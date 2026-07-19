use super::WindowState;
use super::tree_controller::TreeController;
use super::{DirectoryListingController, NavigationController, RolesController};

pub struct ViewSettingsController;

impl ViewSettingsController {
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
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        // #535: 確定モードをこのフォルダーへ即保存する（#478 の ViewProperties 経路）。次回このフォルダー
        // を開くと seed_roles_updater_for_pane が resolve_saved_view_mode で復元する。search:// は保存しない。
        DirectoryListingController::persist_view_mode_for_pane(state, pane_index, new_mode);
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
                .unwrap_or_else(|| {
                    DirectoryListingController::resolve_saved_show_hidden(state, &path)
                })
        } else {
            DirectoryListingController::resolve_saved_show_hidden(state, &path)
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
            NavigationController::navigate_refresh(state, pane_index, None);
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
        DirectoryListingController::persist_show_hidden_for_pane(state, pane_index, next);
        NavigationController::navigate_refresh(state, pane_index, None);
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
        DirectoryListingController::persist_visible_columns_for_pane(
            state,
            pane_index,
            &normalized,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;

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
        let next = ViewSettingsController::toggle_show_hidden(&mut state);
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

        let next = ViewSettingsController::toggle_show_hidden(&mut state);
        assert!(next, "false からの反転で true");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .show_hidden_override,
            None,
            "通常フォルダーのトグルは transient をクリアする"
        );
    }
}
