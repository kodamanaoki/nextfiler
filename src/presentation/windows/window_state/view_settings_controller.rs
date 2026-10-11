use super::WindowState;
use super::tree_controller::TreeController;
use super::{DirectoryListingController, NavigationController, RolesController};
use crate::application::item_model::{SortRole, SortSpec};
use windows::Win32::Foundation::HWND;

pub struct ViewSettingsController;

/// この件数以上の一覧はソートを背景ジョブ化する（#540 Phase 2b 経路B）。これ未満は同期ソート
/// （Phase 1 の高速キーで体感ゼロ）。100万件規模で UI をブロックしないための閾値。
const ASYNC_SORT_THRESHOLD: i32 = 50_000;

/// `role` の次（`forward`）/ 前の基準（#1480）。巡回順は `SortRole` の宣言順
/// （名前→サイズ→更新日時→作成日時→種類）で、端では反対側へ回る。
///
/// 表ではなく網羅 `match` で書くのは、`SortRole` に基準を足したときに巡回への載せ忘れを
/// コンパイルエラーにするため（表だと載せ忘れた基準から先へ進めなくなるだけで気付けない）。
fn cycled_sort_role(role: SortRole, forward: bool) -> SortRole {
    use SortRole::*;
    let (prev, next) = match role {
        Name => (Type, Size),
        Size => (Name, ModifiedTime),
        ModifiedTime => (Size, CreatedTime),
        CreatedTime => (ModifiedTime, Type),
        Type => (CreatedTime, Name),
        // メタデータ（#1385）は巡回に載せない（#2571 で判断）。巡回は値がすでに手元にある基本の
        // 基準を素早く行き来するためのもので、メタデータの基準へ入ると全件走査（項目ごとに
        // Property Store を開く。NAS やクラウドでは重い）が始まる。通り過ぎるだけなら、走査は
        // 巡回を抜けた時点で取り消されて無駄になり、値が揃うまでの並びも値なし扱いのまま
        // 6 段続く。メタデータから巡回すると基本ロールの端へ戻る。
        Metadata(_) => (Type, Name),
    };
    if forward { next } else { prev }
}

impl ViewSettingsController {
    /// 自然順ソート（#1357）の設定を、開いている全ペイン・全タブの一覧とツリーへ反映する。
    /// 実際に切り替わったら `true`、この窓が既に `want` を反映済みなら何もせず `false`。
    ///
    /// 旗（`name_sort`）はプロセス共通だが、設定 OK は全窓へ配られる。差分は旗でなく窓ごとの
    /// 反映済みの値（`applied_view`）と取る——旗と比べると 1 窓目が旗を立て替えた後の 2 窓目
    /// 以降が自分のタブへ反映しない（#2384）。旗は無条件に立てる。
    ///
    /// 名前の照合キーを全件作り直すため、**値が変わったときだけ**走る。一覧とツリーの両方へ
    /// 効かせないと、同じフォルダーが左ペインと一覧で違う順に並んで見える。
    ///
    /// 併せて各タブの `sort_generation` を進める。進行中の背景ソート（#540 経路B）は切替**前**の
    /// キーのスナップショットから order を算出しており、世代を据え置くと完了通知が世代一致と
    /// 見なされて旧比較規則の order が新しいキーのモデルへ被さる。`in_flight_sort` は残す——
    /// 世代不一致を検出した `handle_sort_done` が、利用者の要求したロールを新しいキーで同期に
    /// 掛け直してくれる（要求そのものを捨てない）。
    pub fn apply_natural_sort(state: &mut WindowState, want: bool) -> bool {
        use crate::application::name_sort;
        name_sort::set_natural_sort_enabled(want);
        if want == state.ui.applied_view.natural_sort {
            return false;
        }
        state.ui.applied_view.natural_sort = want;
        for pane in state.ui.pane_manager.panes.iter_mut() {
            for tab in &mut pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.set_natural_sort(want);
                }
                tab.bump_sort_generation();
            }
        }
        if let Some(tree) = &state.ui.tree_view_state.view {
            tree.set_natural_sort(want);
        }
        // 表示順が変わったので、解決層の並びも新しい表示順で取り直す（#540 と同じ作法）。
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            RolesController::seed_roles_updater_for_pane(state, pane_index);
        }
        true
    }

    /// 常時オートフィット（#1829）の設定を、開いている全ペイン・全タブの一覧へ反映する。
    /// 実際に切り替わったら `true`、この窓が既に `want` を反映済みなら何もせず `false`。
    ///
    /// 旗（`item_list_view`）はプロセス共通だが、設定 OK は全窓へ配られる。差分は旗でなく窓ごとの
    /// 反映済みの値（`applied_view`）と取る——旗と比べると 2 窓目以降が反映しない（#2384）。
    /// 旗は無条件に立てる。
    ///
    /// **off へ倒すときは保存済みの列幅（#834）を引き直す。** on の間の幅は内容から決まっていて
    /// config には無いので、フラグを落とすだけだと「合わせた幅のまま固まって、次のナビゲーション
    /// まで戻らない」形になる。引き直す値はそのタブが今いるフォルダーの解決値
    /// （フォルダー個別 → グローバル既定 → ハードコード既定）で、`seed_roles_updater_for_pane` が
    /// ナビゲーションのたびに当てているものと同じ。
    ///
    /// on へ倒すときは各ビューへ合わせ直しを要求する（`request_auto_fit`）。
    pub fn apply_auto_fit_columns(state: &mut WindowState, want: bool) -> bool {
        use crate::presentation::itemviews::item_list_view;
        item_list_view::set_auto_fit_columns_enabled(want);
        if want == state.ui.applied_view.auto_fit_columns {
            return false;
        }
        state.ui.applied_view.auto_fit_columns = want;
        if want {
            for pane in state.ui.pane_manager.panes.iter() {
                for tab in &pane.tabs {
                    if let Some(lv) = &tab.list_view {
                        lv.request_auto_fit();
                    }
                }
            }
            return true;
        }
        // 保存済みの幅を引き直す。**設定ファイルは 1 回だけ読む**——`resolve_saved_column_widths`
        // は 1 タブごとに `repo.load()`（TOML の読み込み＋パース＋migration）を撃つので、タブが
        // 増えるほど OK を押した瞬間のディスク読みが積み上がる。解決規則（フォルダー個別 →
        // グローバル既定の列単位オーバーレイ／検索結果は保存対象外）は `AppConfig` 側に持たせて
        // あるので、ここは同じ関数を同じ config へ引くだけで済む。
        let Some(config) = state.services.config_repository.as_ref().map(|r| r.load()) else {
            return true;
        };
        let empty = std::collections::BTreeMap::new();
        for pane in state.ui.pane_manager.panes.iter() {
            for tab in &pane.tabs {
                let Some(lv) = &tab.list_view else { continue };
                let path = tab.navigator.get_current_path();
                // 検索結果（`search://`）は一時ビューで保存対象外＝ハードコード既定へ戻す
                // （`resolve_saved_column_widths` と同じ規約）。
                let widths = if path.search_base().is_some() {
                    None
                } else {
                    config.resolved_column_widths(&path.to_canonical_url())
                };
                lv.apply_saved_column_widths(widths.as_ref().unwrap_or(&empty));
            }
        }
        true
    }

    /// 列の自動非表示（#1422）の有効/無効を反映し、この窓の全ペイン全タブの一覧へ列構成の
    /// 判定し直し（`refresh_column_layout`）を要求する。旗が切り替わったら `true`。
    ///
    /// 一覧はタブごとに別のビューを持つので、背面のタブにも届ける（切り替えた瞬間に古い列構成の
    /// まま残らないように）。
    ///
    /// **旗が同値でも一覧への要求は止めない。** 設定の変更は全窓へ `SettingsChanged` で配られ
    /// （#798）、窓ごとにここを通るが、旗はプロセスに 1 つなので 2 窓目以降は必ず「同値」になる。
    /// 差分で早期 return すると、最初に処理した窓の一覧しか切り替わらない。判定し直しは見える列が
    /// 変わらなければ何もしないので、同値で呼んでも無駄はほぼ無い。
    pub fn apply_auto_hide_columns(state: &mut WindowState, want: bool) -> bool {
        use crate::presentation::itemviews::item_list_view;
        let changed = want != item_list_view::auto_hide_columns_enabled();
        item_list_view::set_auto_hide_columns_enabled(want);
        for pane in state.ui.pane_manager.panes.iter() {
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.refresh_column_layout();
                }
            }
        }
        changed
    }

    /// アクティブペインのコンテンツビューを List ⇄ Grid で切り替える（#535）。切替後がグリッドなら
    /// サムネイル生成ゲートを ON、詳細に戻すと OFF にし、現在の可視範囲で再投入する（グリッドでは
    /// 可視サムネイルの生成が始まり、詳細では以後の新規サムネイル投入が止まる）。確定した表示モードは
    /// このフォルダーの `ViewProperties.view_mode`（#478 経路）へ即保存し、次回このフォルダーを開いた
    /// ときに復元される（フォルダー単位・#478 の save/apply へ相乗り）。切替後がグリッドなら `true`。
    /// Tree（左ペイン）や list_view 不在時は何もせず `false`。
    pub fn toggle_content_view_mode(state: &mut WindowState) -> bool {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let pane_index = state.ui.pane_manager.active_pane_index();
        // pane/lv の不変借用はこのブロックに閉じ、view_id と新モードだけ持ち出してから
        // roles_updater を可変借用する。
        let (view_id, new_mode, column_roles) = {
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
            (
                view_id,
                new_mode,
                super::roles_controller::column_roles_wanted(new_mode, &lv.visible_columns()),
            )
        };
        let is_grid = new_mode == ViewMode::Grid;
        state
            .ui
            .roles_updater
            .set_thumbnails_enabled(view_id, is_grid);
        // #1105 / #1373: グリッドには列が無いので可視列の解決も止める。詳細へ戻すと、可視集合に
        // 非同期解決列が残っていれば再び投入される（可視集合はモード切替で失われない）。
        state
            .ui
            .roles_updater
            .set_column_roles(view_id, column_roles);
        // 現在の可視範囲で再投入（grid: サムネイル投入開始 / list: 以後の新規投入停止）。
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        // #535: 確定モードをこのフォルダーへ即保存する（#478 の ViewProperties 経路）。次回このフォルダー
        // を開くと seed_roles_updater_for_pane が resolve_saved_view_mode で復元する。search:// は保存しない。
        DirectoryListingController::persist_view_mode_for_pane(state, pane_index, new_mode);
        is_grid
    }

    /// アクティブペインのカレントフォルダーで「隠しファイル表示」が現在 ON か（#835）。
    ///
    /// 検索結果（`search://`）はフォルダー単位で永続化できないためタブの transient オーバーライド
    /// （URL 一致時のみ有効）を優先し、それ以外は config 解決（フォルダー個別 → グローバル既定 →
    /// false）を返す。[`toggle_show_hidden`](Self::toggle_show_hidden) の反転元とメニューの
    /// チェック表示（#1266）はここを共有する。ペイン不在（テスト）では `false`。
    ///
    /// 判定は一覧の列挙と同じ [`VisibilitySource::resolve`] に任せる（#2265）。別に持つと、
    /// 片方だけ直したときにメニューのチェックと実際の一覧が食い違う（#835 と同型）。
    ///
    /// [`VisibilitySource::resolve`]: crate::application::visibility_filter::VisibilitySource::resolve
    pub fn current_show_hidden(state: &WindowState) -> bool {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let path = pane.active_tab().navigator.get_current_path();
        DirectoryListingController::tab_visibility_source(state, pane_index)
            .resolve(path)
            .show_hidden
    }

    /// アクティブペインのコンテンツビューが現在使っているアイコンサイズ段（#883）。
    ///
    /// 表示メニューのチェック表示（#1266 の `Command::checked` 経路）が「今どの段か」を引くための
    /// 単一の入口。Grid 以外のモードでも段は保持されているのでそのまま返す（詳細表示中でも
    /// 「次にグリッドにしたときのサイズ」にチェックが付く）。ペイン / ビュー不在では既定＝中。
    pub fn current_icon_size(
        state: &WindowState,
    ) -> crate::presentation::itemviews::item_list_view::IconSize {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|p| p.active_tab().list_view.as_ref())
            .and_then(|lv| lv.icon_size())
            .unwrap_or_default()
    }

    /// `pane_index` のコンテンツビューを、指定の表示段（表示モード＋アイコンサイズ）へ揃える
    /// （#883）。メニューの「中/大/特大アイコン」と Ctrl+ホイールの両方がここへ合流する。
    ///
    /// メニュー経路は「グリッドにしてこのサイズ」なので `mode = Grid` を渡し、Ctrl+ホイール経路は
    /// ビュー側が既に段を適用済みなので確定した `(mode, size)` をそのまま渡す（`already_applied`
    /// ＝ `true`）。どちらの経路でも、
    ///
    /// 1. ビューの幾何とサムネイル LRU（サイズが変われば破棄）
    /// 2. サムネイル／同期状態の解決ゲート
    /// 3. 新しい要求サイズでのロール再投入
    /// 4. `ViewProperties`（#478 経路）への表示モードとアイコンサイズの保存
    ///
    /// を必ず全部通す。ここが分かれると「メニューでは復元されるがホイールでは復元されない」
    /// のような入口ごとの穴になる。Tree（左ペイン）や `list_view` 不在時は何もせず `false`。
    ///
    /// ペインは呼び出し側が渡す。ホイール経路は**通知元のペイン**を対象にする必要があり、
    /// ここでアクティブペインを決め打ちすると、通知元がアクティブでない瞬間に「ビューは既に
    /// 新しい段なのに、保存と再投入は別のペインへ行く」半端な状態になる。
    pub fn set_display_ladder(
        state: &mut WindowState,
        pane_index: usize,
        mode: crate::presentation::itemviews::item_list_view::ViewMode,
        size: crate::presentation::itemviews::item_list_view::IconSize,
        already_applied: bool,
    ) -> bool {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let (view_id, column_roles) = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return false;
            };
            let view_id = pane.active_tab().view_id;
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return false;
            };
            // Tree（左ペイン）やビュー未初期化は対象外。
            if !matches!(lv.view_mode(), Some(ViewMode::List) | Some(ViewMode::Grid)) {
                return false;
            }
            if !already_applied {
                lv.set_view_mode(mode);
                // 破棄されたサムネイルの安定 ID は、下の `seed_role_items_for_pane` が `set_items`
                // で解決状態ごと作り直すため個別に戻す必要がない。
                let _ = lv.set_icon_size(size);
            }
            (
                view_id,
                super::roles_controller::column_roles_wanted(mode, &lv.visible_columns()),
            )
        };
        state
            .ui
            .roles_updater
            .set_thumbnails_enabled(view_id, mode == ViewMode::Grid);
        // #1105 / #1373: グリッドには列が無いので可視列の解決も止める（#535 の切替と同じ扱い）。
        state
            .ui
            .roles_updater
            .set_column_roles(view_id, column_roles);
        // 新しい要求サイズを載せて全件登録し直す。`update_viewport` だけでは、解決済みの行が
        // 「解決済み」のまま再投入されず、旧サイズのままになる。
        RolesController::seed_role_items_for_pane(state, pane_index);
        DirectoryListingController::persist_view_mode_for_pane(state, pane_index, mode);
        DirectoryListingController::persist_icon_size_for_pane(state, pane_index, size);
        true
    }

    /// アクティブペインのアイコンサイズ段を指定の段にし、グリッド表示へ切り替える（#883）。
    /// 表示メニューの「中/大/特大アイコン」から呼ぶ。詳細表示中でもグリッドへ切り替わる
    /// （サイズを選ぶ＝アイコン表示にする、という Explorer と同じ意味）。
    pub fn set_icon_size(
        state: &mut WindowState,
        size: crate::presentation::itemviews::item_list_view::IconSize,
    ) -> bool {
        Self::set_display_ladder(
            state,
            state.ui.pane_manager.active_pane_index(),
            crate::presentation::itemviews::item_list_view::ViewMode::Grid,
            size,
            false,
        )
    }

    /// アクティブペインのコンテンツビューが現在使っているグループ表示の基準（#880）。
    ///
    /// 表示メニューのチェック表示（#1266 の `Command::checked` 経路）が「今どの基準か」を引く
    /// 単一の入口。config ではなく**ビューの実状態**から取る（トグル直後にチェックが付かない、
    /// を防ぐ）。ペイン / ビュー不在ではグループ化なし。
    pub fn current_group_role(state: &WindowState) -> Option<SortRole> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|p| p.active_tab().list_view.as_ref())
            .and_then(|lv| lv.group_role())
    }

    /// アクティブペインの利用者から見た現在のソート（#1480）。メニュー / パレットのチェックと
    /// ソートコマンドの「今の値」はここを読む。ビュー未初期化なら `None`。
    pub fn current_sort(state: &WindowState) -> Option<SortSpec> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|p| p.active_tab().list_view.as_ref())
            .map(|lv| lv.current_sort())
    }

    /// アクティブペインの主キーの基準を `role` にする（#1480）。主キーの昇順/降順は保つ。
    /// 基準を替えるので副キーは消える（#1462。既に主キーが `role` なら副キーも残る）。
    pub fn set_sort_role(state: &mut WindowState, role: SortRole) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        Self::request_sort(state, pane_index, spec.with_primary_role(role));
    }

    /// アクティブペインの主キーの昇順/降順を設定する（#1480）。基準と副キーは保つ。
    pub fn set_sort_descending(state: &mut WindowState, descending: bool) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        Self::request_sort(state, pane_index, spec.with_primary_descending(descending));
    }

    /// アクティブペインの主キーの基準を次（`forward`）/ 前へ巡回する（#1480）。昇順/降順は保つ。
    /// 主キーの基準を替えるので副キーは消える（#1462）。
    pub fn cycle_sort_role(state: &mut WindowState, forward: bool) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        let next = cycled_sort_role(spec.primary().0, forward);
        Self::request_sort(state, pane_index, spec.with_primary_role(next));
    }

    /// アクティブペインの副キーに `role` を足す / 向きを巡回する / 外す（#1462、
    /// [`SortSpec::toggled_secondary`] の規則）。
    pub fn toggle_secondary_sort(state: &mut WindowState, role: SortRole) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        Self::request_sort(state, pane_index, spec.toggled_secondary(role));
    }

    /// アクティブペインの副キーを全て消す（#1462）。主キーはそのまま。
    pub fn clear_secondary_sort(state: &mut WindowState) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        Self::request_sort(state, pane_index, spec.cleared_secondary());
    }

    /// 利用者が要求したソートを適用する唯一の入口（列ヘッダークリック #540 / ソートコマンド #1480）。
    ///
    /// 小さい一覧は同期で即適用し、大きい一覧（[`ASYNC_SORT_THRESHOLD`] 件以上）は `SortJob`
    /// （Concurrent レーン）へ投入して完了通知（`handle_sort_done`）で適用する（その間 UI は応答を
    /// 保つ）。どちらの経路でも、要求をビューのトグル基準へ記録する——ヘッダーは押した時点で
    /// 自分で記録済みだが、コマンド経路はここで記録しないと次のヘッダークリックが古い値で
    /// 昇降を決める。フラットモデル以外（ツリー）では `set_sort` が何もしない。
    pub fn request_sort(state: &mut WindowState, pane_index: usize, spec: SortSpec) {
        Self::dispatch_sort(state, pane_index, spec);
        // メタデータで並べるなら、未走査のファイルを背景で全件読む（#1385）。同期ソートでも背景ソートでも、
        // 要求済みのソートを見て判断する（飛行中の走査があれば重複して投入しない）。
        let tab_index = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index());
        if let Some(tab_index) = tab_index {
            super::MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        }
    }

    /// [`request_sort`](Self::request_sort) の本体（同期ソート／背景ソートの振り分け）。
    fn dispatch_sort(state: &mut WindowState, pane_index: usize, spec: SortSpec) {
        let count = {
            let Some(lv) = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .and_then(|p| p.active_tab().list_view.as_ref())
            else {
                return;
            };
            lv.note_requested_sort(spec);
            lv.get_item_count()
        };

        // 小さい一覧は同期ソートで即適用する（背景ジョブのオーバーヘッド・適用遅延を避ける）。
        if count < ASYNC_SORT_THRESHOLD {
            RolesController::apply_sort_sync(state, pane_index, spec);
            return;
        }

        // 大きい一覧は背景ソート。スナップショット（キーは Arc 共有で O(1)）と view_id/世代を取る。
        let prepared = {
            let tab = state.ui.pane_manager.panes[pane_index].active_tab();
            tab.list_view
                .as_ref()
                .and_then(|lv| lv.sort_snapshot())
                .map(|snap| (snap, tab.view_id, tab.sort_generation))
        };
        let (Some((snapshot, view_id, generation)), Some(jm)) =
            (prepared, state.services.job_manager.as_ref())
        else {
            // スナップショットを取れない（非フラット）／JobManager 不在なら同期へフォールバック。
            RolesController::apply_sort_sync(state, pane_index, spec);
            return;
        };
        // 進行中の旧ソートがあればキャンセルしてから新ジョブを投入する（再要求の上書き）。
        if let Some(old) = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .in_flight_sort
        {
            jm.request_cancel(old);
        }
        let job_id = jm.request_sort(view_id, generation, snapshot, spec);
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .in_flight_sort = Some(job_id);
    }

    /// アクティブペインのグループ表示の基準を設定する（#880）。`None` で解除。
    ///
    /// ビューへ即適用し、同じ値をこのフォルダーの `ViewProperties.group_role`（#478 経路）へ
    /// 保存する。再列挙は不要（グループ化は列挙結果の並べ替えであって、項目集合は変わらない）。
    /// 詳細（List）表示・グリッド表示（#1291）のどちらでも見出しが出る。検索結果（`search://`）は
    /// `persist_*` が保存しないため一時的な切替に留まる。メタデータ列での基準（#2570）は未走査の
    /// ファイルを全件走査して組み直す（`MetadataSortController::ensure_metadata_scan`）。
    pub fn set_group_role(state: &mut WindowState, role: Option<SortRole>) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return;
            };
            lv.set_group_role(role);
        }
        // 表示順が変わったので `roles_updater` の可視集合も追従させる。ここを飛ばすと
        // `entry.items` が変更前の並びのまま残り、可視 index と解決対象がずれる（#880）。
        RolesController::resync_role_items_for_pane(state, pane_index);
        DirectoryListingController::persist_group_role_for_pane(state, pane_index, role);
        // メタデータでグループ化するなら未走査のファイルを背景で全件読む。メタデータでなくなり、ソートも
        // メタデータでなければ飛行中の走査を取り消す（#2570）。
        let tab_index = state.ui.pane_manager.panes[pane_index].active_tab_index();
        super::MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
    }

    /// アクティブペインの「隠しファイル表示」をトグルする（#835）。現在の解決値（フォルダー個別 →
    /// グローバル既定 → false）を反転してこのフォルダーの `ViewProperties.show_hidden`（#478 経路）へ
    /// 即保存し、現在フォルダーを再列挙する。再列挙は `request_navigation` が保存済みの新値を
    /// `NavigationRequest.show_hidden` へ載せ、`StreamingSink` が隠し項目を除外する（または通す）。
    /// 反転後の値（表示する＝`true`）を返す。`config_repository` 未設定（テスト）でもトグルは効かないが
    /// no-op で安全に返す。検索結果（`search://`）は永続化されないため一時的な切替に留まる。
    pub fn toggle_show_hidden(state: &mut WindowState) -> bool {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        let is_search = path.search_base().is_some();
        let url = path.to_canonical_url();
        // 現在の実効値を反転する。読み取りは `current_show_hidden` と共用する（メニューの
        // チェック表示・#1266 と同じ値でないと、チェック無しの状態から押しても変わらない、
        // という食い違いになる）。
        let next = !Self::current_show_hidden(state);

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

    /// 常時非表示パターン（#1457）の一時解除をトグルする。切り替え後の状態（解除中＝`true`）を返す。
    ///
    /// セッション限りで config へは書かない（`GlobalHideState` のモジュール解説）。反映は
    /// 設定 OK と同じ 2 手順——全ペインの再列挙と、各ペインの現在フォルダーのツリーノードの
    /// 取り直し（`app_messages.rs` の `apply_config` 分岐と同じ）。パターン未設定でもフラグは
    /// 反転する（`effective()` は元から `None` なので表示は変わらない）。
    pub fn toggle_global_hide(state: &mut WindowState, window: HWND) -> bool {
        let suspended = state.ui.global_hide.toggle_suspended();
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
        }
        TreeController::reload_current_folder_nodes(state, window);
        suspended
    }

    /// アクティブペインのカレントフォルダーの**個別ビュー設定を捨てて既定へ戻す**（#1492）。
    /// 実際に捨てたら `true`、元から個別設定が無ければ（または保存に失敗したら）`false`。
    ///
    /// 戻る先はハードコード既定ではなく**グローバル既定（`view_defaults`）**である。個別設定の
    /// エントリを消すだけなので、以降このフォルダーは未設定のフォルダーとまったく同じ解決経路
    /// （#478 のフォールバック）を通る。
    ///
    /// 反映は**再列挙**で行う。項目ごとにビューへ書き戻す形にしないのは、隠しファイル表示だけは
    /// 項目集合そのものを変えるため——`request_navigation` が保存後の値を `NavigationRequest`
    /// へ載せ、`StreamingSink` が除外を決める。
    ///
    /// 7 項目すべてを戻すのは**完了経路**である。`apply_items_to_pane` が末尾で
    /// `seed_roles_updater_for_pane` を呼び、そこで表示モード・アイコンサイズ・可視カラム・
    /// 列幅を解決し直してビューへ当てる（ソートとグループ基準は同じ関数内の `build_list_model`）。
    /// ストリーミングの初回バッチ（`handle_list_dir_partial`）が同じ 4 項目を先に当てるのは
    /// **描き始めを早くするための最適化**で、`push_batch` を呼ばない FS やタブが隠れている間に
    /// 破棄された場合でも完了経路だけで既定へ戻り切る（PR#1815 レビュー P2・門番は
    /// `the_completion_after_a_reset_restores_defaults_without_any_partial_batch`）。
    ///
    /// 検索結果（`search://`）はフォルダー単位で保存されない（`persist_*` が早期 return する）
    /// ので、消せるのはタブの transient オーバーライド（#835 P2 の隠しファイル表示）だけになる。
    ///
    /// 効いたかどうかはトーストで返す。何も保存されていないフォルダーで押しても画面は 1 ミリも
    /// 変わらないので、黙って終わると「効かないコマンド」に見える（#1502 と同じ扱い）。
    /// 有効/無効で示さないのは、判定に config 読み取りが要るため——`CommandContext` は選択が
    /// 動くたびに評価されるホットパス（#1266）で、そこへファイル I/O を持ち込めない。
    pub fn reset_folder_view(state: &mut WindowState) -> bool {
        use crate::presentation::components::toast_notification::ToastOptions;

        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();

        if path.search_base().is_some() {
            // 落とすのは**いま見ている検索結果の**オーバーライドだけ。読む側（`current_show_hidden`
            // / `request_navigation`）は URL 一致時しか使わないので、別の検索結果由来の残骸を
            // 落としても表示は 1 ミリも変わらない——それを「戻した」と言うと嘘になり、無駄な
            // 再列挙まで走る。
            let url = path.to_canonical_url();
            let cleared = state
                .ui
                .pane_manager
                .panes
                .get_mut(pane_index)
                .map(|p| p.active_tab_mut())
                .filter(|tab| {
                    tab.show_hidden_override
                        .as_ref()
                        .is_some_and(|(k, _)| *k == url)
                })
                .and_then(|tab| tab.show_hidden_override.take())
                .is_some();
            if cleared {
                NavigationController::navigate_refresh(state, pane_index, None);
            }
            Self::notify_reset(state, cleared);
            return cleared;
        }

        let Some(repo) = state.services.config_repository.clone() else {
            return false;
        };
        let mut config = repo.load();
        if !config.clear_folder_view(&path.to_canonical_url()) {
            Self::notify_reset(state, false);
            return false;
        }
        // 保存できなければエントリは消えていない。ここで再列挙すると同じ設定が読み直されて
        // 画面が変わらないため、成功したことにせず理由を返す。
        if let Err(e) = repo.save(&config) {
            log::error!("フォルダー個別ビュー設定の破棄を保存できなかった: {e}");
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-view-props-reset-failed"
                )));
            }
            return false;
        }

        NavigationController::navigate_refresh(state, pane_index, None);
        // ツリー側も同じ per-folder の隠しファイル表示を引く（#835 P1 と同じ後始末）。
        if let Some(p) = path.as_physical_path() {
            let p = p.clone();
            TreeController::reload_loaded_folder_node(state, &p);
        }
        Self::notify_reset(state, true);
        true
    }

    /// [`reset_folder_view`](Self::reset_folder_view) の結果をトーストで返す。`cleared` が偽＝
    /// 「このフォルダーには個別設定が無かった」。
    fn notify_reset(state: &mut WindowState, cleared: bool) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(if cleared {
                crate::fl!("toast-view-props-reset")
            } else {
                crate::fl!("toast-view-props-none")
            }));
        }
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
        column: crate::presentation::itemviews::columns::ColumnId,
    ) {
        use crate::presentation::itemviews::columns;
        use crate::presentation::itemviews::item_list_view::ViewMode;
        // Name は必須（列ゼロを防ぐ）。トグル対象外。
        if column == columns::NAME {
            return;
        }
        let pane_index = state.ui.pane_manager.active_pane_index();
        // ビューから現在の可視集合を取り、トグルして適用。適用後の正規化済み集合を保存に使う
        // （ビューの実表示と config を一致させる）。
        let (view_id, normalized) = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            let view_id = pane.active_tab().view_id;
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
            (view_id, lv.visible_columns())
        };
        // #1105 / #1373: 列の出し入れに追随して解決ゲートを切り替え、現在の可視範囲へ投入し直す。
        // これが無いと、列を足しても次にフォルダーを開き直すまで値が埋まらない。
        state.ui.roles_updater.set_column_roles(
            view_id,
            super::roles_controller::column_roles_wanted(ViewMode::List, &normalized),
        );
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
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
    use crate::presentation::itemviews::columns;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, enable_role_resolve_jobs, mk_item, seed_list_with_viewport,
        sync_status_role_submitted,
    };

    /// 表示中のフォルダーへ `count` 件のファイルを載せ、先頭 `rows` 行だけが見える状態にする。
    fn seed(state: &mut WindowState, count: usize, rows: usize) {
        let items: Vec<crate::domain::FileItem> =
            (0..count).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        seed_list_with_viewport(state, items, rows);
    }

    /// アクティブフォルダーの canonical URL（保存キー）。
    fn active_url(state: &WindowState) -> String {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .to_canonical_url()
    }

    // ─── ソートコマンド（#1480） ───────────────────────────────────────────

    /// 巡回は全基準を 1 周して先頭へ戻り、前へ回すと逆順になる（#1480）。
    #[test]
    fn sort_role_cycle_visits_every_role_and_reverses() {
        let all = [
            SortRole::Name,
            SortRole::Size,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
            SortRole::Type,
        ];
        let mut role = SortRole::Name;
        for expected in all.iter().skip(1).chain(std::iter::once(&SortRole::Name)) {
            role = cycled_sort_role(role, true);
            assert_eq!(role, *expected);
        }
        for r in all {
            assert_eq!(cycled_sort_role(cycled_sort_role(r, true), false), r);
        }
    }

    /// メタデータ（#1385）は巡回に載らず、メタデータから巡回すると基本ロールの端へ戻る。
    #[test]
    fn sort_role_cycle_leaves_metadata_for_the_base_roles() {
        use crate::domain::item_metadata::MetadataField;
        for field in MetadataField::ALL {
            let role = SortRole::Metadata(field);
            assert_eq!(cycled_sort_role(role, true), SortRole::Name);
            assert_eq!(cycled_sort_role(role, false), SortRole::Type);
        }
    }

    /// 基準のコマンドは昇降を、昇降のコマンドは基準を保ち、どちらもビューへ適用して保存する。
    /// 保存を落とすと再訪問で戻り、適用を落とすとメニューのチェックだけが変わる。
    #[test]
    fn sort_commands_apply_one_axis_and_persist() {
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);
        let saved = || {
            use crate::domain::config::ConfigStore;
            store.load().resolved_sort(&url)
        };

        ViewSettingsController::set_sort_descending(&mut state, true);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(SortSpec::single(SortRole::Name, true))
        );
        assert_eq!(saved(), Some(("name".to_string(), true, Vec::new())));

        ViewSettingsController::set_sort_role(&mut state, SortRole::Size);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(SortSpec::single(SortRole::Size, true)),
            "基準を変えても降順は保つ"
        );
        assert_eq!(saved(), Some(("size".to_string(), true, Vec::new())));

        ViewSettingsController::cycle_sort_role(&mut state, true);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(SortSpec::single(SortRole::ModifiedTime, true))
        );
        ViewSettingsController::cycle_sort_role(&mut state, false);
        ViewSettingsController::cycle_sort_role(&mut state, false);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(SortSpec::single(SortRole::Name, true))
        );
        // モデル自体も並べ替わっている（同期経路）。
        let model_sort = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.model_sort());
        assert_eq!(model_sort, Some(SortSpec::single(SortRole::Name, true)));

        // 要求はモデルとは別にトグル基準として記録されている。背景ソートの完了前（モデル未変更）
        // を、モデルだけを書き戻して作る。
        ViewSettingsController::set_sort_role(&mut state, SortRole::Size);
        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("list view");
        lv.set_sort(SortSpec::single(SortRole::Name, false));
        assert_eq!(
            lv.current_sort(),
            SortSpec::single(SortRole::Size, true),
            "コマンドの要求がヘッダーのトグル基準へ記録されること"
        );
    }

    /// アクティブペインのビューが実際に持つソート（モデル側）。
    fn model_sort_of(state: &WindowState) -> Option<SortSpec> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.model_sort())
    }

    /// 基準を替える操作（`sort-by-*` / 巡回）は副キーを消し、向きだけ替える操作は副キーを保つ。
    /// どちらもモデルへ適用される（要求の記録だけでなく実際の並び）。
    #[test]
    fn set_sort_role_clears_secondaries_and_set_descending_keeps_them() {
        let mut state = create_test_state();
        seed(&mut state, 20, 5);

        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::Size);
        let with_secondary =
            SortSpec::single(SortRole::Name, false).toggled_secondary(SortRole::Size);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(with_secondary)
        );
        assert_eq!(model_sort_of(&state), Some(with_secondary));

        ViewSettingsController::set_sort_descending(&mut state, true);
        let expected = with_secondary.with_primary_descending(true);
        assert_eq!(ViewSettingsController::current_sort(&state), Some(expected));
        assert_eq!(
            model_sort_of(&state),
            Some(expected),
            "向きだけなら副キーを保つ"
        );

        ViewSettingsController::set_sort_role(&mut state, SortRole::Type);
        let single = SortSpec::single(SortRole::Type, true);
        assert_eq!(ViewSettingsController::current_sort(&state), Some(single));
        assert_eq!(
            model_sort_of(&state),
            Some(single),
            "基準を替えると副キーは消える"
        );

        // 巡回も主キーの基準を替える操作なので副キーを消す。
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::Name);
        ViewSettingsController::cycle_sort_role(&mut state, true);
        assert_eq!(
            model_sort_of(&state),
            Some(SortSpec::single(SortRole::Name, true)),
            "Type の次は巡回の先頭（Name）へ戻り、副キーは消える"
        );
    }

    /// 副キーを足すと config の `sort_then` へ保存され、同じフォルダーの解決で同じ `SortSpec` が戻る。
    #[test]
    fn then_by_command_applies_and_persists_secondary() {
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        ViewSettingsController::set_sort_role(&mut state, SortRole::Type);
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::ModifiedTime);
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::ModifiedTime);
        let expected = SortSpec::single(SortRole::Type, false)
            .toggled_secondary(SortRole::ModifiedTime)
            .toggled_secondary(SortRole::ModifiedTime);

        use crate::domain::config::ConfigStore;
        let saved = store.load().resolved_sort(&url).expect("保存済み");
        assert_eq!(saved.2, vec!["modified:desc".to_string()]);
        let role = SortRole::from_config_str(&saved.0).expect("基準");
        assert_eq!(SortSpec::from_config(role, saved.1, &saved.2), expected);
        assert_eq!(model_sort_of(&state), Some(expected));
    }

    /// 副キーの解除コマンドは主キーを残して副キーだけを消し、結果はモデルへ適用される。
    #[test]
    fn clear_secondary_sort_keeps_only_the_primary() {
        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        ViewSettingsController::set_sort_role(&mut state, SortRole::Size);
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::Type);
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::Type);
        assert_eq!(
            model_sort_of(&state).map(|s| s.secondary().to_vec()),
            Some(vec![(SortRole::Type, true)]),
            "副キーを足して降順へ巡回済み（前提）"
        );

        ViewSettingsController::clear_secondary_sort(&mut state);
        let single = SortSpec::single(SortRole::Size, false);
        assert_eq!(ViewSettingsController::current_sort(&state), Some(single));
        assert_eq!(model_sort_of(&state), Some(single));
    }

    /// 世代不一致（背景ソート中にモデルが変わった）の同期フォールバックは、主キーだけでなく
    /// 副キーまで含めた指定全体を掛け直す。
    #[test]
    fn stale_background_sort_reapplies_the_full_spec() {
        use crate::application::job_manager::{JobId, SortDoneCompletion};
        use crate::presentation::windows::window_state::RolesController;

        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let job = JobId::from_raw(9);
        let (view_id, generation) = {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_sort = Some(job);
            (tab.view_id, tab.sort_generation)
        };
        let spec = SortSpec::single(SortRole::Type, false).toggled_secondary(SortRole::Size);
        RolesController::handle_sort_done(
            &mut state,
            SortDoneCompletion {
                job_id: job,
                view_id,
                generation: generation.wrapping_add(1),
                spec,
                order: Vec::new(),
            },
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().in_flight_sort,
            None
        );
        assert_eq!(model_sort_of(&state), Some(spec));
    }

    /// 非アクティブになったタブ宛ての背景ソートの結果を捨てるとき、そのタブの要求も捨てる
    /// （#1480）。残すと、タブへ戻ったときにメニューのチェック（要求値）が古い並びのままの
    /// 一覧と食い違う。後続の要求で上書き済み（`in_flight_sort` が別ジョブ）なら触らない。
    #[test]
    fn discarded_background_sort_forgets_the_request_of_its_tab() {
        use crate::application::job_manager::{JobId, SortDoneCompletion};
        use crate::presentation::windows::window_state::RolesController;
        use std::path::PathBuf;

        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        // 背景ソートを投入した直後（要求は記録済み・モデルは未変更）の状態を作る。
        let job = JobId::from_raw(7);
        let (view_id, generation) = {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_sort = Some(job);
            (tab.view_id, tab.sort_generation)
        };
        let completion = |job_id| SortDoneCompletion {
            job_id,
            view_id,
            generation,
            spec: SortSpec::single(SortRole::Size, true),
            order: Vec::new(),
        };
        let request = |state: &WindowState| {
            state.ui.pane_manager.panes[0].tabs[0]
                .list_view
                .as_ref()
                .expect("list view")
                .note_requested_sort(SortSpec::single(SortRole::Size, true))
        };
        request(&state);
        // 完了前に別タブへ移る。
        let other = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\other")));
        state.ui.pane_manager.panes[0].set_active_tab_index(other);

        // 上書き済みの古いジョブの完了は、後続の要求を消さない。
        RolesController::handle_sort_done(&mut state, completion(JobId::from_raw(6)));
        let tab = &state.ui.pane_manager.panes[0].tabs[0];
        assert_eq!(tab.in_flight_sort, Some(job));
        assert_eq!(
            tab.list_view.as_ref().map(|lv| lv.current_sort()),
            Some(SortSpec::single(SortRole::Size, true))
        );

        RolesController::handle_sort_done(&mut state, completion(job));
        let tab = &state.ui.pane_manager.panes[0].tabs[0];
        assert_eq!(tab.in_flight_sort, None);
        assert_eq!(
            tab.list_view.as_ref().map(|lv| lv.current_sort()),
            Some(SortSpec::single(SortRole::Name, false)),
            "要求を捨て、チェックはモデルの実際の並びへ戻る"
        );
    }

    // ─── 自然順ソート（#1357） ─────────────────────────────────────────────

    /// 自然順の切り替えが、**アクティブでないタブの一覧にも**届く。
    ///
    /// 一覧はタブごとに別のモデルを持つ。アクティブタブだけ切り替えると、背面のタブは旧モードの
    /// 並びのまま残る。並べ替えの中身は `FileItemModel::set_natural_sort` 側で検証済みなので、
    /// ここは「どのタブへ届いたか」を見る。
    #[test]
    fn apply_natural_sort_reaches_every_tab() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::tests::mocks::ui_mock::MockListView;
        use std::path::PathBuf;

        let _guard = NaturalSortGuard::set(false);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\other")));
        let mock = MockListView::new();
        let hidden_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_natural_sort(&mut state, true));
        assert!(
            hidden_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_natural_sort(true)"),
            "背面のタブの一覧にも届く"
        );

        assert!(
            !ViewSettingsController::apply_natural_sort(&mut state, true),
            "同値なら何もせず false"
        );
    }

    /// 設定 OK は全窓へ配られ、旗はプロセスに 1 つ。1 窓目が旗を立て替えた後でも、2 窓目の
    /// タブへ自然順が届く（旗と比べて早期 return すると 2 窓目は反映しない・#2384）。
    #[test]
    fn natural_sort_reaches_the_second_window_too() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = NaturalSortGuard::set(false);
        let mut first = create_test_state();
        let mut second = create_test_state();
        seed(&mut second, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        second.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_natural_sort(&mut first, true));
        assert!(
            ViewSettingsController::apply_natural_sort(&mut second, true),
            "旗は 1 窓目が立て替え済みでも、2 窓目は未反映なので true"
        );
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_natural_sort(true)"),
            "2 窓目のタブの一覧へ届く"
        );
        assert!(
            !ViewSettingsController::apply_natural_sort(&mut second, true),
            "反映済みなら false"
        );
    }

    /// 自然順が変わっていない窓は、OK のたびに全件を並べ替え直さない（`applied_view` が旗から
    /// 始まること。false 固定だと旗 on の窓が無駄に再ソートする）。
    #[test]
    fn unchanged_natural_sort_does_not_resort_the_window() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = NaturalSortGuard::set(true);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));
        let before = state.ui.pane_manager.panes[0].tabs[0].sort_generation;

        assert!(!ViewSettingsController::apply_natural_sort(
            &mut state, true
        ));
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.starts_with("set_natural_sort")),
            "変わっていないのに一覧へ反映している"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[0].sort_generation, before,
            "世代も進めない"
        );
    }

    /// この窓が反映済みでも、旗は `want` へ立て直す（#2384）。旗は窓をまたいで共有されるので、
    /// 別の窓が逆の値で処理した後にこの窓の OK が来ると、反映済みの値と旗が食い違っている。
    /// 早期 return の後ろで立てると、旗が `!want` のまま残り、以後に作るモデルが旧モードになる。
    #[test]
    fn flags_follow_want_even_when_the_window_already_applied_it() {
        use crate::application::name_sort::{self, NaturalSortGuard};
        use crate::presentation::itemviews::item_list_view::{self, AutoFitGuard};

        let _natural = NaturalSortGuard::set(false);
        let _fit = AutoFitGuard::set(false);
        let mut state = create_test_state();
        state.ui.applied_view.natural_sort = true;
        state.ui.applied_view.auto_fit_columns = true;

        assert!(!ViewSettingsController::apply_natural_sort(
            &mut state, true
        ));
        assert!(
            name_sort::natural_sort_enabled(),
            "自然順の旗が want へ戻る"
        );
        assert!(!ViewSettingsController::apply_auto_fit_columns(
            &mut state, true
        ));
        assert!(
            item_list_view::auto_fit_columns_enabled(),
            "オートフィットの旗が want へ戻る"
        );
    }

    // ─── 常時オートフィット（#1829） ───────────────────────────────────────

    /// 常時オートフィットが変わっていない窓は、OK のたびに全タブへ合わせ直しを撃たない
    /// （`applied_view` が旗から始まること。false 固定だと旗 on の窓が毎回 `request_auto_fit` する）。
    #[test]
    fn unchanged_auto_fit_does_not_refit_the_window() {
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = AutoFitGuard::set(true);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));

        assert!(!ViewSettingsController::apply_auto_fit_columns(
            &mut state, true
        ));
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "request_auto_fit"),
            "変わっていないのに合わせ直しを要求している"
        );
    }

    /// on への切り替えが、**アクティブでないタブの一覧にも**届く。
    ///
    /// 一覧はタブごとに別のビューを持つ。アクティブタブだけ合わせ直すと、背面のタブは設定を
    /// 入れたのに古い幅のまま残り、そのタブへ切り替えても（内容が変わらないので）合わない。
    #[test]
    fn turning_auto_fit_on_reaches_every_tab() {
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::tests::mocks::ui_mock::MockListView;
        use std::path::PathBuf;

        let _guard = AutoFitGuard::set(false);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\other")));
        let mock = MockListView::new();
        let hidden_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut state, true
        ));
        assert!(
            hidden_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "request_auto_fit"),
            "背面のタブの一覧にも届く"
        );
        assert!(
            !ViewSettingsController::apply_auto_fit_columns(&mut state, true),
            "同値なら何もせず false"
        );
    }

    /// off へ戻すと、**そのタブが今いるフォルダーの**保存済み列幅（#834）を引き直す。
    ///
    /// on の間の幅は内容から決まっていて config には無い（`stage_pending_widths` が保存を
    /// 止めている）ので、フラグを落とすだけでは「合わせた幅のまま固まり、次のナビゲーション
    /// まで戻らない」——doc がわざわざ書いている失敗そのものになる。**引き直しのループを丸ごと
    /// 消してもコンパイルは通る**ので、ここで押さえる。
    ///
    /// タブごとに現在のフォルダーが違うことも見る（背面タブへ他のフォルダーの幅を配ると、
    /// 切り替えた瞬間に見覚えのない幅になる）。
    #[test]
    fn turning_auto_fit_off_restores_each_tab_saved_widths() {
        use crate::domain::config::ConfigStore;
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::ui_mock::MockListView;
        use std::path::PathBuf;
        use std::sync::Arc;

        let _guard = AutoFitGuard::set(true);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\other")));
        let mock = MockListView::new();
        let hidden_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        // 背面タブのフォルダーにだけ幅を保存しておく。
        let store = Arc::new(RecordingConfigStore::new());
        let hidden_url = state.ui.pane_manager.panes[0].tabs[hidden]
            .navigator
            .get_current_path()
            .to_canonical_url();
        {
            let mut config = store.load();
            config.set_folder_column_widths(
                hidden_url,
                std::collections::BTreeMap::from([("name".to_string(), 321)]),
            );
            store.save(&config).expect("保存できない");
        }
        state.services.config_repository = Some(store.clone());

        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut state, false
        ));

        let calls = hidden_calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("apply_saved_column_widths") && c.contains("\"name\": 321")),
            "off へ戻したのに、そのタブのフォルダーの保存幅が引き直されていない: {calls:?}"
        );
    }

    /// 列の自動非表示の切り替えが**アクティブでないタブの一覧にも**届く（#1422）。
    #[test]
    fn applying_auto_hide_reaches_every_tab() {
        use crate::presentation::itemviews::item_list_view::AutoHideGuard;
        use crate::tests::mocks::ui_mock::MockListView;
        use std::path::PathBuf;

        let _guard = AutoHideGuard::set(true);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\other")));
        let mock = MockListView::new();
        let hidden_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_auto_hide_columns(
            &mut state, false
        ));
        assert!(
            hidden_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "refresh_column_layout"),
            "背面のタブの一覧にも届く"
        );
    }

    /// 設定の変更は全窓へ配られ、窓ごとにここを通る（#798）。旗はプロセスに 1 つなので
    /// **2 窓目は必ず「同値」で呼ばれる**——それでも一覧へは届く（#1422）。差分で早期 return
    /// すると、最初に処理した窓しか列構成が切り替わらない。
    #[test]
    fn applying_auto_hide_reaches_the_second_window_too() {
        use crate::presentation::itemviews::item_list_view::AutoHideGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = AutoHideGuard::set(true);
        let mut first = create_test_state();
        seed(&mut first, 5, 5);
        let mut second = create_test_state();
        seed(&mut second, 5, 5);
        let mock = MockListView::new();
        let second_calls = mock.calls.clone();
        second.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        assert!(
            ViewSettingsController::apply_auto_hide_columns(&mut first, false),
            "1 窓目で旗が切り替わる"
        );
        assert!(
            !ViewSettingsController::apply_auto_hide_columns(&mut second, false),
            "2 窓目では旗はもう同値"
        );
        assert!(
            second_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "refresh_column_layout"),
            "同値でも 2 窓目の一覧へ届く"
        );
    }

    /// 常時オートフィット on も、1 窓目が旗を立て替えた後の 2 窓目のタブへ届く（#2384）。
    #[test]
    fn turning_auto_fit_on_reaches_the_second_window_too() {
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = AutoFitGuard::set(false);
        let mut first = create_test_state();
        let mut second = create_test_state();
        seed(&mut second, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        second.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut first, true
        ));
        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut second,
            true
        ));
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "request_auto_fit"),
            "2 窓目のタブへ合わせ直しが届く"
        );
    }

    /// off へ戻す側も 2 窓目で保存幅の引き直しが走る（#2384）。
    #[test]
    fn turning_auto_fit_off_reaches_the_second_window_too() {
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = AutoFitGuard::set(true);
        let mut first = create_test_state();
        let mut second = create_test_state();
        seed(&mut second, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        second.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));
        second.services.config_repository = Some(std::sync::Arc::new(
            crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore::new(),
        ));

        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut first, false
        ));
        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut second,
            false
        ));
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.starts_with("apply_saved_column_widths(")),
            "2 窓目のタブへ保存幅の引き直しが届く"
        );
    }

    /// 自然順の切り替えは各タブの `sort_generation` を進める。
    ///
    /// 進行中の背景ソート（#540 経路B）は切替**前**のキーのスナップショットから order を
    /// 算出している。世代を据え置くと、完了通知が世代一致と見なされて旧比較規則の order が
    /// 新しいキーのモデルへ被さる（`handle_sort_done` の世代ガードが素通りする）。
    #[test]
    fn apply_natural_sort_invalidates_in_flight_background_sorts() {
        use crate::application::job_manager::JobId;
        use crate::application::name_sort::NaturalSortGuard;
        use std::path::PathBuf;

        let _guard = NaturalSortGuard::set(false);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\other")));

        // 背景ソートを投入した直後の状態を作る。
        let job = JobId::from_raw(3);
        for tab in &mut state.ui.pane_manager.panes[0].tabs {
            tab.in_flight_sort = Some(job);
        }
        let before: Vec<u64> = state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.sort_generation)
            .collect();

        assert!(ViewSettingsController::apply_natural_sort(&mut state, true));

        for (i, tab) in state.ui.pane_manager.panes[0].tabs.iter().enumerate() {
            assert_ne!(
                tab.sort_generation, before[i],
                "tab {i} の世代が進んでいない（旧キーの order が被さる）"
            );
            assert_eq!(
                tab.in_flight_sort,
                Some(job),
                "要求そのものは捨てない（世代不一致で同期に掛け直される）"
            );
        }
        let _ = hidden;
    }

    /// メニューからアイコンサイズを選ぶと、**表示モードとサイズの両方**がそのフォルダーへ保存され、
    /// ビューにも適用される（#883）。
    ///
    /// サイズだけ保存して表示モードを保存し忘れると、詳細表示中に「大アイコン」を選んだフォルダーが
    /// 次回は詳細表示のまま開き、選んだサイズだけが効かない状態になる。逆にビューへ適用しないと、
    /// 保存はされるのに今見ている画面が変わらない。
    #[test]
    fn choosing_an_icon_size_applies_and_persists_both_the_mode_and_the_size() {
        use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        assert!(ViewSettingsController::set_icon_size(
            &mut state,
            IconSize::ExtraLarge
        ));

        // ビュー側: 詳細からグリッドへ切り替わり、段が適用されている。
        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("list view");
        assert_eq!(lv.view_mode(), Some(ViewMode::Grid));
        assert_eq!(lv.icon_size(), Some(IconSize::ExtraLarge));

        // config 側: 同じフォルダーのエントリに両方が載っている。
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        assert_eq!(saved.resolved_view_mode(&url), Some("grid".to_string()));
        assert_eq!(
            saved.resolved_icon_size(&url),
            Some("extra-large".to_string())
        );
        // 保存値は再訪問時の解決経路（#478）でそのまま段へ戻る。
        assert_eq!(
            saved
                .resolved_icon_size(&url)
                .as_deref()
                .and_then(IconSize::from_config_str),
            Some(IconSize::ExtraLarge)
        );
    }

    /// Ctrl+ホイール経路（ビュー側で適用済み）でも、メニュー経路と同じ保存が起きる（#883）。
    ///
    /// 入口ごとに保存を書くと必ずどちらかが落ちるので、両経路が同じ `set_display_ladder` を通る
    /// ことをここで固定する。`already_applied = true` なのでビューへは再適用しない。
    #[test]
    fn the_wheel_path_persists_without_reapplying_to_the_view() {
        use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        assert!(ViewSettingsController::set_display_ladder(
            &mut state,
            0,
            ViewMode::Grid,
            IconSize::Large,
            true,
        ));

        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        assert_eq!(saved.resolved_view_mode(&url), Some("grid".to_string()));
        assert_eq!(saved.resolved_icon_size(&url), Some("large".to_string()));
        // ビューへは触れていない（ホイール経路ではビューが先に自分で適用済みのため）。
        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("list view");
        assert_eq!(
            lv.icon_size(),
            Some(IconSize::Medium),
            "already_applied のときビューへ再適用しないこと"
        );
    }

    /// メニューからグループ基準を選ぶと、ビューへ適用され、同じ値がフォルダーへ保存される（#880）。
    ///
    /// 保存だけしてビューへ適用しないと「次に開くまで効かない」、逆に適用だけして保存しないと
    /// 「再訪問で戻る」。#883 と同じく、両方を 1 つの入口で通すことをここで固定する。
    #[test]
    fn choosing_a_group_role_applies_and_persists_it() {
        use crate::application::item_model::SortRole;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        ViewSettingsController::set_group_role(&mut state, Some(SortRole::Type));

        assert_eq!(
            ViewSettingsController::current_group_role(&state),
            Some(SortRole::Type),
            "ビューへ適用されること（メニューのチェックはここを読む）"
        );
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        assert_eq!(saved.resolved_group_role(&url), Some("type".to_string()));
        // 保存値は再訪問時の解決経路（#478）でそのまま基準へ戻る。
        assert_eq!(
            saved
                .resolved_group_role(&url)
                .as_deref()
                .and_then(SortRole::from_config_str),
            Some(SortRole::Type)
        );
    }

    /// グループ基準を変えたら `roles_updater` の可視集合も組み直される（#880）。
    ///
    /// `entry.items` の位置がそのまま可視 index として解決対象の選択に使われるため、ここを
    /// 通さないと画面の行と Icon/Thumbnail/SyncStatus の解決対象がずれる。実装（`set_visible_items`）
    /// と配線（`ViewSettingsController` から呼ぶこと）は別物なので、配線側をここで固定する。
    ///
    /// 観測は「窓を遠くへ動かしてから基準を変えると、その窓の行へ投入される」で行う。再同期を
    /// 落とすと `update_viewport` 自体が走らず、動かした先の行は未投入のままになる。
    #[test]
    fn changing_the_group_role_resyncs_the_roles_updater_viewport() {
        use crate::application::item_model::SortRole;
        use crate::presentation::windows::window_state::pane_test_support::icon_role_submitted;

        let mut state = create_test_state();
        let viewport = {
            let items: Vec<crate::domain::FileItem> =
                (0..60).map(|i| mk_item(&format!("f{i}.txt"))).collect();
            crate::presentation::windows::window_state::pane_test_support::seed_list_with_viewport(
                &mut state, items, 5,
            )
        };
        assert!(
            !icon_role_submitted(&state, 50),
            "初期の窓は先頭なので 50 行目へは投入されていない（前提）"
        );

        // ビューの窓だけを遠くへ動かす（親へは通知しない＝再同期はまだ走っていない状態）。
        *viewport.lock().unwrap() = Some((50, 55));

        ViewSettingsController::set_group_role(&mut state, Some(SortRole::Type));
        assert!(
            icon_role_submitted(&state, 50),
            "基準変更で可視集合を組み直し、現在の窓へ投入し直すこと"
        );
    }

    /// 「グループ化しない」を選ぶと、ビューで解除され、**解除も保存される**（#880）。
    ///
    /// グローバル既定でグループ化しているとき、解除でキーを消す実装だと再訪問で戻ってしまう。
    #[test]
    fn choosing_no_grouping_clears_the_view_and_persists_the_clear() {
        use crate::application::item_model::SortRole;
        use crate::domain::config::GROUP_ROLE_NONE;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        ViewSettingsController::set_group_role(&mut state, Some(SortRole::Name));
        ViewSettingsController::set_group_role(&mut state, None);

        assert_eq!(ViewSettingsController::current_group_role(&state), None);
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        assert_eq!(
            saved.resolved_group_role(&url),
            Some(GROUP_ROLE_NONE.to_string()),
            "解除も明示的に保存する"
        );
    }

    /// グリッドのアイコンサイズを選ぶと、サムネイル生成ゲートが立つ（#883 / #535）。
    /// 詳細表示から入った場合にここを落とすと、セルは大きくなるのにサムネイルが永久に出ない。
    #[test]
    fn choosing_an_icon_size_from_details_enables_the_thumbnail_gate() {
        use crate::presentation::itemviews::item_list_view::IconSize;
        use crate::presentation::windows::window_state::pane_test_support::thumbnail_role_submitted;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        assert!(
            !thumbnail_role_submitted(&state, 0),
            "詳細表示ではサムネイルを投入しない"
        );
        ViewSettingsController::set_icon_size(&mut state, IconSize::Large);
        assert!(
            thumbnail_role_submitted(&state, 0),
            "グリッドへ切り替わったら可視行へサムネイルを投入すること"
        );
    }

    /// 既定では「状態」列が無いので同期状態の解決は投入されない（#1105）。1 アイテムごとに
    /// シェルのプロパティストアを開く列なので、既定で走らないことが要件そのもの。
    #[test]
    fn sync_status_is_not_resolved_without_the_status_column() {
        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        assert!(
            !sync_status_role_submitted(&state, 0),
            "既定の可視カラムに「状態」列は無いので投入されない"
        );
    }

    /// 「作成日時」列（#1500）はヘッダーメニューから出し入れでき、可視集合がフォルダーへ
    /// 保存されること。既定では出ないので、出し入れの両方向を測る。
    ///
    /// 保存キーは `ColumnId::as_str()` の `"created"` で、これが変わると既存 config の列設定が
    /// 読めなくなる——文字列そのものをここで固定する。
    #[test]
    fn toggling_the_created_column_applies_and_persists_it() {
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        let visible = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("詳細ビュー")
                .visible_columns()
        };
        assert!(
            !visible(&state).contains(&columns::CREATED),
            "既定の可視カラムに「作成日時」列は無い（前提）"
        );

        ViewSettingsController::toggle_column(&mut state, columns::CREATED);
        assert!(visible(&state).contains(&columns::CREATED), "ビューへ適用");
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        let cols = saved
            .resolved_visible_columns(&url)
            .expect("列設定が保存されること");
        assert!(cols.contains(&"created".to_string()), "保存値: {cols:?}");

        // もう一度押すと外れ、外した集合が保存される（「消したのに戻る」を防ぐ）。
        ViewSettingsController::toggle_column(&mut state, columns::CREATED);
        assert!(!visible(&state).contains(&columns::CREATED));
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        let cols = saved.resolved_visible_columns(&url).expect("列設定");
        assert!(!cols.contains(&"created".to_string()), "保存値: {cols:?}");
    }

    /// 「状態」列を足すと、その場で可視範囲へ同期状態の解決が投入される（#1105）。
    /// 列トグルの直後に再投入しないと、次にフォルダーを開き直すまで値が埋まらない。
    #[test]
    fn toggling_the_status_column_on_submits_sync_status_for_visible_rows() {
        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        assert!(
            sync_status_role_submitted(&state, 0),
            "列を足した直後に可視行へ投入されること"
        );
    }

    /// 「状態」列を外すと、以後新しく可視になる行へは投入されなくなる（#1105）。
    #[test]
    fn toggling_the_status_column_off_stops_new_submissions() {
        let mut state = create_test_state();
        seed(&mut state, 60, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        assert!(sync_status_role_submitted(&state, 0));

        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        // 遠くへスクロールして「新しく可視になる行」を作る。
        if let Some(lv) = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.ensure_visible(50);
        }
        RolesController::update_roles_viewport_for_active_tab(&mut state, 0);
        assert!(
            !sync_status_role_submitted(&state, 50),
            "列を外した後に可視化した行へは投入しない"
        );
    }

    /// グリッド表示には列が無いので同期状態の解決を止める。詳細へ戻せば再開する（#1105）。
    #[test]
    fn grid_mode_suspends_sync_status_and_list_mode_resumes_it() {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let mut state = create_test_state();
        seed(&mut state, 60, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);

        // 詳細 → グリッド。以後新しく可視になる行へは投入されない。
        assert!(ViewSettingsController::toggle_content_view_mode(&mut state));
        if let Some(lv) = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
        {
            assert_eq!(lv.view_mode(), Some(ViewMode::Grid));
            lv.ensure_visible(50);
        }
        RolesController::update_roles_viewport_for_active_tab(&mut state, 0);
        assert!(
            !sync_status_role_submitted(&state, 50),
            "グリッドには列が無いので投入しない"
        );

        // グリッド → 詳細。可視集合の「状態」列は保たれているので再開する。
        assert!(!ViewSettingsController::toggle_content_view_mode(
            &mut state
        ));
        RolesController::update_roles_viewport_for_active_tab(&mut state, 0);
        assert!(
            sync_status_role_submitted(&state, 50),
            "詳細へ戻すと可視集合の「状態」列に従って再開する"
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
        pane.set_active_tab_index(idx);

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
    fn toggle_global_hide_flips_the_session_flag_and_relists_every_pane() {
        // #1457: セッション限りのフラグを反転し、全ペインを再列挙する。config には触らない
        // （`config_repository` が `None` の state でも panic しない）。
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        assert!(
            !state.ui.global_hide.is_suspended(),
            "前提: 既定は一時解除していない"
        );
        let in_flight = |state: &WindowState| {
            state
                .ui
                .pane_manager
                .panes
                .iter()
                .all(|p| p.active_tab().in_flight_listing.is_some())
        };
        assert!(!in_flight(&state), "前提: まだ列挙は投入されていない");

        let suspended =
            ViewSettingsController::toggle_global_hide(&mut state, HWND(std::ptr::null_mut()));
        assert!(suspended, "false からの反転で true（解除中）");
        assert!(state.ui.global_hide.is_suspended());
        // トグルの価値は「一覧が変わる」こと。フラグだけ見ていると再列挙のループを消しても緑のまま。
        assert!(in_flight(&state), "全ペインへ再列挙が投入される");

        let suspended =
            ViewSettingsController::toggle_global_hide(&mut state, HWND(std::ptr::null_mut()));
        assert!(!suspended, "もう一度で false（元に戻る）");
        assert!(!state.ui.global_hide.is_suspended());
    }

    #[test]
    fn current_show_hidden_uses_search_transient_override() {
        // #1266: メニューのチェックはこの読み取りから来る。検索結果では URL 一致の transient
        // オーバーライドが config 解決より優先される（トグル直後にチェックが付かない、を防ぐ）。
        let mut state = create_test_state();
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        let url = search.to_canonical_url();
        let pane = &mut state.ui.pane_manager.panes[0];
        let idx = pane.add_tab(search);
        pane.set_active_tab_index(idx);

        assert!(
            !ViewSettingsController::current_show_hidden(&state),
            "override 未設定なら config 解決（既定 false）"
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some((url, true));
        assert!(
            ViewSettingsController::current_show_hidden(&state),
            "URL 一致の override は config 解決より優先される"
        );

        // 別 URL の残骸は効かない（URL キーでの絞り込みが効いていること）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some(("search://other?q=x".to_string(), true));
        assert!(
            !ViewSettingsController::current_show_hidden(&state),
            "URL が違う override は無視する"
        );
    }

    #[test]
    fn toggle_show_hidden_flips_current_show_hidden() {
        // #1266: トグルの反転元とメニューのチェック表示が同じ読み取りを共有していること。
        // ここがずれると「チェックが付いていないのに押しても付かない（既に true 扱い）」になる。
        let mut state = create_test_state(); // アクティブは C:\（通常フォルダー）
        let before = ViewSettingsController::current_show_hidden(&state);
        let next = ViewSettingsController::toggle_show_hidden(&mut state);
        assert_eq!(next, !before, "トグルの戻り値は現在値の反転");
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

    // ─── 既定へ戻す（#1492） ───────────────────────────────────────────────

    /// 「移動（再列挙）を始めたか」を**同期的に**見る。列挙ジョブの投入は非同期なので、
    /// `try_recv` で「来ていない」を見ると単なる競争になる（#1690）。
    fn listing_in_flight(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some()
    }

    /// アクティブフォルダーへ 7 項目ぶんの個別設定を積んだ store を据える。
    fn store_with_full_entry(
        state: &mut WindowState,
    ) -> std::sync::Arc<
        crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore,
    > {
        use crate::domain::config::{AppConfig, GROUP_ROLE_NONE, ViewProperties};
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let url = active_url(state);
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    url,
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        icon_size: Some("extra-large".to_string()),
                        sort_role: Some("size".to_string()),
                        sort_descending: Some(true),
                        show_hidden: Some(true),
                        visible_columns: Some(vec!["name".to_string(), "size".to_string()]),
                        column_widths: Some(BTreeMap::from([("name".to_string(), 480)])),
                        sort_then: None,
                        // 番兵（「グループ化しない」の明示保存）。キーを残す実装では既定へ戻らない。
                        group_role: Some(GROUP_ROLE_NONE.to_string()),
                    },
                ),
                (
                    "C:\\other".to_string(),
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            view_defaults: Some(ViewProperties {
                group_role: Some("type".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let store = Arc::new(RecordingConfigStore(std::sync::Mutex::new(config)));
        state.services.config_repository = Some(store.clone());
        store
    }

    /// 既定へ戻すと、そのフォルダーのエントリだけが消えて**再列挙が始まる**（#1492）。
    ///
    /// 再列挙が肝である。隠しファイル表示は項目集合そのものを変えるので、ビューへ値を書き戻す
    /// 形では戻らない。ここで「保存が消えたこと」だけを見ると、画面が古い設定のまま残る実装が
    /// 素通りする。
    #[test]
    fn resetting_a_folder_drops_its_entry_and_re_enumerates() {
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        let store = store_with_full_entry(&mut state);
        let url = active_url(&state);
        let requested = attach_listing_job_manager(&mut state);

        assert!(ViewSettingsController::reset_folder_view(&mut state));

        let saved = store.load();
        assert_eq!(
            saved.folder_view(&url),
            None,
            "このフォルダーのエントリは消える"
        );
        // 番兵で潰していたグループ化がグローバル既定へ戻る（キーを残す実装なら "none" のまま）。
        assert_eq!(
            saved.resolved_group_role(&url),
            Some("type".to_string()),
            "消した後はグローバル既定へ落ちる"
        );
        assert_eq!(
            saved.resolved_view_mode("C:\\other"),
            Some("grid".to_string()),
            "他のフォルダーの個別設定は巻き込まない"
        );
        assert!(
            saved.view_defaults.is_some(),
            "グローバル既定も巻き込まない"
        );

        assert!(listing_in_flight(&state), "再列挙が始まるべき");
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("現在フォルダーの列挙要求が投入されるべき");
        assert_eq!(path.to_canonical_url(), url, "再列挙するのは現在フォルダー");
    }

    /// 個別設定が無いフォルダーでは、保存も再列挙もしない（#1492）。
    ///
    /// 「戻すものが無い」を再列挙で誤魔化すと、押すたびに列挙 I/O が走る。返り値だけ偽にして
    /// 処理は続ける実装をここで止める。
    #[test]
    fn resetting_a_folder_without_saved_settings_does_nothing() {
        use crate::domain::config::{AppConfig, ConfigStore, ViewProperties};
        use crate::presentation::windows::window_state::pane_test_support::{
            RecordingConfigStore, attach_listing_job_manager,
        };
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let mut state = create_test_state();
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\other".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let store = Arc::new(RecordingConfigStore(std::sync::Mutex::new(config)));
        state.services.config_repository = Some(store.clone());
        let _requested = attach_listing_job_manager(&mut state);

        assert!(!ViewSettingsController::reset_folder_view(&mut state));

        assert!(!listing_in_flight(&state), "再列挙は始めない");
        assert_eq!(
            store.load().resolved_view_mode("C:\\other"),
            Some("grid".to_string()),
            "他のフォルダーのエントリは残る"
        );
    }

    /// 保存に失敗したら、成功したことにせず再列挙もしない（#1492）。
    ///
    /// エントリが消えていないのに再列挙すると、同じ設定が読み直されて画面は変わらない。
    /// 「戻したのに戻らない」を黙って作らないよう、ここで打ち切る。
    #[test]
    fn a_failed_save_does_not_re_enumerate() {
        use crate::domain::config::{AppConfig, ConfigStore, ViewProperties};
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use std::collections::BTreeMap;
        use std::sync::Arc;

        struct FailingSaveStore(AppConfig);
        impl ConfigStore for FailingSaveStore {
            fn load(&self) -> AppConfig {
                self.0.clone()
            }
            fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
                Err("disk full".into())
            }
        }

        let mut state = create_test_state();
        let url = active_url(&state);
        state.services.config_repository = Some(Arc::new(FailingSaveStore(AppConfig {
            folder_views: Some(BTreeMap::from([(
                url,
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        })));
        let _requested = attach_listing_job_manager(&mut state);

        assert!(!ViewSettingsController::reset_folder_view(&mut state));
        assert!(
            !listing_in_flight(&state),
            "保存できていないなら再列挙しない"
        );
    }

    /// リセット後の再列挙が **partial 無しで完了しても**、表示モード・アイコンサイズ・可視列が
    /// 既定へ戻る（PR#1815 レビュー P2）。
    ///
    /// ストリーミングの初回バッチ（`handle_list_dir_partial`）は任意の最適化で、`push_batch` を
    /// 1 度も呼ばない FS がありうる。ここは完了経路（`apply_items_to_pane`）だけを通し、その
    /// 末尾の `seed_roles_updater_for_pane` が保存値を解決し直してビューへ当てることを固定する。
    /// この不変条件は #535/#836/#883 のものだが、**どのテストも押さえていなかった**——リセットは
    /// 再列挙 1 経路に全部を委ねるので、ここが外れると「エントリは消えて成功トーストも出るのに
    /// 画面は旧設定のまま」になる。
    #[test]
    fn the_completion_after_a_reset_restores_defaults_without_any_partial_batch() {
        use crate::presentation::itemviews::columns;
        use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let _store = store_with_full_entry(&mut state);
        let _requested = attach_listing_job_manager(&mut state);

        // 利用者が見ている状態＝保存値どおりのグリッド・特大・名前とサイズだけ。
        {
            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("list view");
            lv.set_view_mode(ViewMode::Grid);
            let _ = lv.set_icon_size(IconSize::ExtraLarge);
            lv.set_visible_columns(Some(vec![columns::NAME, columns::SIZE]));
        }

        assert!(ViewSettingsController::reset_folder_view(&mut state));

        // partial を 1 度も通さず完了だけを流す（`handle_list_dir_complete` の合流点）。
        let items: Vec<crate::domain::FileItem> =
            (0..5).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("完了経路が通ること");

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("list view");
        assert_eq!(
            lv.view_mode(),
            Some(ViewMode::List),
            "表示モードが既定へ戻る"
        );
        assert_eq!(
            lv.icon_size(),
            Some(IconSize::default()),
            "アイコンサイズが既定へ戻る"
        );
        assert_eq!(
            lv.visible_columns(),
            columns::default_columns().collect::<Vec<_>>(),
            "可視列が既定へ戻る"
        );
    }

    /// 検索結果（`search://`）で戻せるのは、その検索結果に対して一時的にトグルした隠しファイル
    /// 表示だけ（#1492）。フォルダー単位の保存を持たない（`persist_*` が早期 return する）ので、
    /// 消す対象はタブの transient オーバーライド（#835 P2）に限られる。
    #[test]
    fn resetting_a_search_view_clears_the_transient_override() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        let url = search.to_canonical_url();
        let pane = &mut state.ui.pane_manager.panes[0];
        let idx = pane.add_tab(search);
        pane.set_active_tab_index(idx);
        let requested = attach_listing_job_manager(&mut state);

        // オーバーライドが無ければ戻すものが無い（黙って再列挙しない）。
        assert!(!ViewSettingsController::reset_folder_view(&mut state));
        assert!(!listing_in_flight(&state), "戻すものが無ければ再列挙しない");

        // 別の検索結果由来の残骸も「戻すもの」ではない。読む側は URL 一致時しか使わないので、
        // 落としても表示は変わらない——戻したことにすると嘘の成功になる。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some(("search://file:///C:/other?q=x".to_string(), true));
        assert!(!ViewSettingsController::reset_folder_view(&mut state));
        assert!(!listing_in_flight(&state), "URL の違う残骸では再列挙しない");

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some((url, true));

        assert!(ViewSettingsController::reset_folder_view(&mut state));
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .show_hidden_override,
            None,
            "一時的なトグルは落ちる"
        );
        assert!(listing_in_flight(&state), "落とした値で再列挙する");
        let _ = requested.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);
    }
}
