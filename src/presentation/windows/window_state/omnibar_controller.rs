//! Omnibar（統合入力欄）のモード調停層（#644）。
//!
//! アドレスバー行の単一 COMBOBOX（[`AddressBar`](crate::presentation::components::address_bar::AddressBar)）を
//! [`OmnibarMode`] に応じて切り替える。従来はフィルター用に別コントロール（`filter_input` EDIT）を
//! 重ねていたが、コントロール実体を COMBOBOX 一本へ統一し（#644）、入力の意味・確定挙動・
//! 背景更新可否をモードで切り替える。モード状態は
//! [`UIComponents::omnibar_mode`](crate::presentation::windows::window_state::ui_components::UIComponents)
//! に明示保持する（可視状態からの暗黙導出は廃止）。
//!
//! 既定の姿は COMBOBOX ではなくパンくず（#676）で、帯には
//! [`BreadcrumbBar`](crate::presentation::components::breadcrumb_bar::BreadcrumbBar) と COMBOBOX が
//! 重なっている。どちらを可視にするかは [`OmnibarMode::uses_edit_control`] が単独で決め、
//! 実際の切り替えは [`apply_mode_visibility`](OmnibarController::apply_mode_visibility) が行う。
//!
//! - パンくず空白部クリック / `4` キーで [`activate_edit`](OmnibarController::activate_edit)（編集モードへ）。
//! - `/`（リストにフォーカス時）で [`activate`](OmnibarController::activate)（フィルターモードへ）。
//!   ツリーにフォーカスがあるときは [`activate_tree_filter`](OmnibarController::activate_tree_filter)
//!   （ツリー絞り込みモードへ。#1447）。
//! - 入力変更（`CBN_EDITCHANGE`）で [`on_query_changed`](OmnibarController::on_query_changed)
//!   （ツリー絞り込み中は [`on_tree_query_changed`](OmnibarController::on_tree_query_changed)）。
//! - `Escape` で各 `deactivate*`（パンくずモードへ戻る）。
//!
//! フィルター/コマンド/検索モード中は現在パスの背景 refresh を抑止し、照合語が上書きされない
//! ようにする（[`refresh_address_drive_bar`](super::StatusUiController::refresh_address_drive_bar) の
//! [`OmnibarMode::allows_path_refresh`] ガード。[#531] と同型の再発防止）。
//!
//! [#531]: 自動 refresh がアドレスバー入力中テキストを上書きする問題。

use super::popup_host::{self, PopupRequest};
use super::ui_components::{BreadcrumbFlyoutPending, OmnibarOrigin};
use super::{FocusedPane, LayoutController, WindowState};
use crate::application::job_manager::ExpansionTarget;
use crate::application::mark_pattern::{MarkPatternError, MarkPatternSpec};
use crate::domain::config::MarkPatternPresetConfig;
use crate::domain::name_matcher::{NameMatcher, NamePatternError};
use crate::domain::named_presets;
use crate::presentation::breadcrumb::{
    FLYOUT_ITEM_LIMIT, FlyoutChildren, FlyoutEntry, flyout_children,
};
use crate::presentation::command_registry;
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::window_state::{
    DirectoryListingController, MetadataSortController, NavigationController, PendingMetadataMark,
    RolesController, StatusUiController, TreeController,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

pub struct OmnibarController;

/// 一時モードが**何に結びついているか**（[`OmnibarController::mode_binding`]）。
///
/// ペイン切替（`dismiss_pane_unbound_modes`）・起点の再構築（`on_model_rebuilt`）・起点の消失
/// （`dismiss_if_origin_gone`）の 3 つの門番が、この分類 1 本から「畳むか」を決める。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModeBinding {
    /// 何にも結びつかない（Breadcrumb / Edit）。そもそも畳む対象でない（`is_transient`）。
    Unbound,
    /// アクティブペインに結びつく候補ドロップダウン（Command / Tabs / Go）。ペインが移れば畳み、
    /// 起点の再列挙では畳まない。
    Pane,
    /// 起点の一覧（[`OmnibarOrigin`]）に結びつく（Filter / Search / Mark）。ペインが移っても
    /// 畳まず、起点が消えた・別の場所へ移ったら畳む。
    Origin,
    /// ツリー（窓に 1 本の共有ビュー）に結びつく（TreeFilter, #1447）。ペインが移っても、
    /// 一覧の再構築・起点の消失があっても畳まない（作用先の一覧を持たない）。
    Tree,
}

impl OmnibarController {
    /// 現在モードに合わせてパンくずと COMBOBOX の可視を入れ替える（#676）。
    ///
    /// モードを書き換える処理は必ずこれを通す。可視の判断を
    /// [`OmnibarMode::uses_edit_control`] 一箇所へ寄せ、モードごとに ShowWindow を
    /// 書き分けないための入口。
    pub fn apply_mode_visibility(state: &WindowState) {
        let editing = state.ui.ui_components.omnibar_mode.uses_edit_control();
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_ref() {
            bc.set_visible(!editing);
        }
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_visible(editing);
        }
    }

    /// モードを変更する唯一の入口（#676）。
    ///
    /// 代入と可視の更新を必ず対にする。`omnibar_mode` を直接代入すると、入力モードなのに
    /// COMBOBOX が隠れたまま（＝フォーカスも入力も届かない）といった不整合が起きるため、
    /// 全モード遷移はここを通す。
    fn set_mode(state: &mut WindowState, window: HWND, mode: OmnibarMode) {
        // パス編集の補完（#1377）は `Edit` の間だけのもの。抜ける全経路（確定・Esc・フォーカス
        // 喪失・他モードへの遷移）がここを通るので、ここで 1 度だけ畳む。
        if mode != OmnibarMode::Edit {
            Self::cancel_path_completion(state);
        }
        state.ui.ui_components.omnibar_mode = mode;
        Self::apply_mode_visibility(state);
        // #833: モード変化に合わせて帯の実効 Mica を再適用する。編集系モードへ入れば帯を不透明化
        // （COMBOBOX の退色防止）、パンくずへ戻れば Mica を復帰する。全モード遷移がこの 1 箇所を
        // 通るため、入口ごとの貼り忘れが起きない。
        LayoutController::apply_header_backdrop(state, window);
    }

    /// パス編集モード（COMBOBOX 可視）へ入る（#676）。
    ///
    /// パンくずの空白部クリック・`Tab` 巡回での立ち寄り（#1532）・コマンドパレットの
    /// `focus-address-bar` の共通入口（既定キー `4` は #1526 で撤去）。全パスを選択状態にして、
    /// そのまま打ち直せるようにする（Explorer / Files と同じ挙動）。
    pub fn activate_edit(state: &mut WindowState, window: HWND) {
        // 他モードから直接来た場合に前モードの後始末を飛ばさない（activate_search と同方針）。
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Edit);

        Self::set_mode(state, window, OmnibarMode::Edit);
        // 編集開始時点の現在パスを流し込む（mode==Edit は refresh のパス書き込みを許すモード）。
        // 全選択（#1547）はこの**あと**に来る必要がある。`SetWindowTextW` が選択を消すため。
        StatusUiController::refresh_address_drive_bar(state, true);

        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_focus();
            ab.select_all();
        }
    }

    /// 編集モードを抜けてパンくずモードへ戻す（#676）。Escape / フォーカス喪失の共通経路。
    pub fn deactivate_edit(state: &mut WindowState, window: HWND) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        Self::restore_path_mode(state);
    }

    /// パンくずのセグメントがクリックされたとき（#676）。その階層へ移動する。
    pub fn on_breadcrumb_segment_clicked(state: &mut WindowState, window: HWND, index: usize) {
        let Some(target) = state
            .ui
            .ui_components
            .breadcrumb_bar
            .as_ref()
            .and_then(|bc| bc.segment_target(index))
        else {
            return;
        };
        let idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_to_path(state, window, idx, target, None);
    }
    // ===== パンくずのシェブロンフライアウト（#825）=====

    /// シェブロン（または「…」）が押されたとき。
    ///
    /// `segment_index` が `Some(i)` なら **セグメント `i` の子フォルダー**を出す。ここは FS への
    /// I/O になるため非同期で取りに行き、届いてから
    /// [`on_breadcrumb_children_ready`](Self::on_breadcrumb_children_ready) がメニューを開く。
    /// `None`（「…」）なら畳まれた祖先を出す。こちらは手元のセグメント列だけで作れるので同期。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと（`None` の枝はポップアップの
    /// モーダルループを回すため `WindowState` を引数に取らない, #1725）。
    pub unsafe fn on_breadcrumb_flyout_requested(
        window: HWND,
        segment_index: Option<usize>,
        x: i32,
        y: i32,
    ) {
        match segment_index {
            // 列挙を投げるだけ（ポップアップは開かない）ので、ここで借りて閉じる。
            Some(index) => {
                if let Some(state) = unsafe { popup_host::state_of(window) } {
                    Self::request_breadcrumb_children(state, window, index, (x, y));
                }
            }
            None => unsafe { Self::show_hidden_ancestors_flyout(window, (x, y)) },
        }
    }

    /// 「…」のフライアウト。幅不足で畳まれた祖先をそのまま並べる（#825）。
    ///
    /// 列挙は要らない（ラベルも移動先も既にセグメント列が持っている）ので、押した場で開く。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    unsafe fn show_hidden_ancestors_flyout(window: HWND, anchor: (i32, i32)) {
        let entries: Vec<FlyoutEntry> = match unsafe { popup_host::state_of(window) } {
            Some(state) => state
                .ui
                .ui_components
                .breadcrumb_bar
                .as_ref()
                .map(|bc| bc.hidden_ancestors())
                .unwrap_or_default()
                .into_iter()
                .map(|segment| FlyoutEntry {
                    label: segment.label,
                    target: segment.target,
                })
                .collect(),
            None => return,
        };
        if entries.is_empty() {
            // 押せたということは省略があったはずだが、レイアウトが入れ替わっていれば空になる。
            return;
        }
        unsafe {
            Self::show_flyout_menu(
                window,
                FlyoutChildren {
                    entries,
                    dropped: 0,
                },
                anchor,
            )
        };
    }

    /// シェブロンの子フォルダー一覧を非同期に取りに行く（#825）。
    ///
    /// FS の解決はアクティブペインの `Navigator`（＝`FileSystemRouter`）へ委ねる。ルーターは
    /// パスのスキームだけで FS を選ぶので、セクション疑似ルート・クラウド・アーカイブ・接続型が
    /// 1 経路で揃う（ツリー側の `populate_tree_children` はノードハンドル前提の分岐なので使えない）。
    fn request_breadcrumb_children(
        state: &mut WindowState,
        window: HWND,
        segment_index: usize,
        anchor: (i32, i32),
    ) {
        let Some(target) = state
            .ui
            .ui_components
            .breadcrumb_bar
            .as_ref()
            .and_then(|bc| bc.segment_target(segment_index))
        else {
            return;
        };
        // 先の要求は捨てる（連続クリックで古い一覧が後から開かないように）。
        Self::cancel_breadcrumb_flyout(state);

        let active_idx = state.ui.pane_manager.active_pane_index();
        let resolved = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&target);
        let fs = match resolved {
            Ok(fs) => fs,
            Err(error) => {
                // 未ログインのクラウドはツリー展開と同じくログイン確認へ誘導する（#780 の合流点）。
                if let Some(service) = target.service_type()
                    && state.services.cloud_fs.fs_for_service(service).is_none()
                    && state.services.auth_services.get(service).is_some()
                {
                    TreeController::confirm_and_run_login(window, service);
                    return;
                }
                Self::notify_error(window, &error);
                return;
            }
        };

        // 列挙フィルタの扱いはリストペイン・ツリーと同じ解決（#835 / #1457）。
        let visibility = DirectoryListingController::resolve_visibility(state, &target);
        let Some(job_id) = state.services.job_manager.as_ref().and_then(|jm| {
            jm.request_tree_expansion(
                fs,
                target.to_fs_path(),
                ExpansionTarget::BreadcrumbFlyout,
                visibility,
            )
        }) else {
            return;
        };
        state.ui.ui_components.breadcrumb_flyout = Some(BreadcrumbFlyoutPending {
            job_id,
            // 押したタブを覚える。列挙待ちの間にタブ／ペインを切り替えられるため（レビュー指摘）。
            view_id: state.ui.pane_manager.panes[active_idx].active_tab().view_id,
            segment_index,
            target,
            anchor,
        });
        // 待っていることをシェブロンで見せる（UI スレッドは止めないので、ここが唯一の手掛かり）。
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_pending_chevron(Some(segment_index));
        }
    }

    /// 子フォルダーの列挙が終わったとき（`ExpansionTarget::BreadcrumbFlyout` 宛の完了通知）。
    ///
    /// 取得中にユーザーは別の場所へ移れるので、**投入したジョブか**・**押したタブのままか**・
    /// **同じセグメントが今も同じ場所を指しているか**・**まだパンくずモードか**を確かめてから
    /// 開く。どれかが崩れていれば結果を捨てる（押した覚えのない場所の一覧が突然開くのを防ぐ）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと（ポップアップのモーダルループを
    /// 回すため `WindowState` を引数に取らない, #1725）。
    pub unsafe fn on_breadcrumb_children_ready(
        window: HWND,
        job_id: crate::application::job_manager::JobId,
        result: Result<Vec<crate::domain::FileItem>, crate::domain::error::AppError>,
    ) {
        // 受理の判定は借用を閉じてから開く（判定自体はポップアップを開かない）。
        let Some((children, anchor)) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| Self::accept_breadcrumb_children(state, window, job_id, result))
        else {
            return;
        };
        unsafe { Self::show_flyout_menu(window, children, anchor) };
    }

    /// 届いた列挙結果を受理するか決め、受理するならメニューの中身と表示位置を返す。
    ///
    /// [`on_breadcrumb_children_ready`](Self::on_breadcrumb_children_ready) から切り出したのは、
    /// **ポップアップを開く前に借用を閉じる**ため（#1725）。ここは `WindowState` を触るだけで
    /// メニューは開かない。
    fn accept_breadcrumb_children(
        state: &mut WindowState,
        window: HWND,
        job_id: crate::application::job_manager::JobId,
        result: Result<Vec<crate::domain::FileItem>, crate::domain::error::AppError>,
    ) -> Option<(FlyoutChildren, (i32, i32))> {
        let pending = state.ui.ui_components.breadcrumb_flyout.take()?;
        if pending.job_id != job_id {
            // 別の（＝より新しい）要求が待っている。取り出した pending を戻して古い結果を捨てる。
            state.ui.ui_components.breadcrumb_flyout = Some(pending);
            return None;
        }
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_pending_chevron(None);
        }
        if state.ui.ui_components.omnibar_mode.uses_edit_control() {
            return None;
        }
        // 押したタブと今のアクティブタブ、押した階層と今のセグメントの両方を照合する。
        let active_view = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .map(|pane| pane.active_tab().view_id);
        let segment_now = state
            .ui
            .ui_components
            .breadcrumb_bar
            .as_ref()
            .and_then(|bc| bc.segment_target(pending.segment_index));
        if !pending.still_targets(active_view, segment_now.as_ref()) {
            return None;
        }
        // 列挙の失敗（アクセス拒否・通信断）は**空一覧として扱わない**。「サブフォルダーは
        // ありません」と出すと、読めなかっただけのフォルダーを「空」と偽って伝えてしまう。
        // キャンセルは押した本人の操作（次のシェブロンを押した）の結果なので黙って捨てる
        // ——ただしキャンセル時は pending も同時に差し替わるので、通常は上の job_id 照合で
        // 弾かれてここへは来ない。
        let dirs = match result {
            Ok(dirs) => dirs,
            Err(crate::domain::error::AppError::OperationCancelled) => return None,
            Err(error) => {
                Self::notify_error(window, &error);
                return None;
            }
        };
        // 既知フォルダーはパンくずと同じローカライズ名で並べる（#2429）。
        let children = flyout_children(
            &pending.target,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            crate::infrastructure::known_folder_names::localized_name,
        );
        Some((children, pending.anchor))
    }

    /// フライアウトのメニューを開き、選ばれたフォルダーへ移動する（#825）。
    ///
    /// ポップアップは同期（閉じるまで戻らない）モーダルループなので、`&mut WindowState` を
    /// 握ったまま回さない——アイコン付きの項目を組んで出し、**閉じた後に**取り直して移動する
    /// （#1725。区間割りは [`popup_host::with_state`]）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    unsafe fn show_flyout_menu(window: HWND, children: FlyoutChildren, anchor: (i32, i32)) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::glyph_icon::glyph;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // アイコン（#678）はテーマ追従色・DPI スケール 16px。ハイコントラストでは
                    // 付かない（#1110）。
                    let theme = &state.ui.theme_state.theme;
                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(
                            crate::presentation::components::popup_menu::MenuPopupStyle::from_theme(
                                theme,
                            ),
                        );
                    if children.entries.is_empty() {
                        builder =
                            builder.add_disabled_item(0, &crate::fl!("breadcrumb-flyout-empty"));
                    }
                    for (i, entry) in children.entries.iter().enumerate() {
                        // id 0 は「何も選ばれなかった」を表すので、項目は 1 始まりにする。
                        builder = builder.add_icon_item(i + 1, &entry.label, glyph::FOLDER);
                    }
                    if children.dropped > 0 {
                        // 上限で落とした分は黙って消さない（「全部出ている」と誤読させない）。
                        builder = builder.add_separator().add_disabled_item(
                            0,
                            &crate::fl!("breadcrumb-flyout-truncated", count = children.dropped),
                        );
                    }
                    Some(PopupRequest::new(builder, window, anchor).with_data(children))
                },
                |state, cmd, children| {
                    if let Some(entry) = (cmd > 0).then(|| children.entries.get(cmd - 1)).flatten()
                    {
                        let idx = state.ui.pane_manager.active_pane_index();
                        NavigationController::navigate_to_path(
                            state,
                            window,
                            idx,
                            entry.target.clone(),
                            None,
                        );
                    }
                    || {}
                },
            );
        }
    }

    // ===== パンくずセグメントのコンテキストメニュー（#1714）=====

    /// セグメントが右クリックされたとき。そのセグメントが指すフォルダーを対象に
    /// 「新しいタブで開く」「もう一方のペインで開く」を出す。
    ///
    /// メニューは `TrackPopupMenu`（同期）なので、フライアウト（[`Self::show_flyout_menu`]）と
    /// 同じく**閉じた後に実行する**。`WM_COMMAND` を親へ回さないのはそのためで、Issue が挙げて
    /// いた「対象を明示的に渡す経路」は要らない——対象はこの関数のスコープに居る。
    /// `IDM_TAB_OPEN_IN_NEW_TAB` のハンドラー（`last_focused_pane` から対象を選ぶ）に乗せると、
    /// 押したセグメントではなくフォーカス行が開いてしまう。
    ///
    /// 投函（#1714 の `post_context_menu_request`）で 1 メッセージ遅れて来るので、その間に
    /// 編集モードへ移っていたら捨てる（フライアウトの陳腐化判定と同型。パンくずが見えていない
    /// のにパンくず由来のメニューが開くのを防ぐ）。
    ///
    /// # `&mut WindowState` を引数に取らない理由（PR#1724 レビュー P2 → #1725）
    ///
    /// **ポップアップを回している間、`WindowState` の排他参照を 1 つも生かしておけない。**
    /// 区間割りは [`popup_host::with_state`] が持つ（理由と 3 区間の意味はそちらのモジュール
    /// コメント）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、`GWLP_USERDATA` に有効な `WindowState`（または null）が
    /// 載っていること。UI スレッドから呼ぶこと。
    pub unsafe fn on_breadcrumb_context_menu_requested(
        window: HWND,
        segment_index: usize,
        x: i32,
        y: i32,
    ) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::glyph_icon::glyph;

        /// 「新しいタブで開く」。id 0 は「何も選ばれなかった」なので 1 始まり。
        const CMD_NEW_TAB: usize = 1;
        /// 「もう一方のペインで開く」。
        const CMD_OTHER_PANE: usize = 2;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    if state.ui.ui_components.omnibar_mode.uses_edit_control() {
                        return None;
                    }
                    let target = state
                        .ui
                        .ui_components
                        .breadcrumb_bar
                        .as_ref()
                        .and_then(|bc| bc.segment_target(segment_index))?;
                    // 待っているシェブロンのフライアウト（#825）はここで畳む。借用を閉じても
                    // 再入は起こるので、**開く前に**列挙ジョブごと落としておく。残すと、メニュー
                    // 表示中に完了が着弾して `on_breadcrumb_children_ready` が 2 枚目のポップアップを
                    // 開く（`show_flyout_menu` は自分が pending を取り出した後に開くので踏まない）。
                    Self::cancel_breadcrumb_flyout(state);
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme))
                        .add_icon_item(
                            CMD_NEW_TAB,
                            &crate::fl!("menu-open-in-new-tab"),
                            glyph::FOLDER,
                        )
                        // 単一ペイン表示でも**項目は出す**。押すと 2 ペインを作ってからそこへ
                        // 開く（#1496。初版は #869 の前例に倣って警告トーストで止めていたが、
                        // 右クリックから辿り着いた利用者が「先に `2` を押す」以外に進めない
                        // 行き止まりだった）。隠すと機能そのものが見えなくなる。
                        .add_icon_item(
                            CMD_OTHER_PANE,
                            &crate::fl!("menu-open-in-other-pane"),
                            glyph::DUAL_PANE,
                        );
                    Some(PopupRequest::new(builder, window, (x, y)).with_data(target))
                },
                |state, cmd, target| {
                    match cmd {
                        CMD_NEW_TAB => {
                            // #1418 の合流点。設定 `new_tab_find_existing`（#1712）もそのまま効く。
                            // ペインはメニューを閉じた**時点**のアクティブを採る（再入で
                            // 切り替わっていればそちらが今の操作対象）。
                            let pane_index = state.ui.pane_manager.active_pane_index();
                            crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
                                state, window, pane_index, target,
                            );
                        }
                        CMD_OTHER_PANE => {
                            NavigationController::open_path_in_other_pane(state, window, target);
                        }
                        _ => {}
                    }
                    || {}
                },
            );
        }
    }

    /// 待っているフライアウト要求を捨てる（#825）。列挙ジョブも止める。
    fn cancel_breadcrumb_flyout(state: &mut WindowState) {
        if let Some(pending) = state.ui.ui_components.breadcrumb_flyout.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(pending.job_id);
        }
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_pending_chevron(None);
        }
    }

    /// 失敗を severity どおりの経路（トースト / モーダル）で知らせる。
    fn notify_error(window: HWND, error: &crate::domain::error::AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }

    /// フィルターモードが有効か。
    pub fn is_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Filter
    }

    /// フィルターモードへ入る。Omnibar を空にし、cue banner を出してフォーカスする。
    /// 既にフィルターモードで**起点が今の一覧**なら入力欄へフォーカスを戻すだけ。
    ///
    /// フィルターモードのまま別のペインへ移ってから `/` を押した場合は**付け替え**——起点側の
    /// 絞り込みを解除してから、今のアクティブペインを起点に空の入力で入り直す（#2216）。
    /// 反対側の照合語を引き継ぐと、打鍵が反対側の一覧を絞り続ける。
    pub fn activate(state: &mut WindowState, window: HWND) {
        // 他モードから直接来た場合に前モードの後始末を飛ばさない（`:` と同じ。#2219）。
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Filter);
        let already = Self::is_active(state) && Self::origin_is_displayed(state);
        if Self::is_active(state) && !already {
            Self::deactivate_inner(state, window, false);
        }
        Self::set_mode(state, window, OmnibarMode::Filter);
        // 同一ディレクトリ refresh でフィルターを維持するための起点を記録する。
        if !already {
            state.ui.ui_components.omnibar_origin = Self::capture_origin(state);
        }
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            // パス表示を退け、照合語入力にする。保持フィルター（#1347）があれば入力欄へ
            // 入れて全選択する（一覧は既にこの語で絞られている——`held_filter` を張った時点
            // （`hold_current_query`）と再構築の再適用（`on_model_rebuilt` →
            // `apply_held_filter`）でモデル側は常に最新なので、ここで改めて
            // `on_query_changed` を呼ぶ必要は無い）。無ければ空（空クエリ＝未フィルター）。
            let held = Self::active_held_filter(state).map(str::to_string);
            ab.set_path(held.as_deref().unwrap_or(""));
            ab.set_cue_banner(Some(&crate::fl!("omnibar-filter-placeholder")));
            // フィルター中に履歴ドロップダウンが出ていれば閉じる（意味衝突の抑止）。
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// 入力テキストが変わったとき（`CBN_EDITCHANGE`）に呼ぶ。**起点の一覧**へ照合語を適用し、
    /// 状態バーを更新する。空文字なら解除（全件表示）。
    pub fn on_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let trimmed = query.trim();
        let arg = (!trimmed.is_empty()).then_some(trimmed);
        let Some(origin) = Self::resolve_origin(state) else {
            return;
        };
        if let Some(lv) = Self::list_view_at(state, origin.pane_index, origin.tab_index) {
            lv.set_filter(arg);
        }
        // フィルターがメタデータ条件を含むなら全件走査を起こし、含まなくなったら取り消す（#2572）。
        MetadataSortController::ensure_metadata_scan(state, origin.pane_index, origin.tab_index);
        // 可視集合が変わったので、絞り込み後の表示リストでロール解決（アイコン）を張り直す。
        // 旧 viewport 前提のままだと、絞り込みで新たに可視化された項目のアイコンが解決されない（#642）。
        if origin.displayed {
            RolesController::seed_roles_updater_for_pane(state, origin.pane_index);
        }
        StatusUiController::update_status_bar(state);
    }

    /// プリセット（#1356）のトークン（`after:2026-09-22 before:2026-09-23` / `size:>=1MB` …）を絞り込みの
    /// 入力欄へ足し、その場で適用する。
    ///
    /// フィルターモードでなければ入る（他の入力モードは `activate` が畳む）。
    /// 入力済みの照合語があれば**空白で区切って末尾へ足す**——検索トークン文法は空白区切りの
    /// AND なので、`*.jpg` に「今月」を足せば「今月の jpg」になる。同じキーを重ねた場合の
    /// 意味（後勝ち / `attr:` は AND）は文法側（`SearchQuery::parse_omnibar_text`）が決める。
    ///
    /// 足した後はキャレットを末尾へ置く。`activate` がフォーカスと同時に全選択しているので、
    /// そのままだと続けて打った 1 文字で足した分ごと消える。
    pub fn append_filter_token(state: &mut WindowState, window: HWND, token: &str) {
        // Filter 自身は畳まれない（入力済みの照合語へ足すのがこの関数の仕事）。
        Self::activate(state, window);
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        let current = ab.get_path();
        let current = current.trim();
        let text = if current.is_empty() {
            token.to_string()
        } else {
            format!("{current} {token}")
        };
        ab.set_path(&text);
        ab.set_caret_to_end();
        Self::on_query_changed(state);
    }

    /// 保存したフィルター（#1451）の照合語で入力欄を**置き換える**。
    ///
    /// [`append_filter_token`](Self::append_filter_token) と違って足さずに置き換えるのは、保存
    /// したフィルターの名前が指すのは条件**全体**だからである。残っている照合語へ単純に足すと、
    /// 選んだ名前（例えば「大きい画像」）と実際に効いている条件（元の照合語 AND 保存条件）が
    /// 食い違う。
    pub fn replace_filter_query(state: &mut WindowState, window: HWND, query: &str) {
        // Filter 自身は畳まれない（`append_filter_token` と同じ）。
        Self::activate(state, window);
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        ab.set_path(query);
        ab.set_caret_to_end();
        Self::on_query_changed(state);
    }

    /// フィルターモードを抜ける（パスモードへ戻る）。フィルターを解除し、Omnibar へ現在パスを
    /// 復元し、リストへフォーカスを戻す。
    pub fn deactivate(state: &mut WindowState, window: HWND) {
        Self::deactivate_inner(state, window, true);
    }

    /// アクティブペインの即時フィルターが**実際に掛かっていれば**解除して `true` を返す（#1442）。
    ///
    /// 「上へ」の 1 段目に使う。[`deactivate`](Self::deactivate) と違ってフォーカスを動かさない
    /// ——「上へ」はツリービューやコマンドバーのボタンからも来るので、解除のついでにリストへ
    /// フォーカスを移すと押した場所から奪ってしまう。
    ///
    /// 判定は Omnibar のモードではなく**モデルが行を隠しているか**（`filter_active`）で行う。
    /// `/` を押しただけ（照合語が空）でもモードは `Filter` のままなので、モードで判定すると
    /// 画面が何も変わらないまま「上へ」が 1 回飲まれる。
    ///
    /// 絞り込みが掛かるのは起点の一覧だけなので、モード中に反対側のペインへ移ってからそちらで
    /// 「上へ」を押した場合は、反対側の一覧が絞り込まれていないため `false`（反対側の移動を
    /// 1 回飲まない、#2216）。
    pub fn clear_filter_if_filtering(state: &mut WindowState, window: HWND) -> bool {
        // 保持フィルター（#1347）が掛かっている一覧では「上へ」の 1 段目を保持解除に使わない
        // ——保持はフォルダー移動をまたいで効くのが仕様で、ナビゲーション自体が解除の合図では
        // ない。held が無ければ従来どおり（#1442 の固定はここを通らず後段の判定へ落ちる）。
        // ただし保持語の上から `/` で打ち直している最中（起点がこの一覧の Filter モード）は
        // 従来どおり 1 段目を解除に充てる——解除先は保持語（`deactivate_inner`）。
        // 保持語をそのまま入れただけ（打ち直していない）なら解除しても画面が変わらないので、
        // 入力が保持語と違うときだけ「打ち直し中」とみなす。
        let editing_here = Self::is_active(state)
            && Self::origin_is_displayed(state)
            && state
                .ui
                .ui_components
                .address_bar
                .as_ref()
                .is_some_and(|ab| Some(ab.get_path().trim()) != Self::active_held_filter(state));
        if Self::active_held_filter(state).is_some() && !editing_here {
            return false;
        }
        if !Self::active_list_view(state).is_some_and(|lv| lv.filter_active()) {
            return false;
        }
        Self::deactivate_inner(state, window, false);
        true
    }

    /// 今の照合語を起点タブの保持フィルター（#1347、[`Tab::held_filter`](super::tab::Tab::held_filter)）
    /// として張り、絞り込みは解かずにモードだけをパンくずへ畳む（`Shift+Enter`）。
    ///
    /// 入力欄が空なら保持を解除する（`Tab::held_filter = None`）。起点タブが引けなければ
    /// 何もしない（Filter モードでなければそもそも呼ばれない・起点のタブが閉じられていれば
    /// 張る先が無い）。実体は [`deactivate_inner`](Self::deactivate_inner) の再利用——保持を
    /// 先に張ってから呼ぶので、`set_filter` は保持語（または解除時は `None`）へ戻る。
    pub fn hold_current_query(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Filter {
            return;
        }
        let Some(origin) = Self::resolve_origin(state) else {
            return;
        };
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let trimmed = query.trim();
        let held = (!trimmed.is_empty()).then(|| trimmed.to_string());
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(origin.pane_index)
            .and_then(|p| p.tabs.get_mut(origin.tab_index))
        {
            tab.held_filter = held;
        }
        Self::deactivate_inner(state, window, true);
    }

    /// アクティブペインの表示中タブの保持フィルター（#1347）を解除する。掛かっていれば
    /// モデルの絞り込みも解いて `true`、掛かっていなければ何もせず `false`。
    ///
    /// [`deactivate`](Self::deactivate) と違ってフォーカスは動かさない——`Esc` の 1 段目
    /// （モードを経ない解除）から呼ぶため、一覧やツリーにあるフォーカスを奪わない。
    pub fn release_held_filter(state: &mut WindowState, _window: HWND) -> bool {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        else {
            return false;
        };
        let had = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
            .is_some_and(|t| t.held_filter.take().is_some());
        if !had {
            return false;
        }
        if let Some(lv) = Self::list_view_at(state, pane_index, tab_index) {
            lv.set_filter(None);
        }
        // フィルターが外れたのでメタデータ走査が不要なら取り消す（#2572）。
        MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        RolesController::seed_roles_updater_for_pane(state, pane_index);
        StatusUiController::update_status_bar(state);
        true
    }

    /// 保持フィルター（#1347）を張る／外す（コマンド `toggle-held-filter`）。
    ///
    /// 判定の順は「入力中 → 保持中 → それ以外」。Filter モードで起点がアクティブ表示中タブなら、
    /// 保持の有無によらず**今の照合語を保持へ移す**（空なら解除）——保持語の上から打ち直して
    /// いる最中に保持中だけを見て解除すると、入力欄に照合語を残したまま一覧が全件へ戻る。
    /// 入力中でなく保持中なら解除。どちらでもなければフィルターモードへ入る（`/` と同じ。
    /// 続けて `Shift+Enter` で保持する）。
    pub fn toggle_held_filter(state: &mut WindowState, window: HWND) {
        if Self::is_active(state) && Self::origin_is_displayed(state) {
            Self::hold_current_query(state, window);
            return;
        }
        if Self::active_held_filter(state).is_some() {
            Self::release_held_filter(state, window);
            return;
        }
        Self::activate(state, window);
    }

    /// アクティブペインの表示中タブの保持フィルター（#1347）。状態バーとコマンドのチェック表示が使う。
    pub fn active_held_filter(state: &WindowState) -> Option<&str> {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        pane.active_tab().held_filter.as_deref()
    }

    /// 保持フィルター（#1347）の照合語を、フォルダーを選んだコピー/移動とフォルダーサイズの
    /// 配下計算にも効かせるマスクとして取り出す（#2229）。
    ///
    /// 設定 `[filter] held_scopes_operations`（既定オフ）がオンで、かつ保持フィルターが
    /// 張られているときだけ `Some` を返す。呼び出し側はここで得たマスクを
    /// [`TransferSource::with_subtree`](crate::application::job_manager::TransferSource::with_subtree)
    /// 等へそのまま渡す。
    ///
    /// 保持語が `content:` / `tag:` など I/O が要るトークンだけで条件が 1 つも残らない
    /// （[`ItemCondition::parse_for_listing`](crate::application::item_condition::ItemCondition::parse_for_listing)
    /// が全部落とす）なら、一覧側は絞らずに全件表示している——それでもマスクとして返すと、
    /// 一覧に何の効果も無い保持語のせいで操作対象だけが空になる。一覧の
    /// [`set_filter_impl`](crate::application::item_model::ItemModel) と同じ解釈で判定する。
    ///
    /// メタデータ条件（`width:` / `title:` など, #2572）を含む保持語もマスクとして返す。操作側の
    /// 展開（`SubtreeMask`）がジョブのスレッドで 1 件ずつ読んで評価する（#2577）。判定に
    /// `ItemCondition::parse`（メタデータを落とす）を使うと、`width:>1920` だけの保持語が「条件なし」に
    /// 見えて、一覧は絞っているのに操作は全件を運ぶ。
    pub fn held_scope_mask(state: &WindowState) -> Option<String> {
        let held = Self::active_held_filter(state)?;
        let scoped = state
            .services
            .config_repository
            .as_ref()
            .is_some_and(|repo| repo.load().held_filter_scopes_operations());
        if !scoped {
            return None;
        }
        if crate::application::item_condition::ItemCondition::parse_for_listing(held)
            .condition
            .is_empty()
        {
            return None;
        }
        Some(held.to_string())
    }

    /// [`deactivate`](Self::deactivate) の本体。`focus_list` が偽ならフォーカスを動かさない。
    ///
    /// 解除するのは**起点の一覧**（#2216）。アクティブペインの一覧に掛けると、モード中にペインを
    /// 移ってから `Esc` を押したとき反対側（掛かっていない）を解除して、起点側が帯の表示なしに
    /// 絞り込まれたまま残る。起点が引けないとき（起点のタブを閉じた直後。テストではモードを経ずに
    /// 絞り込んだ一覧を「上へ」で解除する #1442 の固定がこれに当たる）はアクティブペインの
    /// 表示中タブへ掛ける——掛かっていない一覧への解除は無害。
    fn deactivate_inner(state: &mut WindowState, window: HWND, focus_list: bool) {
        let target = Self::resolve_origin(state)
            .map(|o| (o.pane_index, o.tab_index, o.displayed))
            .or_else(|| Self::active_tab_location(state).map(|(p, t)| (p, t, true)));
        if let Some((pane_index, tab_index, displayed)) = target {
            // モデルのフィルターを解除する——ただしそのタブに保持フィルター（#1347）があれば
            // 全件表示ではなく保持語へ戻す（Esc / 入力を畳んでも保持は解けない）。
            let held = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .and_then(|p| p.tabs.get(tab_index))
                .and_then(|t| t.held_filter.clone());
            if let Some(lv) = Self::list_view_at(state, pane_index, tab_index) {
                // 保持中はフォルダーを照合から免除する（#2229）。全件表示（held=None）は
                // set_filter のままでよい。
                match held.as_deref() {
                    Some(q) => lv.set_held_filter(q),
                    None => lv.set_filter(None),
                }
            }
            // 解除（または保持語へ戻す）でメタデータ走査の要否が変わる（#2572）。
            MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
            // 全件表示へ戻ったので、旧フィルター表示リストで seed されたロール解決を全件で張り直す（#642）。
            if displayed {
                RolesController::seed_roles_updater_for_pane(state, pane_index);
            }
        }
        // モードを戻してから Omnibar 表示を現在パスへ復元する（mode==Breadcrumb なので
        // refresh のパス上書きガードは効かない）。
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_origin = None;
        if focus_list {
            Self::restore_path_mode(state);
        } else {
            Self::restore_path_display(state);
        }
        StatusUiController::update_status_bar(state);
    }

    /// 入力モードからパンくずモードへ戻るときの共通復帰処理。cue banner を消し、パンくず/
    /// Omnibar へ現在パスを復元し、リストへフォーカスを戻す。呼び出し前に `omnibar_mode` を
    /// [`OmnibarMode::Breadcrumb`] へ戻しておくこと（refresh のパス上書きガードを通すため）。
    fn restore_path_mode(state: &mut WindowState) {
        Self::restore_path_display(state);
        if let Some(lv) = Self::active_list_view(state) {
            lv.set_focus();
        }
    }

    /// [`restore_path_mode`](Self::restore_path_mode) のうち**表示の復帰だけ**を行う。
    ///
    /// フォーカスを移動しないため、フォーカス喪失を契機とする復帰（`CBN_KILLFOCUS`）から
    /// 呼べる。そこでリストへフォーカスを移すと、ユーザーがクリックした先からフォーカスを
    /// 奪い返してしまう。
    fn restore_path_display(state: &mut WindowState) {
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_cue_banner(None);
        }
        // 可視は呼び出し元の set_mode が既に確定させている。
        StatusUiController::refresh_address_drive_bar(state, true);
    }

    /// 編集モード中に COMBOBOX がフォーカスを失ったとき（#676）。
    ///
    /// 入力を破棄してパンくずへ戻す（Explorer / Files と同じ）。フォーカスは既に他所へ
    /// 移っているので奪い返さない。
    pub fn on_edit_focus_lost(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Edit {
            return;
        }
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        Self::restore_path_display(state);
    }

    /// アクティブペインに結びつく一時モード（Command / Tabs / Go）を畳む。
    ///
    /// **アクティブペインを移す入口**（対ペインへのフォーカス切替 #1404）が移る前に呼ぶ。
    /// Filter / Search / Mark は起点の一覧に結びついている（[`OmnibarOrigin`]）ので、ペインを
    /// 移っても畳まない——絞り込んだ一覧を見ながら反対側を操作できる（#2216）。TreeFilter は
    /// 窓に 1 本の共有ツリーに作用するのでペインに関係なく畳まない（#1447）。Command / Tabs / Go は
    /// 候補のドロップダウンで、アクティブペインだけ移すと帯に候補が残ったままになるため畳む。
    /// 分類は [`mode_binding`](Self::mode_binding) の網羅 `match` なので、モードを足すと
    /// 「何に結びつくか」をそこで決めるまで通らない。
    pub fn dismiss_pane_unbound_modes(state: &mut WindowState, window: HWND) {
        let mode = state.ui.ui_components.omnibar_mode;
        if Self::is_transient(mode) && Self::mode_binding(mode) == ModeBinding::Pane {
            Self::fold_current_mode(state, window);
        }
    }

    /// 一時的な入力モード（Filter / TreeFilter / Command / Search / Mark / Tabs）を、`keep` 以外なら畳む。
    ///
    /// モードは同時に 1 つしか立たない（`omnibar_mode` は単一の値）ので、「`keep` 以外を全部
    /// 畳む」は「今のモードが `keep` でなければ畳む」と同じ。各 `activate_*` は自分のモードを
    /// `keep` にして呼ぶ——自分は畳まず、`already` で入力を保持する。モードの外から「今のモードが
    /// 何であれ畳んでから進む」入口（プリセットからのフィルター投入 #1356）は `activate` 経由で
    /// ここを通る。
    ///
    /// `dismiss_*_if_active` を入口ごとに並べる形だと、モードを 1 つ足すたびに列挙漏れが起きる
    /// （#1392 で `Tabs` を 2 か所落とし、#2219 で `activate_command` の Search 抜けが見つかった）。
    /// 畳み方の対応表は [`fold_current_mode`](Self::fold_current_mode) の網羅 `match` 1 か所で、
    /// モードを足すとそこで決めるまでコンパイルが通らない。
    ///
    /// Edit は一時モードでない（`is_transient`）ので `keep` に関係なく畳まない——`deactivate_edit`
    /// は入力を捨てるだけで、続く `set_mode` と `set_path("")` が同じ後始末をする。加えて
    /// `deactivate_edit` は `restore_path_mode` で一覧へフォーカスを移すため、通すと直後の
    /// `activate_*` が帯へ戻す往復が 1 つ増える（逆向きの Filter などから Edit へ入るときは
    /// 相手側の後始末で同じ往復が起きる。これは従来どおりで、ここでは増やさないだけ）。
    fn dismiss_transient_modes_except(state: &mut WindowState, window: HWND, keep: OmnibarMode) {
        let mode = state.ui.ui_components.omnibar_mode;
        if mode != keep && Self::is_transient(mode) {
            if mode == OmnibarMode::TreeFilter {
                // 次のモードへ移るための後始末ではツリーへフォーカスを送らない（#1447）。送ると
                // 同期の `ILVN_GOT_FOCUS` で `last_focused_pane` が TreeView に変わり、一覧から
                // `:` で開いたパレットが一覧向けのコマンドを候補から落とす。ツリーへ戻すのは
                // `Esc`（`fold_current_mode`）だけ。
                Self::deactivate_tree_filter_inner(state, window, false);
            } else {
                Self::fold_current_mode(state, window);
            }
        }
    }

    /// 一時的な入力モード（Filter / TreeFilter / Command / Search / Mark / Tabs）か。
    ///
    /// Breadcrumb は既定の姿、Edit は「同じ帯のもう 1 つの姿」（[`OmnibarMode`] の doc）で、
    /// 別モードへ入るときに畳む対象ではない。`match` は網羅なので、モードを足すと
    /// 「activate 系が畳む相手か」をここで決めるまで通らない。
    fn is_transient(mode: OmnibarMode) -> bool {
        match mode {
            OmnibarMode::Breadcrumb | OmnibarMode::Edit => false,
            OmnibarMode::Filter
            | OmnibarMode::TreeFilter
            | OmnibarMode::Command
            | OmnibarMode::Search
            | OmnibarMode::Mark
            | OmnibarMode::Tabs
            | OmnibarMode::Go => true,
        }
    }

    /// モードが何に結びつくか（[`ModeBinding`]）。
    ///
    /// - [`Origin`](ModeBinding::Origin)（Filter / Search / Mark）: 入力が起点の一覧に作用する。
    ///   **アクティブペインが移っても畳まない**（絞り込んだ一覧を見ながら反対側を操作できる,
    ///   #2216）代わりに、**起点の一覧が消えた・別の場所へ移ったら畳む**（`on_model_rebuilt` /
    ///   `dismiss_if_origin_gone`）。
    /// - [`Pane`](ModeBinding::Pane)（Command / Tabs / Go）: 候補のドロップダウンで一覧に作用しないため
    ///   逆——ペインが移れば畳み、起点の再列挙では畳まない。
    /// - [`Tree`](ModeBinding::Tree)（TreeFilter, #1447）: 作用先は窓に 1 本の共有ツリー。
    ///   ペイン切替でも起点の再構築・消失でも畳まない。
    /// - [`Unbound`](ModeBinding::Unbound)（Breadcrumb / Edit）: そもそも畳む対象でない
    ///   （`is_transient`）。
    ///
    /// この 3 か所（ペイン切替の分類・起点消失の門番・再列挙の門番）が以前は別々の非網羅
    /// `matches!` だったため、モードを足しても黙って通った（#1392 で `Tabs` を落とした型）。
    fn mode_binding(mode: OmnibarMode) -> ModeBinding {
        match mode {
            OmnibarMode::Breadcrumb | OmnibarMode::Edit => ModeBinding::Unbound,
            OmnibarMode::Command | OmnibarMode::Tabs | OmnibarMode::Go => ModeBinding::Pane,
            OmnibarMode::Filter | OmnibarMode::Search | OmnibarMode::Mark => ModeBinding::Origin,
            OmnibarMode::TreeFilter => ModeBinding::Tree,
        }
    }

    /// 今のモードを畳んでパンくずへ戻す。モードごとの後始末（`deactivate_*`）の対応表はここ
    /// （#2219 / #2225）。`Esc`（`KeyboardHandler::handle_escape_key`）はこれを 1 回呼ぶだけで、
    /// activate 系は `dismiss_transient_modes_except`、対ペインへの切替は
    /// [`dismiss_pane_unbound_modes`](Self::dismiss_pane_unbound_modes) を通ってここへ来る。
    ///
    /// 起点の一覧が消えた・移ったときに畳む経路だけは `fold_pane_bound_mode` が別に持つ——
    /// あちらはフォーカスを一覧へ戻すかを呼び出し側が選ぶ（`focus_list`）ため `deactivate_*_inner`
    /// を直に呼ぶ。対象は [`mode_binding`](Self::mode_binding) が
    /// [`Origin`](ModeBinding::Origin) のモードに限られ、そちらの `match` も網羅。
    ///
    /// 畳んだら `true`。Breadcrumb は畳む相手が無いので何もせず `false`——`Esc` はこれで
    /// 「モード解除で消費した」か「終了確認へ進む」かを分ける。
    pub fn fold_current_mode(state: &mut WindowState, window: HWND) -> bool {
        match state.ui.ui_components.omnibar_mode {
            OmnibarMode::Breadcrumb => return false,
            OmnibarMode::Edit => Self::deactivate_edit(state, window),
            OmnibarMode::Filter => Self::deactivate(state, window),
            OmnibarMode::TreeFilter => Self::deactivate_tree_filter(state, window),
            OmnibarMode::Command => Self::deactivate_command(state, window),
            OmnibarMode::Search => Self::deactivate_search(state, window),
            OmnibarMode::Mark => Self::deactivate_mark(state, window),
            OmnibarMode::Tabs => Self::deactivate_tabs(state, window),
            OmnibarMode::Go => Self::deactivate_go(state, window),
        }
        true
    }

    // ===== ツリー絞り込み（#1447 / OmnibarMode::TreeFilter）=====

    /// `/` の入口。ツリーにフォーカスがある（かつツリーが表示中）ならツリー絞り込み
    /// （[`activate_tree_filter`](Self::activate_tree_filter)）、それ以外は一覧の絞り込み
    /// （[`activate`](Self::activate)）へ入る。
    ///
    /// 振り分けの基準は `last_focused_pane`（削除・コピーなど「対象を取る」コマンドと同じ選び方）。
    pub fn activate_for_focus(state: &mut WindowState, window: HWND) {
        let tree_focused = state.ui.layout_state.show_tree_view
            && state.ui.layout_state.last_focused_pane == FocusedPane::TreeView;
        if tree_focused {
            Self::activate_tree_filter(state, window);
        } else {
            Self::activate(state, window);
        }
    }

    /// ツリー絞り込みモードか。
    pub fn is_tree_filter_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::TreeFilter
    }

    /// ツリー絞り込みモードへ入る。Omnibar を空にし、cue banner を出してフォーカスする。
    /// 既にツリー絞り込みモードなら入力欄へフォーカスを戻して全選択するだけ（照合語は保つ）。
    ///
    /// Filter と違って起点（[`OmnibarOrigin`]）は記録しない——作用先は窓に 1 本の共有ツリーで、
    /// 一覧のペインやタブに結びつかない（[`ModeBinding::Tree`]）。
    pub fn activate_tree_filter(state: &mut WindowState, window: HWND) {
        // 他モードから直接来た場合に前モードの後始末を飛ばさない（`activate` と同じ）。
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::TreeFilter);
        let already = Self::is_tree_filter_active(state);
        Self::set_mode(state, window, OmnibarMode::TreeFilter);
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-tree-filter-placeholder")));
            // 履歴ドロップダウンが出ていれば閉じる（意味衝突の抑止。Filter と同じ）。
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// 入力テキストが変わったとき（`CBN_EDITCHANGE`）に呼ぶ。ツリーへ照合語を適用し、
    /// アイコン解決と状態バーを更新する。空白だけなら解除（全ノード表示）。
    pub fn on_tree_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let trimmed = query.trim();
        let arg = (!trimmed.is_empty()).then_some(trimmed);
        if let Some(tv) = state.ui.tree_view_state.view.as_ref() {
            tv.set_tree_filter(arg);
        }
        // 可視集合が変わったので、絞り込み後の表示でロール解決（アイコン）を張り直す（#642 と同型）。
        TreeController::submit_role_resolves_for_visible_tree_nodes(state);
        StatusUiController::update_status_bar(state);
    }

    /// ツリーのルート再構築（`rebuild_tree_roots`）でモデルが作り直されたあとに呼び、
    /// ツリー絞り込み中なら入力欄の照合語を新しいモデルへ掛け直す。モードが違えば何もしない。
    pub fn reapply_tree_filter(state: &mut WindowState) {
        if Self::is_tree_filter_active(state) {
            Self::on_tree_query_changed(state);
        }
    }

    /// 絞り込みを維持したままツリーへフォーカスを移す（`Enter` / `Shift+Enter`。モードは
    /// TreeFilter のまま。一覧の Filter の `Enter` と同型）。
    pub fn focus_tree_keeping_filter(state: &WindowState) {
        if let Some(tv) = state.ui.tree_view_state.view.as_ref() {
            tv.set_focus();
        }
    }

    /// ツリーを非表示にしたとき（メニューの［フォルダーツリー］・設定の反映）に呼ぶ。
    /// ツリー絞り込み中なら畳む（#1447）。
    ///
    /// [`ModeBinding::Tree`] はペイン切替でも一覧の再構築でも畳まない分類なので、ツリー自体が
    /// 消える経路はここで明示的に畳む。残すと帯の打鍵が見えないツリーを絞り込み、`Enter` /
    /// `Esc` が非表示のツリーへフォーカスを送ってキー入力が吸われる。フォーカスは呼び出し側が
    /// 一覧へ戻すので、ここでは動かさない。
    pub fn dismiss_tree_filter_for_hidden_tree(state: &mut WindowState, window: HWND) {
        if Self::is_tree_filter_active(state) {
            Self::deactivate_tree_filter_inner(state, window, false);
        }
    }

    /// ツリー絞り込みモードを抜ける（パスモードへ戻る）。絞り込みを解除し、Omnibar へ現在パスを
    /// 復元し、ツリーへフォーカスを戻して現在地を表示する。
    pub fn deactivate_tree_filter(state: &mut WindowState, window: HWND) {
        Self::deactivate_tree_filter_inner(state, window, true);
    }

    /// [`deactivate_tree_filter`](Self::deactivate_tree_filter) の本体。`focus_tree` が偽なら
    /// フォーカスを動かさない。`omnibar_origin` は触らない（TreeFilter は起点を使わない）。
    fn deactivate_tree_filter_inner(state: &mut WindowState, window: HWND, focus_tree: bool) {
        if let Some(tv) = state.ui.tree_view_state.view.as_ref() {
            tv.set_tree_filter(None);
        }
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        Self::restore_path_display(state);
        if focus_tree {
            Self::focus_tree_keeping_filter(state);
        }
        // 絞り込み中は隠れていた現在地を、全ノード表示へ戻ったツリーで見せる。ただしツリー
        // 選択のロック中（#1898）は揃えない——絞り込みで選んだノードがロックした選択で、
        // 現在地へ戻すとそれを奪う。
        if !TreeController::is_locked(state) {
            TreeController::sync_tree_with_current_path(state, window);
        }
        TreeController::submit_role_resolves_for_visible_tree_nodes(state);
        StatusUiController::update_status_bar(state);
    }

    // ===== コマンドパレット（#42 / OmnibarMode::Command）=====

    /// コマンドパレットを起動する。Omnibar を空にし、全コマンドを候補としてドロップダウンに出す。
    pub fn activate_command(state: &mut WindowState, window: HWND) {
        // フィルターが有効な状態（'/' フィルター→Enter でリストへ戻り Filter モードのままの経路）から
        // 遷移する場合は、先に前モードの cleanup を通す。これを怠ると Command 上書き後の
        // deactivate_command() で `lv.set_filter(None)` が通らず、Path モードなのにリストが隠れ
        // フィルター状態で残る。他モードも同じ（Search を落としていた: #2219）。
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Command);
        Self::set_mode(state, window, OmnibarMode::Command);
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-command-placeholder")));
            ab.set_focus();
            ab.select_all();
        }
        // 名指しできるユーザー定義コマンド（#1344）は**開いたときに 1 度だけ**解決する
        // （`ConfigRepository::load` はキャッシュを持たず、打鍵ごとに呼ぶと UI スレッドで
        // config.toml の読み込みと TOML 解析が走る）。
        state.ui.ui_components.omnibar_user_commands = Self::resolve_user_commands(state);
        // 空クエリ = 全コマンドを候補投入。
        Self::populate_command_candidates(state, "");
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// コマンドモードで入力が変わったとき（`CBN_EDITCHANGE`）に呼ぶ。照合語でファジー絞り込みして
    /// 候補ドロップダウンを更新する。
    pub fn on_command_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        Self::populate_command_candidates(state, query.trim());
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// 現在選択中（未選択なら先頭）のコマンドを実行する。コマンドモードを抜けてから
    /// id を [`CommandHandler`] へ渡し、既存のディスパッチへ合流させる。
    ///
    /// **`WM_COMMAND` を自窓へ送らず、ディスパッチャーを直に呼ぶ**（#1896）。ここは
    /// `&mut WindowState` を握っており、送ると受け側の `WM_COMMAND` 腕が `GWLP_USERDATA` から
    /// もう 1 本の `&mut WindowState` を作って排他参照が重なる。入口の 1 つ（候補クリックの
    /// `CBN_SELENDOK`）はそもそも `CommandHandler::handle` の中なので、送ると `WM_COMMAND` の
    /// 中から `WM_COMMAND` を送る形にもなっていた。
    ///
    /// ユーザー定義コマンド（#1344）だけはコマンド id を経由せず、**エイリアスで**
    /// [`UserCommandController::run_by_alias`] を呼ぶ。候補はパレットを開いた時点の
    /// スナップショットで、ここへ来るまでに config が外部編集されうる——並び順 index を
    /// 送ると、同じ位置に別の登録が入れ替わっていたときに画面で選んだのとは違う外部
    /// プロセスが起動する。
    ///
    /// **コマンドが走るとき、フォーカスは必ず一覧にある**（#2079 / #2087）。先に
    /// [`deactivate_command`](Self::deactivate_command) → `restore_path_mode` → `lv.set_focus()`
    /// を通し、本物の `SetFocus` は `WM_SETFOCUS` → `ILVN_GOT_FOCUS`（`notify_parent` は
    /// `SendMessageW`）を**同期に**起こして `handle_got_focus` が `last_focused_pane = ListView`
    /// にしてから、`CommandHandler::handle` が呼ばれる。したがってパレット経由のコマンドは、
    /// パレットを開く前にツリーへフォーカスを置いていても常に**一覧の選択**を対象にする——
    /// `Scope::List` を掲載条件にしないことを「ツリー選択へ届く」根拠にしてはいけない。
    /// 順序（フォーカス復帰 → 実行）は下のテストが固定し、`GOT_FOCUS` → `last_focused_pane`
    /// の側は `listview_notify_handler::handle_got_focus` が持つ。
    ///
    /// [`UserCommandController::run_by_alias`]: crate::presentation::windows::window_state::UserCommandController::run_by_alias
    pub fn execute_selected_command(state: &mut WindowState, window: HWND) {
        use crate::presentation::command_registry::PaletteTarget;

        let sel = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| ab.get_cur_sel())
            .unwrap_or(0);
        let target = state
            .ui
            .ui_components
            .omnibar_command_results
            .get(sel)
            .cloned();
        // 先にモードを畳んでから実行する（実行がナビゲーション等を伴っても状態が整合するように）。
        Self::deactivate_command(state, window);
        match target {
            Some(PaletteTarget::Builtin(id)) => unsafe {
                crate::presentation::command_handler::CommandHandler::handle(
                    window,
                    state,
                    WPARAM(id),
                    LPARAM(0),
                );
            },
            Some(PaletteTarget::UserCommand(alias)) => {
                super::UserCommandController::run_by_alias(state, &alias, window);
            }
            None => {}
        }
    }

    /// コマンドモードを抜けてパスモードへ戻す。候補リストを消して履歴を復元し、パスを書き戻す。
    pub fn deactivate_command(state: &mut WindowState, window: HWND) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_command_results.clear();
        state.ui.ui_components.omnibar_user_commands.clear();
        // 候補で差し替えたリストを片付け、履歴ドロップダウンを復元する。
        Self::rebuild_history_items(state);
        Self::restore_path_mode(state);
    }

    // ===== タブ一覧（#1392 / OmnibarMode::Tabs）=====

    /// タブ一覧を開く。Omnibar を空にし、開いているタブ（最終アクティブ順・現在のタブを除く）と
    /// 閉じたタブ（#1343）を候補としてドロップダウンに出す。
    ///
    /// 器はコマンドパレット（[`activate_command`](Self::activate_command)）と同じで、
    /// 他モードから来たときの後始末も同じ順で通す。行の並びと絞り込みは
    /// [`tab_list`](super::tab_list) が持つ（ここで組み立て直すと、モデルのテストが通っても
    /// 実機の並びだけが別物になる——#1355 と同じ理由）。
    pub fn activate_tabs(state: &mut WindowState, window: HWND) {
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Tabs);
        Self::set_mode(state, window, OmnibarMode::Tabs);
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-tabs-placeholder")));
            ab.set_focus();
            ab.select_all();
        }
        // 行は開いたときに 1 度だけ組む（`omnibar_tab_rows` の doc）。
        state.ui.ui_components.omnibar_tab_rows =
            super::tab_list::collect_rows(&state.ui.pane_manager);
        Self::populate_tab_candidates(state, "");
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// タブ一覧モードで入力が変わったとき（`CBN_EDITCHANGE`）に呼ぶ。照合語で絞り込んで
    /// 候補ドロップダウンを更新する。
    pub fn on_tabs_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        Self::populate_tab_candidates(state, query.trim());
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// 現在選択中（未選択なら先頭）の行へ跳ぶ。モードを畳んでから、開いているタブなら
    /// [`tab_ops::jump_to_tab`]、閉じたタブなら記録を取り出して
    /// [`tab_ops::reopen_closed_entry`] へ渡す。
    ///
    /// 行が持つのは同一性で、**ここで引き直す**——開いている間に届いた `AppMessage`
    /// （#1991 の自動クローズ等）でそのタブが消えていれば何もしない。閉じたタブも
    /// `index` の記録が表示したときのパスと違えば取りやめる（表示した行と違う場所を開くより、
    /// 何もしないほうが正しい。履歴一覧 #1389 と同じ規則）。
    ///
    /// 先に畳むのはコマンドパレットと同じ理由——`restore_path_mode` が一覧へフォーカスを
    /// 戻してから切替に入るので、切替後のフォーカス移動（`TabFocus::ContentView`）が
    /// 「隠れた一覧にフォーカスが残る」形にならない。
    ///
    /// [`tab_ops::jump_to_tab`]: crate::presentation::keyboard::tab_ops::jump_to_tab
    /// [`tab_ops::reopen_closed_entry`]: crate::presentation::keyboard::tab_ops::reopen_closed_entry
    pub fn execute_selected_tab(state: &mut WindowState, window: HWND) {
        use super::tab_list::{TabTarget, resolve_open};
        use crate::presentation::keyboard::tab_ops;

        let sel = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| ab.get_cur_sel())
            .unwrap_or(0);
        let target = state.ui.ui_components.omnibar_tab_results.get(sel).cloned();
        Self::deactivate_tabs(state, window);
        match target {
            Some(TabTarget::Open { pane_id, view_id }) => {
                if let Some((pane_index, tab_index)) =
                    resolve_open(&state.ui.pane_manager, pane_id, view_id)
                {
                    unsafe { tab_ops::jump_to_tab(state, window, pane_index, tab_index) };
                }
            }
            Some(TabTarget::Closed { index, path }) => {
                let still_there = state
                    .ui
                    .pane_manager
                    .closed_tabs()
                    .iter_recent_first()
                    .any(|(i, closed)| i == index && closed.path == path);
                if !still_there {
                    return;
                }
                let Some(closed) = state.ui.pane_manager.remove_closed_tab(index) else {
                    return;
                };
                let pane_index = state.ui.pane_manager.active_pane_index();
                unsafe { tab_ops::reopen_closed_entry(state, window, pane_index, closed) };
            }
            None => {}
        }
    }

    /// タブ一覧モードを抜けてパンくずへ戻す。候補を消して履歴ドロップダウンを復元し、
    /// パスを書き戻す（`deactivate_command` と同型）。
    pub fn deactivate_tabs(state: &mut WindowState, window: HWND) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_tab_results.clear();
        state.ui.ui_components.omnibar_tab_rows.clear();
        Self::rebuild_history_items(state);
        Self::restore_path_mode(state);
    }

    /// 開いたときの行（`omnibar_tab_rows`）を絞り込んで COMBOBOX の候補リストを差し替え、
    /// `omnibar_tab_results` を表示順で同期する。
    fn populate_tab_candidates(state: &mut WindowState, query: &str) {
        use super::tab_list::filter_rows;

        let rows = filter_rows(query, &state.ui.ui_components.omnibar_tab_rows);
        state.ui.ui_components.omnibar_tab_results =
            rows.iter().map(|r| r.target.clone()).collect();
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.clear_items();
            for row in &rows {
                ab.add_plain_item(&row.label);
            }
        }
    }

    // ===== 場所へ移動（#1425 / OmnibarMode::Go）=====

    /// 場所へ移動モード（#1425）へ入る。器と流れはタブ一覧（[`activate_tabs`](Self::activate_tabs)）
    /// と同じで、候補は [`goto_list`](super::goto_list) が組む。
    pub fn activate_go(state: &mut WindowState, window: HWND) {
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Go);
        Self::set_mode(state, window, OmnibarMode::Go);
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-go-placeholder")));
            ab.set_focus();
            ab.select_all();
        }
        // 行は開いたときに 1 度だけ組む（`omnibar_go_rows` の doc）。
        let sources = Self::gather_go_sources(state);
        state.ui.ui_components.omnibar_go_rows = super::goto_list::collect_rows(&sources);
        Self::populate_go_candidates(state, "");
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// 候補源を集める。**応答待ちを起こしうる問い合わせはしない**——UI スレッドで開くたびに
    /// 走るので、ボリュームラベル（`GetVolumeInformationW`）やピンのシェル表示名
    /// （`pinned_display_name`）は引かない（ネットワークドライブ・NAS で数十秒止まる）。
    /// ドライブは文字の列挙（`GetLogicalDrives`）、定番フォルダーは既知フォルダーの実パス
    /// （存在は確かめない。`AppAliasSources::builtin` と同じ）と一度だけ組む表引きの表示名だけ。
    fn gather_go_sources(state: &WindowState) -> super::goto_list::GotoSources {
        use super::NavigationController;
        use super::goto_list::{BuiltinSource, DriveSource, GotoSources};
        use crate::application::location_alias::{AliasSources, BuiltinFolder};
        use crate::domain::virtual_path::VirtualPath;

        let services = &state.services;
        let history = &services.history_manager;
        // ドライブ行に併記する「入る場所」は、確定時の `navigate_to_drive` と同じ規則
        // （`drive_entry_target`）で求める。設定の読み込みは開いたときの 1 回だけ。
        let remember = services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .remember_drive_dirs();
        let current = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let drives = services
            .file_system
            .list_drives()
            .unwrap_or_default()
            .into_iter()
            .map(|root| {
                let root_path = VirtualPath::from_string(&root);
                let remembered = NavigationController::drive_memory_key(&root_path)
                    .and_then(|c| history.drive_dir(c))
                    .map(|dir| VirtualPath::from_string(&dir));
                let target = NavigationController::drive_entry_target(
                    &root_path, &current, remembered, remember,
                );
                let entry = (target != root_path).then(|| target.to_canonical_url());
                DriveSource { root, entry }
            })
            .collect();
        let alias_sources =
            crate::presentation::location_alias_sources::AppAliasSources::new(Vec::new());
        let builtin = BuiltinFolder::ALL
            .into_iter()
            .filter_map(|folder| {
                let path = alias_sources.builtin(folder)?;
                let name = crate::infrastructure::known_folder_names::localized_name(
                    std::path::Path::new(&path),
                );
                Some(BuiltinSource { folder, path, name })
            })
            .collect();
        GotoSources {
            registered: services.registered_folder_manager.get(),
            pinned: services
                .cloud_fs
                .pinned_folder_manager()
                .map(|m| m.get())
                .unwrap_or_default(),
            drives,
            builtin,
            history: history.get_history().unwrap_or_default(),
        }
    }

    /// 場所へ移動モードで入力が変わったとき（`CBN_EDITCHANGE`）に呼ぶ。
    pub fn on_go_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        Self::populate_go_candidates(state, query.trim());
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// 現在選択中（未選択なら先頭）の行の場所へ移動する。モードを畳んでから移動するのは
    /// [`execute_selected_tab`](Self::execute_selected_tab) と同じ理由。移動先はその時点の
    /// アクティブペイン。候補が無ければ畳むだけ。
    ///
    /// 行の指す先は文字列（パス）かドライブ文字で、開いている間に候補源が変わっても別の場所へは
    /// 跳ばない。消えた場所なら通常のナビゲーションが「見つかりません」を返す。
    pub fn execute_selected_go(state: &mut WindowState, window: HWND) {
        use super::NavigationController;
        use super::goto_list::GotoTarget;
        use crate::domain::virtual_path::VirtualPath;

        let sel = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| ab.get_cur_sel())
            .unwrap_or(0);
        let target = state.ui.ui_components.omnibar_go_results.get(sel).cloned();
        Self::deactivate_go(state, window);
        let pane_index = state.ui.pane_manager.active_pane_index();
        match target {
            // 登録フォルダー・定番・履歴。ID ベースのクラウド（GD / Box）で未ログインなら、
            // アドレス欄の Enter と同じくログイン確認を挟む（ログイン後にそこへ移動する）。
            Some(GotoTarget::Path(path)) => {
                let target = VirtualPath::from_string(&path);
                if crate::presentation::keyboard::KeyboardHandler::confirm_id_based_login(
                    state, window, &target,
                ) {
                    return;
                }
                NavigationController::navigate_to_path(
                    state,
                    window,
                    pane_index,
                    target,
                    Some(String::new()),
                );
            }
            // ピン留めはホームのピン留め一覧と同じ開き方（サービスルートのログイン確認・
            // ドライブのルートの #1350 入場）。
            Some(GotoTarget::Pinned(path)) => {
                crate::presentation::windows::listview_notify_handler::open_pinned_listing_item(
                    state, window, pane_index, &path,
                );
            }
            Some(GotoTarget::Drive(letter)) => NavigationController::navigate_to_drive(
                state,
                window,
                pane_index,
                VirtualPath::from_string(&format!("{letter}:\\")),
            ),
            None => {}
        }
    }

    /// 場所へ移動モードを抜けてパンくずへ戻す（`deactivate_tabs` と同型）。
    pub fn deactivate_go(state: &mut WindowState, window: HWND) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_go_results.clear();
        state.ui.ui_components.omnibar_go_rows.clear();
        Self::rebuild_history_items(state);
        Self::restore_path_mode(state);
    }

    /// 開いたときの行（`omnibar_go_rows`）を絞り込んで COMBOBOX の候補リストを差し替え、
    /// `omnibar_go_results` を表示順で同期する。
    fn populate_go_candidates(state: &mut WindowState, query: &str) {
        let rows = super::goto_list::filter_rows(query, &state.ui.ui_components.omnibar_go_rows);
        state.ui.ui_components.omnibar_go_results = rows.iter().map(|r| r.target.clone()).collect();
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.clear_items();
            for row in &rows {
                ab.add_plain_item(&row.label);
            }
        }
    }

    // ===== 検索（#649 / OmnibarMode::Search）=====

    /// 検索モード（#649）が有効か。
    pub fn is_search_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Search
    }

    /// 検索モードを起動する。Omnibar を空にし、cue banner を出してフォーカスする。
    /// 既に検索モードで起点が今の一覧なら入力欄へフォーカスを戻すだけ（入力中の検索語を保持する）。
    /// 別のペインへ移ってから押した場合は付け替える（[`activate`](Self::activate) と同じ）。
    pub fn activate_search(state: &mut WindowState, window: HWND) {
        // 他モードから遷移する場合は、先に前モードの cleanup を通す
        // （activate_command と同じ理由: フィルター解除やコマンド候補の片付けを飛ばさない）。
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Search);
        let already = Self::is_search_active(state) && Self::origin_is_displayed(state);
        if Self::is_search_active(state) && !already {
            Self::deactivate_search_inner(state, window, false);
        }
        Self::set_mode(state, window, OmnibarMode::Search);
        // 同一ディレクトリ refresh で検索語を維持するための起点を記録する。
        if !already {
            state.ui.ui_components.omnibar_origin = Self::capture_origin(state);
        }
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-search-placeholder")));
            // 検索語入力中に履歴ドロップダウンが出ていれば閉じる（意味衝突の抑止）。
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// 入力中の検索条件で検索を実行する（Enter 確定）。検索モードを畳んでから
    /// `search://{起点フォルダー}?q={検索語}...` へナビゲートする（#482 基盤へ合流）。
    /// 入力は `report type:image after:2026-01-01` のトークン文法で解釈する（#650）。
    /// 条件が 1 つも取れなければ（空白のみ等）解除だけ行う。
    ///
    /// 起点も移動先も**モードを始めたペイン**（#2216）。検索語を打っている途中で反対側のペインを
    /// クリックしても、確定は始めた側で開く。起点のタブが既に無ければ解除だけ行う。
    pub fn execute_search(state: &mut WindowState, window: HWND) {
        let text = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let query = crate::domain::virtual_path::SearchQuery::parse_omnibar_text(&text);
        if query.is_empty() {
            Self::deactivate_search(state, window);
            return;
        }
        // 読めない正規表現（`m/^img` の閉じ忘れ等）はここで止める（#1444）。`NameMatcher::parse`
        // は部分一致へ倒すので、そのまま進むと基底配下を全部走査した末に 0 件が返るだけで、
        // 利用者には `/` が足りないという手掛かりが出ない。マークの確定（`execute_mark`）と
        // 同じく、理由をトーストで知らせてモードを畳まず打ち直させる。**打鍵ごとに評価される
        // 即時フィルターは対象外**——確定点が無く、隠れる行がその場で見えるので黙って倒す。
        if let Err(e) = NameMatcher::try_parse(&query.term) {
            Self::toast_name_pattern_error(state, &e);
            return;
        }
        if Self::refuse_unreadable_exclude(state, &text) {
            return;
        }
        let target = Self::resolve_origin(state).and_then(|origin| {
            // 起点のタブが隠れていれば（通常はタブ切替の再構築で畳まれている）開く先が無い。
            if !origin.displayed {
                return None;
            }
            let current = state
                .ui
                .pane_manager
                .panes
                .get(origin.pane_index)?
                .tabs
                .get(origin.tab_index)?
                .navigator
                .get_current_path();
            Some((origin.pane_index, search_target(current, query)))
        });
        // 先にモードを畳んでからナビゲートする（execute_selected_command と同方針）。
        Self::deactivate_search(state, window);
        if let Some((pane_index, target)) = target {
            NavigationController::navigate_to_path(state, window, pane_index, target, None);
        }
    }

    /// 現在フォルダー配下の空フォルダーを検索する（#941）。ツールメニュー / コマンドパレット
    /// から起動し、`search://{現在フォルダー}?empty=folders` へ直接ナビゲートする（Omnibar へは
    /// 入らない。条件が固定で打ち込む余地がないため）。
    ///
    /// 結果は最外殻の空フォルダーだけで、実体パスを持つ。そのまま複数選択して削除できる。
    pub fn search_empty_folders(state: &mut WindowState, window: HWND) {
        let query = crate::domain::virtual_path::SearchQuery {
            empty_folders: true,
            ..Default::default()
        };
        let idx = state.ui.pane_manager.active_pane_index();
        // 現在地が既に検索結果なら base を引き継ぐ（`search://` の入れ子を防ぐ）。
        let Some(target) = state
            .ui
            .pane_manager
            .panes
            .get(idx)
            .map(|p| search_target(p.get_current_path(), query))
        else {
            return;
        };
        NavigationController::navigate_to_path(state, window, idx, target, None);
    }

    /// サブフォルダー平坦化トグル（#1424）。現在フォルダー配下の全項目を 1 枚に合流させる
    /// `search://{現在フォルダー}?flatten=1` へ移動する／既に平坦化表示なら元フォルダーへ戻す。
    /// [`search_empty_folders`](Self::search_empty_folders) と同じく Omnibar へは入らず直接ナビゲートする。
    pub fn toggle_flatten(state: &mut WindowState, window: HWND) {
        let idx = state.ui.pane_manager.active_pane_index();
        let Some(target) = state
            .ui
            .pane_manager
            .panes
            .get(idx)
            .map(|p| flatten_toggle_target(p.get_current_path()))
        else {
            return;
        };
        NavigationController::navigate_to_path(state, window, idx, target, None);
    }

    /// 保存したフィルター（#1451）の条件で検索する。Omnibar モードには入らず、アクティブ
    /// ペインの現在地から直接 `search://` へ移動する（[`search_empty_folders`](Self::search_empty_folders)
    /// と同じ形——固定条件を打ち込む余地がないため）。
    ///
    /// 条件が 1 つも取れなければ（空文字・空白のみの登録）何もしない。読めない名前パターン
    /// （`m/…/` の閉じ忘れ等）は [`execute_search`](Self::execute_search) と同じくトーストで
    /// 知らせて移動しない。
    pub fn search_with_query(state: &mut WindowState, window: HWND, text: &str) {
        let query = crate::domain::virtual_path::SearchQuery::parse_omnibar_text(text);
        if query.is_empty() {
            return;
        }
        if let Err(e) = NameMatcher::try_parse(&query.term) {
            Self::toast_name_pattern_error(state, &e);
            return;
        }
        if Self::refuse_unreadable_exclude(state, text) {
            return;
        }
        let idx = state.ui.pane_manager.active_pane_index();
        let Some(target) = state
            .ui
            .pane_manager
            .panes
            .get(idx)
            .map(|p| search_target(p.get_current_path(), query))
        else {
            return;
        };
        NavigationController::navigate_to_path(state, window, idx, target, None);
    }

    /// 読めない除外パターン（`exclude:a/b` のように途中に区切りがある、#1400）での確定を
    /// トーストで断る。断ったら真。
    ///
    /// トークン文法の規約どおり `parse_omnibar_text` は読めない値を条件なしへ倒すので、その
    /// まま進むと除外したつもりの配下が結果に並び、利用者には除外が効いていない理由が見えない。
    /// 読めない正規表現（#1444）と同じく確定点で知らせる。文言は「除外してコピー / 移動」
    /// （#1406）と同じ文法の同じ誤りなので共有する。
    fn refuse_unreadable_exclude(state: &mut WindowState, text: &str) -> bool {
        let Some(pattern) =
            crate::domain::virtual_path::SearchQuery::unreadable_exclude_pattern(text)
        else {
            return false;
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!(
                "error-exclude-pattern-path",
                pattern = pattern
            )));
        }
        true
    }

    /// 検索モードを抜けてパスモードへ戻す。Omnibar へ現在パスを復元し、リストへフォーカスを戻す。
    pub fn deactivate_search(state: &mut WindowState, window: HWND) {
        Self::deactivate_search_inner(state, window, true);
    }

    /// [`deactivate_search`](Self::deactivate_search) の本体。`focus_list` が偽ならフォーカスを
    /// 動かさない（背景にいる起点の再構築で畳むとき。[`on_model_rebuilt`](Self::on_model_rebuilt)）。
    fn deactivate_search_inner(state: &mut WindowState, window: HWND, focus_list: bool) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_origin = None;
        if focus_list {
            Self::restore_path_mode(state);
        } else {
            Self::restore_path_display(state);
        }
    }

    // ===== パターン一括マーク（#860 / OmnibarMode::Mark）=====

    /// マークモード（#860）が有効か。
    pub fn is_mark_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Mark
    }

    /// マークモードを起動する（`G`）。**直前に確定したパターンを入力欄へ復元し全選択**して
    /// おく。そのまま Enter で再適用でき、打ち始めれば 1 打鍵目で置き換わる。
    ///
    /// 記憶したパターンを入力欄という見える場所へ出すことで、`mark-pattern-toggle` が何に
    /// 効くかをここで確認できる。既にマークモードなら入力欄へフォーカスを戻すだけ（入力中の
    /// パターンを保持する）。
    ///
    /// **名前付きプリセット（#1487）はここには出さない。** 呼び出しは
    /// [`mark_preset_menu`](super::mark_preset_menu) のポップアップが担う——理由（キーボードで
    /// 選べない・COMBOBOX が編集欄を上書きする）はそちらのモジュールに書いてある。
    pub fn activate_mark(state: &mut WindowState, window: HWND) {
        // 他モードから直接来た場合に前モードの後始末を飛ばさない（activate_search と同方針）。
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Mark);

        // 起点が別のペインなら付け替える（[`activate`](Self::activate) と同じ、#2216）。
        let already = Self::is_mark_active(state) && Self::origin_is_displayed(state);
        if Self::is_mark_active(state) && !already {
            Self::deactivate_mark_inner(state, window, false);
        }
        Self::set_mode(state, window, OmnibarMode::Mark);
        if !already {
            state.ui.ui_components.omnibar_origin = Self::capture_origin(state);
        }
        let previous = state.ui.ui_components.omnibar_mark_pattern.clone();
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            ab.set_path(previous.as_deref().unwrap_or(""));
            ab.set_cue_banner(Some(&crate::fl!("omnibar-mark-placeholder")));
            // パターン入力中に履歴ドロップダウンが出ていれば閉じる（意味衝突の抑止）。
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// 入力中のパターンでマークを確定する（Enter）。該当行を `spec` の動作どおりに動かし、
    /// 入力を**そのまま**（スイッチ込みで）記憶してからモードを畳む。
    ///
    /// 空入力なら何も適用せず解除だけ行う（記憶も変えない）。書式が読めない入力は
    /// トーストで知らせ、**モードを畳まない**——畳むと打ち直しにもう一度 `G` が要る。
    pub fn execute_mark(state: &mut WindowState, window: HWND) {
        let pattern = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let pattern = pattern.trim().to_string();
        let spec = match MarkPatternSpec::parse(&pattern) {
            Ok(spec) => spec,
            // 空入力は「何も打っていない」なので黙って畳む（#860 からの挙動）。
            Err(MarkPatternError::Blank) => {
                Self::deactivate_mark(state, window);
                return;
            }
            Err(e) => {
                Self::toast_mark_error(state, &e);
                return;
            }
        };
        // 当てる先は**モードを始めた一覧**（#2216）。パターンを打っている途中で反対側のペインを
        // クリックしても、確定は始めた側に効く。起点のタブが既に無い・隠れている
        // （`execute_search` と同じ規則）なら一覧には当てず記憶だけ更新する。
        let target = Self::resolve_origin(state)
            .filter(|origin| origin.displayed)
            .map(|origin| (origin.pane_index, origin.tab_index));
        Self::apply_parsed_mark(state, &spec, pattern, target);
        Self::deactivate_mark(state, window);
    }

    /// 生の入力 1 本でマークを適用し、直前パターンとして記憶する（#1487）。
    ///
    /// プリセットのポップアップ（[`mark_preset_menu`](super::mark_preset_menu)）から呼ぶ入口。
    /// Omnibar を経由しないので**モードには入らない**が、解析・適用・記憶・書式の誤りの
    /// 知らせ方は `G` の確定とまったく同じ経路を通す——別に書くと、スイッチを足したときに
    /// 片方だけ古くなる。
    ///
    /// 空入力（パターンを書いていない登録）は黙って何もしない。`G` の空入力と同じ扱いで、
    /// 「何も打っていない」ものを誤りとして知らせない。
    pub fn apply_mark_pattern(state: &mut WindowState, pattern: &str) {
        let pattern = pattern.trim().to_string();
        match MarkPatternSpec::parse(&pattern) {
            // モードを経由しないので当てる先はアクティブペインの表示中タブ。
            Ok(spec) => {
                let target = Self::active_tab_location(state);
                Self::apply_parsed_mark(state, &spec, pattern, target);
            }
            Err(MarkPatternError::Blank) => {}
            Err(e) => Self::toast_mark_error(state, &e),
        }
    }

    /// 解析済みの `spec` を `target`（`(pane_index, tab_index)`）の一覧へ当て、`pattern` を直前
    /// パターンとして記憶する。`target` が `None`（起点のタブが閉じられた等）なら記憶だけ更新する。
    fn apply_parsed_mark(
        state: &mut WindowState,
        spec: &MarkPatternSpec,
        pattern: String,
        target: Option<(usize, usize)>,
    ) {
        if let Some(target) = target {
            Self::mark_or_defer(state, spec, &pattern, target, false);
        }
        state.ui.ui_components.omnibar_mark_pattern = Some(pattern);
        StatusUiController::update_status_bar(state);
    }

    /// 直前に確定したパターンでマークをトグルする（`mark-pattern-toggle`）。該当行が全てマーク済みなら解除、
    /// そうでなければ付与。記憶が無ければ何もしない（モードにも入らない）。
    ///
    /// 記憶はスイッチ込みの生入力なので、対象の絞り込み（`-D` / `-F`）は引き継がれる。動作
    /// スイッチ（`-U` / `-!`）を見ないのはコントローラー側の規約（`on_toggle_mark_by_pattern`）。
    /// 解析できない記憶は残らない（`execute_mark` が確定時に弾く）ので、ここで失敗したら黙って
    /// 何もしない。
    pub fn toggle_mark_with_last_pattern(state: &mut WindowState) {
        let Some(pattern) = state.ui.ui_components.omnibar_mark_pattern.clone() else {
            return;
        };
        let Ok(spec) = MarkPatternSpec::parse(&pattern) else {
            return;
        };
        if let Some(target) = Self::active_tab_location(state) {
            Self::mark_or_defer(state, &spec, &pattern, target, true);
        }
        StatusUiController::update_status_bar(state);
    }

    /// `(pane, tab)` の一覧へマークを当てる。メタデータ条件（#2578）で、表示中の行に未走査の
    /// ファイルがあるときは当てず、タブに待ちを置いて全件走査を起こす（完了で
    /// [`MetadataSortController::apply_pending_mark`] が 1 回だけ当てる）。`toggle` は集合トグル
    /// （`mark-pattern-toggle`）かどうか。
    fn mark_or_defer(
        state: &mut WindowState,
        spec: &MarkPatternSpec,
        pattern: &str,
        (pane_index, tab_index): (usize, usize),
        toggle: bool,
    ) {
        let Some(lv) = Self::list_view_at(state, pane_index, tab_index) else {
            return;
        };
        if !(spec.reads_metadata() && lv.mark_awaits_metadata()) {
            if toggle {
                lv.toggle_mark_by_pattern(spec);
            } else {
                lv.mark_by_pattern(spec);
            }
            // 後から確定したパターンマークが優先する。前のメタデータ条件の待ちを残すと、走査の
            // 完了で利用者の最後の操作（`-U *` での全解除など）が黙って覆される。
            state.ui.pane_manager.panes[pane_index].tabs[tab_index].pending_metadata_mark = None;
            return;
        }
        // 既に待ちがあれば上書きする（メタデータ条件の要求どうしでは最後の 1 回だけを当てる）。
        let tab = &mut state.ui.pane_manager.panes[pane_index].tabs[tab_index];
        let location = tab.navigator.get_current_path().to_canonical_url();
        tab.pending_metadata_mark = Some(PendingMetadataMark {
            pattern: pattern.to_string(),
            toggle,
            location,
            // 待つ全件走査は `ensure_metadata_scan` が出したときに記録する。既に飛んでいる走査は
            // 待ち先にしない（場所で絞った走査かもしれない）。
            awaiting: None,
        });
        // 走査が出なければ（読めるファイルが 0 件など）`ensure` が今ある値で当てて待ちを消費する。
        // 待ちが残った＝本当に待つときだけ知らせる。
        MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        let waiting = state.ui.pane_manager.panes[pane_index].tabs[tab_index]
            .pending_metadata_mark
            .is_some();
        if waiting && let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-mark-pattern-awaiting-metadata"
            )));
        }
    }

    /// 設定からパターンマークのプリセット（#1487）を読み、一覧に出せる形へ整える。
    ///
    /// **ポップアップを開く直前に 1 度だけ**呼ぶ（`ConfigRepository::load` はキャッシュを
    /// 持たないので、頻繁に呼ぶと UI スレッドで config.toml の解析が走る）。整えた結果を
    /// 設定へ書き戻すことはしない（呼び出しただけで原本に触らない）。
    pub fn resolve_mark_presets(state: &WindowState) -> Vec<MarkPatternPresetConfig> {
        let Some(repo) = state.services.config_repository.as_ref() else {
            return Vec::new();
        };
        named_presets::sanitize(repo.load().mark_pattern_presets.unwrap_or_default())
    }

    /// 設定から保存したフィルター（#1451）を読み、一覧に出せる形へ整える。
    ///
    /// [`resolve_mark_presets`](Self::resolve_mark_presets) と同型——**ポップアップを開く直前に
    /// 1 度だけ**呼ぶ（`ConfigRepository::load` はキャッシュを持たない）。整えた結果を設定へ
    /// 書き戻すことはしない。
    pub fn resolve_saved_filters(
        state: &WindowState,
    ) -> Vec<crate::domain::config::SavedFilterConfig> {
        let Some(repo) = state.services.config_repository.as_ref() else {
            return Vec::new();
        };
        named_presets::sanitize(repo.load().saved_filters.unwrap_or_default())
    }

    /// 書式が読めなかったことを利用者へ知らせる（#1487 / #1459）。
    fn toast_mark_error(state: &mut WindowState, error: &MarkPatternError) {
        let message = match error {
            // 呼び出し側が先に畳むので、ここへは来ない。
            MarkPatternError::Blank => return,
            MarkPatternError::MissingPattern => crate::fl!("toast-mark-pattern-missing"),
            // 正規表現の誤りはマークに固有でないので、文言は検索の確定と共有する（#1444）。
            MarkPatternError::UnterminatedRegex => {
                Self::toast_name_pattern_error(state, &NamePatternError::UnterminatedRegex);
                return;
            }
            MarkPatternError::InvalidRegex(reason) => {
                Self::toast_name_pattern_error(
                    state,
                    &NamePatternError::InvalidRegex(reason.clone()),
                );
                return;
            }
            // 条件トークン（#1459）——黙って条件なしへ倒すと全件マークが走るため、綴りのまま
            // 知らせる（`filtered_refusal_message` と同じ整形）。
            MarkPatternError::UnreadableToken(tokens) => crate::fl!(
                "toast-mark-pattern-unreadable-token",
                tokens = tokens.join(" / ")
            ),
            MarkPatternError::UnsupportedToken(tokens) => crate::fl!(
                "toast-mark-pattern-unsupported-token",
                tokens = tokens
                    .iter()
                    .map(|key| format!("{key}:"))
                    .collect::<Vec<_>>()
                    .join(" / ")
            ),
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// 名前のパターン（`m/…/`）が読めなかったことを利用者へ知らせる（#1444）。
    ///
    /// 読み方は [`NameMatcher`] 1 か所に揃えてあるので、理由の文言も入口で分けない——
    /// マークの確定（`G`）と検索の確定（`S`）が同じ打ち間違いに同じことを言う。
    fn toast_name_pattern_error(state: &mut WindowState, error: &NamePatternError) {
        let message = Self::name_pattern_error_message(error);
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// 名前パターンが読めなかった理由の文言（#1444）。検索・マークのトーストと、条件付き
    /// コピー / 移動（#1451）の断りで同じ言い方を使う。
    pub fn name_pattern_error_message(error: &NamePatternError) -> String {
        match error {
            NamePatternError::UnterminatedRegex => {
                crate::fl!("toast-name-pattern-unterminated-regex")
            }
            NamePatternError::EmptyRegex => crate::fl!("toast-name-pattern-empty-regex"),
            NamePatternError::InvalidRegex(reason) => {
                crate::fl!("toast-name-pattern-invalid-regex", reason = reason.clone())
            }
        }
    }

    /// マークモードを抜けてパンくずモードへ戻す。
    pub fn deactivate_mark(state: &mut WindowState, window: HWND) {
        Self::deactivate_mark_inner(state, window, true);
    }

    /// [`deactivate_mark`](Self::deactivate_mark) の本体。`focus_list` の意味は
    /// [`deactivate_search_inner`](Self::deactivate_search_inner) と同じ。
    fn deactivate_mark_inner(state: &mut WindowState, window: HWND, focus_list: bool) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_origin = None;
        if focus_list {
            Self::restore_path_mode(state);
        } else {
            Self::restore_path_display(state);
        }
    }

    /// レジストリをファジー絞り込みして COMBOBOX の候補リストを差し替え、`omnibar_command_results`
    /// を表示順で同期する。
    ///
    /// 掲載対象はパレット掲載（`in_palette`）かつ**現在の文脈で実行可能**なコマンドに限る（#876）。
    /// COMBOBOX はグレーアウト表示ができないため、選択が無いときの「コピー」等、実行できない
    /// コマンドは候補から外す。エイリアスを付けたユーザー定義コマンド（#1344）も同じ列に並ぶ。
    ///
    /// 絞り込み・並べ替え・行の文言はレジストリ側（[`command_registry::palette_candidates`]）が
    /// 持つ。ここで組み立て直すと、レジストリのテストが通っても実機の並びだけが別物に
    /// なりうる（#1355）。
    fn populate_command_candidates(state: &mut WindowState, query: &str) {
        let ctx = StatusUiController::command_context(state);
        let candidates = command_registry::palette_candidates(
            query,
            &ctx,
            &state.ui.ui_components.omnibar_user_commands,
        );

        state.ui.ui_components.omnibar_command_results =
            candidates.iter().map(|c| c.target.clone()).collect();
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.clear_items();
            for c in &candidates {
                ab.add_plain_item(&c.label);
            }
        }
    }

    /// 設定から、名指しできるユーザー定義コマンド（#1344）を解決する。
    ///
    /// 採用できなかったエイリアス（語形不正・内蔵との衝突・重複）は `log::warn!` に落とす。
    /// トーストにしないのは、パレットを開くたびに同じ警告が積み上がるため——利用者への
    /// 提示は設定ダイアログ側が入力時に行う。
    fn resolve_user_commands(
        state: &WindowState,
    ) -> Vec<crate::presentation::command_registry::user_entries::UserEntry> {
        use crate::presentation::command_registry::user_entries;

        let Some(repo) = state.services.config_repository.as_ref() else {
            return Vec::new();
        };
        let (entries, conflicts) = user_entries::resolve(&repo.load());
        for conflict in &conflicts {
            log::warn!(
                "user_commands: エイリアス '{}'（{}）は採用できません（{:?}）。",
                conflict.alias,
                conflict.display,
                conflict.problem
            );
        }
        entries
    }

    /// 履歴ドロップダウン項目を作り直す（#42 コマンドモード終了時の復元、起動時の初期投入で共用）。
    /// ナビゲーション履歴と登録フォルダーを、起動時と同じ手順で投入する。
    pub fn rebuild_history_items(state: &WindowState) {
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        ab.clear_items();
        let history = state
            .services
            .history_manager
            .get_history()
            .unwrap_or_default();
        // ホーム/セクションノード（#656）は固定ローカライズ名で表示する（英語フォールバック
        // の address_bar_path を生で出さない）。
        for h in history.into_iter().rev() {
            let vp = crate::domain::virtual_path::VirtualPath::from_string(&h);
            ab.add_history_display(&crate::presentation::utils::display_path(&vp), &h);
        }
        let registered = state.services.registered_folder_manager.get();
        for r in registered {
            let vp = crate::domain::virtual_path::VirtualPath::from_string(&r.path);
            ab.add_history_display(&crate::presentation::utils::display_path(&vp), &r.path);
        }
    }

    /// 保持フィルター（#1347、[`Tab::held_filter`](super::tab::Tab::held_filter)）が張られた
    /// タブなら、その表示中一覧へ再適用する。無ければ何もしない（新モデルは未フィルターのまま）。
    ///
    /// [`on_model_rebuilt`](Self::on_model_rebuilt) の冒頭から呼ぶ——保持はモードと独立に
    /// フォルダー移動をまたいで効くため、Filter/Search/Mark の判定（`mode_binding`）より
    /// 前に適用する。
    pub(crate) fn apply_held_filter(state: &mut WindowState, pane_index: usize) {
        let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        else {
            return;
        };
        let Some(held) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_index))
            .and_then(|t| t.held_filter.clone())
        else {
            return;
        };
        if let Some(lv) = Self::list_view_at(state, pane_index, tab_index) {
            // 保持中はフォルダーを照合から免除する（#2229）。フォルダー選択のコピー/移動へ
            // マスクを効かせるには、保持中でもフォルダーが辿れ・選べる必要がある。
            lv.set_held_filter(&held);
        }
        // 保持語がメタデータ条件なら走査を起こす（#2572）。
        MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        RolesController::seed_roles_updater_for_pane(state, pane_index);
        StatusUiController::update_status_bar(state);
    }

    /// `pane_index` のペインの表示中タブのモデルが再構築された直後に呼ぶ（#644）。
    /// フィルター / 検索 / マークモード中のとき、再構築が「起点の一覧の同一ディレクトリの refresh
    /// （ファイル操作完了・ファイル監視）」なら入力（フィルターは照合語を新モデルへ再適用、検索は
    /// 入力中の検索語、マークは入力中のパターン）を維持し、「起点の一覧の別ディレクトリへの
    /// ナビゲーション」ならモードを畳む（#642 の transient 性）。
    ///
    /// 判定は**起点**（[`OmnibarOrigin`]）に対して行う（#2216）。アクティブペインで判定すると、
    /// モード中に反対側のペインへ移ってからそちらが再列挙されたとき、別ディレクトリなら畳んで
    /// 起点側の絞り込みが取り残され、同じディレクトリなら反対側の新モデルへ起点の照合語が
    /// 再適用される。具体的には:
    ///
    /// - 起点のタブがもう無い（タブやペインを閉じた）→ 畳む。
    /// - 再構築されたのが起点でないペイン → 何もしない（起点の一覧は変わっていない）。
    /// - 起点のペインだが表示中タブが起点のタブでない（タブを切り替えた）→ 畳む。同じフォルダーを
    ///   開いていても、別のタブの新モデルへ照合語を持ち越さない。
    /// - 起点のタブで別ディレクトリ → 畳む。同一ディレクトリ → 維持（Filter は再適用）。
    ///
    /// 畳まないとき refresh のパス上書きガードが効き続けるのは従来どおり（アドレスバーは照合語を
    /// 保持し、起点側が別の場所へ移った時点で畳まれて現在パスへ戻る）。
    pub fn on_model_rebuilt(state: &mut WindowState, window: HWND, pane_index: usize) {
        // 保持フィルター（#1347）は Omnibar のモードと独立に効く——起点に結びつく一時モード
        // （Filter/Search/Mark）の判定より前に、そのペインの表示中タブへ毎回再適用する。
        Self::apply_held_filter(state, pane_index);
        let mode = state.ui.ui_components.omnibar_mode;
        if Self::mode_binding(mode) != ModeBinding::Origin {
            return;
        }
        let keep = match Self::resolve_origin(state) {
            None => false,
            Some(origin) if origin.pane_index != pane_index => return,
            Some(origin) => {
                origin.displayed
                    && state
                        .ui
                        .ui_components
                        .omnibar_origin
                        .as_ref()
                        .is_some_and(|o| o.canonical == origin.canonical)
            }
        };
        // 畳むときにリストへフォーカスを戻すのは、起点がアクティブペインのときだけ（従来の
        // 「アクティブペインの再構築で畳む」と同じ範囲）。背景にいる起点が別の場所へ移されて
        // 畳まれる場合（反対側からのパス同期など）、利用者はツリーや反対側の一覧を操作している
        // 最中なので、そこからフォーカスを奪わない。
        let focus_list = pane_index == state.ui.pane_manager.active_pane_index();
        match (mode, keep) {
            // 同一ディレクトリ: 未フィルターで再構築された新モデルへ照合語を再適用する。
            (OmnibarMode::Filter, true) => Self::on_query_changed(state),
            (OmnibarMode::Search, true) | (OmnibarMode::Mark, true) => {}
            (_, false) => Self::fold_pane_bound_mode(state, window, focus_list),
            _ => {}
        }
    }

    /// 起点の一覧が**再構築を伴わずに**消えたときに呼び、一時モード（Filter / Search / Mark）の
    /// 起点が引けなくなっていれば畳む（#2216）。
    ///
    /// 呼ぶのは最後のタブを閉じてペインごと消す `close_tab`——タブを 1 枚閉じる・デュアルを
    /// シングルへ戻すといった他の消し方は残った一覧の再構築を伴うので
    /// [`on_model_rebuilt`](Self::on_model_rebuilt) が同じ判定を行う。フォーカスは動かさない
    /// （閉じた後のフォーカス復帰は呼び出し側が行う）。
    pub fn dismiss_if_origin_gone(state: &mut WindowState, window: HWND) {
        if Self::mode_binding(state.ui.ui_components.omnibar_mode) != ModeBinding::Origin
            || Self::resolve_origin(state).is_some()
        {
            return;
        }
        Self::fold_pane_bound_mode(state, window, false);
    }

    /// 起点に結びつくモード（Filter / Search / Mark）を、フォーカスの扱いを選べる解除経路で畳む。
    ///
    /// [`fold_current_mode`](Self::fold_current_mode) と対になる表で、違いは `focus_list` だけ
    /// （呼び出し元は起点が背景にいるとき一覧へフォーカスを移さない）。`match` は網羅なので、
    /// モードを足すと「ここでも畳むのか」を決めるまで通らない——それ以外の腕が空なのは
    /// [`mode_binding`](Self::mode_binding) が [`Origin`](ModeBinding::Origin) の門番で弾かれて
    /// 到達しないため。
    fn fold_pane_bound_mode(state: &mut WindowState, window: HWND, focus_list: bool) {
        match state.ui.ui_components.omnibar_mode {
            OmnibarMode::Filter => Self::deactivate_inner(state, window, focus_list),
            OmnibarMode::Search => Self::deactivate_search_inner(state, window, focus_list),
            OmnibarMode::Mark => Self::deactivate_mark_inner(state, window, focus_list),
            OmnibarMode::Breadcrumb
            | OmnibarMode::Edit
            | OmnibarMode::TreeFilter
            | OmnibarMode::Command
            | OmnibarMode::Tabs
            | OmnibarMode::Go => {}
        }
    }

    /// アクティブペインの表示中タブを起点として記録する形にする（#2216）。
    fn capture_origin(state: &WindowState) -> Option<OmnibarOrigin> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?;
        let tab = pane.active_tab();
        Some(OmnibarOrigin {
            pane_id: pane.id,
            view_id: tab.view_id,
            canonical: tab.navigator.get_current_path().to_canonical_url(),
        })
    }

    /// 起点（[`OmnibarOrigin`]）を今の `(pane_index, tab_index)` へ引き直す。タブやペインが
    /// 既に閉じられていれば `None`。
    fn resolve_origin(state: &WindowState) -> Option<ResolvedOrigin> {
        let origin = state.ui.ui_components.omnibar_origin.as_ref()?;
        let (pane_index, tab_index) =
            super::tab_list::resolve_open(&state.ui.pane_manager, origin.pane_id, origin.view_id)?;
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let tab = pane.tabs.get(tab_index)?;
        Some(ResolvedOrigin {
            pane_index,
            tab_index,
            displayed: pane.active_tab_index() == tab_index,
            canonical: tab.navigator.get_current_path().to_canonical_url(),
        })
    }

    /// 起点がアクティブペインの表示中タブか。モード中に別のペインへ移っていれば偽。
    fn origin_is_displayed(state: &WindowState) -> bool {
        Self::resolve_origin(state).is_some_and(|o| {
            o.displayed && o.pane_index == state.ui.pane_manager.active_pane_index()
        })
    }

    /// アクティブペインの表示中タブの `(pane_index, tab_index)`。モードを経由しない入口
    /// （プリセットからのマーク）が当てる先。
    fn active_tab_location(state: &WindowState) -> Option<(usize, usize)> {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        Some((pane_index, pane.active_tab_index()))
    }

    /// `(pane_index, tab_index)` のタブのリストビュー（隠れているタブも含む）。
    fn list_view_at(
        state: &WindowState,
        pane_index: usize,
        tab_index: usize,
    ) -> Option<&dyn crate::presentation::components::specs::ListViewOperation> {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)?
            .tabs
            .get(tab_index)?
            .list_view
            .as_deref()
    }

    /// アクティブペインのアクティブタブのリストビュー。
    fn active_list_view(
        state: &WindowState,
    ) -> Option<&dyn crate::presentation::components::specs::ListViewOperation> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?
            .active_tab()
            .list_view
            .as_deref()
    }
}

/// [`OmnibarOrigin`] を今のペイン番号・タブ番号へ引き直した結果（[`OmnibarController::resolve_origin`]）。
struct ResolvedOrigin {
    pane_index: usize,
    tab_index: usize,
    /// 起点のタブがそのペインの表示中タブか。隠れているタブの一覧にはロール解決を張り直さない。
    displayed: bool,
    /// 起点のタブが**今**開いているディレクトリ（canonical URL）。起点の記録と比べて
    /// ナビゲーションの有無を決める。
    canonical: String,
}

/// 現在地と検索条件から検索先の [`VirtualPath::Search`] を組み立てる（#649）。
/// 現在地が既に検索結果（`search://`）なら base を引き継いで「同じ場所からの再検索」にする
/// （`search://` の入れ子を防ぐ）。
fn search_target(
    current: &crate::domain::virtual_path::VirtualPath,
    query: crate::domain::virtual_path::SearchQuery,
) -> crate::domain::virtual_path::VirtualPath {
    use crate::domain::virtual_path::VirtualPath;
    let base = match current {
        VirtualPath::Search { base, .. } => (**base).clone(),
        other => other.clone(),
    };
    VirtualPath::Search {
        base: Box::new(base),
        query: Box::new(query),
    }
}

/// `toggle-subfolders`（#1424）のトグル先を求める純粋関数。
///
/// - 既に flatten 検索なら base（元フォルダー）へ戻る。
/// - 通常検索（flatten 偽）なら同じ base で flatten だけを立てた検索へ切り替える。
/// - それ以外（通常のフォルダー等）なら現在地を base に flatten 検索へ入る。
fn flatten_toggle_target(
    current: &crate::domain::virtual_path::VirtualPath,
) -> crate::domain::virtual_path::VirtualPath {
    use crate::domain::virtual_path::{SearchQuery, VirtualPath};
    match current {
        VirtualPath::Search { base, .. } if current.is_flattened_search() => (**base).clone(),
        VirtualPath::Search { base, .. } => VirtualPath::Search {
            base: base.clone(),
            query: Box::new(SearchQuery {
                flatten: true,
                ..Default::default()
            }),
        },
        other => search_target(
            other,
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{OmnibarController, flatten_toggle_target, search_target};
    use crate::domain::config::{AppConfig, ConfigStore, MarkPatternPresetConfig};
    use crate::domain::virtual_path::{SearchQuery, VirtualPath};
    use crate::presentation::components::omnibar::OmnibarMode;
    use crate::presentation::components::specs::AddressBarOperation;
    use crate::presentation::windows::window_state::WindowState;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_listing_job_manager, create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::{MockAddressBar, MockFileSystem, MockListView};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::HWND;

    /// 固定の `AppConfig` を返す `ConfigStore`（`user_command_controller` のテストと同じ流儀）。
    struct FixedConfigStore(AppConfig);

    impl ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    fn preset(name: &str, pattern: &str) -> MarkPatternPresetConfig {
        MarkPatternPresetConfig {
            name: Some(name.to_string()),
            pattern: Some(pattern.to_string()),
        }
    }

    /// アドレスバーのモックと、指定したプリセットを持つ設定を差した状態を作る。
    fn state_with_presets(presets: Vec<MarkPatternPresetConfig>) -> (WindowState, MockAddressBar) {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
        state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
            mark_pattern_presets: (!presets.is_empty()).then_some(presets),
            ..Default::default()
        })));
        (state, address_bar)
    }

    /// マークモードは**プリセットをドロップダウンへ出さない**（#1487）。
    ///
    /// 呼び出しは `mark_preset_menu` のポップアップが担う。ここで候補を並べると、
    /// マークモードのキー処理（`FilterInputKeyHandler`）が `↑` / `↓` / `F4` を握り潰す
    /// ため**マウスでしか選べない**帯になり、しかも COMBOBOX が選択行の文字列を編集欄へ
    /// 写すので確定対象が見出しに化ける。
    #[test]
    fn activate_mark_does_not_put_presets_in_the_dropdown() {
        let (mut state, ab) = state_with_presets(vec![
            preset("画像だけ", "-F *.jpg;*.png"),
            preset("連番の写真", r"m/^img\d+\.jpg$/"),
        ]);
        state.ui.ui_components.omnibar_mark_pattern = Some("*.txt".to_string());

        OmnibarController::activate_mark(&mut state, HWND::default());

        assert!(ab.items().is_empty(), "候補を投入しない");
        assert!(!ab.dropdown_open(), "パス履歴も出さない（意味衝突の抑止）");
        assert_eq!(ab.path(), "*.txt", "直前のパターンは復元される");
        assert_eq!(
            ab.selection(),
            (0, "*.txt".encode_utf16().count()),
            "打ち始めれば置き換わるよう全選択しておく"
        );
    }

    /// 名前の無い登録はポップアップへ渡す一覧から落ちる（#1487）。
    ///
    /// ここがずれると、画面で選んだ行と適用するパターンが 1 つずつ食い違う。
    #[test]
    fn nameless_presets_are_dropped_before_the_popup() {
        let (state, _ab) = state_with_presets(vec![
            MarkPatternPresetConfig {
                name: None,
                pattern: Some("*.tmp".to_string()),
            },
            preset("画像だけ", "-F *.jpg"),
        ]);

        let presets = OmnibarController::resolve_mark_presets(&state);

        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].pattern(), "-F *.jpg");
    }

    /// 設定が無ければ空（ポップアップは開かず、呼び出し側がトーストで知らせる）。
    #[test]
    fn no_config_means_no_presets() {
        let (mut state, _ab) = state_with_presets(vec![]);
        assert!(OmnibarController::resolve_mark_presets(&state).is_empty());
        state.services.config_repository = None;
        assert!(OmnibarController::resolve_mark_presets(&state).is_empty());
    }

    /// ポップアップから適用した入力も、`G` の確定と同じく**スイッチ込みで**記憶される
    /// （#1487）。落とすと直前パターンのトグルが別の対象へ効く。
    #[test]
    fn a_preset_applied_from_the_popup_is_remembered_like_a_typed_one() {
        let (mut state, _ab) = state_with_presets(vec![]);

        OmnibarController::apply_mark_pattern(&mut state, "  -D *.txt  ");

        assert_eq!(
            state.ui.ui_components.omnibar_mark_pattern.as_deref(),
            Some("-D *.txt"),
            "前後の空白だけは落として記憶する（`G` の確定と同じ）"
        );
    }

    /// 即時フィルターのプリセット（#1356）: フィルターモードでなければ入り、トークンを
    /// 入力欄へ置いてその場で一覧へ適用する。キャレットは末尾（`activate` の全選択のままだと
    /// 続けて打った 1 文字で足した分ごと消える）。
    #[test]
    fn append_filter_token_enters_filter_mode_when_idle() {
        let (mut state, ab) = state_with_presets(vec![]);
        let mock = crate::tests::mocks::MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        OmnibarController::append_filter_token(&mut state, HWND::default(), "size:>=1MB");

        assert!(
            OmnibarController::is_active(&state),
            "フィルターモードへ入る"
        );
        assert_eq!(ab.path(), "size:>=1MB");
        let end = "size:>=1MB".encode_utf16().count();
        assert_eq!(ab.selection(), (end, end), "キャレットは末尾・選択なし");
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_filter(Some(\"size:>=1MB\"))"),
            "一覧へその場で適用する: {:?}",
            calls.lock().unwrap()
        );
    }

    /// 入力済みの照合語があれば**空白で区切って末尾へ足す**（AND で重なる）。
    #[test]
    fn append_filter_token_appends_with_a_space() {
        let (mut state, ab) = state_with_presets(vec![]);
        let mock = crate::tests::mocks::MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        OmnibarController::activate(&mut state, HWND::default());
        ab.set_path("  *.jpg  ");

        OmnibarController::append_filter_token(&mut state, HWND::default(), "after:2026-09-01");

        assert_eq!(ab.path(), "*.jpg after:2026-09-01");
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_filter(Some(\"*.jpg after:2026-09-01\"))"),
            "{:?}",
            calls.lock().unwrap()
        );
    }

    /// 保存したフィルター（#1451）は入力欄を**置き換える**——足すと名前と中身が食い違うため。
    #[test]
    fn replace_filter_query_replaces_existing_text() {
        let (mut state, ab) = state_with_presets(vec![]);
        let mock = crate::tests::mocks::MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        OmnibarController::activate(&mut state, HWND::default());
        ab.set_path("*.jpg");

        OmnibarController::replace_filter_query(&mut state, HWND::default(), "size:>=1MB");

        assert_eq!(ab.path(), "size:>=1MB", "残っていた照合語は残らない");
        let end = "size:>=1MB".encode_utf16().count();
        assert_eq!(ab.selection(), (end, end), "キャレットは末尾・選択なし");
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_filter(Some(\"size:>=1MB\"))"),
            "{:?}",
            calls.lock().unwrap()
        );
    }

    /// 書式が読めないプリセット・パターンの無いプリセットは、記憶を書き換えない（#1487）。
    #[test]
    fn an_unreadable_preset_does_not_touch_the_remembered_pattern() {
        let (mut state, _ab) = state_with_presets(vec![]);
        state.ui.ui_components.omnibar_mark_pattern = Some("*.txt".to_string());

        for bad in ["-D", "m/^img", "m/[a-/", "", "   "] {
            OmnibarController::apply_mark_pattern(&mut state, bad);
            assert_eq!(
                state.ui.ui_components.omnibar_mark_pattern.as_deref(),
                Some("*.txt"),
                "`{bad}` は記憶を書き換えない"
            );
        }
    }

    /// 確定するとスイッチ込みの入力がそのまま記憶され、モードが畳まれる（#1487）。
    #[test]
    fn executing_remembers_the_input_with_its_switches() {
        let (mut state, ab) = state_with_presets(vec![]);
        ab.set_path("-D *.txt");

        OmnibarController::execute_mark(&mut state, HWND::default());

        assert_eq!(
            state.ui.ui_components.omnibar_mark_pattern.as_deref(),
            Some("-D *.txt"),
            "スイッチを落として覚えると、直前パターンのトグルが別の対象へ効く"
        );
        assert!(!OmnibarController::is_mark_active(&state));
    }

    /// 書式が読めない入力はモードを畳まない（打ち直せるように）。記憶も変えない（#1487）。
    #[test]
    fn an_unreadable_input_keeps_the_mode_open() {
        let (mut state, ab) = state_with_presets(vec![]);
        state.ui.ui_components.omnibar_mark_pattern = Some("*.txt".to_string());
        OmnibarController::activate_mark(&mut state, HWND::default());

        for bad in ["-D", "m/^img", "m/[a-/"] {
            ab.set_path(bad);
            OmnibarController::execute_mark(&mut state, HWND::default());
            assert!(
                OmnibarController::is_mark_active(&state),
                "`{bad}` で畳まれてしまうと、打ち直しにもう一度 G が要る"
            );
            assert_eq!(
                state.ui.ui_components.omnibar_mark_pattern.as_deref(),
                Some("*.txt"),
                "`{bad}` は記憶を書き換えない"
            );
        }
    }

    /// 空入力は黙って畳む（#860 からの挙動）。記憶も変えない。
    #[test]
    fn a_blank_input_just_closes_the_mode() {
        let (mut state, ab) = state_with_presets(vec![]);
        state.ui.ui_components.omnibar_mark_pattern = Some("*.txt".to_string());
        OmnibarController::activate_mark(&mut state, HWND::default());
        ab.set_path("   ");

        OmnibarController::execute_mark(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert_eq!(
            state.ui.ui_components.omnibar_mark_pattern.as_deref(),
            Some("*.txt")
        );
    }

    /// 編集モードへ入ったら、流し込まれた現在パスが**全選択**で残ること（#1547）。
    ///
    /// `activate_edit` は「パスを書き込む → 全選択する」の順に依存している。本物の
    /// `SetWindowTextW` は選択を消してキャレットを末尾へ置くため、`select_all` を先に呼ぶ形へ
    /// 入れ替えると選択が消えて末尾追記になる（`MockAddressBar::set_path` が同じ後始末を
    /// 再現しているので、順序を崩せばここが落ちる）。
    ///
    /// `HWND::default()`（null）で呼べるのは `apply_header_backdrop` が null を早期 return
    /// するため。ウィンドウを作らずに結線だけを見る。
    #[test]
    fn activate_edit_leaves_the_current_path_fully_selected() {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\Windows")));
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));

        OmnibarController::activate_edit(&mut state, HWND::default());

        assert_eq!(address_bar.path(), r"C:\Windows");
        assert_eq!(
            address_bar.selection(),
            (0, r"C:\Windows".encode_utf16().count()),
            "the whole path must be selected so typing replaces it"
        );
    }

    #[test]
    fn flatten_toggle_target_enters_flatten_from_a_folder() {
        let current = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let target = flatten_toggle_target(&current);
        assert_eq!(
            target,
            VirtualPath::Search {
                base: Box::new(current),
                query: Box::new(SearchQuery {
                    flatten: true,
                    ..Default::default()
                }),
            }
        );
    }

    #[test]
    fn flatten_toggle_target_leaves_flatten_to_its_base() {
        let base = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let current = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery {
                flatten: true,
                ..Default::default()
            }),
        };
        let target = flatten_toggle_target(&current);
        assert_eq!(target, base);
    }

    #[test]
    fn flatten_toggle_target_from_a_search_keeps_the_base() {
        let base = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let current = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::new("a")),
        };
        let target = flatten_toggle_target(&current);
        assert_eq!(
            target,
            VirtualPath::Search {
                base: Box::new(base),
                query: Box::new(SearchQuery {
                    flatten: true,
                    ..Default::default()
                }),
            }
        );
    }

    #[test]
    fn search_target_uses_current_dir_as_base() {
        let current = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let target = search_target(&current, SearchQuery::new("report"));
        assert_eq!(
            target,
            VirtualPath::Search {
                base: Box::new(current),
                query: Box::new(SearchQuery::new("report")),
            }
        );
        assert_eq!(
            target.to_canonical_url(),
            "search://file:///C:/work?q=report"
        );
    }

    #[test]
    fn search_target_reuses_base_when_already_searching() {
        // 検索結果の上から再検索しても search:// が入れ子にならず、base を引き継ぐ。
        let base = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let current = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::new("old")),
        };
        let target = search_target(&current, SearchQuery::new("new"));
        assert_eq!(
            target,
            VirtualPath::Search {
                base: Box::new(base),
                query: Box::new(SearchQuery::new("new")),
            }
        );
    }

    #[test]
    fn search_target_carries_omnibar_filters_into_the_url() {
        // Omnibar のトークン文法（#650）が search:// のクエリまで通ることを端から端まで確認する。
        let current = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let query = SearchQuery::parse_omnibar_text("report type:image after:2026-01-01");
        let target = search_target(&current, query);
        assert_eq!(
            target.to_canonical_url(),
            "search://file:///C:/work?q=report&type=image&modified_since=2026-01-01"
        );
    }

    /// **パレットはコマンドを走らせる前に一覧へフォーカスを戻す**（#2079 / #2087）。
    ///
    /// ツリーへフォーカスを置いたままパレットを開いて確定しても、`CommandHandler::handle` が
    /// 呼ばれる時点では一覧が `SetFocus` 済み——本物では `WM_SETFOCUS` → `ILVN_GOT_FOCUS` が
    /// 同期に `last_focused_pane = ListView` にする——ので、パレット経由のコマンドは常に一覧の
    /// 選択を対象にする。ここで固定するのはその**順序**（`set_focus` → 実行）。`MockListView`
    /// の `set_focus` は通知を起こさないので `last_focused_pane` 自体は動かず、順序を
    /// `calls` の並びで見る。`deactivate_command` を `handle` の後ろへ動かすと落ちる。
    ///
    /// 実行するコマンドは一覧に痕跡（`select_all(true)`）を残す `IDM_EDIT_SELECT_ALL`。
    /// 対象を「いまフォーカスがある側」から引くコマンドでは、モックが通知を起こさない以上
    /// 差が出ない。
    #[test]
    fn the_palette_hands_focus_back_to_the_list_before_running_the_command() {
        use crate::presentation::command_registry::PaletteTarget;
        use crate::presentation::components::menu;
        use crate::presentation::windows::window_state::FocusedPane;
        use crate::tests::mocks::MockListView;

        let (mut state, _ab) = state_with_presets(vec![]);
        let lv = MockListView::new();
        let calls = lv.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        OmnibarController::activate_command(&mut state, HWND::default());
        assert!((state.ui.ui_components.omnibar_mode == OmnibarMode::Command));
        // 候補の先頭（未選択時に確定されるもの）を「すべて選択」に差し替える。
        state.ui.ui_components.omnibar_command_results =
            vec![PaletteTarget::Builtin(menu::IDM_EDIT_SELECT_ALL)];
        calls.lock().unwrap().clear();

        OmnibarController::execute_selected_command(&mut state, HWND::default());

        let calls = calls.lock().unwrap().clone();
        let focus = calls.iter().position(|c| c == "set_focus");
        let run = calls.iter().position(|c| c == "select_all(true)");
        assert!(
            run.is_some(),
            "確定したコマンドが一覧まで届いていない: {calls:?}"
        );
        assert!(
            matches!((focus, run), (Some(f), Some(r)) if f < r),
            "一覧の set_focus はコマンド実行より前でなければならない: {calls:?}"
        );
        assert!(
            !(state.ui.ui_components.omnibar_mode == OmnibarMode::Command),
            "実行後はコマンドモードが畳まれている"
        );
    }

    // ===== タブ一覧（#1392）=====

    /// 3 枚のタブ（先頭が表示中）とアドレスバーのモックを持つ状態。`D:\one` → `D:\two` の順に
    /// 活性化してから先頭へ戻しておくので、一覧の先頭は「直前にアクティブだった `D:\two`」。
    fn state_with_three_tabs() -> (WindowState, MockAddressBar) {
        let (mut state, ab) = state_with_presets(vec![]);
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"D:\one")));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"D:\two")));
        pane.switch_tab(1);
        pane.switch_tab(2);
        pane.switch_tab(0);
        (state, ab)
    }

    /// 開くと候補が並び、ドロップダウンが開く。候補は表示中のタブを含まず、`omnibar_tab_results`
    /// と同じ並び・同じ件数で COMBOBOX に投入される。
    #[test]
    fn activating_tabs_lists_the_other_tabs_and_opens_the_dropdown() {
        let (mut state, ab) = state_with_three_tabs();

        OmnibarController::activate_tabs(&mut state, HWND::default());

        assert!((state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs));
        assert!(ab.dropdown_open(), "候補のドロップダウンが開いているべき");
        assert_eq!(ab.path(), "", "照合語は空から始まる");
        let items = ab.items();
        assert_eq!(items.len(), 2, "表示中のタブは載らない: {items:?}");
        assert_eq!(
            state.ui.ui_components.omnibar_tab_results.len(),
            items.len(),
            "実行対象の列と COMBOBOX の行数が揃っているべき"
        );
        assert!(
            items[0].contains("two"),
            "先頭は直前にアクティブだった D:\\two: {items:?}"
        );
    }

    /// 確定はモードを畳んでから跳ぶ。未選択（`get_cur_sel` = None）なら先頭行＝直前のタブへ。
    #[test]
    fn selecting_a_tab_row_folds_the_mode_before_jumping() {
        let (mut state, _ab) = state_with_three_tabs();
        OmnibarController::activate_tabs(&mut state, HWND::default());

        OmnibarController::execute_selected_tab(&mut state, HWND::default());

        assert!(
            !(state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs),
            "実行後はタブ一覧モードが畳まれている"
        );
        assert!(
            state.ui.ui_components.omnibar_tab_results.is_empty(),
            "候補の列は畳むときに捨てる"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            2,
            "空のまま Enter で直前にアクティブだった D:\\two（index 2）へ"
        );
    }

    /// 開いている間に消えたタブの行を確定しても、別のタブへは跳ばない（同一性で引き直す）。
    #[test]
    fn a_row_whose_tab_was_closed_meanwhile_does_nothing() {
        let (mut state, _ab) = state_with_three_tabs();
        OmnibarController::activate_tabs(&mut state, HWND::default());
        // 先頭行（D:\two, index 2）が指すタブを、開いている間に閉じる（#1991 相当）。
        assert!(state.ui.pane_manager.remove_tab(0, 2));
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 2);

        OmnibarController::execute_selected_tab(&mut state, HWND::default());

        assert!(!(state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs));
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "index で引くと D:\\one（旧 index 1 → 今は末尾）へ跳んでしまう。同一性で引くので動かない"
        );
    }

    /// 閉じたタブの行を確定すると、その記録だけが取り出されて開き直される。
    #[test]
    fn selecting_a_closed_tab_row_reopens_exactly_that_entry() {
        use super::super::tab_list::TabTarget;

        let (mut state, _ab) = state_with_three_tabs();
        // D:\two（index 2）→ D:\one（index 1）の順で閉じる。記録は [two, one]。
        assert!(state.ui.pane_manager.remove_tab(0, 2));
        assert!(state.ui.pane_manager.remove_tab(0, 1));
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 2);
        OmnibarController::activate_tabs(&mut state, HWND::default());
        let results = state.ui.ui_components.omnibar_tab_results.clone();
        assert_eq!(
            results.len(),
            2,
            "開いているのは表示中の 1 枚だけなので閉じた 2 行のみ"
        );
        // 2 行目（古いほう＝ D:\two）を選んだことにする。
        let TabTarget::Closed { index, .. } = &results[1] else {
            panic!("2 行目は閉じたタブの行のはず: {results:?}");
        };
        assert_eq!(*index, 0, "entries 上で古いほうが index 0");
        state.ui.ui_components.omnibar_tab_results = vec![results[1].clone()];

        OmnibarController::execute_selected_tab(&mut state, HWND::default());

        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "選んだ 1 件だけが記録から消える"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "タブが 1 枚戻る"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs.iter().any(|t| t
                .navigator
                .get_current_path()
                .address_bar_path()
                .contains("two")),
            "戻ったのは選んだ D:\\two"
        );
    }

    /// プリセットからのフィルター投入（#1356 `append_filter_token`）はタブ一覧中でも一覧を畳んで
    /// から Filter へ入る。メニューバーの「即時フィルターのプリセット」は一覧を開いたままマウスで
    /// 選べるので、畳まないと COMBOBOX にタブ行が残ったまま Filter になり、後で Edit モードの
    /// 履歴ドロップダウンにタブ行が並んで「選ぶとそのラベルへナビゲート」する。
    #[test]
    fn a_filter_preset_folds_the_tab_list_before_entering_filter_mode() {
        let (mut state, ab) = state_with_three_tabs();
        OmnibarController::activate_tabs(&mut state, HWND::default());
        assert!(!state.ui.ui_components.omnibar_tab_results.is_empty());

        OmnibarController::append_filter_token(&mut state, HWND::default(), "type:image");

        assert!(OmnibarController::is_active(&state), "Filter へ入っている");
        assert!(
            state.ui.ui_components.omnibar_tab_results.is_empty()
                && state.ui.ui_components.omnibar_tab_rows.is_empty(),
            "タブ一覧の候補列は捨てられる"
        );
        assert!(
            !ab.items()
                .iter()
                .any(|i| i.contains(super::super::tab_list::LABEL_SEPARATOR)),
            "ドロップダウンにタブ行が残らない: {:?}",
            ab.items()
        );
    }

    /// フィルター中に開くとフィルターの後始末を通し、逆にタブ一覧中に他モードを開くと
    /// 一覧の候補が捨てられる（モード遷移の後始末漏れの型、#649 / #860 の教訓）。
    #[test]
    fn activating_tabs_from_another_mode_cleans_it_up() {
        let (mut state, ab) = state_with_three_tabs();

        OmnibarController::activate(&mut state, HWND::default());
        assert!(OmnibarController::is_active(&state));
        OmnibarController::activate_tabs(&mut state, HWND::default());
        assert!(
            !OmnibarController::is_active(&state),
            "フィルターは畳まれる"
        );
        assert!((state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs));
        assert_eq!(ab.items().len(), 2);

        OmnibarController::activate_search(&mut state, HWND::default());
        assert!(
            !(state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs),
            "検索を開くと一覧は畳まれる"
        );
        assert!(
            state.ui.ui_components.omnibar_tab_results.is_empty(),
            "一覧の候補列は捨てられる"
        );
        assert!(
            ab.items().is_empty()
                || !ab.items()[0].contains(super::super::tab_list::LABEL_SEPARATOR),
            "ドロップダウンはタブ候補のままではない（履歴へ戻す）: {:?}",
            ab.items()
        );
    }

    // ===== 一時モードの起点（#2216）=====

    /// 2 ペイン（ペイン 0 = `C:\work`、ペイン 1 = `D:\other`。アクティブは 0）に観測用の一覧を
    /// 据えた状態。戻り値の `calls` はペイン番号順。
    fn state_with_two_panes() -> (WindowState, MockAddressBar, Vec<Arc<Mutex<Vec<String>>>>) {
        let (mut state, ab) = state_with_presets(vec![]);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"D:\other")));
        let calls = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .map(|pane| {
                let lv = MockListView::new();
                let calls = lv.calls.clone();
                pane.active_tab_mut().list_view = Some(Box::new(lv));
                calls
            })
            .collect();
        (state, ab, calls)
    }

    fn received(calls: &Arc<Mutex<Vec<String>>>, needle: &str) -> bool {
        calls.lock().unwrap().iter().any(|s| s == needle)
    }

    /// 記録の中から**最後の `set_filter(..)` 呼び出し**だけを取り出す（保持フィルターのテスト用）。
    /// `focus_list` 付きの解除は同じ一覧へ続けて `set_focus` を積むため、単純な `.last()` では
    /// 拾えない。
    fn last_set_filter(calls: &Arc<Mutex<Vec<String>>>) -> Option<String> {
        calls
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|c| c.starts_with("set_filter(") || c.starts_with("set_held_filter("))
            .cloned()
    }

    fn clear_all(calls: &[Arc<Mutex<Vec<String>>>]) {
        for c in calls {
            c.lock().unwrap().clear();
        }
    }

    /// アクティブペイン（0）でフィルターモードに入り、照合語 `a` を掛ける。
    fn begin_filter(state: &mut WindowState, ab: &MockAddressBar) {
        OmnibarController::activate(state, HWND::default());
        ab.set_path("a");
        OmnibarController::on_query_changed(state);
    }

    const FILTER_A: &str = "set_filter(Some(\"a\"))";
    const FILTER_NONE: &str = "set_filter(None)";
    /// 保持フィルター（#1347）の適用は `set_filter` でなく `set_held_filter` を通る（#2229）。
    const HELD_FILTER_A: &str = "set_held_filter(\"a\")";

    /// ペイン 0 で絞り込んでからペイン 1 へ移り `Esc`——解除は**起点のペイン 0** に届き、
    /// ペイン 1 の一覧には触らない（Issue の症状 1）。
    #[test]
    fn esc_after_moving_to_the_other_pane_unfilters_the_origin_pane() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        assert!(
            received(&calls[0], FILTER_A),
            "前提: ペイン 0 が絞り込まれている"
        );
        state.ui.pane_manager.set_active_pane_index(1);

        OmnibarController::deactivate(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            received(&calls[0], FILTER_NONE),
            "起点のペイン 0 へ解除が届くべき: {:?}",
            calls[0].lock().unwrap()
        );
        assert!(
            !received(&calls[1], FILTER_NONE),
            "ペイン 1 の一覧に触ってはいけない: {:?}",
            calls[1].lock().unwrap()
        );
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// 反対側のペインから「上へ」を押しても、起点の絞り込みに 1 回を費やさない（`false`）。
    #[test]
    fn go_up_from_the_other_pane_does_not_spend_a_press_on_the_origin_filter() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);

        assert!(!OmnibarController::clear_filter_if_filtering(
            &mut state,
            HWND::default()
        ));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(!received(&calls[0], FILTER_NONE));
    }

    /// 起点でないペインの再構築はモードに関係ない——別フォルダーでも同じフォルダーでも、
    /// 畳まれず、どちらの一覧にも照合語が飛ばない（Issue の症状 2）。
    #[test]
    fn a_rebuild_of_the_other_pane_leaves_the_mode_alone() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);

        // 別フォルダー。
        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 1);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            calls[0].lock().unwrap().is_empty(),
            "{:?}",
            calls[0].lock().unwrap()
        );
        assert!(
            calls[1].lock().unwrap().is_empty(),
            "{:?}",
            calls[1].lock().unwrap()
        );

        // 同じフォルダーを開いていても、反対側の新モデルへ照合語を再適用しない。
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 1);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            !received(&calls[1], FILTER_A),
            "反対側へ照合語が流れてはいけない: {:?}",
            calls[1].lock().unwrap()
        );
    }

    /// 起点のペインが背景にいるあいだに同じフォルダーで再列挙されたら（監視・`F5`）、
    /// 照合語は起点の新モデルへ再適用される。
    #[test]
    fn a_same_folder_rebuild_of_the_origin_pane_reapplies_the_query_while_inactive() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            received(&calls[0], FILTER_A),
            "起点のペイン 0 へ再適用されるべき: {:?}",
            calls[0].lock().unwrap()
        );
        // ステータスバーの更新がアクティブ側（1）の件数を読むのは構わない。照合語だけ流れない。
        assert!(
            !received(&calls[1], FILTER_A),
            "アクティブなだけのペイン 1 へ照合語が流れてはいけない: {:?}",
            calls[1].lock().unwrap()
        );
    }

    /// 起点のタブが別のフォルダーへ移ったら畳む（#644 の規約そのまま）。
    #[test]
    fn navigating_the_origin_pane_folds_the_filter() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        clear_all(&calls);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(received(&calls[0], FILTER_NONE));
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// 起点のペインでタブを切り替えたら、同じフォルダーを開いていても畳む——別のタブの
    /// 新モデルへ照合語を持ち越さない。解除は起点のタブ（隠れた側）の一覧に届く。
    #[test]
    fn switching_tabs_in_the_origin_pane_folds_the_filter_even_for_the_same_folder() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        clear_all(&calls);
        let pane = &mut state.ui.pane_manager.panes[0];
        let new_tab = pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        pane.switch_tab(new_tab);

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            received(&calls[0], FILTER_NONE),
            "起点のタブの一覧へ解除が届くべき: {:?}",
            calls[0].lock().unwrap()
        );
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// 起点のペインが閉じられた（デュアル→シングル）あとの最初の再構築でモードが畳まれる。
    #[test]
    fn closing_the_origin_pane_folds_the_mode_on_the_next_rebuild() {
        let (mut state, ab, calls) = state_with_two_panes();
        state.ui.pane_manager.set_active_pane_index(1);
        begin_filter(&mut state, &ab);
        assert!(received(&calls[1], FILTER_A), "前提: 起点はペイン 1");
        state.ui.pane_manager.panes.truncate(1);
        state.ui.pane_manager.set_active_pane_index(0);
        clear_all(&calls);

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(state.ui.ui_components.omnibar_origin.is_none());
        // 起点が引けないので解除はアクティブ側（残ったペイン 0）へ落ちる。掛かっていない一覧への
        // `set_filter(None)` なので無害。照合語が流れないことだけを見る。
        assert!(
            !received(&calls[0], FILTER_A),
            "残ったペイン 0 へ照合語が流れてはいけない: {:?}",
            calls[0].lock().unwrap()
        );
    }

    /// フィルターモードのまま反対側へ移って `/` を押すと付け替え——起点側を解除し、今の
    /// ペインを起点に空の入力で入り直す。以降の打鍵は新しい起点に効く。
    #[test]
    fn activating_the_filter_from_another_pane_rebinds_it() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);

        OmnibarController::activate(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(received(&calls[0], FILTER_NONE), "前の起点は解除される");
        assert_eq!(ab.path(), "", "入力は空から始まる");
        let origin = state
            .ui
            .ui_components
            .omnibar_origin
            .as_ref()
            .expect("起点は記録される");
        assert_eq!(origin.pane_id, state.ui.pane_manager.panes[1].id);

        ab.set_path("b");
        OmnibarController::on_query_changed(&mut state);
        assert!(received(&calls[1], "set_filter(Some(\"b\"))"));
        assert!(!received(&calls[0], "set_filter(Some(\"b\"))"));
    }

    /// 検索の確定は**モードを始めたペイン**で開く。打っている途中で反対側をクリックしていても、
    /// 列挙が投入されるのは起点側。
    #[test]
    fn search_executes_against_the_origin_pane() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        state.ui.pane_manager.set_active_pane_index(1);
        ab.set_path("report");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "起点のペイン 0 に検索の列挙が投入されるべき"
        );
        assert!(
            state.ui.pane_manager.panes[1]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "アクティブなだけのペイン 1 には投入されない"
        );
    }

    /// 保存したフィルター（#1451）の呼び出しは Omnibar モードに入らず、アクティブペインの
    /// 現在地からそのまま検索の列挙が投入される。
    #[test]
    fn search_with_query_navigates_the_active_pane() {
        let (mut state, _ab) = state_with_presets(vec![]);
        let _rx = attach_listing_job_manager(&mut state);

        OmnibarController::search_with_query(&mut state, HWND::default(), "size:>=1MB");

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "検索の列挙が投入されるべき"
        );
    }

    /// 条件が 1 つも取れない（空文字・空白のみ）保存したフィルターは移動しない。
    #[test]
    fn search_with_query_does_nothing_when_the_condition_is_empty() {
        let (mut state, _ab) = state_with_presets(vec![]);
        let _rx = attach_listing_job_manager(&mut state);

        OmnibarController::search_with_query(&mut state, HWND::default(), "   ");

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "空条件では移動しない"
        );
    }

    /// 読めない名前パターンはトーストで知らせ、移動しない（`execute_search` と同じ扱い）。
    #[test]
    fn search_with_query_does_not_navigate_on_broken_regex() {
        let (mut state, _ab) = state_with_presets(vec![]);
        let _rx = attach_listing_job_manager(&mut state);

        OmnibarController::search_with_query(&mut state, HWND::default(), "m/^img");

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "読めない正規表現では移動しない"
        );
    }

    /// 読めない正規表現での確定は、走査へ出さずモードも畳まない（#1444）。そのまま進むと
    /// 基底配下を全部舐めた末に 0 件が返るだけで、`/` の閉じ忘れに気付く材料が画面に無い。
    #[test]
    fn a_broken_regex_does_not_start_a_search() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("m/^img");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(
            state.ui.ui_components.omnibar_mode,
            OmnibarMode::Search,
            "打ち直せるよう検索モードのまま留まる"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "走査を投入しない"
        );
    }

    /// 読めない除外パターン（途中に区切りがある、#1400）での確定は走査へ出さず、モードも
    /// 畳まない。条件なしへ倒して進むと、除外したつもりの配下が黙って結果に並ぶ。
    #[test]
    fn an_unreadable_exclude_does_not_start_a_search() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("report exclude:build/out");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(
            state.ui.ui_components.omnibar_mode,
            OmnibarMode::Search,
            "打ち直せるよう検索モードのまま留まる"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "走査を投入しない"
        );
    }

    /// 読める除外パターンはそのまま検索へ進む（上のテストの対）。
    #[test]
    fn a_readable_exclude_starts_a_search() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("report exclude:node_modules/;*.tmp");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        );
    }

    /// 保存したフィルターからの検索も同じ除外パターンの誤りで止まる。
    #[test]
    fn search_with_query_does_not_navigate_on_unreadable_exclude() {
        let (mut state, _ab) = state_with_presets(vec![]);
        let _rx = attach_listing_job_manager(&mut state);

        OmnibarController::search_with_query(&mut state, HWND::default(), "x exclude:a/b");

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "読めない除外パターンでは移動しない"
        );
    }

    /// 閉じた正規表現はそのまま検索へ進む（上のテストが「正規表現そのもの」を止めていない
    /// ことを示す対）。
    #[test]
    fn a_closed_regex_starts_a_search() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("m/^img/");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        );
    }

    /// マークの確定も起点の一覧に当たる。
    #[test]
    fn mark_executes_against_the_origin_pane() {
        let (mut state, ab, calls) = state_with_two_panes();
        OmnibarController::activate_mark(&mut state, HWND::default());
        state.ui.pane_manager.set_active_pane_index(1);
        ab.set_path("*.txt");

        OmnibarController::execute_mark(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            received(&calls[0], "mark_by_pattern"),
            "起点のペイン 0 に当たるべき: {:?}",
            calls[0].lock().unwrap()
        );
        assert!(!received(&calls[1], "mark_by_pattern"));
    }

    /// 背景にいる起点が別の場所へ移されて畳まれるとき（反対側からのパス同期など）、リストへ
    /// フォーカスを戻さない——利用者はそのとき反対側やツリーを操作している。起点がアクティブ
    /// ペインなら従来どおりリストへ戻す。
    #[test]
    fn folding_from_a_background_origin_does_not_move_focus() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(received(&calls[0], FILTER_NONE), "起点の解除は行う");
        assert!(
            !received(&calls[1], "set_focus"),
            "アクティブ側の一覧へフォーカスを奪ってはいけない: {:?}",
            calls[1].lock().unwrap()
        );

        // 起点がアクティブペインのときは、入力欄からリストへフォーカスを戻す（従来どおり）。
        state.ui.pane_manager.set_active_pane_index(0);
        begin_filter(&mut state, &ab);
        clear_all(&calls);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            received(&calls[0], "set_focus"),
            "{:?}",
            calls[0].lock().unwrap()
        );
    }

    /// 検索モードのまま反対側へ移って再度開くと付け替え（起点が今のペインへ移り、入力は空）。
    /// Filter と同じ型を 3 か所に手書きしているので、モードごとに固定する。
    #[test]
    fn activating_search_from_another_pane_rebinds_it() {
        let (mut state, ab, _calls) = state_with_two_panes();
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("report");
        state.ui.pane_manager.set_active_pane_index(1);

        OmnibarController::activate_search(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Search);
        assert_eq!(ab.path(), "", "入力は空から始まる");
        let origin = state
            .ui
            .ui_components
            .omnibar_origin
            .as_ref()
            .expect("起点は記録される");
        assert_eq!(origin.pane_id, state.ui.pane_manager.panes[1].id);
    }

    /// マークモードも同じ（付け替え後の入力欄は直前パターンの復元で始まる）。
    #[test]
    fn activating_mark_from_another_pane_rebinds_it() {
        let (mut state, ab, _calls) = state_with_two_panes();
        OmnibarController::activate_mark(&mut state, HWND::default());
        ab.set_path("*.txt");
        state.ui.pane_manager.set_active_pane_index(1);

        OmnibarController::activate_mark(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Mark);
        assert_eq!(ab.path(), "", "確定していないパターンは引き継がない");
        let origin = state
            .ui
            .ui_components
            .omnibar_origin
            .as_ref()
            .expect("起点は記録される");
        assert_eq!(origin.pane_id, state.ui.pane_manager.panes[1].id);
    }

    /// 起点のペインが再構築を伴わずに消えた（最後のタブを閉じた）ときは、その場で畳む。
    /// 起点が残っていれば何もしない。
    #[test]
    fn dismiss_if_origin_gone_folds_only_when_the_origin_is_gone() {
        let (mut state, ab, calls) = state_with_two_panes();
        state.ui.pane_manager.set_active_pane_index(1);
        begin_filter(&mut state, &ab);
        clear_all(&calls);

        OmnibarController::dismiss_if_origin_gone(&mut state, HWND::default());
        assert_eq!(
            state.ui.ui_components.omnibar_mode,
            OmnibarMode::Filter,
            "起点が残っているなら畳まない"
        );

        state.ui.pane_manager.panes.truncate(1);
        state.ui.pane_manager.set_active_pane_index(0);
        OmnibarController::dismiss_if_origin_gone(&mut state, HWND::default());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(state.ui.ui_components.omnibar_origin.is_none());
        assert!(
            !received(&calls[0], "set_focus"),
            "フォーカスは動かさない: {:?}",
            calls[0].lock().unwrap()
        );
    }

    // ===== activate_* が畳む相手の表（#2219）=====

    /// 一時モード（Filter / Command / Search / Mark / Tabs / Go）。表テストの行と列の元。
    const TRANSIENT_MODES: [OmnibarMode; 6] = [
        OmnibarMode::Filter,
        OmnibarMode::Command,
        OmnibarMode::Search,
        OmnibarMode::Mark,
        OmnibarMode::Tabs,
        OmnibarMode::Go,
    ];

    /// 3 枚のタブ（`Tabs` の候補列が空にならない）と、アクティブなタブに観測用の一覧を据えた状態。
    /// 戻り値の `calls` はその一覧への呼び出し記録。
    fn state_for_mode_table() -> (WindowState, MockAddressBar, Arc<Mutex<Vec<String>>>) {
        let (mut state, ab) = state_with_three_tabs();
        // `Go` の候補列が OS の既知フォルダーの解決に依らず空にならないように（残骸の判定が
        // 「行がある」なので、空だと畳んだかどうかを何も確かめずに通る）。
        state
            .services
            .registered_folder_manager
            .add(r"D:\registered".to_string());
        let lv = MockListView::new();
        let calls = lv.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        (state, ab, calls)
    }

    /// `mode` へ入り、そのモードが後始末で消すはずの残骸を植える。
    fn enter_mode_with_residue(state: &mut WindowState, ab: &MockAddressBar, mode: OmnibarMode) {
        match mode {
            OmnibarMode::Filter => begin_filter(state, ab),
            OmnibarMode::Command => OmnibarController::activate_command(state, HWND::default()),
            OmnibarMode::Search => OmnibarController::activate_search(state, HWND::default()),
            OmnibarMode::Mark => OmnibarController::activate_mark(state, HWND::default()),
            OmnibarMode::Tabs => OmnibarController::activate_tabs(state, HWND::default()),
            OmnibarMode::Go => OmnibarController::activate_go(state, HWND::default()),
            OmnibarMode::Breadcrumb | OmnibarMode::Edit => unreachable!("一時モードではない"),
            OmnibarMode::TreeFilter => unreachable!("一覧の表の外。ツリー側の表で固定する"),
        }
        assert_eq!(
            state.ui.ui_components.omnibar_mode, mode,
            "前提: {mode:?} へ入った"
        );
        assert!(residue_of(state, mode), "前提: {mode:?} の残骸が植わった");
    }

    /// `mode` の後始末（`deactivate_*`）だけが消す残骸が残っているか。
    fn residue_of(state: &WindowState, mode: OmnibarMode) -> bool {
        let ui = &state.ui.ui_components;
        match mode {
            OmnibarMode::Filter => state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .is_some_and(|lv| lv.filter_active()),
            OmnibarMode::Command => !ui.omnibar_command_results.is_empty(),
            OmnibarMode::Search | OmnibarMode::Mark => ui.omnibar_origin.is_some(),
            OmnibarMode::Tabs => !ui.omnibar_tab_rows.is_empty(),
            OmnibarMode::Go => !ui.omnibar_go_rows.is_empty(),
            OmnibarMode::Breadcrumb | OmnibarMode::Edit => unreachable!("一時モードではない"),
            OmnibarMode::TreeFilter => unreachable!("一覧の表の外。ツリー側の表で固定する"),
        }
    }

    /// 対象の `activate_*` を呼ぶ。
    fn activate_into(state: &mut WindowState, target: OmnibarMode) {
        let window = HWND::default();
        match target {
            OmnibarMode::Filter => OmnibarController::activate(state, window),
            OmnibarMode::Command => OmnibarController::activate_command(state, window),
            OmnibarMode::Search => OmnibarController::activate_search(state, window),
            OmnibarMode::Mark => OmnibarController::activate_mark(state, window),
            OmnibarMode::Tabs => OmnibarController::activate_tabs(state, window),
            OmnibarMode::Go => OmnibarController::activate_go(state, window),
            OmnibarMode::Edit => OmnibarController::activate_edit(state, window),
            OmnibarMode::TreeFilter => OmnibarController::activate_tree_filter(state, window),
            OmnibarMode::Breadcrumb => unreachable!("activate を持たない"),
        }
    }

    /// どの `activate_*` がどのモードを畳むかの表（#2219）。
    ///
    /// 起点の一時モード 6 つ × 入口 7 つ（Filter / Command / Search / Mark / Tabs / Go / Edit）の全組で、
    /// 入った後のモードが対象で、起点を畳んだことと起点の残骸が消えたことを固定する。
    ///
    /// 「畳んだ」は、どの `deactivate_*` も通る `restore_path_mode` が一覧へ `set_focus` する
    /// ことで測る（対象の `activate_*` 自身は一覧へフォーカスを移さない）。残骸のほうは起点ごと
    /// （Filter: 一覧の絞り込み / Command: 候補列 / Tabs: 行 / Search・Mark: `omnibar_origin`）。
    /// 残骸が残ってよいのは 2 種類だけ：
    /// - 同じモードへの再入。Filter / Search / Mark は `already` で入力を保持し、Command / Tabs / Go は
    ///   候補を組み直すので、どちらも空にならない。
    /// - Search / Mark から Filter / Search / Mark へ移る組。対象が同じ起点を捕り直すので
    ///   `omnibar_origin` は Some のまま——畳んだかどうかは `set_focus` の記録だけが見せる。
    ///
    /// 手で `dismiss_*_if_active` を並べる形へ戻して 1 つ落とすと、その組の行がここで赤くなる
    /// （#1392 で `Tabs` を 2 か所落とし、#2219 で `activate_command` の Search 抜けと
    /// `activate` の Command / Tabs 抜けが見つかった型）。
    #[test]
    fn every_activate_folds_every_other_transient_mode() {
        let targets = [
            OmnibarMode::Filter,
            OmnibarMode::Command,
            OmnibarMode::Search,
            OmnibarMode::Mark,
            OmnibarMode::Tabs,
            OmnibarMode::Go,
            OmnibarMode::Edit,
        ];
        let mut failures = Vec::new();
        for from in TRANSIENT_MODES {
            for to in targets {
                let (mut state, ab, calls) = state_for_mode_table();
                enter_mode_with_residue(&mut state, &ab, from);
                calls.lock().unwrap().clear();

                activate_into(&mut state, to);

                let folded = received(&calls, "set_focus");
                let residue = residue_of(&state, from);
                let rebinds_origin = matches!(
                    (from, to),
                    (
                        OmnibarMode::Search | OmnibarMode::Mark,
                        OmnibarMode::Filter | OmnibarMode::Search | OmnibarMode::Mark
                    )
                );
                let expect_folded = from != to;
                let expect_residue = from == to || rebinds_origin;
                if state.ui.ui_components.omnibar_mode != to
                    || folded != expect_folded
                    || residue != expect_residue
                {
                    failures.push(format!(
                        "{from:?} → {to:?}: mode={:?} folded={folded} (expected {expect_folded}) \
                         residue={residue} (expected {expect_residue})",
                        state.ui.ui_components.omnibar_mode
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "畳み漏れ:\n{}", failures.join("\n"));
    }

    /// ペインを移る前に畳むのは「ペインに結びつかない」Command / Tabs / Go だけ（#1404 / #2216）。
    /// 起点に結びつく Filter / Search / Mark は持ち越す。モードを 1 つ足して分類を忘れると
    /// ここが赤くなる。
    #[test]
    fn focus_other_pane_folds_only_pane_unbound_modes() {
        for from in TRANSIENT_MODES {
            let (mut state, ab, _calls) = state_for_mode_table();
            enter_mode_with_residue(&mut state, &ab, from);

            OmnibarController::dismiss_pane_unbound_modes(&mut state, HWND::default());

            let expected = match from {
                OmnibarMode::Command | OmnibarMode::Tabs | OmnibarMode::Go => {
                    OmnibarMode::Breadcrumb
                }
                other => other,
            };
            assert_eq!(
                state.ui.ui_components.omnibar_mode, expected,
                "{from:?} から F6: ペインに結びつくモードだけ持ち越す"
            );
        }
    }

    /// `Esc` が通る表（#2225）: 一時モード 6 つと Edit のどれからでも `fold_current_mode` 1 回で
    /// パンくずへ戻り（`true`）、そのモードの後始末（残骸の除去・一覧へのフォーカス戻し）が走る。
    /// Breadcrumb は畳む相手が無く `false`（終了確認へ進む側）。
    ///
    /// 腕を 1 つ `{}` に戻す（#2225 以前の Edit がそうだった）と、その起点の行が赤くなる。
    /// モードの**追加**を捕まえるのはこの配列ではなく、`enter_mode_with_residue` /
    /// `residue_of` / `activate_into` の網羅 `match`（新しい腕を書かないと通らない）。
    #[test]
    fn fold_current_mode_folds_every_mode_to_breadcrumb() {
        let mut failures = Vec::new();
        for from in TRANSIENT_MODES.into_iter().chain([OmnibarMode::Edit]) {
            let (mut state, ab, calls) = state_for_mode_table();
            if from == OmnibarMode::Edit {
                OmnibarController::activate_edit(&mut state, HWND::default());
            } else {
                enter_mode_with_residue(&mut state, &ab, from);
            }
            assert_eq!(
                state.ui.ui_components.omnibar_mode, from,
                "前提: {from:?} へ入った"
            );
            calls.lock().unwrap().clear();

            let folded = OmnibarController::fold_current_mode(&mut state, HWND::default());

            let focused_list = received(&calls, "set_focus");
            // Edit は「残骸」を持たない（次の `set_mode` が上書きする）ので、一覧へのフォーカス
            // 戻しだけを後始末の証拠にする。
            let residue = from != OmnibarMode::Edit && residue_of(&state, from);
            if !folded
                || state.ui.ui_components.omnibar_mode != OmnibarMode::Breadcrumb
                || !focused_list
                || residue
            {
                failures.push(format!(
                    "{from:?}: folded={folded} mode={:?} focused_list={focused_list} residue={residue}",
                    state.ui.ui_components.omnibar_mode
                ));
            }
        }
        assert!(failures.is_empty(), "畳み漏れ:\n{}", failures.join("\n"));

        let (mut state, _ab, calls) = state_for_mode_table();
        assert!(
            !OmnibarController::fold_current_mode(&mut state, HWND::default()),
            "Breadcrumb は畳む相手が無い"
        );
        assert!(
            !received(&calls, "set_focus"),
            "Breadcrumb で何もしないはずが一覧へ触った: {:?}",
            calls.lock().unwrap()
        );
    }

    /// Edit から別モードへ入るとき（`activate_*`）は Edit を畳まない——`deactivate_edit` が
    /// 一覧へ移したフォーカスを直後の `activate_*` が帯へ戻す往復を避ける。
    /// [`fold_current_mode`] に Edit の腕が付いた（#2225）あとも、activate 系がそこを通らない
    /// ことの見張り。`dismiss_transient_modes_except` が Edit を畳むようになると赤くなる。
    #[test]
    fn activate_from_edit_does_not_bounce_focus_through_list() {
        let targets = [
            OmnibarMode::Filter,
            OmnibarMode::Command,
            OmnibarMode::Search,
            OmnibarMode::Mark,
            OmnibarMode::Tabs,
            OmnibarMode::Go,
            OmnibarMode::Edit,
        ];
        for to in targets {
            let (mut state, _ab, calls) = state_for_mode_table();
            OmnibarController::activate_edit(&mut state, HWND::default());
            calls.lock().unwrap().clear();

            activate_into(&mut state, to);

            assert_eq!(state.ui.ui_components.omnibar_mode, to, "Edit → {to:?}");
            assert!(
                !received(&calls, "set_focus"),
                "Edit → {to:?}: 一覧へフォーカスを往復させてはいけない: {:?}",
                calls.lock().unwrap()
            );
        }
    }

    // ===== 保持フィルター（#1347）=====

    /// `Shift+Enter`（コントローラー側は [`hold_current_query`]）で今の照合語を保持へ移すと、
    /// タブへ張られ、絞り込みは解かれず、モードだけがパンくずへ畳まれる。
    #[test]
    fn holding_pins_the_query_and_folds_without_unfiltering() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        clear_all(&calls);

        OmnibarController::hold_current_query(&mut state, HWND::default());

        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .as_deref(),
            Some("a")
        );
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        let last_filter = last_set_filter(&calls[0]);
        assert_eq!(
            last_filter,
            Some(HELD_FILTER_A.to_string()),
            "絞り込みは解かれず保持語のまま残ること（フォルダー免除の set_held_filter, #2229): {:?}",
            calls[0].lock().unwrap()
        );
    }

    /// 保持後にフォルダーを移っても、再構築のたびに保持語が新モデルへ再適用される
    /// （`on_model_rebuilt` の冒頭、モードとは独立）。
    #[test]
    fn a_held_filter_is_reapplied_after_navigating() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        clear_all(&calls);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert!(
            received(&calls[0], HELD_FILTER_A),
            "フォルダー移動後も保持語が再適用されること（フォルダー免除の set_held_filter, #2229): {:?}",
            calls[0].lock().unwrap()
        );
    }

    /// 保持中にもう一度 `/` で入力を変えても、モードを畳めば絞り込みは保持語へ戻る
    /// （全件解除にはならない）。
    #[test]
    fn esc_in_filter_mode_falls_back_to_the_held_query() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        OmnibarController::activate(&mut state, HWND::default());
        ab.set_path("ab");
        OmnibarController::on_query_changed(&mut state);
        clear_all(&calls);

        OmnibarController::deactivate(&mut state, HWND::default());

        let last_filter = last_set_filter(&calls[0]);
        assert_eq!(
            last_filter,
            Some(HELD_FILTER_A.to_string()),
            "畳んだあとは保持語（a）へ戻ること。全件解除（None）にならないこと（#2229): {:?}",
            calls[0].lock().unwrap()
        );
    }

    /// 保持中に `/` で入るとき、入力欄には保持語が入って全選択される。
    #[test]
    fn activate_prefills_the_held_query() {
        let (mut state, ab, _calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());

        OmnibarController::activate(&mut state, HWND::default());

        assert_eq!(ab.path(), "a");
        let end = "a".encode_utf16().count();
        assert_eq!(ab.selection(), (0, end));
    }

    /// 解除はタブの保持とモデルの両方を落とし `true` を返す。保持が無ければ `false`。
    #[test]
    fn releasing_clears_the_tab_and_the_model() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        clear_all(&calls);

        assert!(OmnibarController::release_held_filter(
            &mut state,
            HWND::default()
        ));
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none()
        );
        assert!(
            received(&calls[0], FILTER_NONE),
            "{:?}",
            calls[0].lock().unwrap()
        );

        assert!(!OmnibarController::release_held_filter(
            &mut state,
            HWND::default()
        ));
    }

    /// 保持フィルターが掛かっているとき、「上へ」（`clear_filter_if_filtering`、#1442）は
    /// それを解除する 1 段に使わない——保持はナビゲーションをまたいで効くのが仕様。
    #[test]
    fn go_up_does_not_spend_a_press_on_a_held_filter() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        clear_all(&calls);

        assert!(!OmnibarController::clear_filter_if_filtering(
            &mut state,
            HWND::default()
        ));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        let recorded = calls[0].lock().unwrap().clone();
        assert!(
            recorded.is_empty(),
            "保持を解除してはいけない: {recorded:?}"
        );
    }

    /// 保持はタブ単位。同じペインで別のタブが表示中になった再構築では適用されない。
    #[test]
    fn a_held_filter_belongs_to_its_tab() {
        let (mut state, ab, _calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        let pane = &mut state.ui.pane_manager.panes[0];
        let new_tab = pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\other")));
        pane.switch_tab(new_tab);
        let mock = MockListView::new();
        let new_tab_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        let recorded = new_tab_calls.lock().unwrap().clone();
        assert!(
            recorded.is_empty(),
            "別タブの一覧へ保持語が流れてはいけない: {recorded:?}"
        );
    }

    /// 入力が空のまま保持すると、保持が張られるのではなく解除になる。
    #[test]
    fn holding_an_empty_query_releases() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        ab.set_path("");
        clear_all(&calls);

        OmnibarController::hold_current_query(&mut state, HWND::default());

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none()
        );
        assert!(
            received(&calls[0], FILTER_NONE),
            "{:?}",
            calls[0].lock().unwrap()
        );
    }

    /// 保持語の上から打ち直している最中のトグルは「解除」でなく「今の照合語で保持し直す」。
    /// 保持中かだけを見て解除すると、入力欄に照合語を残したまま一覧が全件へ戻る。
    #[test]
    fn toggling_while_retyping_over_a_held_filter_reholds_the_new_query() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        OmnibarController::activate(&mut state, HWND::default());
        ab.set_path("ab");
        OmnibarController::on_query_changed(&mut state);
        clear_all(&calls);

        OmnibarController::toggle_held_filter(&mut state, HWND::default());

        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .as_deref(),
            Some("ab")
        );
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert_eq!(
            last_set_filter(&calls[0]),
            Some("set_held_filter(\"ab\")".to_string())
        );
    }

    /// 入力中でなく保持中ならトグルは解除、どちらでもなければフィルターモードへ入る。
    #[test]
    fn toggling_outside_the_filter_mode_releases_or_starts_filtering() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        clear_all(&calls);

        OmnibarController::toggle_held_filter(&mut state, HWND::default());
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none()
        );
        assert!(received(&calls[0], FILTER_NONE));

        OmnibarController::toggle_held_filter(&mut state, HWND::default());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none()
        );
    }

    /// 保持語の上から打ち直している最中の「上へ」は、従来どおり 1 段目を解除（＝保持語へ戻す）に
    /// 充てる。保持語をそのまま入れただけなら画面が変わらないので飲まない。
    #[test]
    fn go_up_while_retyping_over_a_held_filter_falls_back_to_it() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        OmnibarController::activate(&mut state, HWND::default());

        // 保持語のまま: 飲まない。
        assert!(!OmnibarController::clear_filter_if_filtering(
            &mut state,
            HWND::default()
        ));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);

        // 打ち直した: 1 段目を使い、保持語へ戻る。
        ab.set_path("ab");
        OmnibarController::on_query_changed(&mut state);
        clear_all(&calls);
        assert!(OmnibarController::clear_filter_if_filtering(
            &mut state,
            HWND::default()
        ));
        assert_eq!(last_set_filter(&calls[0]), Some(HELD_FILTER_A.to_string()));
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .as_deref(),
            Some("a")
        );
    }

    /// 保持語が名前に効く条件を 1 つも持たない（`content:` のような I/O 前提のトークンだけ）
    /// なら、設定がオンでも `held_scope_mask` は `None`。一覧側は絞っておらず全件表示のままな
    /// ので、マスクとして返すと一覧に効いていない語のせいで操作対象だけが空になる。
    ///
    /// 落ちる条件: 設定オンだけで無条件に `Some` を返す。
    #[test]
    fn held_scope_mask_is_none_when_the_held_query_filters_nothing() {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter =
            Some("content:foo".to_string());
        state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
            filter: Some(crate::domain::config::FilterConfig {
                clear_on_go_up: None,
                hide_patterns: None,
                held_scopes_operations: Some(true),
            }),
            ..Default::default()
        })));

        assert_eq!(OmnibarController::held_scope_mask(&state), None);
    }

    /// 保持語がメタデータ条件を含んでも、設定がオンなら `held_scope_mask` はそれを返す（#2577。
    /// 操作の展開がメタデータを評価する）。メタデータ条件だけの保持語も「条件なし」にしない。
    ///
    /// 落ちる条件: メタデータ条件を含む保持語を `None` にする／空判定がメタデータを落とす
    /// `ItemCondition::parse` のままで `width:>1920` を `None` にする。
    #[test]
    fn held_scope_mask_carries_metadata_held_filter() {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
            filter: Some(crate::domain::config::FilterConfig {
                clear_on_go_up: None,
                hide_patterns: None,
                held_scopes_operations: Some(true),
            }),
            ..Default::default()
        })));

        state.ui.pane_manager.panes[0].active_tab_mut().held_filter =
            Some("*.jpg width:>1920".to_string());
        assert_eq!(
            OmnibarController::held_scope_mask(&state),
            Some("*.jpg width:>1920".to_string())
        );

        state.ui.pane_manager.panes[0].active_tab_mut().held_filter =
            Some("width:>1920".to_string());
        assert_eq!(
            OmnibarController::held_scope_mask(&state),
            Some("width:>1920".to_string())
        );

        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("*.jpg".to_string());
        assert_eq!(
            OmnibarController::held_scope_mask(&state),
            Some("*.jpg".to_string())
        );
    }

    // ===== ツリー絞り込み（#1447 / OmnibarMode::TreeFilter）=====

    /// モックへの呼び出し記録。
    type Calls = Arc<Mutex<Vec<String>>>;

    /// `state_with_two_panes` にツリー（ルート 2 つ）を据え、ツリーへフォーカスがある状態にする。
    /// 戻り値の `list_calls` はペイン番号順、`tree_calls` はツリーへの呼び出し記録。
    fn tree_focused_state() -> (WindowState, MockAddressBar, Vec<Calls>, Calls) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::FocusedPane;
        use crate::tests::mocks::MockTreeView;

        let (mut state, ab, list_calls) = state_with_two_panes();
        let roots = [r"C:\work", r"D:\other"]
            .iter()
            .map(|p| {
                FileItem::new(
                    p[3..].to_string(),
                    PathBuf::from(p),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let tv = MockTreeView::new(roots);
        let tree_calls = tv.calls.clone();
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state.ui.layout_state.show_tree_view = true;
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        (state, ab, list_calls, tree_calls)
    }

    fn tree_filtered(state: &WindowState) -> bool {
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.tree_filter_active())
    }

    fn list_filtered(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .is_some_and(|lv| lv.filter_active())
    }

    /// ツリーにフォーカスがある状態でツリー絞り込みへ入り、照合語 `a` を打つ。
    fn begin_tree_filter(state: &mut WindowState, ab: &MockAddressBar) {
        OmnibarController::activate_tree_filter(state, HWND::default());
        ab.set_path("a");
        OmnibarController::on_tree_query_changed(state);
    }

    /// ツリーにフォーカスがある `/` はツリー絞り込みへ入り、打鍵はツリーだけを絞る。一覧は
    /// 絞られず、モードは Filter にならず、起点も記録されない。
    ///
    /// 落ちる条件: `/` の入口がフォーカスを見ずに常に一覧の `activate` へ行く（モードが Filter・
    /// 一覧が絞られる・ツリーが絞られない）。
    #[test]
    fn slash_on_tree_focus_enters_tree_filter_and_list_is_untouched() {
        let (mut state, ab, list_calls, _tree_calls) = tree_focused_state();

        OmnibarController::activate_for_focus(&mut state, HWND::default());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(!tree_filtered(&state), "入っただけでは絞らない（空の入力）");

        ab.set_path("a");
        OmnibarController::on_tree_query_changed(&mut state);

        assert!(tree_filtered(&state), "照合語でツリーが絞られる");
        assert!(!list_filtered(&state), "一覧は絞られない");
        for calls in &list_calls {
            assert!(
                !calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c.starts_with("set_filter")),
                "一覧へ照合語が流れてはいけない: {:?}",
                calls.lock().unwrap()
            );
        }
        assert!(state.ui.ui_components.omnibar_origin.is_none());

        // 空白だけに戻せば解除。
        ab.set_path("  ");
        OmnibarController::on_tree_query_changed(&mut state);
        assert!(!tree_filtered(&state));
    }

    /// 一覧にフォーカスがある `/`（ツリーが非表示でフォーカスだけ残っている場合も含む）は
    /// 従来どおり一覧の絞り込み。ツリーは絞られない。
    #[test]
    fn slash_on_list_focus_still_enters_list_filter() {
        use crate::presentation::windows::window_state::FocusedPane;
        for (focus, show_tree) in [
            (FocusedPane::ListView, true),
            (FocusedPane::TreeView, false),
        ] {
            let (mut state, ab, list_calls, _tree_calls) = tree_focused_state();
            state.ui.layout_state.last_focused_pane = focus;
            state.ui.layout_state.show_tree_view = show_tree;

            OmnibarController::activate_for_focus(&mut state, HWND::default());
            ab.set_path("a");
            OmnibarController::on_query_changed(&mut state);

            assert_eq!(
                state.ui.ui_components.omnibar_mode,
                OmnibarMode::Filter,
                "{focus:?} / ツリー表示={show_tree}"
            );
            assert!(received(&list_calls[0], FILTER_A));
            assert!(!tree_filtered(&state));
        }
    }

    /// `Esc`（`fold_current_mode`）でツリー絞り込みが解け、パンくずへ戻り、ツリーへフォーカスが戻る。
    #[test]
    fn escape_folds_tree_filter_and_clears_it() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        assert!(tree_filtered(&state), "前提: ツリーが絞られている");
        tree_calls.lock().unwrap().clear();

        assert!(OmnibarController::fold_current_mode(
            &mut state,
            HWND::default()
        ));

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(!tree_filtered(&state));
        assert!(
            received(&tree_calls, "set_focus"),
            "ツリーへフォーカスが戻る: {:?}",
            tree_calls.lock().unwrap()
        );
    }

    /// ツリーを非表示にしたら、ツリー絞り込みを畳む。フォーカスは非表示のツリーへ送らない。
    ///
    /// 落ちる条件: 非表示の経路が TreeFilter を残す（帯の打鍵が見えないツリーを絞り、`Enter` /
    /// `Esc` が非表示のツリーへフォーカスを送る）／畳むときに非表示のツリーへ `set_focus` する。
    #[test]
    fn hiding_the_tree_folds_tree_filter_without_focusing_it() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        tree_calls.lock().unwrap().clear();
        state.ui.layout_state.show_tree_view = false;

        OmnibarController::dismiss_tree_filter_for_hidden_tree(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(!tree_filtered(&state));
        assert!(
            !received(&tree_calls, "set_focus"),
            "非表示のツリーへフォーカスを送らない: {:?}",
            tree_calls.lock().unwrap()
        );

        // TreeFilter でなければ何もしない（一覧の Filter を巻き込まない）。
        OmnibarController::activate(&mut state, HWND::default());
        OmnibarController::dismiss_tree_filter_for_hidden_tree(&mut state, HWND::default());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
    }

    /// ツリー選択のロック中（#1898）に絞り込みを抜けても、選択は現在地へ戻らない。
    ///
    /// **落ちる条件**: `deactivate_tree_filter_inner` のロック判定が無い（絞り込みで選んだ
    /// ロックの選択を、抜けた拍子に現在地へ奪う）。対照としてロックしていなければ同じ操作で
    /// 現在地 `C:\work` へ戻ることも見る。
    #[test]
    fn leaving_tree_filter_keeps_a_locked_selection() {
        fn run(locked: bool) -> Option<usize> {
            let (mut state, ab, _list_calls, _tree_calls) = tree_focused_state();
            let roots = state.ui.tree_view_state.view.as_ref().unwrap().root_nodes();
            for (&node, path) in roots.iter().zip([r"C:\work", r"D:\other"]) {
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .insert(node, VirtualPath::from_string(path));
            }
            let active = state.ui.pane_manager.active_pane_index();
            let pane = &mut state.ui.pane_manager.panes[active];
            let tab = pane.add_tab(VirtualPath::from_string(r"C:\work"));
            pane.switch_tab(tab);
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .select_node(roots[1]);
            state.ui.tree_view_state.locked = locked;
            begin_tree_filter(&mut state, &ab);

            OmnibarController::deactivate_tree_filter(&mut state, HWND::default());

            assert!(!tree_filtered(&state));
            let selected = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .selected_node();
            assert!(selected == Some(roots[0]) || selected == Some(roots[1]));
            selected.map(|s| roots.iter().position(|&r| r == s).unwrap())
        }

        assert_eq!(run(true), Some(1), "ロック中は D:\\other の選択が残るべき");
        assert_eq!(
            run(false),
            Some(0),
            "対照: ロックが無ければ現在地 C:\\work へ戻る"
        );
    }

    /// `Enter` はモードも絞り込みも保ったままツリーへフォーカスだけを移す。
    #[test]
    fn enter_in_tree_filter_moves_focus_to_the_tree_and_keeps_the_filter() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        tree_calls.lock().unwrap().clear();

        OmnibarController::focus_tree_keeping_filter(&state);

        assert!(received(&tree_calls, "set_focus"));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(tree_filtered(&state));
    }

    /// ツリー絞り込み中に一覧の `/`（`activate`）を押すと、ツリーの絞り込みを畳んでから一覧の
    /// Filter へ入る。逆（一覧の Filter 中にツリーで `/`）も同じ。
    ///
    /// 落ちる条件: `dismiss_transient_modes_except` が TreeFilter を畳まない（ツリーが絞られた
    /// まま取り残される）。
    #[test]
    fn entering_list_filter_folds_tree_filter() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        tree_calls.lock().unwrap().clear();

        OmnibarController::activate(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(!tree_filtered(&state), "ツリーの絞り込みは解除される");
        assert!(
            !received(&tree_calls, "set_focus"),
            "次のモードへ移る後始末でツリーへフォーカスを送らない: {:?}",
            tree_calls.lock().unwrap()
        );

        // 逆向き: 一覧の Filter 中にツリーへ移って `/`。
        ab.set_path("b");
        OmnibarController::on_query_changed(&mut state);
        assert!(list_filtered(&state), "前提: 一覧が絞られている");

        OmnibarController::activate_for_focus(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(!list_filtered(&state), "一覧の絞り込みは解除される");
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// ツリー絞り込み中に一覧から `:` でパレットを開くと、ツリーの絞り込みは畳むがツリーへ
    /// フォーカスを送らない（PR#2450 レビュー P2）。
    ///
    /// 落ちる条件: 後始末がツリーへ `set_focus` する（実機では同期の `ILVN_GOT_FOCUS` で
    /// `last_focused_pane` が TreeView に変わり、パレットが一覧向けのコマンドを候補から落とす。
    /// モックは通知を起こさないので、`set_focus` の呼び出しそのものを見る）。
    #[test]
    fn opening_the_palette_from_tree_filter_does_not_focus_the_tree() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        state.ui.layout_state.last_focused_pane = super::super::FocusedPane::ListView;
        tree_calls.lock().unwrap().clear();

        OmnibarController::activate_command(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Command);
        assert!(!tree_filtered(&state), "ツリーの絞り込みは解除される");
        assert!(
            !received(&tree_calls, "set_focus"),
            "ツリーへフォーカスを送らない: {:?}",
            tree_calls.lock().unwrap()
        );
        assert_eq!(
            state.ui.layout_state.last_focused_pane,
            super::super::FocusedPane::ListView
        );
    }

    /// 既に TreeFilter 中のツリーで再度 `/`: 入力欄の照合語は保ったまま、絞り込みも維持される。
    #[test]
    fn slash_again_in_tree_filter_keeps_the_query() {
        let (mut state, ab, _list_calls, _tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);

        OmnibarController::activate_for_focus(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert_eq!(ab.path(), "a");
        assert!(tree_filtered(&state));
    }

    /// ペインを移っても、一覧の再構築・起点の消失があっても、ツリー絞り込みは畳まれない
    /// （ツリーは窓に 1 本の共有ビューで、一覧の起点を持たない）。
    ///
    /// 落ちる条件: `mode_binding` が TreeFilter を Pane / Origin と分類する。
    #[test]
    fn pane_switch_and_model_rebuilt_do_not_fold_tree_filter() {
        let (mut state, ab, _list_calls, _tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        let window = HWND::default();

        OmnibarController::dismiss_pane_unbound_modes(&mut state, window);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(tree_filtered(&state));

        // 同じフォルダーの再構築・別フォルダーへ移った再構築のどちらでも畳まない。
        OmnibarController::on_model_rebuilt(&mut state, window, 0);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));
        OmnibarController::on_model_rebuilt(&mut state, window, 0);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(tree_filtered(&state));

        // 起点（TreeFilter は持たない）が引けなくても畳まない。ペインが消えた後も同じ。
        state.ui.pane_manager.panes.truncate(1);
        OmnibarController::dismiss_if_origin_gone(&mut state, window);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(tree_filtered(&state));
    }

    /// ルート再構築でモデルが作り直されて絞り込みを失っても、`reapply_tree_filter` が入力欄の
    /// 照合語で掛け直す。ツリー絞り込み中でなければ何もしない。
    #[test]
    fn reapply_tree_filter_restores_the_query_after_roots_rebuild() {
        let (mut state, ab, _list_calls, _tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        // モデル差し替え相当: 新しいモデルは未フィルター。
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .set_tree_filter(None);
        assert!(!tree_filtered(&state), "前提: 絞り込みが失われた");

        OmnibarController::reapply_tree_filter(&mut state);

        assert!(tree_filtered(&state));

        // ツリー絞り込み中でなければ何もしない（入力欄に語が残っていても）。
        OmnibarController::fold_current_mode(&mut state, HWND::default());
        ab.set_path("a");
        OmnibarController::reapply_tree_filter(&mut state);
        assert!(!tree_filtered(&state));
    }
}
