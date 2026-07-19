use super::{
    WindowState, layout_controller::LayoutController, state::FocusedPane,
    tree_controller::TreeController,
};
use crate::application::item_model::{FileItemModel, ItemModel, SortRole};
use crate::domain::FileItem;
use crate::domain::config::ConfigStore;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::Pane;
use crate::presentation::components::specs::{
    AddressBarOperation, BreadcrumbBarOperation, ListDiff,
};
use crate::presentation::components::toolbar::CommandContext;
use crate::presentation::panels::PanelHost;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

pub struct PaneController;

impl PaneController {
    fn with_pane_mut<T, F>(state: &mut WindowState, pane_index: usize, f: F) -> Result<T, AppError>
    where
        F: FnOnce(&mut Pane) -> Result<T, AppError>,
    {
        state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .ok_or_else(|| AppError::PathNotFound("Pane not found".to_string()))
            .and_then(f)
    }

    /// 一覧 `items` と表示対象パス `path` からリストモデルを構築する。検索結果（`search://`）
    /// のときは検索起点 `base` の実体パスを `location_base` として渡し、モデル側で「場所」列
    /// （#653）のテキストを計算させる。それ以外は通常の一覧モデル。ビュー（`ItemListView`）は
    /// `set_model` 時に `ItemModel::has_location()` を見て場所列の有無を自動で切り替える。
    ///
    /// `saved_sort`（#478）はこのフォルダーの保存済みソート（フォルダー個別 → グローバル既定で
    /// 解決済み）。`Some` かつハードコード既定（Name 昇順）と異なるときだけモデル生成直後に
    /// [`set_sort`](ItemModel::set_sort) を適用する。`items` は列挙ワーカー／`sort_in_display_order`
    /// により Name 昇順（表示順）で来るため、Name 昇順・`None` のときは再ソート不要でそのまま使う。
    fn build_list_model(
        items: Vec<FileItem>,
        path: &VirtualPath,
        saved_sort: Option<(SortRole, bool)>,
    ) -> Box<dyn ItemModel> {
        let location_base = path
            .search_base()
            .and_then(|base| base.as_physical_path())
            .map(|p| p.to_path_buf());
        let mut model = FileItemModel::with_location_base(items, location_base);
        if let Some((role, descending)) = saved_sort {
            // presorted は Name 昇順表示順。既定（Name 昇順）と一致するなら再ソート不要。
            let is_default_order = role == SortRole::Name && !descending;
            if !is_default_order {
                model.set_sort(role, descending);
            }
        }
        Box::new(model)
    }

    /// このフォルダー `path` の保存済みソートを解決する（#478）。フォルダー個別 → グローバル既定の
    /// 順にフォールバックし、どちらにも無ければ（または `config_repository` 未設定なら）`None`。
    fn resolve_saved_sort(state: &WindowState, path: &VirtualPath) -> Option<(SortRole, bool)> {
        let repo = state.services.config_repository.as_ref()?;
        Self::resolve_sort_from_repo(repo.as_ref(), path)
    }

    /// `repo` から `path` の保存済みソートを解決する純粋ヘルパ（`state` を借用しないので、
    /// pane を可変借用中の経路（`apply_items_to_pane`）から `config_repository` の Arc clone
    /// 越しに呼べる）。
    fn resolve_sort_from_repo(
        repo: &dyn ConfigStore,
        path: &VirtualPath,
    ) -> Option<(SortRole, bool)> {
        let config = repo.load();
        let (role_str, descending) = config.resolved_sort(&path.to_canonical_url())?;
        SortRole::from_config_str(&role_str).map(|role| (role, descending))
    }

    /// このフォルダー `path` の保存済み表示モード（詳細/グリッド）を解決する（#535）。フォルダー
    /// 個別 → グローバル既定の順にフォールバックし、どちらにも無ければ（または `config_repository`
    /// 未設定なら）`None`（呼び出し側でハードコード既定＝詳細表示）。検索結果（`search://`）は一時
    /// ビューのため保存対象外で、常に `None`（＝詳細）になる。
    fn resolve_saved_view_mode(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Option<crate::presentation::itemviews::item_list_view::ViewMode> {
        // 検索結果（`search://`）は一時ビューで保存対象外（`persist_view_mode_for_pane` も早期
        // return する）。ここで `resolved_view_mode` を呼ぶと `view_defaults.view_mode = "grid"` が
        // 設定されているときグローバル既定 Grid が返り、検索結果の「場所」列（#653）が消え、保存
        // されない一時ビューにサムネイル生成ゲートまで有効化されてしまう。常に既定=詳細へ。
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        let config = repo.load();
        let mode_str = config.resolved_view_mode(&path.to_canonical_url())?;
        crate::presentation::itemviews::item_list_view::ViewMode::from_config_str(&mode_str)
    }

    /// このフォルダー `path` の保存済み「隠しファイル表示」を解決する（#835）。フォルダー個別 →
    /// グローバル既定の順にフォールバックし、どちらにも無ければ（または `config_repository`
    /// 未設定なら）ハードコード既定＝非表示 `false`。`request_navigation` が列挙前にこれを
    /// `NavigationRequest.show_hidden` へ載せ、`StreamingSink` が隠し項目を除外する。
    /// フォルダーツリー側（`TreeController`）も同じ per-folder 値で隠しディレクトリを除外するため
    /// `pub(crate)`。
    pub(crate) fn resolve_saved_show_hidden(state: &WindowState, path: &VirtualPath) -> bool {
        let Some(repo) = state.services.config_repository.as_ref() else {
            return false;
        };
        let config = repo.load();
        config
            .resolved_show_hidden(&path.to_canonical_url())
            .unwrap_or(false)
    }

    /// このフォルダー `path` の保存済み「表示する列（可視カラム）」を解決する（#836）。フォルダー
    /// 個別 → グローバル既定の順にフォールバックし、どちらにも無ければ（または `config_repository`
    /// 未設定なら）ハードコード既定＝全基本列（Name/Size/Type/Modified）。保存文字列のうち未知の列名は
    /// 読み飛ばす。結果が実質空（Name のみへ潰れる等）にならないよう、ビュー側 `set_visible_columns`
    /// が Name 必須・正準順へ再正規化する。検索結果の「場所」列（#653）は別軸のため含めない。
    fn resolve_saved_visible_columns(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Vec<crate::presentation::itemviews::layouter::Column> {
        use crate::presentation::itemviews::layouter::Column;
        let all = || vec![Column::Name, Column::Size, Column::Type, Column::Modified];
        let Some(repo) = state.services.config_repository.as_ref() else {
            return all();
        };
        let config = repo.load();
        match config.resolved_visible_columns(&path.to_canonical_url()) {
            Some(names) => {
                let cols: Vec<Column> = names
                    .iter()
                    .filter_map(|s| Column::from_config_str(s))
                    // 場所列（#653）は自動制御の別軸のため保存値にあっても無視する。
                    .filter(|c| *c != Column::Location)
                    .collect();
                // 保存値が全て未知でひとつも残らなければ既定（全列）へ倒す。
                if cols.is_empty() { all() } else { cols }
            }
            None => all(),
        }
    }

    /// このフォルダー `path` の保存済み列幅（#834）を解決する。フォルダー個別 → グローバル既定の
    /// 順に列単位フォールバックし、どちらにも無ければ（または `config_repository` 未設定なら）`None`
    /// （呼び出し側でハードコード既定＝`build_metrics` の `COL_*_WIDTH`）。検索結果（`search://`）は
    /// 一時ビューで保存対象外のため常に `None`。値は列 config キー → 96dpi 論理 px。
    fn resolve_saved_column_widths(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Option<std::collections::BTreeMap<String, i32>> {
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        repo.load().resolved_column_widths(&path.to_canonical_url())
    }

    /// 確定した表示モードを、アクティブタブの現在フォルダーへ即保存する（#535・#478 と同じ即時保存
    /// 方針）。検索結果（`search://`）はフォルダーではなく毎検索でキーが変わるため保存しない。
    /// `config_repository` 未設定（テスト）なら no-op。`Tree` は写像を持たないため保存しない。
    fn persist_view_mode_for_pane(
        state: &WindowState,
        pane_index: usize,
        mode: crate::presentation::itemviews::item_list_view::ViewMode,
    ) {
        let Some(mode_str) = mode.as_config_str() else {
            return;
        };
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_view_mode(key, mode_str.to_string());
        let _ = repo.save(&config);
    }

    /// 確定した「隠しファイル表示」を、アクティブタブの現在フォルダーへ即保存する（#835・#478/#535 と
    /// 同じ即時保存方針）。検索結果（`search://`）は毎検索でキーが変わり config を肥大させるため保存
    /// しない。`config_repository` 未設定（テスト）なら no-op。
    fn persist_show_hidden_for_pane(state: &WindowState, pane_index: usize, show: bool) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_show_hidden(key, show);
        let _ = repo.save(&config);
    }

    /// 確定した「表示する列（可視カラム）」を、アクティブタブの現在フォルダーへ即保存する（#836・
    /// #478/#535/#835 と同じ即時保存方針）。検索結果（`search://`）は毎検索でキーが変わるため保存
    /// しない。`config_repository` 未設定（テスト）なら no-op。`columns` は基本列の集合で、安定
    /// 文字列（`Column::as_config_str`）に写して保存する。
    fn persist_visible_columns_for_pane(
        state: &WindowState,
        pane_index: usize,
        columns: &[crate::presentation::itemviews::layouter::Column],
    ) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let names: Vec<String> = columns
            .iter()
            .map(|c| c.as_config_str().to_string())
            .collect();
        let mut config = repo.load();
        config.set_folder_visible_columns(key, names);
        let _ = repo.save(&config);
    }

    /// 確定したソートを、アクティブタブの現在フォルダーへ即保存する（#478・クラッシュ耐性のため
    /// ピン留め等と同じ即時保存方針）。検索結果（`search://`）はフォルダーではなく毎検索でキーが
    /// 変わり config を肥大させるため保存しない。`config_repository` 未設定（テスト）なら no-op。
    fn persist_sort_for_pane(
        state: &WindowState,
        pane_index: usize,
        role: SortRole,
        descending: bool,
    ) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        // 検索結果は一時ビューのため永続化しない。
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_sort(key, role.as_config_str().to_string(), descending);
        let _ = repo.save(&config);
    }

    /// 確定した列幅を、アクティブタブの現在フォルダーへ即保存する（#834・#478/#535/#835 と同じ即時
    /// 保存方針）。`widths` は列 config キー → 96dpi 論理 px。検索結果（`search://`）は毎検索でキーが
    /// 変わり config を肥大させるため保存しない。`config_repository` 未設定（テスト）なら no-op。
    /// `listview_notify_handler` が `ILVN_COLUMN_RESIZED` 受信時に呼ぶため `pub(crate)`。
    pub(crate) fn persist_column_widths_for_pane(
        state: &WindowState,
        pane_index: usize,
        widths: std::collections::BTreeMap<String, i32>,
    ) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_column_widths(key, widths);
        let _ = repo.save(&config);
    }

    pub fn go_up(
        state: &mut WindowState,
        pane_index: usize,
    ) -> Result<Vec<crate::domain::FileItem>, AppError> {
        Self::with_pane_mut(state, pane_index, |pane| {
            pane.active_tab_mut().navigator.go_up()
        })
    }

    pub fn set_path(
        state: &mut WindowState,
        pane_index: usize,
        path: VirtualPath,
    ) -> Result<Vec<crate::domain::FileItem>, AppError> {
        Self::with_pane_mut(state, pane_index, |pane| {
            pane.active_tab_mut().navigator.set_path(path)
        })
    }

    pub fn get_focused_item(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<crate::domain::FileItem> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let lv = pane.active_tab().list_view.as_ref()?;
        let index = lv.get_focused_item_index()?;
        lv.item_at(index as usize)
    }

    pub fn refresh_active_pane(
        state: &mut WindowState,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        Self::refresh_pane(state, state.ui.pane_manager.active_pane_index, target_name)
    }

    pub fn refresh_all_panes(state: &mut WindowState) -> Result<(), windows::core::Error> {
        for i in 0..state.ui.pane_manager.panes.len() {
            Self::refresh_pane(state, i, None)?;
        }
        Ok(())
    }

    /// ナビゲーション成功時に取得済みの items を使って描画する。
    /// `refresh_pane` と異なり `list_current()` を呼ばないため二重取得を防ぐ。
    pub fn apply_items_to_active_pane(
        state: &mut WindowState,
        items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        Self::apply_items_to_pane(
            state,
            state.ui.pane_manager.active_pane_index,
            items,
            target_name,
            false,
        )
    }

    /// 指定ペインに取得済みの items を描画する（再取得なし）。
    ///
    /// `presorted` が真なら items は既に [`sort_in_display_order`] 済みとして再整列を省く
    /// （#540 Phase 2b: 非同期列挙はワーカースレッドで整列済み）。偽なら従来どおりここで整列する
    /// （同期初期表示など、未整列の入力経路）。
    pub fn apply_items_to_pane(
        state: &mut WindowState,
        pane_index: usize,
        mut items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
        presorted: bool,
    ) -> Result<(), windows::core::Error> {
        // FileItemModel を表示順に正規化する（全モデル構築のチョークポイント）。ローカル列挙は
        // FindFirstFileW 順（混在）のため、`..` 先頭・ディレクトリ優先・名前順へ整列し、差分挿入の
        // 二分探索前提も満たす (#538)。非同期列挙はワーカー側で整列済み（`presorted`）なので、
        // ここでは省いて UI スレッドのブロックを避ける。
        if !presorted {
            crate::application::item_model::sort_in_display_order(&mut items);
        }
        // #478: 保存済みソートの解決には config_repository（＝state 不変借用）が要るが、直後に
        // pane を可変借用するため、Arc を先に clone して借用を切っておく（clone は refcount++ で安価）。
        let config_repo = state.services.config_repository.clone();
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            let tab = pane.active_tab_mut();
            // 新しいモデルで一覧を差し替えるので、進行中の背景ソートは陳腐化する（#540 経路B）。
            // 世代を進めて完了通知を破棄させ、in_flight_sort もクリアする（ジョブは結果破棄で十分）。
            tab.bump_sort_generation();
            tab.in_flight_sort = None;
            if let Some(lv) = &tab.list_view {
                // Determine selection strategy
                let strategy = if let Some(target) = target_name {
                    if target.is_empty() {
                        SelectionStrategy::Index(0)
                    } else {
                        SelectionStrategy::Name(target.to_string())
                    }
                } else if let Some(idx) = tab.temp_focused_index {
                    SelectionStrategy::TempIndex(idx)
                } else {
                    SelectionStrategy::Restore(lv.get_selected_item_index())
                };

                // 単一ソース化 (#625): 一覧の唯一の保持先はビューの FileItemModel。選択位置は
                // モデルへ移す前の items から決め、複製せずそのまま渡す（旧 current_items への
                // 二重保持・全件クローンを廃止）。
                let index_to_select = strategy.determine_index(&items);
                let is_empty = items.is_empty();

                // 表示ロール（名前/サイズ/種別/日時/仮アイコン）の整形は ItemModel 層へ集約する
                // (#480)。列挙直後は仮アイコンで先に描画し、可視範囲のロール解決ジョブ
                // (`RoleResolveJob`) が完了したら `WM_APP_ROLE_RESOLVED` 経由で実アイコンへ
                // 差し替える（#477）。検索結果（`search://`）なら「場所」列（#653）を有効化する。
                let current_path = tab.navigator.get_current_path().clone();
                // #478: このフォルダーの保存済みソートを解決して初期適用する（無ければ Name 昇順）。
                let saved_sort = config_repo
                    .as_ref()
                    .and_then(|repo| Self::resolve_sort_from_repo(repo.as_ref(), &current_path));
                lv.set_model(Self::build_list_model(items, &current_path, saved_sort));

                if !is_empty {
                    lv.set_selected_item(index_to_select);
                    lv.ensure_visible(index_to_select);
                }

                // クラウドセクション一覧はサービス SVG を行アイコンへ適用する（#656）。
                Self::apply_cloud_section_icons(tab);

                if let SelectionStrategy::TempIndex(_) = strategy {
                    tab.temp_focused_index = None;
                }

                pane.update_active_tab_text();
            }
        }

        if pane_index == state.ui.pane_manager.active_pane_index {
            // モデル再構築後のフィルタモード処理（#644）。同一ディレクトリの refresh（ファイル操作
            // 完了・監視）なら未フィルタの新モデルへ照合語を再適用して維持し、別ディレクトリへの
            // ナビゲーションなら畳む。フィルタは現フォルダー内の transient な絞り込み（#642）。
            crate::presentation::windows::window_state::OmnibarController::on_model_rebuilt(
                state,
                windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            );
            Self::update_ui_state(state);
            Self::update_status_bar(state);
        }

        // 可視範囲ロール解決（アイコン）に当タブの items を登録し、
        // 現在の viewport で先頭の解決ジョブを投入する。タブが非アクティブで
        // ListView が非表示でも、ViewportRange::default()（空）で set_items のみ行い、
        // 後でアクティブ化したタイミングで実際の可視範囲が `update_viewport` 経由で投入される。
        Self::seed_roles_updater_for_pane(state, pane_index);

        Ok(())
    }

    /// アクティブペインでフォーカス中のディレクトリ項目を、ピン留め/登録フォルダー管理が
    /// 保存・照合に使う正規 URL として返す（#657 レビュー）。
    ///
    /// - `pinned://` 一覧: `item.path` が実体ロケーション（ローカルは絶対パス、クラウドは
    ///   正規 URL）なので、それを正規化して返す。カレント（疑似ルート）との `join` は
    ///   `"pinned://\名前"` のようなゴミパスになるため使わない。
    /// - Google Drive / Box 一覧: 項目は ID アドレス型。`join(&name)` は表示名を ID として
    ///   連結してしまう（API が 404 を返す）ため、`item.path` の ID から child を作る
    ///   （ダブルクリックのナビゲーションと同じ規則）。
    /// - シェル/セクション疑似ルート（drives:// / cloud://）のカレント: 対象外（`None`）。
    ///
    /// フォーカスが無い・項目がディレクトリでない場合も `None`。
    pub fn focused_dir_canonical_url(state: &WindowState, pane_index: usize) -> Option<String> {
        use crate::presentation::utils;
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        let lv = tab.list_view.as_ref()?;
        let index = lv.get_focused_item_index()?;
        if index < 0 {
            return None;
        }
        let item = lv.item_at(index as usize)?;
        if item.file_type != crate::domain::FileType::Directory {
            return None;
        }
        let current = state.ui.pane_manager.panes[pane_index].get_current_path();
        if utils::is_pinned_root(current) {
            return Some(VirtualPath::from_string(&item.path.to_string_lossy()).to_canonical_url());
        }
        if current.is_shell() || utils::is_drives_root(current) || utils::is_cloud_root(current) {
            return None;
        }
        let child = match current {
            VirtualPath::GoogleDrive { .. } => {
                let file_id_cow = item.path.to_string_lossy();
                let file_id = file_id_cow
                    .strip_prefix("gdrive://")
                    .unwrap_or(&file_id_cow);
                current
                    .google_drive_child(file_id, &item.name)
                    .unwrap_or_else(|| VirtualPath::from_string(&file_id_cow))
            }
            VirtualPath::Box { .. } => {
                let file_id_cow = item.path.to_string_lossy();
                let file_id = file_id_cow.strip_prefix("box://").unwrap_or(&file_id_cow);
                current
                    .box_child(file_id, &item.name)
                    .unwrap_or_else(|| VirtualPath::from_string(&file_id_cow))
            }
            _ => current.join(&item.name),
        };
        Some(child.to_canonical_url())
    }

    /// クラウドセクション（`cloud://`, #656）の一覧に各サービスの SVG アイコンを適用する。
    /// 疑似パスはロール解決だと汎用フォルダーアイコンに落ちるため、ツリーと同じ SVG を
    /// 行アイコンとして直接設定する（該当項目は `seed_roles_updater_for_pane` が解決対象から外す）。
    fn apply_cloud_section_icons(tab: &crate::presentation::windows::window_state::tab::Tab) {
        if !crate::presentation::utils::is_cloud_root(tab.navigator.get_current_path()) {
            return;
        }
        let Some(lv) = &tab.list_view else {
            return;
        };
        let mut targets: Vec<(usize, u16)> = Vec::new();
        lv.for_each_item(&mut |_i, stable_id, item| {
            if let Some(res_id) =
                crate::application::navigator::service_svg_id(&item.path.to_string_lossy())
            {
                targets.push((stable_id, res_id));
            }
        });
        for (stable_id, res_id) in targets {
            // 同一リソースはビュー内でキャッシュされ 1 回だけ登録される（成長しない）。
            let icon = lv.custom_icon_from_svg(res_id);
            if icon >= 0 {
                lv.apply_resolved_icon(stable_id, icon);
            }
        }
    }

    /// 当該ペインのアクティブタブの items を `roles_updater` に登録し、
    /// ListView の現在の可視範囲を反映してロール解決ジョブを投入する。
    pub(crate) fn seed_roles_updater_for_pane(state: &mut WindowState, pane_index: usize) {
        // #535/#836: このフォルダーの保存済み表示モード（詳細/グリッド）と可視カラムを解決する。
        // config 解決には state 不変借用が要るため、下の `pane` 借用より前に済ませる。表示モードは
        // 保存が無ければ詳細（List）へ、可視カラムは無ければ全列。検索結果（search://）や config
        // 未設定は表示モード None ＝ 詳細・可視カラム既定＝全列になる。
        // #834: 保存済み列幅も同じく pane 借用前に解決する（無ければ None＝ハードコード既定）。
        let (target_mode, target_columns, saved_widths) = {
            let path = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .map(|p| p.active_tab().navigator.get_current_path().clone());
            let mode = path
                .as_ref()
                .and_then(|p| Self::resolve_saved_view_mode(state, p))
                .unwrap_or(crate::presentation::itemviews::item_list_view::ViewMode::List);
            let columns = path
                .as_ref()
                .map(|p| Self::resolve_saved_visible_columns(state, p));
            let widths = path.and_then(|p| Self::resolve_saved_column_widths(state, &p));
            (mode, columns, widths)
        };

        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let tab = pane.active_tab();
        let view_id = tab.view_id;
        // `entry.items` は表示順で保持し、各 `RoleItem.index` は安定 ID（source index）にする。
        // 解決結果の `apply_resolved_icon` / icon_overrides も同じ安定 ID で引く (#548)。新規列挙時は
        // モデルの order が恒等（表示 index == source index）。列ヘッダー再ソート（#540 Phase 2）後は
        // 安定 ID が表示順とは別物（source index）になるため、表示順は走査順 i、安定キーは
        // `for_each_item` が渡す stable_id を使う。
        // 単一ソース化 (#625): items はモデルから表示順に走査する。`for_each_item` は安定 ID を
        // 引数で渡すため、クロージャ内で `lv.stable_id` を呼ばずに済む（二重借用回避）。
        // クラウドセクション（cloud://, #656）の一覧か。該当項目は SVG アイコン適用済み
        // （apply_cloud_section_icons）のためロール解決対象から外す（フォルダーアイコンで
        // 上書きされるのを防ぐ）。
        let is_cloud_section =
            crate::presentation::utils::is_cloud_root(tab.navigator.get_current_path());
        let mut role_items: Vec<crate::application::roles_updater::RoleItem> = Vec::new();
        if let Some(lv) = tab.list_view.as_ref() {
            // #535: このフォルダーの保存済みモードをビューへ適用する（詳細⇄グリッド）。以降の
            // viewport_range はグリッドなら多列基準になるため、role 投入範囲の算出前に適用する。
            // 同一モードなら set_view_mode は no-op（スクロール・選択は保持）。
            lv.set_view_mode(target_mode);
            // #836: 保存済みの可視カラムを適用する（詳細モードのみ列構成へ反映・Grid/Tree は記憶のみ）。
            // 解決値は正準順・Name 必須へビュー側で正規化される。検索結果の場所列（#653）は別軸で維持。
            if let Some(columns) = target_columns {
                lv.set_visible_columns(Some(columns));
            }
            // #834: 保存済み列幅を適用する（可視カラム確定後・set_view_mode で列が作り直されうるため後に）。
            // 上書きはビュー側 ViewState に保持され、以降の mode 切替・DPI 変更・列トグルでも維持される。
            // None は空マップ扱いで全列ハードコード既定へ戻す（別フォルダーの幅が残らない）。
            lv.apply_saved_column_widths(
                saved_widths
                    .as_ref()
                    .unwrap_or(&std::collections::BTreeMap::new()),
            );
            lv.for_each_item(&mut |_i, stable_id, item| {
                let path_str = item.path.to_string_lossy();
                if is_cloud_section
                    && crate::application::navigator::service_svg_id(&path_str).is_some()
                {
                    return;
                }
                let is_virtual = path_str.starts_with("https://")
                    || path_str.starts_with("gdrive://")
                    || (item.path.is_relative() && !VirtualPath::is_shell_parsing_name(&path_str));
                role_items.push(crate::application::roles_updater::RoleItem {
                    index: stable_id,
                    path: item.path.clone(),
                    file_type: item.file_type,
                    name: item.name.clone(),
                    is_virtual,
                });
            });
        }

        let viewport = pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        // #535: グリッド表示のフォルダーだけサムネイル生成ゲートを ON にする。以降の
        // submit_role_jobs / update_viewport が可視範囲へ Thumbnail を投入する（詳細は Icon のみ）。
        let want_thumbnails =
            target_mode == crate::presentation::itemviews::item_list_view::ViewMode::Grid;
        state
            .ui
            .roles_updater
            .set_thumbnails_enabled(view_id, want_thumbnails);
        Self::submit_role_jobs(state, view_id, Some(role_items), viewport);
    }

    /// 列ヘッダーソートを **同期で** 適用する（#540 Phase 2b 経路B）。小さい一覧と、背景ソートが
    /// 陳腐化した場合の同期フォールバックで使う。モデルの order を並べ替え、`roles_updater` を
    /// 新表示順で再 seed する。
    pub(crate) fn apply_sort_sync(
        state: &mut WindowState,
        pane_index: usize,
        role: crate::application::item_model::SortRole,
        descending: bool,
    ) {
        if let Some(lv) = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.set_sort(role, descending);
        }
        Self::seed_roles_updater_for_pane(state, pane_index);
        // #478: 確定したソートをこのフォルダーへ即保存する（同期経路・stale フォールバック共通）。
        Self::persist_sort_for_pane(state, pane_index, role, descending);
    }

    /// 背景ソートジョブ完了（`WM_APP_SORT_DONE`、#540 Phase 2b 経路B）。算出された新しい表示順を
    /// 適用する。`view_id` でアクティブタブを照合し、`in_flight_sort == job_id` かつ世代一致のときだけ
    /// `order` を適用する。世代不一致（ソート中にファイル監視差分等でモデルが変化）なら破棄して
    /// 同期で再ソートする。古い/上書き済み（job_id 不一致）・タブ非アクティブ化は破棄。
    pub fn handle_sort_done(
        state: &mut WindowState,
        completion: crate::application::job_manager::SortDoneCompletion,
    ) {
        let crate::application::job_manager::SortDoneCompletion {
            job_id,
            view_id,
            generation,
            role,
            descending,
            order,
        } = completion;

        // view_id が一致する「アクティブな」タブを探す。非アクティブ化していれば破棄
        // （ユーザーが他タブ/他フォルダーへ移った）。
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| (pane.active_tab().view_id == view_id).then_some(pi));
        let Some(pane_idx) = target else {
            return;
        };

        let tab = state.ui.pane_manager.panes[pane_idx].active_tab_mut();
        // 上書き済み/キャンセル済み（再クリックで in_flight_sort が別 job_id）なら破棄。
        if tab.in_flight_sort != Some(job_id) {
            return;
        }
        tab.in_flight_sort = None;
        let stale = tab.sort_generation != generation;

        if stale {
            // ソート中にモデルが変化（差分/再列挙）。陳腐化した order は使えないので同期で再ソートする。
            Self::apply_sort_sync(state, pane_idx, role, descending);
            return;
        }

        // 世代一致＝モデル不変。算出された order をそのまま適用（O(1)）。`roles_updater` は
        // 新表示順へ並べ替え（全件再構築せず move のみ）、可視範囲を再投入する。
        state.ui.roles_updater.reorder(view_id, &order);
        if let Some(lv) = state.ui.pane_manager.panes[pane_idx]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.apply_sorted_order(role, descending, order);
        }
        Self::update_roles_viewport_for_active_tab(state, pane_idx);
        // #478: 背景ソート（世代一致）で確定したソートをこのフォルダーへ即保存する。
        // stale 経路は apply_sort_sync 側で保存されるため、ここは世代一致経路のみ担う。
        Self::persist_sort_for_pane(state, pane_idx, role, descending);
    }

    /// `roles_updater` への登録と viewport 投入を 1 か所にまとめる。
    /// `items` が `Some` なら `set_items` を呼んで in-flight をリセットする。
    /// `None` ならスクロール時の `update_viewport` だけを行う。
    pub(crate) fn submit_role_jobs(
        state: &mut WindowState,
        view_id: crate::application::roles_updater::ViewId,
        items: Option<Vec<crate::application::roles_updater::RoleItem>>,
        viewport: crate::application::roles_updater::ViewportRange,
    ) {
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        // kind ごとに解決バックエンドを選ぶ（#534）: Icon は既定リゾルバ、Thumbnail は生成器。
        // クロージャ内で state.services を再借用できないため両 Arc を先に取り出す。
        let icon_resolver = state.services.role_resolver.clone();
        let thumbnail_resolver = state.services.thumbnail_resolver.clone();
        // JobManager は `&self` メソッドなので参照だけ借りる。
        if let Some(items) = items {
            state
                .ui
                .roles_updater
                .set_items(view_id, items, |id| jm.request_cancel(id));
        }
        state.ui.roles_updater.update_viewport(
            view_id,
            viewport,
            |item, kind| {
                let resolver = Self::select_resolver(&icon_resolver, &thumbnail_resolver, kind);
                jm.request_role_resolve(view_id, item.clone(), kind, resolver)
            },
            |id| jm.request_cancel(id),
        );
    }

    /// 投入する `RoleKind` に応じた解決バックエンドを選ぶ（#534）。submitter クロージャが
    /// `state.services` を再借用せずに済むよう、両 Arc の参照から選択する薄いヘルパ。
    fn select_resolver(
        icon_resolver: &std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
        thumbnail_resolver: &std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
        kind: crate::application::roles_updater::RoleKind,
    ) -> std::sync::Arc<dyn crate::application::roles_updater::RoleResolver> {
        match kind {
            crate::application::roles_updater::RoleKind::Icon => icon_resolver.clone(),
            crate::application::roles_updater::RoleKind::Thumbnail => thumbnail_resolver.clone(),
        }
    }

    /// `WM_APP_ROLE_RESOLVED` を受けて 1 アイテムのアイコンを更新する。
    pub fn handle_role_resolved(
        state: &mut WindowState,
        payload: crate::application::job_manager::RoleResolvedPayload,
    ) {
        let crate::application::job_manager::RoleResolvedPayload {
            view_id,
            index,
            kind,
            value,
        } = payload;

        // TreeView 用は roles_updater を介さず直接 spawn しているため、TREE_VIEW_ID なら
        // そのまま HTREEITEM のアイコン差し替えに転送する。LV 用は roles_updater 経由で
        // in-flight 管理されているので `mark_resolved` で stale 判定する。
        if view_id == crate::application::roles_updater::TREE_VIEW_ID {
            // ツリーはアイコンのみ解決対象（サムネイルは投入しない）。Thumbnail が届いた場合は
            // ここで value が drop され自動解放される（#534）。
            if let (
                crate::application::roles_updater::RoleKind::Icon,
                crate::application::roles_updater::RoleValue::Icon(icon),
            ) = (kind, value)
            {
                crate::presentation::windows::window_state::tree_controller::TreeController::apply_resolved_icon_to_tree(state, index, icon);
            }
            return;
        }

        // `mark_resolved` が false（既にキャンセル/上書き済み）なら UI 更新せず破棄する。
        if !state.ui.roles_updater.mark_resolved(view_id, index, kind) {
            return;
        }

        // view_id から (pane, tab) を逆引きする。LV 用 ViewId は Tab.view_id と一致する。
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.view_id == view_id)
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };
        let active_tab_idx = state.ui.pane_manager.panes[pane_idx].active_tab_index;
        if tab_idx != active_tab_idx {
            // 非アクティブタブ: 描画は次回 active 時に列挙→再投入されるためここでは破棄。
            return;
        }
        // lv の借用（state 不変借用）を閉じてから roles_updater を可変借用するため、退避キーは
        // ブロックの戻り値で受け取る。
        let evicted_thumbs: Vec<usize> = {
            let Some(lv) = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].list_view else {
                return;
            };
            match (kind, value) {
                (
                    crate::application::roles_updater::RoleKind::Icon,
                    crate::application::roles_updater::RoleValue::Icon(icon),
                ) => {
                    lv.apply_resolved_icon(index, icon);
                    Vec::new()
                }
                // 生成済みサムネイルをビュー側 LRU スロットへ格納する（#534 Phase 3）。実描画
                // （グリッド/大アイコン）は #535。詳細表示にはサムネイルを出さないため格納のみで
                // 再描画はしない。容量超過で退避されたキーを受け取る。
                (
                    crate::application::roles_updater::RoleKind::Thumbnail,
                    crate::application::roles_updater::RoleValue::Thumbnail(thumb),
                ) => lv.apply_resolved_thumbnail(index, thumb),
                // kind と value の不整合（フォールバック等）は破棄。
                _ => Vec::new(),
            }
        };
        // LRU から退避されたサムネイルは解決層でも未解決へ戻す。これをしないと再可視化時に
        // 「解決済み」として再投入が抑止され、キャッシュ miss のまま二度と復元できない（#534）。
        for evicted_id in evicted_thumbs {
            state.ui.roles_updater.mark_unresolved(
                view_id,
                evicted_id,
                crate::application::roles_updater::RoleKind::Thumbnail,
            );
        }
    }

    /// 指定 `view_id`（LV 用 Tab.view_id）に紐づくロール解決状態と in-flight ジョブを破棄する。
    /// タブ/ペイン削除前に呼び、解決状態の蓄積と背景ジョブの取りこぼしを防ぐ (#477 PR レビュー指摘 2)。
    pub fn cleanup_roles_for_view(
        state: &mut WindowState,
        view_id: crate::application::roles_updater::ViewId,
    ) {
        let Some(jm) = state.services.job_manager.as_ref() else {
            state.ui.roles_updater.clear(view_id, |_| {});
            return;
        };
        state
            .ui
            .roles_updater
            .clear(view_id, |id| jm.request_cancel(id));
    }

    /// ListView 可視範囲変化（スクロール中・リサイズ）: 現在の可視範囲で `update_viewport` する。
    /// `ILVN_VIEWPORT_CHANGED` を受けて呼ぶ。
    pub fn update_roles_viewport_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        let viewport = pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        Self::submit_role_jobs(state, view_id, None, viewport);
    }

    /// アクティブペインのコンテンツビューを List ⇄ Grid で切り替える（#535）。切替後がグリッドなら
    /// サムネイル生成ゲートを ON、詳細に戻すと OFF にし、現在の可視範囲で再投入する（グリッドでは
    /// 可視サムネイルの生成が始まり、詳細では以後の新規サムネイル投入が止まる）。確定した表示モードは
    /// このフォルダーの `ViewProperties.view_mode`（#478 経路）へ即保存し、次回このフォルダーを開いた
    /// ときに復元される（フォルダー単位・#478 の save/apply へ相乗り）。切替後がグリッドなら `true`。
    /// Tree（左ペイン）や list_view 不在時は何もせず `false`。
    pub fn toggle_content_view_mode(state: &mut WindowState) -> bool {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let pane_index = state.ui.pane_manager.active_pane_index;
        // pane/lv の不変借用はこのブロックに閉じ、view_id と新モードだけ持ち出してから
        // roles_updater を可変借用する。
        let (view_id, new_mode) = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return false;
            };
            let view_id = pane.active_tab().view_id;
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return false;
            };
            let new_mode = match lv.view_mode() {
                Some(ViewMode::List) => ViewMode::Grid,
                Some(ViewMode::Grid) => ViewMode::List,
                // Tree（左ペイン）やビュー未初期化は対象外。
                _ => return false,
            };
            lv.set_view_mode(new_mode);
            (view_id, new_mode)
        };
        let is_grid = new_mode == ViewMode::Grid;
        state
            .ui
            .roles_updater
            .set_thumbnails_enabled(view_id, is_grid);
        // 現在の可視範囲で再投入（grid: サムネイル投入開始 / list: 以後の新規投入停止）。
        Self::update_roles_viewport_for_active_tab(state, pane_index);
        // #535: 確定モードをこのフォルダーへ即保存する（#478 の ViewProperties 経路）。次回このフォルダー
        // を開くと seed_roles_updater_for_pane が resolve_saved_view_mode で復元する。search:// は保存しない。
        Self::persist_view_mode_for_pane(state, pane_index, new_mode);
        is_grid
    }

    /// アクティブペインの「隠しファイル表示」をトグルする（#835）。現在の解決値（フォルダー個別 →
    /// グローバル既定 → false）を反転してこのフォルダーの `ViewProperties.show_hidden`（#478 経路）へ
    /// 即保存し、現在フォルダーを再列挙する。再列挙は `request_navigation` が保存済みの新値を
    /// `NavigationRequest.show_hidden` へ載せ、`StreamingSink` が隠し項目を除外する（または通す）。
    /// 反転後の値（表示する＝`true`）を返す。`config_repository` 未設定（テスト）でもトグルは効かないが
    /// no-op で安全に返す。検索結果（`search://`）は永続化されないため一時的な切替に留まる。
    pub fn toggle_show_hidden(state: &mut WindowState) -> bool {
        let pane_index = state.ui.pane_manager.active_pane_index;
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        let is_search = path.search_base().is_some();
        // 現在の実効値を反転する。検索結果は transient オーバーライド（あれば）から、通常フォルダーは
        // config 解決から取る。これでメニュー/パレット/コマンドバーのどの入口からでも同じ結果になる。
        let url = path.to_canonical_url();
        let current = if is_search {
            pane.active_tab()
                .show_hidden_override
                .as_ref()
                .filter(|(k, _)| *k == url)
                .map(|(_, v)| *v)
                .unwrap_or_else(|| Self::resolve_saved_show_hidden(state, &path))
        } else {
            Self::resolve_saved_show_hidden(state, &path)
        };
        let next = !current;

        if is_search {
            // #835 P2: 検索結果（search://）はフォルダー単位で永続化できないため、トグル値をタブへ
            // transient に持つ。直後の refresh で request_navigation が URL 一致の本値を使い、検索結果の
            // 隠し項目表示が実際に切り替わる（検索結果 FileItem は元の属性を保持している）。
            if let Some(tab) = state
                .ui
                .pane_manager
                .panes
                .get_mut(pane_index)
                .map(|p| p.active_tab_mut())
            {
                tab.show_hidden_override = Some((url, next));
            }
            Self::navigate_refresh(state, pane_index, None);
            return next;
        }

        // 通常フォルダー: config へ永続化し、タブの transient オーバーライドはクリアする。
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .map(|p| p.active_tab_mut())
        {
            tab.show_hidden_override = None;
        }
        Self::persist_show_hidden_for_pane(state, pane_index, next);
        Self::navigate_refresh(state, pane_index, None);
        // #835 P1: 現在フォルダーがツリーにロード済みなら、その子ノードを新しい設定で再取得する
        // （隠しディレクトリの表示/非表示を反映）。未ロード/クラウド等では何もしない。
        if let Some(p) = path.as_physical_path() {
            let p = p.clone();
            TreeController::reload_loaded_folder_node(state, &p);
        }
        next
    }

    /// アクティブペインの詳細表示で、指定した列 `column` の表示/非表示をトグルする（#836）。現在の
    /// 可視カラム集合をビューから取り、`column` を反転（含めば外し・無ければ加える）してビューへ即
    /// 適用し、このフォルダーの `ViewProperties.visible_columns`（#478 経路）へ永続化する。次回この
    /// フォルダーを開くと `seed_roles_updater_for_pane` が `resolve_saved_visible_columns` で復元する。
    ///
    /// 列構成のみ変わり項目集合は不変のため再列挙は不要（ビューが既存の `ItemRoles` から再描画する）。
    /// Name 列は必須のためトグル対象外（呼ばれても no-op）。List モード以外（Tree/Grid）や list_view
    /// 不在時も no-op。`search://`（検索結果）は `persist_*` が保存しないため一時的な切替に留まる。
    pub fn toggle_column(
        state: &mut WindowState,
        column: crate::presentation::itemviews::layouter::Column,
    ) {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        use crate::presentation::itemviews::layouter::Column;
        // Name は必須（列ゼロを防ぐ）。トグル対象外。
        if column == Column::Name {
            return;
        }
        let pane_index = state.ui.pane_manager.active_pane_index;
        // ビューから現在の可視集合を取り、トグルして適用。適用後の正規化済み集合を保存に使う
        // （ビューの実表示と config を一致させる）。
        let normalized = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return;
            };
            // 列を持つのは詳細（List）モードのみ。Tree/Grid では列トグルの意味が無い。
            if lv.view_mode() != Some(ViewMode::List) {
                return;
            }
            let mut cols = lv.visible_columns();
            if let Some(pos) = cols.iter().position(|c| *c == column) {
                cols.remove(pos);
            } else {
                cols.push(column);
            }
            lv.set_visible_columns(Some(cols));
            lv.visible_columns()
        };
        Self::persist_visible_columns_for_pane(state, pane_index, &normalized);
    }

    /// ListView スクロール開始: 新規ロール解決投入を止める。
    pub fn pause_roles_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        state.ui.roles_updater.pause(view_id);
    }

    /// ListView スクロール停止: 現在の可視範囲で再投入する。
    pub fn resume_roles_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        let viewport = pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let icon_resolver = state.services.role_resolver.clone();
        let thumbnail_resolver = state.services.thumbnail_resolver.clone();
        // resume は viewport も渡して内部で update_viewport を呼ぶ。
        state.ui.roles_updater.resume(
            view_id,
            |item, kind| {
                let resolver = Self::select_resolver(&icon_resolver, &thumbnail_resolver, kind);
                jm.request_role_resolve(view_id, item.clone(), kind, resolver)
            },
            |id| jm.request_cancel(id),
        );
        // resume 内部の sync は最後に保存された viewport を使うが、スクロール中に viewport が
        // 変わっている可能性があるため最新値で明示的に update する。
        state.ui.roles_updater.update_viewport(
            view_id,
            viewport,
            |item, kind| {
                let resolver = Self::select_resolver(&icon_resolver, &thumbnail_resolver, kind);
                jm.request_role_resolve(view_id, item.clone(), kind, resolver)
            },
            |id| jm.request_cancel(id),
        );
    }

    /// パス指定での非同期ナビゲーション（フォルダを開く / アドレスバー Enter / メニュー Open 等）。
    /// `prepare_set_path` で FS 解決まで行い、列挙を Concurrent レーンに投入する。
    /// 失敗時はエラーダイアログを表示する。`target_name` は完了後にフォーカスする項目名で、
    /// `Some(String::new())` なら先頭を選択する。
    pub fn navigate_to_path(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_set_path(path)
        };
        match result {
            Ok(mut req) => {
                req.target_name = target_name;
                Self::request_navigation(state, pane_index, req);
            }
            Err(e) => Self::show_navigation_error(state, window, &e),
        }
    }

    /// 指定パスを新規タブで開く。タブ生成 → ListView 生成 → アクティブ化 → 監視張り替え →
    /// 全 Panel 通知 → レイアウト再計算までを 1 本にまとめる。`target_name` は
    /// [`navigate_to_path`](Self::navigate_to_path) へそのまま渡され、`Some(name)` なら列挙完了後に
    /// その項目を選択する（IPC の `ShowItems` で親を開いて対象を選択する用途）。
    ///
    /// キーボードの新規タブ（Ctrl+Insert）と IPC 起動（#487）の共通経路。
    ///
    /// # Safety
    /// 新 ListView 生成時に Win32 のフォーカス設定を行うため unsafe。
    pub unsafe fn open_path_in_new_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
    ) {
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ItemListView;

        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };

        // タブ生成 + 現アクティブ ListView を隠す。
        let new_tab_index = pane.add_tab(path.clone());
        if let Some(lv) = &pane.active_tab().list_view {
            lv.set_visible(false);
        }
        pane.active_tab_index = new_tab_index;
        let listview_id = if pane_index == 0 {
            id::LIST_VIEW
        } else {
            id::LIST_VIEW_2
        };

        // 新タブ用の ListView を生成してアクティブ化する。
        if let Ok(lv) = ItemListView::new(window, listview_id, &state.ui.theme_state.theme) {
            let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
            let pane = &mut state.ui.pane_manager.panes[pane_index];
            pane.active_tab_mut().list_view = Some(boxed_lv);
            if let Some(lv_ref) = &pane.active_tab().list_view {
                lv_ref.set_visible(true);
                unsafe {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(
                        lv_ref.get_handle(),
                    ));
                }
            }
        }

        // IPC / 新規タブでは開いたペインをアクティブにする。
        state.ui.pane_manager.active_pane_index = pane_index;

        // 指定パスへナビゲート（target_name があれば完了後に選択）。
        Self::navigate_to_path(state, window, pane_index, path, target_name);

        // 新タブのフォルダーへ監視を張り替え、全 Panel へ URL 変更を通知し、レイアウトを更新する。
        Self::reattach_watcher(state, window, pane_index);
        PanelHost::url_changed(state, window);
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                window,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }
    }

    /// 親フォルダーへの非同期ナビゲーション。元フォルダー名を `target_name` として完了時に
    /// フォーカスする。
    pub fn navigate_go_up(state: &mut WindowState, window: HWND, pane_index: usize) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_up()
        };
        Self::dispatch_prepared(state, window, pane_index, result);
    }

    /// 履歴を一つ戻る非同期ナビゲーション。列挙成功時のみ history index を確定する。
    pub fn navigate_go_back(state: &mut WindowState, window: HWND, pane_index: usize) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_back()
        };
        Self::dispatch_prepared(state, window, pane_index, result);
    }

    /// 履歴を一つ進む非同期ナビゲーション。列挙成功時のみ history index を確定する。
    pub fn navigate_go_forward(state: &mut WindowState, window: HWND, pane_index: usize) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_forward()
        };
        Self::dispatch_prepared(state, window, pane_index, result);
    }

    /// 現在パスを再列挙する非同期ナビゲーション (refresh)。失敗は起こらず history も不変。
    /// `target_name` は列挙完了後にフォーカスする項目名 (空文字列なら先頭を選択)。
    ///
    /// 進行中の listing ジョブがある場合は投入をスキップする。Push/Back/Forward 進行中に
    /// ファイル操作完了の自動 refresh が割り込むと、`request_navigation` が旧ジョブを
    /// キャンセルしてユーザーの移動要求を失わせてしまうため。Push/Back/Forward 完了時に
    /// 最新内容が表示されるので追加の refresh は不要。Replace 同士も既に走っている方の
    /// 完了で十分。
    pub fn navigate_refresh(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<String>,
    ) {
        let req = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            if pane.active_tab().in_flight_listing.is_some() {
                return;
            }
            let mut req = pane.active_tab().navigator.prepare_refresh();
            req.target_name = target_name;
            req
        };
        Self::request_navigation(state, pane_index, req);
    }

    fn dispatch_prepared(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        result: Result<crate::application::navigator::NavigationRequest, AppError>,
    ) {
        match result {
            Ok(req) => Self::request_navigation(state, pane_index, req),
            Err(e) => Self::show_navigation_error(state, window, &e),
        }
    }

    fn show_navigation_error(state: &mut WindowState, window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::notify(
            state.services.dialog_service.as_ref(),
            state.ui.toast_manager.as_mut(),
            Some(window),
            &title,
            error,
        );
    }

    /// ナビゲーション要求を Concurrent レーンに投入する（非同期）。
    ///
    /// active tab の `in_flight_listing` を取得して旧ジョブをキャンセルし、新ジョブの JobId を
    /// 保存する。完了は `WM_APP_LIST_DIR_COMPLETE` → `handle_list_dir_complete` で受信する。
    pub fn request_navigation(
        state: &mut WindowState,
        pane_index: usize,
        mut req: crate::application::navigator::NavigationRequest,
    ) {
        // #835: 遷移先フォルダーの「隠しファイル表示」を解決して要求へ載せる。全ナビ
        // （Push/Back/Forward/Replace/refresh）はここへ集約されるため、単一箇所で列挙前に確定できる。
        // まずタブの transient オーバーライド（検索結果のトグル値）を、現在パスの canonical URL が
        // 一致するときだけ優先する。一致しなければ config 解決（フォルダー個別→グローバル既定→false）。
        // ワーカー側 StreamingSink がこの値で隠し項目を除外する。
        let url = req.path.to_canonical_url();
        let override_val = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.active_tab().show_hidden_override.clone())
            .filter(|(k, _)| *k == url)
            .map(|(_, v)| v);
        req.show_hidden =
            override_val.unwrap_or_else(|| Self::resolve_saved_show_hidden(state, &req.path));
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        if let Some(old) = tab.in_flight_listing.take() {
            jm.request_cancel(old);
        }
        // 旧ジョブの逐次表示追跡を破棄する。新ジョブの partial は別 job_id で初回バッチ扱い
        // となり、モデルを差し替えてから逐次 append される (#533)。
        tab.streaming_listing = None;
        if let Some(job_id) = jm.request_list_directory(req, pane_index) {
            tab.in_flight_listing = Some(job_id);
        }
    }

    /// `WM_APP_LIST_DIR_COMPLETE` を受けて、対象タブに列挙結果を反映する。
    ///
    /// `Tab.in_flight_listing == Some(job_id)` のタブを全ペイン/タブから特定し、
    /// 一致が無ければ古い結果として破棄する (タブ削除済み・別ジョブで上書き・キャンセル後通知)。
    /// 成功時のみ Navigator の状態をコミットし、active tab なら ListView を再描画する。
    pub fn handle_list_dir_complete(
        state: &mut WindowState,
        window: HWND,
        completion: crate::application::job_manager::ListDirCompletion,
    ) {
        let crate::application::job_manager::ListDirCompletion { job_id, result, .. } = completion;

        // 全 pane/tab を走査し、in_flight_listing == Some(job_id) のタブを特定する。
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.in_flight_listing == Some(job_id))
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };

        // ストリーミング初回バッチで navigator を既に確定済みか (#557)。`streaming_listing`
        // はアクティブ可視タブで初回バッチを描画したときのみ立つため、これが立っていれば
        // `begin_navigation` も実行済み。クリア前に捕捉する。
        let early_committed =
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing == Some(job_id);

        // in_flight をクリアしてから結果処理へ進む。逐次表示の追跡もここで終える
        // （成功時は apply_items_to_pane が全件で最終モデルを作り直す, #533）。
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].in_flight_listing = None;
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing = None;

        let prepared = match result {
            Ok(p) => p,
            Err(AppError::OperationCancelled) => return,
            Err(e) => {
                // 列挙失敗が「表示中ローカルフォルダー自身の消失」由来なら、エラーダイアログを
                // 出さず最寄りの祖先へフォールバックする (#552)。BackSpace で削除済み親へ移動
                // しようとしたケース等。それ以外（権限・ネットワーク等で表示元は健在）は従来
                // どおりエラー表示する。
                if Self::handle_self_deletion(state, window, pane_idx) {
                    return;
                }
                let title = crate::fl!("error-title-default");
                crate::presentation::error_notification::ErrorPresenter::notify(
                    state.services.dialog_service.as_ref(),
                    state.ui.toast_manager.as_mut(),
                    Some(window),
                    &title,
                    &e,
                );
                return;
            }
        };

        // 状態コミット (current_fs / current_path / history) と成功時後処理。
        let target_name = prepared.target_name.clone();
        let kind = prepared.kind;
        let items = if early_committed {
            // ストリーミング初回バッチで `begin_navigation` 済み。navigator 状態は確定パスで
            // 確定済みのため再コミットせず（履歴の二重 push を避ける, #557）、最終ソート用の
            // 全件 items だけ取り出す。
            prepared.items
        } else {
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .commit_navigation(prepared)
        };

        let active_tab_idx = state.ui.pane_manager.panes[pane_idx].active_tab_index;
        let is_active_tab_in_pane = tab_idx == active_tab_idx;
        let is_active_pane = state.ui.pane_manager.active_pane_index == pane_idx;

        if !is_active_tab_in_pane {
            // 非アクティブタブ: 隠れた ListView のモデルだけ更新する（単一ソース化 #625）。
            // items はワーカー側（list_for_request）で整列済みのため再整列は不要（#540 Phase 2b）。
            // index アクセスの整合と差分挿入前提（表示順ソート済み）はそのまま保たれる (#538)。
            // #478: 保存済みソートを解決してから tab を借用する（両方 state 不変借用で共存可）。
            let current_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .get_current_path()
                .clone();
            let saved_sort = Self::resolve_saved_sort(state, &current_path);
            let tab = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
            if let Some(lv) = &tab.list_view {
                // 検索結果（`search://`）なら「場所」列（#653）を有効化する。commit_navigation 済みで
                // navigator は確定パスを指す。
                let model = Self::build_list_model(items, &current_path, saved_sort);
                lv.set_model(model);
                // クラウドセクション一覧はサービス SVG を行アイコンへ適用する（#656）。
                Self::apply_cloud_section_icons(tab);
            }
            return;
        }

        // 描画 + UI 状態更新。items は list_for_request がワーカー側で整列済み（presorted=true）。
        let _ = Self::apply_items_to_pane(state, pane_idx, items, target_name.as_deref(), true);

        use crate::application::navigator::NavKind;
        use crate::presentation::windows::window_state::tree_controller::TreeController;

        // 履歴登録 + SharePoint 登録は Push (新規ナビ) 時のみ。
        // Back/Forward は既に履歴上にあり、Replace は同パスの再列挙。
        if kind == NavKind::Push {
            let (canonical, display, current_path) = {
                let nav = &state.ui.pane_manager.panes[pane_idx].active_tab().navigator;
                let p = nav.get_current_path();
                // 履歴表示名: ホーム/セクション（#656）は固定ローカライズ名を使う。
                (
                    p.to_canonical_url(),
                    crate::presentation::utils::display_path(p),
                    p.clone(),
                )
            };
            let _ = state
                .services
                .history_manager
                .add_history(canonical.clone());
            if let Some(ab) = &state.ui.ui_components.address_bar {
                ab.add_history_display(&display, &canonical);
            }
            // SharePoint ナビ成功時: 登録フォルダーへ追加して永続化・ツリー site 追加。
            if let VirtualPath::SharePoint { url } = &current_path {
                let url_str = url.clone();
                let already = state
                    .services
                    .registered_folder_manager
                    .get()
                    .iter()
                    .any(|f| f.path == url_str);
                if !already {
                    state
                        .services
                        .registered_folder_manager
                        .add(url_str.clone());
                    if let Some(repo) = &state.services.config_repository {
                        let mut config = repo.load();
                        config.registered_folders =
                            Some(state.services.registered_folder_manager.to_vec());
                        let _ = repo.save(&config);
                    }
                    TreeController::add_sharepoint_site_to_tree(state, &url_str);
                }
            }
        }

        // active pane なら全 Panel へ URL 変更を通知する。差分判定により、パスが変わった
        // (Push/Back/Forward) ときのみツリー同期等が走り、同パス再列挙 (Replace) では
        // スキップされる（旧 `kind != Replace` ガードと等価）。
        if is_active_pane {
            PanelHost::url_changed(state, window);
        }
        // ナビ完了したペイン（アクティブタブ）の表示フォルダーへ監視を張り替える (#536)。
        // 2ペイン時は非アクティブ側のナビでも各々のフォルダーを監視する。同一パス再列挙
        // (Replace) では `reattach_watcher` 側で no-op になる。
        Self::reattach_watcher(state, window, pane_idx);
        // 列挙中（in-flight）は `apply_fs_events` が差分適用を見送りイベントを watcher バッファに
        // 残している。完了後の権威的モデルに対して保留分を反映する (#533 / PR #556 再レビュー P2)。
        // 同一フォルダー refresh ではスキャン後に起きた変更（列挙済み項目の削除等）の取りこぼしを
        // 防ぐ。別フォルダー遷移では直前の `reattach_watcher` が watcher ごと差し替えており、
        // 旧フォルダーのイベントは既に破棄済みで、ここでは新 watcher の空イベントを drain するだけ。
        Self::apply_fs_events(state, pane_idx);
        // パスが移動した (Push/Back/Forward) ときのみフォーカスを調整する。
        if is_active_pane && kind != NavKind::Replace {
            // ツリー操作由来のナビゲーション（直前にツリーがフォーカスを持っていた）では、
            // フォーカスをツリーに残してカーソル上下移動を継続できるようにする。それ以外
            // （リストのダブルクリック・アドレスバー・Back/Forward 等）は従来どおりリストへ。
            let keep_tree_focus = state.ui.layout_state.last_focused_pane
                == crate::presentation::windows::window_state::FocusedPane::TreeView
                && state.ui.layout_state.show_tree_view
                && state.ui.tree_view_state.view.is_some();
            if keep_tree_focus {
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.set_focus();
                }
            } else if let Some(lv) = &state.ui.pane_manager.panes[pane_idx].active_tab().list_view {
                lv.set_focus();
            }
        }
    }

    /// `WM_APP_LIST_DIR_PARTIAL` を受けて、列挙スキャン途中のバッチを逐次表示する (#533)。
    ///
    /// `job_id` で対象タブを照合し（complete と同一ロジック）、そのタブが**アクティブ可視タブ**
    /// のときのみ描画する（非可視タブは完了時に一括反映）。初回バッチでモデルを到着順の新規
    /// モデルへ差し替え（旧フォルダー表示をクリア）、以降は末尾へ append する。確定（最終ソート・
    /// 履歴・監視・フォーカス）は `handle_list_dir_complete` 側で行う。
    pub fn handle_list_dir_partial(
        state: &mut WindowState,
        partial: crate::application::job_manager::ListDirPartial,
    ) {
        let crate::application::job_manager::ListDirPartial {
            job_id, items, nav, ..
        } = partial;

        // in_flight_listing == job_id のタブを特定。古い/キャンセル済みは破棄。
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.in_flight_listing == Some(job_id))
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };

        // アクティブ可視タブのみ逐次描画する（背景タブは完了時にモデルへ一括反映）。
        if tab_idx != state.ui.pane_manager.panes[pane_idx].active_tab_index {
            return;
        }

        let is_first =
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing != Some(job_id);

        // #478/#535/#836: 初回バッチで新規モデルを作る前に、確定先フォルダーの保存済みソート・表示
        // モード・可視カラム・列幅を解決する（pane を可変借用する前に state 不変借用で済ませる）。確定
        // パスは nav（NavCommit）優先、refresh 系（nav=None）は現在パス。後続バッチは append のみで
        // モデルを作らないため不要。表示モード・可視カラム・列幅を初回バッチで適用しないと、設定の異なる
        // フォルダー間の移動で列挙完了（apply_items_to_pane→seed）まで旧フォルダーの構成のまま表示される
        // （#535/#836 レビュー）。クラウドや大量項目では全列挙完了まで旧構成が長く残るため初回で揃える。
        let (saved_sort, target_mode, target_columns, saved_widths) = if is_first {
            let path_for_sort = match nav.as_ref() {
                Some(commit) => commit.path.clone(),
                None => state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                    .navigator
                    .get_current_path()
                    .clone(),
            };
            let sort = Self::resolve_saved_sort(state, &path_for_sort);
            // 保存が無ければ既定＝詳細（List）。search:// は resolve 側で常に None＝詳細。
            let mode = Self::resolve_saved_view_mode(state, &path_for_sort)
                .unwrap_or(crate::presentation::itemviews::item_list_view::ViewMode::List);
            // 保存が無ければ既定＝全列（#836）。
            let columns = Self::resolve_saved_visible_columns(state, &path_for_sort);
            // #834: 保存済み列幅も初回バッチで適用し、列挙完了を待たず正しい列幅で描画を始める。
            let widths = Self::resolve_saved_column_widths(state, &path_for_sort);
            (sort, Some(mode), Some(columns), widths)
        } else {
            (None, None, None, None)
        };

        let pane = &mut state.ui.pane_manager.panes[pane_idx];
        let tab = &mut pane.tabs[tab_idx];
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };

        if is_first {
            // 初回バッチ: 旧フォルダー表示をクリアし、到着順の新規モデルで描画を開始する
            // （単一ソース化 #625: 一覧の保持先はモデルのみ）。検索結果（`search://`）なら「場所」列
            // （#653）を有効化する。確定パスは begin_navigation 前のため NavCommit から引く（navigator
            // はまだ遷移元を指す, #557）。nav が無い refresh 系は現在パスへフォールバックする。
            let model = match nav.as_ref() {
                Some(commit) => Self::build_list_model(items, &commit.path, saved_sort),
                None => Self::build_list_model(items, tab.navigator.get_current_path(), saved_sort),
            };
            lv.set_model(model);
            // #535: 確定先フォルダーの保存済み表示モードを初回バッチで適用する（詳細⇄グリッド）。
            // これで列挙完了を待たず正しい幾何で描画が始まる。gate は下でこのモードに合わせる。
            if let Some(mode) = target_mode {
                lv.set_view_mode(mode);
            }
            // #836: 確定先フォルダーの保存済み可視カラムを初回バッチで適用する（詳細モードのみ列構成へ
            // 反映）。これで設定の異なるフォルダーへ移っても、列挙完了を待たず正しい列構成で描画が始まる。
            if let Some(columns) = target_columns {
                lv.set_visible_columns(Some(columns));
            }
            // #834: 保存済み列幅を初回バッチで適用する（可視カラム確定後・set_view_mode 後・List のみ
            // 効果）。None は空マップ扱いで全列ハードコード既定へ戻す。
            lv.apply_saved_column_widths(
                saved_widths
                    .as_ref()
                    .unwrap_or(&std::collections::BTreeMap::new()),
            );
            tab.streaming_listing = Some(job_id);
            // 初回バッチ到着 = 列挙成功確定とみなし、navigator 状態（current_path / FS /
            // 履歴）を遷移先へ確定する (#557)。これで列挙完了を待たずに新規作成・貼り付け等の
            // 「現在ディレクトリ基準」操作が表示中フォルダーを対象にする。確定パスは列挙前に
            // 正規化済みのため、完了時の commit_navigation と同一値になり二重 push しない。
            if let Some(commit) = nav {
                tab.navigator.begin_navigation(commit);
            }
        } else {
            // 後続バッチ: 末尾へ追記する（モデルのみ, #625）。
            lv.append_streaming_batch(items);
        }

        // ストリーミングでモデルが差し替わった/増えたので世代を進める（#540 経路B P1）。これにより
        // partial 列挙中に開始した async ソートが完了時に陳腐化検出され、snapshot 後に到着した
        // バッチを欠いた order の誤適用（後続行の脱落）を防ぐ。初回バッチは旧フォルダーの in-flight
        // sort も破棄する。
        tab.bump_sort_generation();
        if is_first {
            tab.in_flight_sort = None;
        }

        // #535: 初回バッチで適用した表示モードに合わせてサムネイル生成ゲートを更新する（tab の
        // 可変借用を手放した後に roles_updater を可変借用する）。Grid のフォルダーだけ ON。これで
        // 旧フォルダーの gate が残って詳細フォルダーへ不要なサムネイル投入が続くのを防ぐ。
        if let Some(mode) = target_mode {
            let view_id = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id;
            let want_thumbnails =
                mode == crate::presentation::itemviews::item_list_view::ViewMode::Grid;
            state
                .ui
                .roles_updater
                .set_thumbnails_enabled(view_id, want_thumbnails);
        }

        if pane_idx == state.ui.pane_manager.active_pane_index {
            if is_first {
                // ストリーミング初回バッチは apply_items_to_pane を経ないため、フィルタモードの
                // 処理をここでも明示的に通す（#644）。別ディレクトリへのナビゲーションなら畳んで
                // アドレスバーを新パスへ同期し、同一ディレクトリの refresh なら照合語を再適用する。
                // フィルタ非アクティブ時のみ、早期確定したアドレスバー表示を遷移先へ同期する
                // （入力中でも force=true で確実に更新, #557。背景ペインでは active 表示を乱さない）。
                if crate::presentation::windows::window_state::OmnibarController::is_active(state) {
                    crate::presentation::windows::window_state::OmnibarController::on_model_rebuilt(
                        state,
                        windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                    );
                } else {
                    Self::refresh_address_drive_bar(state, true);
                }
            }
            Self::update_status_bar(state);
        }
    }

    pub fn update_ui_state(state: &mut WindowState) {
        // 汎用 UI 更新経路。バックグラウンドのファイル操作完了等で走る自動 refresh も
        // ここを通るため、アドレスバー編集中は上書きしない (force=false) (#531)。
        Self::refresh_address_drive_bar(state, false);
        Self::update_status_bar(state);
    }

    /// アドレスバー文字列とドライブバー選択をアクティブペインの現在パスへ同期する。
    /// URL 追従要素として [`AddressBarPanel`] からも呼ばれる。
    ///
    /// `force` が `false` のときは、ユーザーがアドレスバーに別パスを入力中
    /// （コンボボックスのエディット部にフォーカス）なら更新をスキップする。これは
    /// バックグラウンドのファイル操作完了等で走る自動 refresh が入力を上書きするのを
    /// 防ぐためで、汎用経路 [`Self::update_ui_state`] から `false` で呼ばれる (#531)。
    /// URL が実際に変わったときだけ発火する [`AddressBarPanel`]（Push/Back/Forward の
    /// ナビゲーション完了）からは `true` で呼ばれ、入力中フォーカスでも表示名・ドライブバーを
    /// 確実に同期する。
    ///
    /// [`AddressBarPanel`]: crate::presentation::panels::AddressBarPanel
    pub fn refresh_address_drive_bar(state: &mut WindowState, force: bool) {
        let pane_index = state.ui.pane_manager.active_pane_index;
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        // フィルタ/コマンド/検索モード（Omnibar #644 / #42 / #649）中は COMBOBOX が照合語入力を
        // 保持している。現在パスを書き込むと照合語を上書きしてしまうため（#531 と同型）、force に
        // 関わらず抑止する。Command も force=true の同期経路（streaming 初回バッチ等）でクエリが
        // 上書きされ得る。判定は OmnibarMode 側の単一定義へ寄せる（#676）。
        if !state.ui.ui_components.omnibar_mode.allows_path_refresh() {
            return;
        }

        // パンくずのセグメント列を更新する（#676）。COMBOBOX と違い入力を持たないため、
        // 編集中フォーカスによるスキップ（下の force 判定）の対象外で、常に現在パスへ追従させる。
        let segments = crate::presentation::breadcrumb::build_segments(pane.get_current_path());
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_segments(segments);
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };

        // Update Address Bar
        if let Some(ab) = &state.ui.ui_components.address_bar {
            if !force {
                let ab_hwnd = ab.get_handle();
                let is_editing = unsafe {
                    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
                    use windows::Win32::UI::WindowsAndMessaging::IsChild;
                    let focus = GetFocus();
                    ab_hwnd == focus || IsChild(ab_hwnd, focus).as_bool()
                };
                if is_editing {
                    return;
                }
            }

            let path = pane.get_current_path();

            // 表示名を取得。ホーム/セクションノード（#656）はツリーと同じ固定ローカライズ名
            // （domain の address_bar_path は英語フォールバックのためここで上書きする）。
            let display_name =
                if let Some(name) = crate::presentation::utils::section_display_name(path) {
                    name
                } else if let VirtualPath::Shell(s) = path {
                    state
                        .services
                        .shell_fs
                        .get_display_name(&std::path::PathBuf::from(s))
                        .unwrap_or_else(|| path.address_bar_path())
                } else {
                    path.address_bar_path()
                };

            ab.set_path(&display_name);

            // Synch drive bar
            // canonical URL ではなくネイティブパス（C:\...）を渡す。
            // select_drive_from_path は Path::components() の Prefix::Disk から
            // ドライブを判定するため、file:///C:/ ではドライブを検出できない。
            if let Some(tb) = &state.ui.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
            {
                db.select_drive_from_path(&path.address_bar_path());
            }
        }
    }

    /// ドライブバー（コンボ）の項目を現在の `list_drives()` で作り直し、現在パスのドライブを
    /// 選択し直す。`build_tree_roots` と同様にドライブバーも起動時静的投入のため、デバイス
    /// ホットプラグ（#661）で `WM_DEVICECHANGE` を受けたときにここで再構築する。項目差し替え
    /// 後の選択は `select_drive_from_path` に委ねる（`refresh_address_drive_bar` と同じ経路）。
    pub fn refresh_drive_bar_items(state: &mut WindowState) {
        let Ok(drives) = state.services.file_system.list_drives() else {
            return;
        };
        let path = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index]
            .active_tab()
            .navigator
            .get_current_path()
            .address_bar_path();
        if let Some(tb) = &state.ui.ui_components.toolbar
            && let Some(db) = tb.get_drive_bar()
        {
            db.clear_drives();
            for d in &drives {
                db.add_drive(d);
            }
            // 現在パスのドライブを選択し直す。
            db.select_drive_from_path(&path);
            // 現在パスがディスク配下でない（ホーム/セクション/クラウド等）場合や、選択中だった
            // ドライブが取り外された場合、CB_RESETCONTENT で外れた選択が空表示のまま残る。
            // 既定として C:（無ければ先頭）へ戻す（#661）。
            if db.get_selected_drive().is_none() {
                db.select_drive_from_path("C:\\");
                if db.get_selected_drive().is_none() && !drives.is_empty() {
                    db.set_cur_sel(0);
                }
            }
        }
    }

    pub fn update_status_bar(state: &mut WindowState) {
        if let Some(pane) = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)
            && let Some(sb) = &state.ui.ui_components.status_bar
        {
            // Part 0: Item count or processing status
            if state.ui.processing_tasks_count > 0 {
                let text = crate::fl!("status-processing", count = state.ui.processing_tasks_count);
                sb.set_text(&text);
            } else {
                // 単一ソース化 (#625): 件数はモデルから数える（`..` を除く）。
                let mut count = 0usize;
                let mut filtered = false;
                let mut total = 0usize;
                if let Some(lv) = &pane.active_tab().list_view {
                    lv.for_each_item(&mut |_i, _id, item| {
                        if item.file_type != crate::domain::file_system::FileType::ParentDir {
                            count += 1;
                        }
                    });
                    // 即時フィルタ有効時は「N / M 件」を出す（#642）。N=可視, M=全件（`..` 除く）。
                    filtered = lv.filter_active();
                    total = lv.total_item_count();
                }
                let text = if filtered {
                    crate::fl!("status-items-filtered", visible = count, total = total)
                } else {
                    crate::fl!("status-items", count = count)
                };
                sb.set_text(&text);
            }
        }

        // Part 1: クラウドサービス接続アイコン（オーナードロー）
        if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
            icons.update_state(&state.services);
        }

        // Part 2: コマンドバーのボタン可否（#677）。ナビゲーション・ファイル操作の完了など、
        // 状態が動いた後の再描画点は事実上ここへ集まっているため、可否もここで追随させる。
        // 選択操作だけはこの経路を通らないので、リストから `ILVN_SELECTION_CHANGED` を受けた
        // 側でも同じ更新を呼ぶ。
        Self::update_command_states(state);
    }

    /// アクティブペインの状態からコマンドバーのボタン可否を更新する（#677）。
    pub fn update_command_states(state: &mut WindowState) {
        let context = Self::command_context(state);
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            tb.set_command_context(context);
        }
    }

    /// コマンドの実行可否の判定材料を集める。
    ///
    /// 「操作対象があるか」は `FileOperationController::get_selected_items` と**同じ規則**で数える。
    /// あれはフォーカスがツリーにあるときツリーのノードを対象にするので、ここでリストだけを
    /// 見るとボタンが「押せないのにメニューからは実行できる」状態になる。パスや名前は要らない
    /// ため、有無の判定だけで済ませる。
    fn command_context(state: &WindowState) -> CommandContext {
        let Some(pane) = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)
        else {
            return CommandContext::default();
        };
        let list_view = pane.active_tab().list_view.as_ref();

        let has_target = match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                TreeController::get_tree_selected_path_with_name(state).is_some()
            }
            // チェック集合が空ならフォーカス行が対象になる（`Pane::get_selected_items`）。
            FocusedPane::ListView => list_view
                .is_some_and(|lv| lv.has_any_checked() || lv.get_focused_item_index().is_some()),
        };

        CommandContext {
            has_target,
            has_items: list_view.is_some_and(|lv| lv.get_item_count() > 0),
            // 新規フォルダーはアクティブペインのカレントへ作るため、その FS の書き込み可否で決まる
            // （アーカイブ等の読み取り専用 FS では作れない）。移動・削除・名前の変更は対象の
            // FS 次第でこことは一致しないことがあるため、書き込み可否では絞らない。
            writable: pane.get_current_fs().as_writable().is_some(),
            has_parent: pane.get_current_path().parent().is_some(),
        }
    }

    /// コマンドバーの「…」オーバーフローメニューを `(x, y)`（画面座標）へ出す（#677）。
    ///
    /// 選ばれた項目は `WM_COMMAND` としてメインウィンドウへ送り、メニューバーやコマンド
    /// パレットと同じディスパッチへ合流させる（`TPM_RETURNCMD` は自動送出しないため）。
    pub fn show_command_overflow(state: &mut WindowState, window: HWND, x: i32, y: i32) {
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::toolbar::commands;

        let Some(tb) = &state.ui.ui_components.toolbar else {
            return;
        };
        let items = tb.overflow_items();
        let Ok(mut menu) = MenuBuilder::new_popup() else {
            return;
        };
        for (id, enabled) in items {
            let text = commands::display_name(id);
            menu = if enabled {
                menu.add_item(id, &text)
            } else {
                menu.add_disabled_item(id, &text)
            };
        }

        if let Ok(cmd) = menu.show_popup(window, x, y)
            && cmd != 0
        {
            unsafe {
                SendMessageW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
                    Some(WPARAM(cmd & 0xFFFF)),
                    Some(LPARAM(0)),
                );
            }
        }
    }

    /// 指定ペインの現在パスに合わせてローカルフォルダー監視 (#536) を張り替える。
    ///
    /// `Physical` フォルダーなら（未監視 or 監視先が異なるとき）`DirectoryWatcher` を生成し、
    /// 監視中だった旧フォルダーは `Drop` で停止させる。非ローカル（クラウド/アーカイブ/Shell）
    /// なら監視を解除する。同一パスへの再装着は no-op（refresh での無駄な張り替えを防ぐ）。
    pub fn reattach_watcher(state: &mut WindowState, window: HWND, pane_index: usize) {
        // 監視は FileSystem のケイパビリティ経由で張る (#693)。Win32 watcher へ直接依存せず、
        // `as_watchable()` が返す実装（ローカルは ReadDirectoryChangesW ラッパー）に委ねる。
        let fs = state.services.file_system.clone();
        let new_path = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    // 疑似 Physical パス（onedrive-root:// 等）は is_absolute=false。実ローカル
                    // ディレクトリではなく ReadDirectoryChangesW で監視できないため非ローカル
                    // 扱いにする（ツリー監視 reconcile_tree_watchers と同じガード）。
                    .filter(|p| p.is_absolute())
            })
            .cloned();

        // `dir_watchers` をペイン数に追従させる（縮小時に消えた要素は Drop で停止）。
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.dir_watchers.resize_with(pane_count, || None);
        let Some(slot) = state.ui.dir_watchers.get_mut(pane_index) else {
            return;
        };

        match new_path {
            Some(path) => {
                // 同一パスを既に監視中なら何もしない。
                if let Some(active) = slot
                    && active.path == path
                {
                    return;
                }
                // 旧監視を停止してから新規装着する（生成失敗時は監視なしへフォールバック）。
                *slot = None;
                // HWND は Send でないため isize でキャプチャし、コールバック内で復元して
                // AppMessage::FsChanged を post する（infra 層は WM_APP を知らない, #685）。
                let hwnd_raw = window.0 as isize;
                let on_fs_changed = move || {
                    crate::presentation::windows::main_window::app_message::post_app_message(
                        windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                        crate::presentation::windows::main_window::app_message::AppMessage::FsChanged {
                            pane_index,
                        },
                    );
                };
                // リスト差分更新 (#548): 監視スレッドが FsEvent を蓄積する共有列を渡す。
                let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                // 監視非対応 FS（`as_watchable()==None`）はここに到達しない（表示は常にローカル
                // Physical）。到達しても監視なしへフォールバックする。
                let watch_result = fs
                    .as_watchable()
                    .map(|w| w.watch(&path, Box::new(on_fs_changed), Some(events.clone())));
                match watch_result {
                    Some(Ok(watcher)) => {
                        // 親ディレクトリにも監視を張り、表示フォルダー自身の削除/リネームでも通知が
                        // 飛ぶようにする (#552)。`events=None` で「変化あり」通知のみ。生成失敗（親が
                        // 無いドライブルート等）は親監視なしへフォールバックする。
                        let parent_watcher = path.parent().and_then(|parent| {
                            fs.as_watchable().and_then(|w| {
                                w.watch(
                                    parent,
                                    Box::new(move || {
                                        crate::presentation::windows::main_window::app_message::post_app_message(
                                            windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                                            crate::presentation::windows::main_window::app_message::AppMessage::FsChanged {
                                                pane_index,
                                            },
                                        );
                                    }),
                                    None,
                                )
                                .ok()
                            })
                        });
                        *slot = Some(
                            crate::presentation::windows::window_state::state::ActiveDirWatcher {
                                path,
                                watcher,
                                events,
                                parent_watcher,
                            },
                        );
                    }
                    Some(Err(e)) => {
                        log::warn!("Failed to watch directory {:?}: {}", path, e);
                    }
                    None => {
                        log::warn!("File system is not watchable for {:?}", path);
                    }
                }
            }
            None => {
                // 非ローカル表示: このペインの監視は解除する。
                *slot = None;
            }
        }
    }

    /// 全ペインの監視を現在の表示フォルダーへ張り替える (#536)。ペインの追加・削除や
    /// 左ペイン削除による index ずれ（pane 1 → 0 昇格）が起きたときに呼び、各 index の
    /// 監視先を正しく対応させ直す。余剰スロットは `resize_with` で切り詰められ Drop で停止する。
    pub fn reattach_all_watchers(state: &mut WindowState, window: HWND) {
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.dir_watchers.resize_with(pane_count, || None);
        for pane_index in 0..pane_count {
            Self::reattach_watcher(state, window, pane_index);
        }
    }

    /// 表示中ローカルフォルダー自身が外部で削除/リネームされていないか確認し、消えていれば
    /// 最寄りの存在する祖先へナビゲートする (#552)。フォールバックした場合は `true` を返し、
    /// 呼び出し側（`WM_APP_FS_CHANGED` ハンドラ）は差分適用をスキップする。
    ///
    /// 親ディレクトリ監視 (#552) は self-watcher が報告できない自身の削除/リネームでも通知を
    /// 飛ばすが、通知はあくまで「再確認のきっかけ」であり、存在確認 (`exists`) が真の判定。
    /// これにより親通知の取りこぼし（深い階層の一括削除等）にも頑健になる。非ローカル表示や
    /// フォルダーが健在な場合は `false`（従来の差分適用へ進む）。
    pub fn handle_self_deletion(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
        let current = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    // 疑似 Physical パス（onedrive-root:// 等）は is_absolute=false。実ローカル
                    // ディレクトリではなく ReadDirectoryChangesW で監視できないため非ローカル
                    // 扱いにする（ツリー監視 reconcile_tree_watchers と同じガード）。
                    .filter(|p| p.is_absolute())
            })
            .cloned();
        // 非ローカル表示は対象外（クラウド/アーカイブ/Shell）。
        let Some(current) = current else {
            return false;
        };
        if current.exists() {
            return false;
        }
        // 消えているが、既にこのペインで列挙が進行中ならフォールバックを再投入しない
        // (#552 PR #555 P1)。削除済みフォルダーは列挙完了まで `current_path` が更新されない
        // ため、存在確認タイマーが毎秒 `request_navigation` を再実行すると in-flight の祖先列挙を
        // キャンセルし続け、低速 FS（ネットワーク/巨大ディレクトリ）でフォールバックが完了しない。
        // 「消えている」ことは確定なので差分適用はスキップさせる（`true` を返す）。
        if state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
        {
            return true;
        }
        // 最寄りの存在する祖先を探してフォールバックナビする。祖先が全滅（理論上ドライブ消失）
        // なら何もしない（残骸は残るが無理に遷移先を作らない）。
        let Some(ancestor) = nearest_existing_ancestor(&current, |p| p.exists()) else {
            return true;
        };
        Self::navigate_to_path(
            state,
            window,
            pane_index,
            VirtualPath::from_physical(ancestor),
            None,
        );
        true
    }

    /// 全ペインについて [`handle_self_deletion`](Self::handle_self_deletion) を実行する (#552)。
    /// 親より上の階層の外部削除は監視で検知できないため、存在確認タイマー (`WM_TIMER`) から
    /// 定期的に呼び、表示中ローカルフォルダーが消えていれば最寄りの祖先へフォールバックさせる。
    pub fn check_panes_self_deletion(state: &mut WindowState, window: HWND) {
        let pane_count = state.ui.pane_manager.panes.len();
        for pane_index in 0..pane_count {
            Self::handle_self_deletion(state, window, pane_index);
        }
    }

    /// `WM_APP_FS_CHANGED` 受信時にペインの監視イベントをドレインし、リストへ差分適用する (#548)。
    ///
    /// Overflow（バッファ溢れ）や監視先とアクティブタブの不一致、stat 不能な場合はフル再列挙
    /// （[`refresh_pane`](Self::refresh_pane)）へフォールバックして #536 の経路を温存する。
    pub fn apply_fs_events(state: &mut WindowState, pane_index: usize) {
        use crate::domain::watcher::FsEvent;

        // 列挙ジョブが in-flight の間（ストリーミング表示中・refresh 中）は差分を適用しない (#533)。
        // この間の表示 model は遷移先の部分列挙で `append_items` により未ソート（到着順）であり、
        // ソート済みを前提とする `apply_diff`/`insert_item` を適用すると不変条件を破って panic /
        // モデル破損を招く。また commit 前は `current_path`/watcher が旧フォルダーを指す。
        //
        // ここではイベントを**ドレインせず watcher のバッファに残す**。`handle_list_dir_complete`
        // が列挙完了後（in-flight クリア・モデル再構築・watcher 張り替え後）に本関数を再度呼んで
        // 保留分を処理する。別フォルダーへ遷移した場合は完了時の `reattach_watcher` が watcher ごと
        // 差し替えて旧イベントを破棄し、同一フォルダー refresh（Replace）の場合は watcher 据え置きの
        // ため保留イベントが取りこぼしなく反映される（PR #556 再レビュー P2）。
        if state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
        {
            return;
        }

        // 監視スレッドが蓄積したイベントをドレインする。
        let events = {
            let Some(Some(w)) = state.ui.dir_watchers.get(pane_index) else {
                return;
            };
            let Ok(mut g) = w.events.lock() else {
                return;
            };
            std::mem::take(&mut *g)
        };
        if events.is_empty() {
            return;
        }

        // アクティブタブの表示フォルダーと監視先パス。非ローカルや不一致ならフル再列挙。
        let dir = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    // 疑似 Physical パス（onedrive-root:// 等）は is_absolute=false。実ローカル
                    // ディレクトリではなく ReadDirectoryChangesW で監視できないため非ローカル
                    // 扱いにする（ツリー監視 reconcile_tree_watchers と同じガード）。
                    .filter(|p| p.is_absolute())
            })
            .cloned();
        let watch_path = state
            .ui
            .dir_watchers
            .get(pane_index)
            .and_then(|s| s.as_ref())
            .map(|w| w.path.clone());
        let overflow = events.iter().any(|e| matches!(e, FsEvent::Overflow));

        // 非ローカル / 監視先不一致は「イベントの監視元」と「現在表示中ディレクトリ」が異なる
        // 防御経路。別ディレクトリに溜まった rename target を現在側へ適用すると誤選択になるため、
        // ここではリネーム追従名を使わず None でフル再列挙する。
        let (Some(dir), Some(watch_path)) = (dir, watch_path) else {
            let _ = Self::refresh_pane(state, pane_index, None);
            return;
        };
        if dir != watch_path {
            let _ = Self::refresh_pane(state, pane_index, None);
            return;
        }

        // ここから先は dir == watch_path 確定。overflow / stat 失敗でフル再列挙へフォールバック
        // する際の選択追従名 (#546)。フル再列挙は既定で選択を index 復元するため、リネームで
        // 名前が動くと同じ index が別ファイルを指してしまう。フォーカス中アイテムがこのバッチで
        // リネームされていれば、その新名を載せて追従する（非リネーム時は None で従来動作を温存）。
        let focused_name = Self::get_focused_item(state, pane_index).map(|i| i.name.clone());
        let fallback_target = rename_follow_target(focused_name.as_deref(), &events);

        if overflow {
            let _ = Self::refresh_pane(state, pane_index, fallback_target.as_deref());
            return;
        }

        let view_id = state.ui.pane_manager.panes[pane_index].active_tab().view_id;
        let fs = state.services.file_system.clone();

        for ev in events {
            // FsEvent を ListDiff + roles_updater 用 FileItem へ変換する。追加/更新/リネームは
            // 1 件だけ stat してメタデータを得る（全件再 stat を避ける）。stat 失敗（リネーム直後
            // の削除/移動などで対象が既に消えた等）は差分適用不能なので、このバッチを中断して
            // フル再列挙へフォールバックする（古いエントリが残らないよう #536 経路に委ねる）。
            let (diff, item) = match ev {
                FsEvent::Overflow => continue, // 直上で除外済みだが防御的に。
                FsEvent::Removed(name) => (ListDiff::Remove(name), None),
                FsEvent::Added(name) => match fs.get_item(&dir.join(&name)) {
                    Ok(item) => (ListDiff::Insert(item.clone()), Some(item)),
                    Err(_) => {
                        let _ = Self::refresh_pane(state, pane_index, fallback_target.as_deref());
                        return;
                    }
                },
                FsEvent::Modified(name) => match fs.get_item(&dir.join(&name)) {
                    Ok(item) => (
                        ListDiff::Update {
                            name: name.clone(),
                            item: item.clone(),
                        },
                        Some(item),
                    ),
                    Err(_) => {
                        let _ = Self::refresh_pane(state, pane_index, fallback_target.as_deref());
                        return;
                    }
                },
                FsEvent::Renamed { old_name, new_name } => {
                    match fs.get_item(&dir.join(&new_name)) {
                        Ok(item) => (
                            ListDiff::Rename {
                                old_name,
                                item: item.clone(),
                            },
                            Some(item),
                        ),
                        Err(_) => {
                            let _ =
                                Self::refresh_pane(state, pane_index, fallback_target.as_deref());
                            return;
                        }
                    }
                }
            };
            Self::apply_one_list_diff(state, pane_index, view_id, diff, item);
        }

        // 新規に可視となったアイテムのロール解決を投入する（既存の解決済みは安定キーで保持）。
        let viewport = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        Self::submit_role_jobs(state, view_id, None, viewport);

        if pane_index == state.ui.pane_manager.active_pane_index {
            Self::update_ui_state(state);
            Self::update_status_bar(state);
        }
    }

    /// 1 件の [`ListDiff`] を View（モデル）と `roles_updater` へ整合的に適用する。
    fn apply_one_list_diff(
        state: &mut WindowState,
        pane_index: usize,
        view_id: crate::application::roles_updater::ViewId,
        diff: ListDiff,
        item: Option<crate::domain::FileItem>,
    ) {
        // View（モデル）へ適用。表示位置・安定 ID を得る。対象不在等で None ならスキップ。
        let applied = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return;
            };
            lv.apply_diff(diff)
        };
        let Some(applied) = applied else {
            return;
        };

        // モデルが変化したので世代を進める（#540 経路B）。実行中の背景ソートがあれば、その snapshot は
        // この差分を含まないため完了時に陳腐化として破棄され、同期で再ソートされる。
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().bump_sort_generation();
        }

        // 単一ソース化 (#625): 一覧はモデルが唯一の保持先。差分は上の apply_diff でモデルへ
        // 適用済みのため、ここで別途の更新は不要（旧 current_items への二重 remove/insert を廃止）。

        // roles_updater をモデルと同じ位置で増分更新する（resolved/in_flight は安定キーで不変）。
        if let Some(old) = applied.old_pos {
            if let Some(jm) = state.services.job_manager.as_ref() {
                state
                    .ui
                    .roles_updater
                    .remove_role_item(view_id, old, |id| jm.request_cancel(id));
            } else {
                state
                    .ui
                    .roles_updater
                    .remove_role_item(view_id, old, |_| {});
            }
        }
        if let (Some(new), Some(it)) = (applied.new_pos, item.as_ref()) {
            let role_item = crate::application::roles_updater::RoleItem {
                index: applied.source_id,
                path: it.path.clone(),
                file_type: it.file_type,
                name: it.name.clone(),
                is_virtual: false, // ローカル監視のみ（#548 スコープ）。
            };
            state
                .ui
                .roles_updater
                .insert_role_item(view_id, new, role_item);
        }
    }

    pub fn refresh_pane(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        // refresh は Concurrent レーンで非同期に列挙する。完了は `WM_APP_LIST_DIR_COMPLETE`
        // 経由で `apply_items_to_pane` に流れる。戻り値 `Ok(())` は投入の成否のみで、
        // 描画完了は意味しない（呼び出し側はすべて結果を破棄している）。
        Self::navigate_refresh(state, pane_index, target_name.map(String::from));
        Ok(())
    }

    pub fn set_dual_mode(state: &mut WindowState, enable: bool, window: HWND) {
        if enable {
            if state.ui.pane_manager.panes.len() < 2 {
                let current_path = state.ui.pane_manager.panes
                    [state.ui.pane_manager.active_pane_index]
                    .get_current_path()
                    .clone();
                let fs = state.services.file_system.clone();
                let shell_fs = state.services.shell_fs.clone();
                let cloud_fs = state.services.cloud_fs.clone();
                let auth_services = state.services.auth_services.clone();
                let factory = state.services.archive_factory.clone_box();
                let providers = state.services.archive_providers.clone();
                let mut pane = crate::presentation::components::pane::Pane::new(
                    current_path,
                    fs,
                    shell_fs,
                    cloud_fs,
                    auth_services,
                    factory,
                    providers,
                );

                // Init ListView with ID 6 (LIST_VIEW_2)
                if let Ok(boxed_lv) = state.services.view_factory.create_list_view(
                    window,
                    crate::presentation::constants::id::LIST_VIEW_2,
                    &state.ui.theme_state.theme,
                ) {
                    pane.active_tab_mut().list_view = Some(boxed_lv);
                }

                // Initialize TabControl for Pane 2
                if let Ok(mut boxed_tc) = state
                    .services
                    .view_factory
                    .create_tab_control(window, crate::presentation::constants::id::TAB_CONTROL_2)
                {
                    if let Some(ui_font) = state.ui.theme_state.ui_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, ui_font);
                    } else if let Some(h_font) = state.ui.theme_state.h_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, h_font);
                    }
                    boxed_tc.set_dpi(state.ui.theme_state.theme.dpi);

                    pane.tab_control = Some(boxed_tc);
                    pane.sync_tabs();
                }

                state.ui.pane_manager.panes.push(pane);

                // Populate the new pane
                let old_index = state.ui.pane_manager.active_pane_index;
                state.ui.pane_manager.active_pane_index = 1;
                let _ = Self::refresh_active_pane(state, None);
                state.ui.pane_manager.active_pane_index = old_index;
            }
        } else if state.ui.pane_manager.panes.len() > 1 {
            // 2ペイン目を削除（RAIIにより自動的にリソース解放される）。
            // 削除対象ペインの全タブの view_id を回収して RolesUpdater をクリーンアップ。
            let view_ids: Vec<_> = state.ui.pane_manager.panes[1]
                .tabs
                .iter()
                .map(|t| t.view_id)
                .collect();
            for view_id in view_ids {
                Self::cleanup_roles_for_view(state, view_id);
            }
            state.ui.pane_manager.panes.truncate(1);
            state.ui.pane_manager.active_pane_index = 0;
        }

        // Ensure UI update
        let _ = Self::refresh_all_panes(state);

        // ペイン追加/削除に合わせて全ペインの監視を張り替える (#536)。
        Self::reattach_all_watchers(state, window);
    }

    pub fn close_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        tab_identifier: LPARAM,
    ) {
        // 削除対象タブの view_id を先に回収する (`pane.remove_tab` 後はインデックスが
        // ずれるため事前に拾う)。タブ/ペイン削除の各経路で `cleanup_roles_for_view` を呼んで
        // 解決状態と in-flight ジョブを破棄する (#477 PR レビュー指摘 2)。
        let tab_idx = tab_identifier.0 as usize;
        let removed_view_id = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_idx))
            .map(|t| t.view_id);

        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            if pane.tabs.len() > 1 {
                // RAIIによりTabがドロップされる際にListViewも自動破棄される
                pane.remove_tab(tab_idx);
                if let Some(view_id) = removed_view_id {
                    Self::cleanup_roles_for_view(state, view_id);
                }

                // Switch focus to this pane if it wasn't active
                state.ui.pane_manager.active_pane_index = pane_index;

                // Refresh UI
                let _ = Self::refresh_pane(state, pane_index, None);

                // タブ削除でアクティブタブが変わるため、監視を新タブのフォルダーへ即時張り替える
                // (#536)。async refresh 完了や in_flight スキップを待たずに stale を防ぐ。
                Self::reattach_watcher(state, window, pane_index);

                // Ensure the active tab's list view is visible
                if let Some(pane) = state.ui.pane_manager.panes.get(pane_index)
                    && let Some(lv) = &pane.active_tab().list_view
                {
                    lv.set_visible(true);
                }

                // タブ削除でアクティブタブの URL が変わるため、全 Panel へ通知する。
                PanelHost::url_changed(state, window);

                // Layout update for new tab button positions
                use crate::presentation::windows::main_window_layout::MainWindowLayout;
                unsafe {
                    let mut rect = windows::Win32::Foundation::RECT::default();
                    let _ =
                        windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                    MainWindowLayout::layout(
                        window,
                        state,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                    );
                }

                // Restore focus to list view
                LayoutController::restore_active_pane_focus(state);
            } else {
                // Last tab in the pane
                if state.ui.pane_manager.panes.len() > 1 {
                    // 2-pane mode: Close the targeted pane.
                    // 削除対象ペインの全タブの view_id を回収して RolesUpdater をクリーンアップ。
                    let removed_index = pane_index;
                    let view_ids: Vec<_> = state.ui.pane_manager.panes[removed_index]
                        .tabs
                        .iter()
                        .map(|t| t.view_id)
                        .collect();
                    for view_id in view_ids {
                        Self::cleanup_roles_for_view(state, view_id);
                    }
                    state.ui.pane_manager.panes.remove(removed_index);

                    // If we removed the first pane (left), the second pane (right) becomes pane 0.
                    // We must update its control IDs to match the primary pane IDs.
                    if removed_index == 0
                        && let Some(pane) = state.ui.pane_manager.panes.first()
                    {
                        unsafe {
                            use windows::Win32::UI::WindowsAndMessaging::{
                                GWLP_ID, SetWindowLongPtrW,
                            };
                            if let Some(tc) = &pane.tab_control {
                                SetWindowLongPtrW(
                                    tc.get_handle(),
                                    GWLP_ID,
                                    crate::presentation::constants::id::TAB_CONTROL_1 as isize,
                                );
                            }
                            // 昇格したペインの「全タブ」の ListView を LIST_VIEW へ採番し直す。
                            // ItemListView は通知時に GetDlgCtrlID を読むため、active_tab だけ
                            // 採番すると隠れタブが LIST_VIEW_2 のまま残り、切替後の ILVN_* 通知が
                            // 削除済みの pane 1 と解釈されて panic する（レビュー指摘 P1）。
                            for tab in &pane.tabs {
                                if let Some(lv) = &tab.list_view {
                                    SetWindowLongPtrW(
                                        lv.get_handle(),
                                        GWLP_ID,
                                        crate::presentation::constants::id::LIST_VIEW as isize,
                                    );
                                }
                            }
                        }
                    }

                    state.ui.pane_manager.active_pane_index = 0;

                    // レイアウトを強制更新（view_mode.rs のパターンに合わせる）
                    use windows::Win32::Foundation::{RECT, TRUE};
                    use windows::Win32::Graphics::Gdi::InvalidateRect;
                    use windows::Win32::UI::WindowsAndMessaging::{
                        GetClientRect, SendMessageW, WM_SIZE,
                    };
                    let mut rect = RECT::default();
                    unsafe {
                        let _ = GetClientRect(window, &mut rect);
                        let _ = SendMessageW(
                            window,
                            WM_SIZE,
                            Some(windows::Win32::Foundation::WPARAM(0)),
                            Some(windows::Win32::Foundation::LPARAM(
                                (((rect.bottom - rect.top) as isize) << 16)
                                    | ((rect.right - rect.left) as isize),
                            )),
                        );
                        let _ = InvalidateRect(Some(window), None, TRUE.into());
                    }

                    // ペイン削除（左ペイン削除時は pane 1 → 0 へ index ずれ）に合わせて
                    // 全ペインの監視を正しい表示フォルダーへ張り替える (#536)。
                    Self::reattach_all_watchers(state, window);

                    // Focus should already be on pane 0
                    LayoutController::restore_active_pane_focus(state);
                } else {
                    // 1-pane mode: Keep the last tab
                    // NOP as per requirements, but restore focus to list view
                    LayoutController::restore_active_pane_focus(state);
                }
            }
        }
    }
}

#[derive(Debug)]
enum SelectionStrategy {
    Name(String),
    TempIndex(i32),
    Index(i32),
    Restore(Option<i32>),
}

impl SelectionStrategy {
    fn determine_index(&self, items: &[crate::domain::FileItem]) -> i32 {
        if items.is_empty() {
            return 0;
        }

        match self {
            SelectionStrategy::Name(name) => {
                if let Some(idx) = items.iter().position(|item| &item.name == name) {
                    return idx as i32;
                }
                0 // Default to 0 if not found
            }
            SelectionStrategy::TempIndex(idx) | SelectionStrategy::Index(idx) => {
                let idx = *idx;
                let count = items.len() as i32;
                if idx >= count {
                    count - 1
                } else if idx < 0 {
                    0
                } else {
                    idx
                }
            }
            SelectionStrategy::Restore(Some(idx)) => {
                let idx = *idx;
                if (idx as usize) < items.len() { idx } else { 0 }
            }
            SelectionStrategy::Restore(None) => 0,
        }
    }
}

/// フォールバック再列挙時に選択を追従させる名前を決める純粋関数 (#546)。`focused` は
/// フォーカス中アイテムの名前、`events` はこのデバウンスバッチの `FsEvent` 列。focused が
/// このバッチでリネームされていれば、連鎖を辿った最終的な新名を返す（best-effort）。
/// リネームが無い／focused が対象でない場合は `None` を返し、既存の index 復元動作に委ねる。
fn rename_follow_target(
    focused: Option<&str>,
    events: &[crate::domain::watcher::FsEvent],
) -> Option<String> {
    use crate::domain::watcher::FsEvent;
    let mut cur = focused?.to_string();
    let mut renamed = false;
    for ev in events {
        if let FsEvent::Renamed { old_name, new_name } = ev
            && *old_name == cur
        {
            cur = new_name.clone();
            renamed = true;
        }
    }
    renamed.then_some(cur)
}

/// `path` の祖先のうち、`exists` 判定で最初に存在するものを返す (#552)。`path` 自身は除外し、
/// 親→祖父→…の順に遡る。表示フォルダーが外部削除された際のフォールバック先を求めるのに使う。
/// 存在判定を引数で受けることで I/O に依存せず単体テストできる。
fn nearest_existing_ancestor(
    path: &std::path::Path,
    exists: impl Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    path.ancestors()
        .skip(1)
        .find(|p| exists(p))
        .map(|p| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveFileSystemFactory;
    use crate::presentation::components::pane::Pane;
    use crate::presentation::components::specs::TreeViewOperation;
    use crate::presentation::theme::Theme;
    use crate::presentation::windows::window_state::UIState;
    use crate::presentation::windows::window_state::layout_state::LayoutState;
    use crate::presentation::windows::window_state::pane_manager::PaneManager;
    use crate::presentation::windows::window_state::search_state::SearchState;
    use crate::presentation::windows::window_state::state::WindowServices;
    use crate::presentation::windows::window_state::theme_state::ThemeState;
    use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
    use crate::presentation::windows::window_state::ui_components::UIComponents;
    use crate::tests::mocks::{
        CapturingFileOperationNotifier, MockDialogService, MockFactory, MockFileSystem,
        MockToolbar, MockTreeView, MockViewFactory,
    };
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::HWND;

    fn create_test_state() -> WindowState {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let dialog_service = Arc::new(MockDialogService::new());
        let view_factory = Arc::new(MockViewFactory);
        let archive_factory = Box::new(MockFactory {});
        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());

        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs.clone(),
            fs.clone(),
            cloud_fs.clone(),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            archive_factory.clone_box(),
            Vec::new(),
        );

        WindowState {
            ui: UIState {
                pane_manager: PaneManager::new(pane),
                tree_view_state: TreeViewState::default(),
                layout_state: LayoutState::default(),
                ui_components: UIComponents::default(),
                theme_state: ThemeState::new(Theme::new(&None)),
                search_state: SearchState::default(),
                processing_tasks_count: 0,
                progress_dialog: None,
                progress_dialog_job: None,
                progress_dialog_shown: false,
                current_op_label: None,
                pending_op_labels: Default::default(),
                pending_apply_view_props: Default::default(),
                last_focused_hwnd: None,
                toast_manager: None,
                roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
                panels: Vec::new(),
                dir_watchers: Vec::new(),
                tree_watch: Default::default(),
                undo: Default::default(),
                active_shell_menu: None,
            },
            services: WindowServices {
                job_manager: None,
                auth_services: Arc::new(crate::application::auth_services::AuthServices::new()),
                history_manager,
                registered_folder_manager: Arc::new(
                    crate::application::registered_folder_manager::RegisteredFolderManager::new(),
                ),
                config_repository: None,
                file_system: fs.clone(),
                shell_fs: fs,
                cloud_fs: cloud_fs.clone(),
                file_operation_notifier: notifier,
                list_directory_notifier: Arc::new(
                    crate::application::job_manager::NoopListDirectoryNotifier,
                ),
                tree_expansion_notifier: Arc::new(
                    crate::application::job_manager::NoopTreeExpansionNotifier,
                ),
                role_resolved_notifier: Arc::new(
                    crate::application::job_manager::NoopRoleResolvedNotifier,
                ),
                sort_done_notifier: Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
                preview_ready_notifier: Arc::new(
                    crate::application::job_manager::NoopPreviewReadyNotifier,
                ),
                preview_resolver: Arc::new(
                    crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
                ),
                role_resolver: Arc::new(crate::infrastructure::system_icon::DefaultRoleResolver),
                thumbnail_resolver: Arc::new(
                    crate::infrastructure::thumbnail::ThumbnailResolver::new(),
                ),
                archive_factory,
                archive_providers: Vec::new(),
                dialog_service,
                view_factory,
            },
        }
    }

    /// `load()` が固定の `AppConfig` を返すテスト用 ConfigStore（保存は破棄）。
    struct FixedConfigStore(crate::domain::config::AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.clone()
        }
        fn save(
            &self,
            _config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    #[test]
    fn resolve_saved_view_mode_skips_search_even_with_global_default_grid() {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let mut state = create_test_state();
        // グローバル既定を Grid にする（#535 レビュー: search:// にこれを適用してはならない）。
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                view_mode: Some("grid".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));

        // 通常フォルダーはグローバル既定 Grid を受ける。
        let folder = VirtualPath::from_physical(PathBuf::from("C:\\pics"));
        assert_eq!(
            PaneController::resolve_saved_view_mode(&state, &folder),
            Some(ViewMode::Grid)
        );
        // search:// は一時ビューのため既定 Grid を適用せず常に None（＝詳細・場所列/ゲートを乱さない）。
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        assert!(
            search.search_base().is_some(),
            "search:// を構築できていること"
        );
        assert_eq!(
            PaneController::resolve_saved_view_mode(&state, &search),
            None
        );
    }

    #[test]
    fn toggle_show_hidden_sets_transient_override_in_search() {
        // #835 P2: 検索結果（search://）でのトグルは config へ永続化せず、タブへ URL キー付きの
        // transient オーバーライドを載せる。直後の refresh で request_navigation がこれを使う。
        let mut state = create_test_state();
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        assert!(
            search.search_base().is_some(),
            "search:// を構築できていること"
        );
        let url = search.to_canonical_url();
        let pane = &mut state.ui.pane_manager.panes[0];
        let idx = pane.add_tab(search);
        pane.active_tab_index = idx;

        // 既定（config 未設定＝false）からトグル → override=(url, true) がセットされる。
        let next = PaneController::toggle_show_hidden(&mut state);
        assert!(next, "false からの反転で true");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .show_hidden_override,
            Some((url, true)),
            "検索結果のトグルは URL キー付き transient を載せる"
        );
    }

    #[test]
    fn toggle_show_hidden_clears_transient_override_on_normal_folder() {
        // 通常フォルダーのトグルは config へ永続化し、過去の検索由来 transient をクリアする。
        let mut state = create_test_state(); // アクティブは C:\（通常フォルダー）
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some(("search://stale?q=x".to_string(), true));

        let next = PaneController::toggle_show_hidden(&mut state);
        assert!(next, "false からの反転で true");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .show_hidden_override,
            None,
            "通常フォルダーのトグルは transient をクリアする"
        );
    }

    /// ツリーに選択済みノードがあり、リスト側には操作対象が無い状態を作る。
    /// リストは `create_test_state` の時点で未生成（`list_view` が `None`）なので、
    /// `has_target` はフォーカスの所在だけで決まる。
    fn with_selected_tree_node(state: &mut WindowState) -> Arc<Mutex<Vec<CommandContext>>> {
        let tv = MockTreeView::new(vec![FileItem::new(
            "test".to_string(),
            PathBuf::from("C:\\test"),
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::from_physical(PathBuf::from("C:\\test")));

        let toolbar = MockToolbar::new();
        let contexts = toolbar.contexts.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));
        contexts
    }

    /// ツリーへフォーカスが移っただけ（選択は動かない）でも、コマンド可否が
    /// 「対象はツリーのノード」へ追随すること（#677）。
    ///
    /// `has_target` は `last_focused_pane` でツリー/リストを切り替えるため、選択変化の通知
    /// （`ILVN_COMMAND_TARGET_CHANGED`）だけに頼ると、既に選択済みのノードへフォーカスを
    /// 移しただけのときに可否が古いまま残る（リストが空ならコピー等がグレーのまま、しかし
    /// メニュー経由では実行できてしまう）。
    #[test]
    fn tree_focus_gain_refreshes_command_states() {
        let mut state = create_test_state();
        let contexts = with_selected_tree_node(&mut state);

        // 前提: リストにフォーカスがある間は対象なし（リスト未生成）。
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        PaneController::update_command_states(&mut state);
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(false),
            "list focus with no list target means nothing to operate on"
        );

        // ツリーがフォーカスを得た通知だけを流す（選択は動かさない）。
        let result = unsafe {
            crate::presentation::windows::treeview_notify_handler::handle(
                &mut state,
                HWND(std::ptr::null_mut()),
                windows::Win32::Foundation::LPARAM(0),
                std::ptr::null(),
                crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
            )
        };
        assert!(
            result.is_some(),
            "the tree handler must consume ILVN_GOT_FOCUS"
        );

        assert_eq!(
            state.ui.layout_state.last_focused_pane,
            FocusedPane::TreeView
        );
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(true),
            "the target is now the selected tree node, so the buttons must come back"
        );
    }

    /// ツリーからリストへフォーカスが戻ったら、対象もリスト側の規則へ戻ること（#677）。
    ///
    /// リスト側のフォーカス獲得は `PanelHost::url_changed` → `update_status_bar` を経由するため
    /// 可否は自然に追随する。この経路が失われたら気付けるよう、振る舞いとして固定しておく。
    #[test]
    fn list_focus_gain_refreshes_command_states() {
        let mut state = create_test_state();
        let contexts = with_selected_tree_node(&mut state);

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        PaneController::update_command_states(&mut state);
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(true)
        );

        // リストがフォーカスを得た通知。ツリーの選択は残ったままでも、対象はリストへ移る。
        // リスト側のハンドラは `idFrom` からペイン番号を引くため、NMHDR を実際に渡す。
        let mut nmhdr = windows::Win32::UI::Controls::NMHDR {
            hwndFrom: HWND(std::ptr::null_mut()),
            idFrom: crate::presentation::constants::id::LIST_VIEW as usize,
            code: crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
        };
        let lparam = windows::Win32::Foundation::LPARAM(&mut nmhdr as *mut _ as isize);
        let result = unsafe {
            crate::presentation::windows::listview_notify_handler::handle(
                &mut state,
                HWND(std::ptr::null_mut()),
                lparam,
                &nmhdr,
                crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
            )
        };
        assert!(
            result.is_some(),
            "the list handler must consume ILVN_GOT_FOCUS"
        );

        assert_eq!(
            state.ui.layout_state.last_focused_pane,
            FocusedPane::ListView
        );
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(false),
            "the target follows the focus back to the (empty) list"
        );
    }

    #[test]
    fn test_go_up() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\",
            "C:\\test",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ]));
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let dialog_service = Arc::new(MockDialogService::new());
        let view_factory = Arc::new(MockViewFactory);
        let archive_factory = Box::new(MockFactory {});
        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());

        // Use the SAME fs for both Pane and WindowServices
        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs.clone(),
            fs.clone(),
            cloud_fs.clone(),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            archive_factory.clone_box(),
            Vec::new(),
        );

        let mut state = WindowState {
            ui: UIState {
                pane_manager: PaneManager::new(pane),
                tree_view_state: TreeViewState::default(),
                layout_state: LayoutState::default(),
                ui_components: UIComponents::default(),
                theme_state: ThemeState::new(Theme::new(&None)),
                search_state: SearchState::default(),
                processing_tasks_count: 0,
                progress_dialog: None,
                progress_dialog_job: None,
                progress_dialog_shown: false,
                current_op_label: None,
                pending_op_labels: Default::default(),
                pending_apply_view_props: Default::default(),
                last_focused_hwnd: None,
                toast_manager: None,
                roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
                panels: Vec::new(),
                dir_watchers: Vec::new(),
                tree_watch: Default::default(),
                undo: Default::default(),
                active_shell_menu: None,
            },
            services: WindowServices {
                job_manager: None,
                auth_services: Arc::new(crate::application::auth_services::AuthServices::new()),
                history_manager,
                registered_folder_manager: Arc::new(
                    crate::application::registered_folder_manager::RegisteredFolderManager::new(),
                ),
                config_repository: None,
                file_system: fs.clone(),
                shell_fs: fs,
                cloud_fs: cloud_fs.clone(),
                file_operation_notifier: notifier,
                list_directory_notifier: Arc::new(
                    crate::application::job_manager::NoopListDirectoryNotifier,
                ),
                tree_expansion_notifier: Arc::new(
                    crate::application::job_manager::NoopTreeExpansionNotifier,
                ),
                role_resolved_notifier: Arc::new(
                    crate::application::job_manager::NoopRoleResolvedNotifier,
                ),
                sort_done_notifier: Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
                preview_ready_notifier: Arc::new(
                    crate::application::job_manager::NoopPreviewReadyNotifier,
                ),
                preview_resolver: Arc::new(
                    crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
                ),
                role_resolver: Arc::new(crate::infrastructure::system_icon::DefaultRoleResolver),
                thumbnail_resolver: Arc::new(
                    crate::infrastructure::thumbnail::ThumbnailResolver::new(),
                ),
                archive_factory,
                archive_providers: Vec::new(),
                dialog_service,
                view_factory,
            },
        };

        let path = VirtualPath::from_physical(PathBuf::from("C:\\test"));
        PaneController::set_path(&mut state, 0, path).expect("set_path should succeed");

        let result = PaneController::go_up(&mut state, 0);
        assert!(result.is_ok(), "go_up should return Ok");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .get_current_path()
                .address_bar_path(),
            "C:\\"
        );

        // One more go_up leads to the Drives section (drives://, #656)
        let result = PaneController::go_up(&mut state, 0);
        assert!(result.is_ok(), "Second go_up should return Ok");
        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &VirtualPath::Physical(PathBuf::from("drives://"))
        );
    }

    #[test]
    fn test_set_dual_mode_enables_second_pane() {
        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());

        PaneController::set_dual_mode(&mut state, true, dummy_hwnd);

        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert!(
            state.ui.pane_manager.panes[1]
                .active_tab()
                .list_view
                .is_some()
        );
        assert!(state.ui.pane_manager.panes[1].tab_control.is_some());
    }

    #[test]
    fn test_set_dual_mode_disables_second_pane() {
        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());

        PaneController::set_dual_mode(&mut state, true, dummy_hwnd);
        assert_eq!(state.ui.pane_manager.panes.len(), 2);

        PaneController::set_dual_mode(&mut state, false, dummy_hwnd);
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
    }

    // ---- rename_follow_target (#546) ----
    use crate::domain::watcher::FsEvent;

    fn renamed(old: &str, new: &str) -> FsEvent {
        FsEvent::Renamed {
            old_name: old.to_string(),
            new_name: new.to_string(),
        }
    }

    #[test]
    fn rename_follow_target_follows_focused_rename() {
        let events = vec![FsEvent::Added("x.txt".into()), renamed("a.txt", "b.txt")];
        assert_eq!(
            rename_follow_target(Some("a.txt"), &events),
            Some("b.txt".to_string())
        );
    }

    #[test]
    fn rename_follow_target_ignores_unrelated_rename() {
        let events = vec![renamed("other.txt", "renamed.txt")];
        // フォーカス中アイテムが対象でなければ None（index 復元動作を温存）。
        assert_eq!(rename_follow_target(Some("a.txt"), &events), None);
    }

    #[test]
    fn rename_follow_target_follows_chain() {
        // デバウンス窓内で連鎖した場合は最終新名まで辿る。
        let events = vec![renamed("a.txt", "b.txt"), renamed("b.txt", "c.txt")];
        assert_eq!(
            rename_follow_target(Some("a.txt"), &events),
            Some("c.txt".to_string())
        );
    }

    #[test]
    fn rename_follow_target_none_without_rename() {
        let events = vec![
            FsEvent::Added("x.txt".into()),
            FsEvent::Removed("y.txt".into()),
        ];
        assert_eq!(rename_follow_target(Some("a.txt"), &events), None);
        // focused 自体が無い場合も None。
        assert_eq!(
            rename_follow_target(None, &[renamed("a.txt", "b.txt")]),
            None
        );
    }

    #[test]
    fn nearest_existing_ancestor_skips_self_and_missing_parents() {
        // C:\a\b\c が表示中で a だけが残っている（b, c は削除済み）→ C:\a へ遡る。
        let existing: std::collections::HashSet<PathBuf> =
            [PathBuf::from("C:\\a"), PathBuf::from("C:\\")]
                .into_iter()
                .collect();
        let path = PathBuf::from("C:\\a\\b\\c");
        assert_eq!(
            nearest_existing_ancestor(&path, |p| existing.contains(p)),
            Some(PathBuf::from("C:\\a"))
        );
    }

    #[test]
    fn nearest_existing_ancestor_returns_immediate_parent_when_present() {
        let path = PathBuf::from("C:\\foo\\bar");
        // 親 C:\foo が健在ならそれを返す（自身 bar は除外）。
        assert_eq!(
            nearest_existing_ancestor(&path, |p| p == std::path::Path::new("C:\\foo")),
            Some(PathBuf::from("C:\\foo"))
        );
    }

    #[test]
    fn nearest_existing_ancestor_none_when_all_gone() {
        let path = PathBuf::from("C:\\foo\\bar");
        assert_eq!(nearest_existing_ancestor(&path, |_| false), None);
    }

    // ---- ストリーミング列挙の split-brain ガード (#557 / #704) ----
    //
    // presentation 層のガードは job_id 照合に集約されている:
    //   - `handle_list_dir_partial` / `handle_list_dir_complete` は
    //     `in_flight_listing == Some(job_id)` のタブにのみバッチ/結果を適用し、
    //     一致しない（＝旧ジョブの遅延到着）通知は破棄する。
    //   - `request_navigation` は新ナビゲーション開始時に旧ジョブを cancel し、
    //     `in_flight_listing` を差し替え・`streaming_listing` をリセットする。
    // navigator 層のテスト（navigator.rs）はワーカー側の早期確定/キャンセルを、
    // ここでは UI スレッド側の job_id ガードを検証する。

    use crate::application::job_manager::{JobId, JobManager, ListDirCompletion, ListDirPartial};
    use crate::application::navigator::{NavCommit, NavKind, PreparedListing};
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::tests::mocks::MockListView;

    fn mk_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{}", name)),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// active タブに観測可能な `MockListView` を差し込み、モデル項目を覗く Arc を返す。
    fn attach_mock_list_view(state: &mut WindowState) -> Arc<std::sync::Mutex<Vec<FileItem>>> {
        let mock = MockListView::new();
        let model_items = mock.model_items.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        model_items
    }

    fn nav_commit(path: &str, fs: Arc<dyn crate::domain::FileSystem>, kind: NavKind) -> NavCommit {
        NavCommit {
            path: VirtualPath::from_physical(PathBuf::from(path)),
            fs,
            kind,
            target_name: None,
        }
    }

    /// job_id が一致する初回バッチは navigator を早期確定し（`begin_navigation`）、
    /// `streaming_listing` を立ててモデルを差し替える。照合の識別能（＝正常経路）を示す。
    #[test]
    fn handle_list_dir_partial_first_batch_early_commits() {
        let mut state = create_test_state();
        let model_items = attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        PaneController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt"), mk_item("b.txt")],
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // 初回バッチ到着で navigator が遷移先へ早期確定している (#557)。
        assert_eq!(
            tab.navigator.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\target")
        );
        // streaming 追跡が当該 job で立つ。
        assert_eq!(tab.streaming_listing, Some(job));
        // モデルがバッチ内容へ差し替わっている。
        let names: Vec<_> = model_items
            .lock()
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(names, vec!["a.txt".to_string(), "b.txt".to_string()]);
    }

    /// 旧 job のバッチが新ナビゲーション開始後に遅延到着しても破棄され、navigator も
    /// モデルも汚染されないこと（split-brain 回帰の中核）。
    #[test]
    fn handle_list_dir_partial_discards_stale_job() {
        let mut state = create_test_state();
        let model_items = attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();

        // 現在は新ジョブ job_new を待っている状態（旧ジョブ job_old は差し替え済み）。
        let job_old = JobId::from_raw(1);
        let job_new = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job_new);

        let path_before = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        // 旧ジョブ job_old のバッチが遅れて到着する。
        PaneController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job_old,
                pane_index: 0,
                items: vec![mk_item("stale.txt")],
                nav: Some(nav_commit("C:\\stale", fs, NavKind::Push)),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // navigator は旧パスへ早期確定していない（現在パス不変）。
        assert_eq!(tab.navigator.get_current_path(), &path_before);
        // streaming 追跡は立たない（旧ジョブは破棄された）。
        assert_eq!(tab.streaming_listing, None);
        // in_flight は新ジョブのまま。
        assert_eq!(tab.in_flight_listing, Some(job_new));
        // モデルへ stale 項目が入っていない。
        assert!(model_items.lock().unwrap().is_empty());
    }

    /// 旧 job の完了通知が遅延到着しても破棄され、navigator が旧結果へコミットされないこと。
    #[test]
    fn handle_list_dir_complete_discards_stale_job() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job_old = JobId::from_raw(1);
        let job_new = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job_new);

        let path_before = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        // 旧ジョブ job_old の完了結果（遷移先 C:\stale）が遅れて到着する。
        let stale_path = VirtualPath::from_physical(PathBuf::from("C:\\stale"));
        PaneController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job_old,
                pane_index: 0,
                path: stale_path.clone(),
                result: Ok(PreparedListing {
                    path: stale_path,
                    fs,
                    items: vec![mk_item("stale.txt")],
                    kind: NavKind::Push,
                    target_name: None,
                }),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // 旧結果は破棄され、navigator は現在パスのまま・in_flight も新ジョブのまま。
        assert_eq!(tab.navigator.get_current_path(), &path_before);
        assert_eq!(tab.in_flight_listing, Some(job_new));
    }

    /// 新ナビゲーション開始（`request_navigation`）は、進行中だった旧ジョブを**実際に
    /// キャンセルする**こと。実在するブロッキング列挙ジョブを登録し、`request_navigation`
    /// 後にその完了通知が `OperationCancelled` で届くことを観測する（#704 レビュー指摘対応:
    /// 未登録 job_id への no-op cancel ではキャンセル削除に気付けないため）。併せて
    /// `in_flight_listing` の差し替えと `streaming_listing` のリセットも確認する。
    #[test]
    fn request_navigation_cancels_old_inflight_job() {
        use crate::application::job_manager::ListDirectoryNotifier;
        use crate::application::navigator::NavigationRequest;
        use crate::domain::FileSystem;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        // 列挙に入ったことを通知してから、キャンセルトークンが立つまで実行中を維持する FS。
        // request_navigation が旧ジョブへ request_cancel するまでトークンを登録済みに保つ。
        struct BlockingUntilCancelFs {
            entered: Mutex<Option<mpsc::Sender<()>>>,
        }
        impl FileSystem for BlockingUntilCancelFs {
            fn list_directory(
                &self,
                _path: &std::path::Path,
                _sink: &mut dyn crate::domain::file_system::ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                if let Some(tx) = self.entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                // キャンセルされるまで実行中を維持する（＝トークンが登録済みのまま残る）。
                loop {
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            fn exists(&self, _: &std::path::Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        // 列挙完了通知を記録するテストダブル（job_id と OperationCancelled 判定を送る）。
        struct CapturingListNotifier {
            tx: Mutex<mpsc::Sender<(JobId, bool)>>,
        }
        impl ListDirectoryNotifier for CapturingListNotifier {
            fn notify_list_complete(&self, completion: ListDirCompletion) {
                let cancelled = matches!(completion.result, Err(AppError::OperationCancelled));
                let _ = self.tx.lock().unwrap().send((completion.job_id, cancelled));
            }
        }

        let mut state = create_test_state();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let list_notifier = Arc::new(CapturingListNotifier {
            tx: Mutex::new(done_tx),
        });
        let jm = JobManager::new_with_ui_delegate(
            notifier,
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            list_notifier,
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
        );
        state.services.job_manager = Some(jm);

        // 旧ジョブをブロッキング FS で投入し、実行中（トークン登録済み）にする。
        let blocking_fs: Arc<dyn FileSystem> = Arc::new(BlockingUntilCancelFs {
            entered: Mutex::new(Some(entered_tx)),
        });
        let old_req = NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from("C:\\big")),
            fs: blocking_fs,
            kind: NavKind::Replace,
            target_name: None,
            show_hidden: false,
        };
        let old_id = state
            .services
            .job_manager
            .as_ref()
            .unwrap()
            .request_list_directory(old_req, 0)
            .expect("old list job should be submitted");
        // ワーカーが列挙に入り、キャンセルトークンをポーリングし始めるまで待つ。
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("old job should enter list_directory");

        // アクティブタブが旧ジョブを待っている状態にする。
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(old_id);
            tab.streaming_listing = Some(old_id);
        }

        // 新ナビゲーション開始。ここで旧ジョブが request_cancel される。
        let new_req = NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs: state.services.file_system.clone(),
            kind: NavKind::Replace,
            target_name: None,
            show_hidden: false,
        };
        PaneController::request_navigation(&mut state, 0, new_req);

        // 旧ジョブの完了通知が OperationCancelled で届くことを観測する（キャンセルの実観測）。
        let mut saw_old_cancelled = false;
        while let Ok((jid, cancelled)) = done_rx.recv_timeout(Duration::from_secs(5)) {
            if jid == old_id {
                saw_old_cancelled = cancelled;
                break;
            }
        }
        assert!(
            saw_old_cancelled,
            "新ナビゲーション開始で旧ジョブが OperationCancelled になるべき"
        );

        // 併せて in_flight の差し替えと streaming リセットも確認する。
        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(tab.in_flight_listing.is_some());
        assert_ne!(tab.in_flight_listing, Some(old_id));
        assert_eq!(tab.streaming_listing, None);
    }
}
