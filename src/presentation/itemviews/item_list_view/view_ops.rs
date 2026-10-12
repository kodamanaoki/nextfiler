//! `ItemListView` の列定義・列幅永続化・ソート・即時フィルター・行データ問い合わせの公開 API。
//!
//! details 列（#836）・列幅ドラッグ/保存（#834）・ソートパイプライン（#540）・即時フィルター
//! （#642）・安定 ID / 行データアクセス（`stable_id` / `item_at` / `for_each_item`）を束ねる。
//! 状態アクセサ・自由関数・定数へは `use super::*` 経由で本体（[`super`]）に依存する。

use super::*;
use crate::application::item_model::ViewChange;

impl ItemListView {
    /// 列定義（モードと現在の DPI に応じた列・幅・ラベル）を作り直して反映する。
    ///
    /// ネイティブ ListView の `set_columns(theme)` 相当。DPI は `state.dpi` を、ラベルは
    /// `column_label`（`fl!`）を使うため引数は不要。ツリーモードは名前列をクライアント幅へ追従させる。
    pub fn set_columns(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // 検索結果の「場所」列（#653）の有無・可視カラム（#836）・アイコンサイズ段（#883）は
        // 現在の表示状態を維持する。
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
            state.icon_size,
            state.label.line_height(),
        );
        apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
        install_metrics(state, metrics, None);
        sync_tree_column_width(state);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// ユーザーが選んだ「表示する列（可視カラム）」を適用する（#836）。`columns` はトグル可能な
    /// 基本列（Name/Size/Type/Modified/Status）の集合で、`None` は既定表示の列へ戻す
    /// （「状態」列は既定非表示のため外れる, #1105）。Name は必須のため内部で必ず含められ、
    /// 列順は正準順（Name→Size→Type→Modified→Status）に正規化される。検索結果の「場所」列（#653）は
    /// 別軸のため本設定では制御しない（現在の表示状態を維持して末尾に付く）。
    ///
    /// 列構成のみ変え、件数・スクロール量・選択・モデルは保持する（再列挙は不要。既存の
    /// `ItemRoles` から各セルテキストを引くだけ）。List モード以外では可視集合を記憶するのみで
    /// 現在の列（ツリー=名前1列 / グリッド=列無し）は変えない。
    pub fn set_visible_columns(&self, visible: Option<Vec<ColumnId>>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // 記憶は正準順・Name 必須で正規化する。既定（全列）は `None` として保持し、TOML/メニューの
        // 表現とも一致させる。
        state.visible_columns = visible.map(|cols| normalize_visible_columns(Some(&cols)));
        // 列を持つのは List モードのみ。Tree/Grid は列構成を変えず記憶だけ更新する。
        if state.mode != ViewMode::List {
            return;
        }
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
            state.icon_size,
            state.label.line_height(),
        );
        // 可視カラムの切替で列を作り直しても、ユーザーが変更した列幅（#834）を維持する。
        apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
        install_metrics(state, metrics, None);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 現在の実効的な可視カラム（基本列の集合）を正準順で返す（#836）。既定（未設定）は
    /// 既定表示の列（Name/Size/Type/Modified。「状態」列は既定非表示, #1105）。検索結果の「場所」列
    /// （#653）は別軸のため含めない。列選択メニューのチェック状態や、トグルの基準集合として
    /// 親（`PaneController`）が使う。
    pub fn visible_columns(&self) -> Vec<ColumnId> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return default_visible_columns();
        };
        normalize_visible_columns(state.visible_columns.as_deref())
    }

    /// スクリーン座標 `(screen_x, screen_y)` が List モードの列ヘッダー帯の内側かを返す（#836）。
    /// 列選択メニュー（ヘッダー右クリック）を出すべきかの判定に親（`WM_CONTEXTMENU`）が使う。
    /// Tree/Grid モード（ヘッダー無し）や範囲外は `false`。
    pub fn point_in_header(&self, screen_x: i32, screen_y: i32) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        if state.mode != ViewMode::List {
            return false;
        }
        let header_h = state.metrics.header_height;
        if header_h <= 0 {
            return false;
        }
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        // スクリーン→クライアント変換。失敗（ウィンドウ無効等）は帯外扱い。
        if unsafe { ScreenToClient(self.handle, &mut pt) }.0 == 0 {
            return false;
        }
        pt.y >= 0 && pt.y < header_h && pt.x >= 0 && pt.x < state.layouter.total_columns_width()
    }

    /// スクリーン座標の下にある行の表示 index（#884）。行が無い余白なら `None`。
    ///
    /// コンテキストメニューを「項目に対するもの」と「フォルダーに対するもの（新規作成・貼り付け）」の
    /// どちらで出すかの判定に使う。選択・フォーカスでは代用できない——余白を右クリックしても
    /// フォーカス行は動かないため（Explorer は余白なら常にフォルダー向けメニューを出す）。
    pub fn index_at_point(&self, screen_x: i32, screen_y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        if unsafe { ScreenToClient(self.handle, &mut pt) }.0 == 0 {
            return None;
        }
        state.layouter.hit_test(pt.x, pt.y)
    }

    /// 列ヘッダーのラベルだけを現在のロケールで作り直して再描画する。
    ///
    /// ネイティブ ListView の `update_column_headers(theme)` 相当（ロケール切替時）。列幅・列構成は
    /// 変えない。引数 `theme` はネイティブでも未使用のため取らない。
    pub fn update_column_headers(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        relabel_headers(state);
        self.invalidate();
    }

    /// このビューへキーボードフォーカスを移す。
    pub fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    /// 内部 D&D（#587）。クライアント座標 `(x, y)` の行がドロップ可能なフォルダー行なら表示
    /// インデックスを返す（`..` は除外）。ファイル行・余白は `None`（＝現在ディレクトリへのドロップ）。
    pub fn folder_index_at(&self, x: i32, y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        dnd::list_folder_index_at(state, x, y)
    }

    /// 内部 D&D（#587）。クライアント座標 `(x, y)` のツリーノードハンドルを返す（tree モードのみ）。
    pub fn node_at(&self, x: i32, y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        dnd::tree_node_at(state, x, y)
    }

    /// スクリーン座標の下にあるツリーノードハンドル（#1742）。ノードの無い余白なら `None`。
    ///
    /// 右クリックメニューの対象決定に使う。`WM_CONTEXTMENU` はスクリーン座標を運ぶので、
    /// [`node_at`](Self::node_at) との差は `ScreenToClient` だけ。一覧側の
    /// [`index_at_point`](Self::index_at_point) と対称。
    pub fn node_at_point(&self, screen_x: i32, screen_y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        if unsafe { ScreenToClient(self.handle, &mut pt) }.0 == 0 {
            return None;
        }
        dnd::tree_node_at(state, pt.x, pt.y)
    }

    /// 内部 D&D（#587）。確定したドロップ情報を取り出す（取り出すとクリアする）。
    pub fn take_pending_drop(&self) -> Option<PendingDrop> {
        let state = unsafe { state_mut(self.handle) }?;
        state.dnd.pending_drop.take()
    }

    /// 列ヘッダークリックで確定したソート要求 [`SortSpec`] を取り出す（#540 Phase 2）。
    /// 取り出すとクリアする。親（`listview_notify_handler`）が `ILVN_HEADER_CLICK` 受信時に呼ぶ。
    pub fn take_pending_sort(&self) -> Option<SortSpec> {
        let state = unsafe { state_mut(self.handle) }?;
        state.sort.pending.take()
    }

    /// 利用者から見た現在のソート [`SortSpec`]（#1480）。最後に要求したソート
    /// （背景ソートの完了前でも要求どおり）を優先し、無ければモデルの値を返す。ヘッダーの
    /// 昇降トグルの基準・メニューのチェック・ソートコマンドの「今の値」はすべてこれを読む。
    /// ビュー未初期化なら既定（名前・昇順の単一キー）。
    pub fn current_sort(&self) -> SortSpec {
        unsafe { state_mut(self.handle) }
            .map(|state| current_sort_of(state))
            .unwrap_or_default()
    }

    /// モデルが実際に持っているソート（要求の記録を見ない）。テストで「要求」と「適用」を
    /// 区別して観測するための口。モデル未設定なら `None`。
    #[cfg(test)]
    pub fn model_sort(&self) -> Option<SortSpec> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().map(|m| m.sort_spec())
    }

    /// ヘッダー以外の経路（ソートコマンド、#1480）で要求したソートを、次のヘッダークリックの
    /// トグル基準として記録する。記録しないと、背景ソートの完了前にヘッダーを押したとき
    /// 古い要求を基準に昇降を決めてしまう。
    pub fn note_requested_sort(&self, spec: SortSpec) {
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.sort.requested = Some(spec);
        }
    }

    /// 記録した要求を捨てる（#1480）。背景ソートの結果がタブの非アクティブ化で捨てられたとき、
    /// 要求だけが残るとメニューのチェックとヘッダーのトグル基準が実際の並びとずれたままになる。
    pub fn forget_requested_sort(&self) {
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.sort.requested = None;
        }
    }

    /// 保存済みの列幅（#834・`ViewProperties.column_widths` 由来）をこのビューへ適用する。
    /// `widths` は列 config キー（"name" 等）→ **96dpi 論理 px**。未知キー・場所列キーは無視する。
    /// 上書きを ViewState に保持し、以後の列再構築（mode 切替・DPI 変更）でも維持する。ナビゲーション
    /// 完了時に親（`PaneController`）が解決済みの値で呼ぶ。空マップならクリア（全列ハードコード既定）。
    pub fn apply_saved_column_widths(&self, widths: &std::collections::BTreeMap<String, i32>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let mut overrides = HashMap::new();
        for (key, &w) in widths {
            // 場所列（#653）は検索専用の別軸で幅を永続化しないため、キーがあっても無視する。
            if let Some(col) =
                columns::column_by_config_str(key).filter(|c| *c != columns::LOCATION)
            {
                // 壊れた値（0・負）を保存値として持ち込まないための床。**実効の下限はここでは
                // 決まらない**——列ごとの下限は `apply_width_overrides` が device px で当てる
                // （#1911 の `col_min_width`）。
                overrides.insert(col, w.max(COL_MIN_WIDTH));
            }
        }
        // 変化が無ければ再構築を避ける（毎ナビの無駄な invalidate 抑止）。
        if state.columns.widths == overrides {
            return;
        }
        state.columns.widths = overrides;
        // 現在の列定義へ即反映する（List のみ効果あり。Tree/Grid は列が無く実質 no-op）。可視カラム
        // （#836）のフィルターも尊重したうえで幅を上書きする。
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
            state.icon_size,
            state.label.line_height(),
        );
        apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
        install_metrics(state, metrics, None);
        sync_tree_column_width(state);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 列 `column` の幅を内容へ合わせる（オートフィット、#1499）。合わせられたら `true`。
    ///
    /// 幅の決め方と実測件数の上限は [`autofit`](super::autofit) を参照。確定した幅は列ドラッグと
    /// 同じ `pending_widths` に載るので、呼び出し側は [`take_pending_column_widths`] で引き取って
    /// `ViewProperties.column_widths` へ保存すること（保存しないと次のナビゲーションで消える）。
    /// ヘッダーを持たない Tree/Grid モード・非表示の列は `false`。
    ///
    /// [`take_pending_column_widths`]: Self::take_pending_column_widths
    pub fn autofit_column(&self, column: ColumnId) -> bool {
        autofit::autofit(self.handle, autofit::Target::One(column))
    }

    /// 表示中の全列の幅を内容へ合わせる（オートフィット、#1499）。詳細は
    /// [`autofit_column`](Self::autofit_column) と同じ。
    pub fn autofit_all_columns(&self) -> bool {
        autofit::autofit(self.handle, autofit::Target::All)
    }

    /// 常時オートフィット（#1829）の合わせ直しを要求する。設定を on にした直後に呼ぶ。
    ///
    /// 印を立てて即座にデバウンスタイマーを張る（描画を待たない）ので、設定ダイアログで OK を
    /// 押してから [`autofit::DEBOUNCE_MS`] 後には開いている全タブが合っている。設定が off なら
    /// 印だけが残り、次に on にしたときの最初の描画で拾われる。
    pub fn request_auto_fit(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        autofit::mark_dirty(state);
        autofit::arm_if_dirty(self.handle, state);
    }

    /// 列の自動非表示（#1422）を今の設定・幅で判定し直す。設定を切り替えた直後に呼ぶ。
    /// 見える列が変わったときだけ据え直して再描画する。
    pub fn refresh_column_layout(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if refresh_auto_hide(state) {
            update_scrollbar(self.handle, state);
            self.invalidate();
        }
    }

    /// スクリーン座標 `(screen_x, screen_y)` の下にある列の安定 ID（#1499）。ヘッダー帯の外・
    /// Tree/Grid モードは `None`。ヘッダー右クリックのメニューが「押した列」を掴むために使う。
    ///
    /// 返すのは並び順 index ではなく安定 ID。メニューを開いている間に可視カラムが変わっても
    /// 別の列を指さない（#1440）。
    pub fn column_at_point(&self, screen_x: i32, screen_y: i32) -> Option<ColumnId> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode != ViewMode::List || state.metrics.header_height <= 0 {
            return None;
        }
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        unsafe {
            if ScreenToClient(self.handle, &mut pt).0 == 0 {
                return None;
            }
        }
        if pt.y < 0 || pt.y >= state.metrics.header_height {
            return None;
        }
        let index = state.layouter.hit_test_column(pt.x)?;
        column_id_at(state, index)
    }

    /// 列リサイズ確定時に親へ渡す列幅マップ（#834）を取り出す（取り出すとクリア）。親
    /// （`listview_notify_handler`）が `ILVN_COLUMN_RESIZED` 受信時に呼び、config へ保存する。
    /// 値は保存対象列（場所列を除く全列。キーは [`ColumnId::as_str`]）の **96dpi 論理 px**。
    pub fn take_pending_column_widths(&self) -> Option<std::collections::BTreeMap<String, i32>> {
        let state = unsafe { state_mut(self.handle) }?;
        state.columns.pending_widths.take()
    }

    /// 表示順 `index` の安定 ID（フラットモデルは source index）を返す（#540 Phase 2）。
    /// ソート後に `roles_updater` を新しい表示順で再登録する際、各 `RoleItem.index` を
    /// 解決済みアイコン（`icon_overrides`）と同じ安定キーへ揃えるために使う。
    pub fn stable_id(&self, index: usize) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.stable_id(index))
    }

    /// 表示順 `index` のアイテムを複製して返す（#625 単一ソース化）。モデルは HWND userdata の
    /// 背後にあり借用を外へ持ち出せないため、複製を返す。範囲外・モデル未設定なら `None`。
    pub fn item_at(&self, index: usize) -> Option<FileItem> {
        let state = unsafe { state_mut(self.handle) }?;
        state
            .model
            .as_deref()
            .and_then(|m| m.item_at(index))
            .cloned()
    }

    /// 表示順 `index` の行のメタデータ走査状態つきの値を複製して返す（#2578）。範囲外・モデル
    /// 未設定・値を持たないモデル（ツリー）は `None`。
    pub fn metadata_at(&self, index: usize) -> Option<crate::application::item_model::MetadataKey> {
        let state = unsafe { state_mut(self.handle) }?;
        state
            .model
            .as_deref()
            .and_then(|m| m.metadata_at(index))
            .cloned()
    }

    /// `prefix` 自身、またはその配下（区切り境界つき）にあたる行の path 一覧（#2250）。
    ///
    /// フラットモデル以外（ツリー）では空。検索結果一覧の `LiveSearchChange::Remove { subtree:
    /// true, .. }` を、一覧からパスで除くための窓口。
    pub fn paths_under_any(
        &self,
        prefixes: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Vec<std::path::PathBuf> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        state
            .model
            .as_deref()
            .and_then(|m| m.as_flat())
            .map(|flat| flat.paths_under_any(prefixes))
            .unwrap_or_default()
    }

    /// 全アイテムを表示順に走査し、各 `(表示 index, 安定 ID, &FileItem)` を `f` へ渡す
    /// （#625 単一ソース化）。全件複製を避けて反復消費（roles 登録・名前解決・件数集計）する
    /// ための入口。`f` 内で再度ビューを触ると `state_mut` の二重借用になるため、roles 登録に
    /// 要る安定 ID（フラットモデルは source index）を引数で渡す。
    /// 即時フィルター（#642）を無視して全アイテムを走査する（#861 フォルダー比較）。
    ///
    /// フォルダー比較の**相手側**は、絞り込みで隠れているかどうかに関わらずフォルダーに実在する
    /// 項目でなければならない（[`ItemModel::for_each_unfiltered`] 参照）。表示中の行だけが要る
    /// 用途は [`for_each_item`](Self::for_each_item) を使うこと。
    pub fn for_each_unfiltered_item(&self, f: &mut dyn FnMut(&FileItem)) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        model.for_each_unfiltered(f);
    }

    /// フィルターを無視した全項目を安定 ID（source index）つきで回す（#1385）。
    pub fn for_each_unfiltered_item_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        model.for_each_unfiltered_with_id(f);
    }

    pub fn for_each_item(&self, f: &mut dyn FnMut(usize, usize, &FileItem)) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        for i in 0..model.count() {
            if let Some(item) = model.item_at(i) {
                let stable = model.stable_id(i).unwrap_or(i);
                f(i, stable, item);
            }
        }
    }

    /// ファイルタイプサマリー（#1467）の集計を、**表示中の一覧**と**チェック集合**の 2 本
    /// まとめて作る。チェックが無い（または `..` だけの）なら 2 本目は `None`。
    ///
    /// **数えるのはチェックであってハイライトではない。** 他のコマンドが「選択項目」と呼ぶのは
    /// チェック集合（`Pane::get_selected_file_items` が見るもの）で、`Space` も
    /// `Ctrl`/`Shift` クリックもそちらへ入る。対してハイライトは**実質カーソル行**である
    /// ——一覧を差し替えるたび `select_single(0)` が走り、矢印キーの `move_to(_, false)` も
    /// `select_single` なので、常に 1 件だけが立っている。ハイライトを数えると「選択項目のみ」が
    /// 既定でカーソル 1 行だけの表になり、`Space` で選んだ 20 件は 1 件も入らない
    /// （ステータスバーの「N 個選択」も同じ理由でチェックを数える, #2424。ただしあちらは操作の
    /// 対象件数なので、チェックが無ければカーソル行 1 件へフォールバックする）。
    ///
    /// `item_at` の複製をせずモデル上の参照だけで畳み込む
    /// （[`selection_summary`](Self::selection_summary) と同じ作法）。**1 回の `state_mut` で
    /// 両方を作る**のは、[`for_each_item`](Self::for_each_item) の中から
    /// [`is_checked`](Self::is_checked) を呼ぶと `state_mut` の二重借用になるためで、
    /// 呼び出し側で 2 回に分けられる形にはしていない。`checked_indices` の `Vec` 確保は、
    /// ここがコマンドを押した 1 回しか通らない（選択のたびに走るステータスバーとは違う）ので
    /// そのまま使う。
    ///
    /// 数えるのは**フィルター適用後の表示中の行**である（`for_each_unfiltered` ではない）。
    /// ステータスバーの件数と食い違わないこと、そして「今見えているものの内訳」が問いだからで、
    /// 絞り込み中に隠れている項目まで数えると画面と合わない。
    pub fn file_type_summaries(
        &self,
    ) -> (
        crate::application::file_type_summary::FileTypeSummary,
        Option<crate::application::file_type_summary::FileTypeSummary>,
    ) {
        use crate::application::file_type_summary::{FileTypeSummary, summarize};

        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return (FileTypeSummary::default(), None);
        };
        let checked = state.selection.checked_indices();
        let Some(model) = state.model.as_deref() else {
            return (FileTypeSummary::default(), None);
        };
        let all = summarize((0..model.count()).filter_map(|i| model.item_at(i)));
        let selected = summarize(checked.into_iter().filter_map(|i| model.item_at(i)));
        // 数えられるものが 1 件も選ばれていないなら「選択なし」と同じ扱いにする（`..` だけを
        // チェックした状態がここに来る）。空の表へ切り替えられるチェックは出さない。
        let selected = (!selected.is_empty()).then_some(selected);
        (all, selected)
    }

    /// 一覧エクスポート（#1366）の対象。**チェック集合**に `..` 以外が 1 件でもあればそれを、
    /// 無ければ**表示中の全行**を表示順で返す。2 つ目の値は前者（チェックから取った）か。
    ///
    /// ハイライトではなくチェックを見るのは [`file_type_summaries`](Self::file_type_summaries)
    /// と同じ理由（ハイライトは実質カーソル行で、常に 1 件立っている）。`..` はどちらでも
    /// 落とす——path が親フォルダー自身なので、書き出すとカレントの外の行が混ざる。
    /// 全行はフィルター適用後の**見えている行**（画面と同じものを書き出す）。
    pub fn export_targets(&self) -> (Vec<crate::domain::FileItem>, bool) {
        use crate::domain::file_system::FileType;

        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return (Vec::new(), false);
        };
        let mut checked = state.selection.checked_indices();
        checked.sort_unstable();
        let Some(model) = state.model.as_deref() else {
            return (Vec::new(), false);
        };
        let pick = |indices: &mut dyn Iterator<Item = usize>| -> Vec<crate::domain::FileItem> {
            indices
                .filter_map(|i| model.item_at(i))
                .filter(|item| item.file_type != FileType::ParentDir)
                .cloned()
                .collect()
        };
        let from_checked = pick(&mut checked.into_iter());
        if !from_checked.is_empty() {
            return (from_checked, true);
        }
        (pick(&mut (0..model.count())), false)
    }

    /// 表示順を変える共通処理（#540 Phase 2）。スクロール offset を保ち、選択・チェック・フォーカス・
    /// アンカーを **安定 ID** で再マップして「同じアイテム」へ追従させる（[`apply_diff`](Self::apply_diff)
    /// と同じ作法）。`mutate` がモデルの表示順を変える。`mutate` が `false` を返した場合
    /// （フラットモデル以外＝ツリー）は何もしない。
    fn reorder_with_selection<F>(&self, mutate: F)
    where
        F: FnOnce(&mut dyn ItemModel) -> bool,
    {
        reorder_with_selection(self.handle, mutate);
    }

    /// グループ表示（#880）の基準を設定する。`None` で解除。基準が変わると表示順と件数
    /// （折りたたみ）が変わるため、[`reorder_with_selection`] と同じ作法で選択を安定 ID で
    /// 追従させる。フラットモデル以外（ツリー）では何もしない。
    pub fn set_group_role(&self, role: Option<SortRole>) {
        self.reorder_with_selection(|model| {
            if model.as_flat_mut().is_none() {
                return false;
            }
            model.set_group_role(role);
            true
        });
        // 基準が変わればグループの意味そのものが変わる。同じ位置に別のグループが来るので、
        // 見出しへのキーボードフォーカス（#1292）は範囲検証では守れない——ここで落とす。
        if let Some(state) = unsafe { state_mut(self.handle) } {
            let _ = group_focus::clear(state);
        }
    }

    /// 現在のグループ表示の基準（#880）。グループ化していなければ `None`。
    pub fn group_role(&self) -> Option<SortRole> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.group_role())
    }

    /// 即時フィルターがメタデータ条件を含むか（#2572）。モデル無しは偽。
    pub fn filter_reads_metadata(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        state
            .model
            .as_deref()
            .is_some_and(|m| m.filter_reads_metadata())
    }

    /// 表示中の（`..` 以外の）行に、メタデータが未走査の項目があるか（#2578）。モデル無しは偽。
    pub fn mark_awaits_metadata(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        state
            .model
            .as_deref()
            .is_some_and(crate::application::item_model::has_unscanned_visible_row)
    }

    /// ソート指定（主キー + 副キー）を **同期で** 適用して表示順を再構築する（#540 Phase 2a）。
    /// 小さい一覧や背景ソートの同期フォールバックで使う。フラットモデル以外では何もしない。
    pub fn set_sort(&self, spec: SortSpec) {
        self.reorder_with_selection(|model| {
            if model.as_flat_mut().is_none() {
                return false;
            }
            model.set_sort(spec);
            true
        });
    }

    /// オンデマンドで計算した配下の合計サイズ（#39）を比較キーへ載せる（#1426）。`sizes` は
    /// `(安定 ID, バイト数)`。**表示順が変わったら `true`**（＝現在のソートがサイズ列だった）。
    ///
    /// 行が動いた場合は [`set_sort`](Self::set_sort) と同じ作法で、選択・チェック・フォーカス・
    /// アンカーを安定 ID で追従させ、スクロール offset を保つ。
    ///
    /// 動かなかった場合（サイズ列で並べ替えていない／測った行が同じ位置に留まった）は、値を
    /// キーへ書くだけで**後始末を 1 つも行わない**——`reorder_with_selection` は行が動いたときだけ
    /// 編集中のインラインリネームを畳むので、この経路を通っても入力は消えない。
    /// フラットモデル以外（ツリー）では何もしない。
    pub fn apply_measured_sizes(&self, sizes: &[(usize, u64)]) -> bool {
        let mut reordered = false;
        self.reorder_with_selection(|model| {
            let Some(flat) = model.as_flat_mut() else {
                return false;
            };
            reordered = flat.set_measured_sizes(sizes.iter().copied());
            reordered
        });
        reordered
    }

    /// まだメタデータを走査していない行の安定 ID（#1385）。フラットモデル以外では空。
    pub fn unscanned_metadata_ids(&self) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        state
            .model
            .as_deref()
            .and_then(|m| m.as_flat())
            .map(|flat| flat.unscanned_metadata_ids())
            .unwrap_or_default()
    }

    /// 全件走査（#1385）で読んだメタデータを比較キーへ載せる。`entries` は `(安定 ID, 値)`。
    /// **行の並びが変わったら `true`**（＝ソートかグループ化にメタデータを含んでいた）。行が動いたときの
    /// 選択・フォーカス・スクロールの追従は [`apply_measured_sizes`](Self::apply_measured_sizes) と
    /// 同じで、何も変わらなければ後始末を一切しない。見出しだけが変わったとき（#2570）はレイアウトを
    /// 同期するが、編集中のインラインリネームは畳まず `false` を返す（[`apply_view_change`]）。
    /// フラットモデル以外（ツリー）では何もしない。
    pub fn apply_item_metadata(
        &self,
        entries: &[(
            usize,
            Option<std::sync::Arc<crate::domain::item_metadata::ItemMetadata>>,
        )],
    ) -> bool {
        let mut change = ViewChange::Unchanged;
        apply_view_change(self.handle, |model| {
            let Some(flat) = model.as_flat_mut() else {
                return ViewChange::Unchanged;
            };
            change = flat.set_item_metadata(entries.iter().cloned());
            change
        });
        change == ViewChange::Rows
    }

    /// 自然順ソート（#1357）の切り替えを適用して表示順を再構築する。設定ダイアログでの変更を
    /// 開いている一覧・ツリーへ即時反映する経路で使う。
    ///
    /// フラットモデルとツリーモデルの**両方**に効く（`set_sort` と違いツリーで打ち切らない）。
    /// 左ペインのツリーも同じ規則で並んでおり、片方だけ切り替わると一覧とツリーで並びが
    /// 食い違って見える。値が変わらなければモデル側が `false` を返して再整列は起きない。
    ///
    /// 選択の追い方がモデル種別で違うため経路を分ける。フラットは安定 ID（source index）で
    /// 再マップできるが、**ツリーの安定 ID は表示 index 恒等**（アイコンキャッシュのキーが
    /// それに依存している, #548）で、並べ替えの前後を結べない。ツリーは展開/折り畳みと同じく
    /// ノードハンドルで退避・復元する。
    pub fn set_natural_sort(&self, natural: bool) {
        if self.is_tree_mode_model() {
            self.set_natural_sort_tree(natural);
            return;
        }
        self.reorder_with_selection(|model| model.set_natural_sort(natural));
    }

    /// モデルがツリーか。
    fn is_tree_mode_model(&self) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .is_some_and(|m| m.as_tree().is_some())
    }

    /// ツリーモデルへ自然順の切り替えを適用する（[`set_node_expanded`] と同じ作法）。
    fn set_natural_sort_tree(&self, natural: bool) {
        // 並べ替えで表示 index がずれる。編集中のインラインリネームは畳む（#1050）。
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            if !tree.set_natural_sort(natural) {
                return;
            }
            tree.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 背景ソート（#540 Phase 2b 経路B）用に、現在のキーと表示順のスナップショットを取り出す。
    /// フラットモデルのみ `Some`（ツリーは同期ソート）。
    pub fn sort_snapshot(&self) -> Option<crate::application::item_model::SortSnapshot> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.sort_snapshot())
    }

    /// 背景ソートが算出した新しい表示順 `order` を適用する（#540 Phase 2b 経路B）。
    /// 選択・スクロールは [`set_sort`](Self::set_sort) と同じく安定 ID で保持する。
    pub fn apply_sorted_order(&self, spec: SortSpec, order: Vec<usize>) {
        self.reorder_with_selection(move |model| {
            if model.as_flat_mut().is_none() {
                return false;
            }
            model.apply_sorted_order(spec, order);
            true
        });
    }

    /// 即時フィルター（#642）の照合語を適用する。非該当行を隠す。`query` が空 / `None` のとき解除。
    /// フラットモデル以外では何もしない。
    ///
    /// 選択・チェック・フォーカスは**安定 ID 空間のバックアップ**で保持する。`reorder_with_selection`
    /// と違い、フィルターは項目を「隠す」ため `visible_index_of=None` の選択が出る。これを毎回
    /// 落とすと解除時に復元できない（隠した選択が失われる）。そこでフィルター中は「フィルターが無い
    /// ものとした全選択」を `filter_sel_backup` に安定 ID で保ち、解除時に全件へ復元する。
    pub fn set_filter(&self, query: Option<&str>) {
        self.set_filter_impl(query, false);
    }

    /// [`set_filter`](Self::set_filter) と同じだが、フォルダーを照合から免除して常に表示する
    /// （#1347 保持フィルター用、#2229）。保持中に `*.jpg` のようなマスクを掛けてもフォルダーへ
    /// 辿り・選ぶ導線を残すため。選択退避・復元は `set_filter` と共通。
    pub fn set_held_filter(&self, query: &str) {
        self.set_filter_impl(Some(query), true);
    }

    /// ツリーの絞り込み照合語を設定する（`None` / 空で解除 #1447）。
    ///
    /// 展開状態は変えない。選択は前の選択ノードが絞り込み後も表示されていれば保ち、無ければ
    /// 解除する。祖先への着地（`restore_selection_to_node`）は使わない——絞り込みで無関係な
    /// 祖先へ選択を移さないため。ナビ通知（`ILVN_TREE_SELECTION_CHANGED`）も出さない。
    pub fn set_tree_filter(&self, query: Option<&str>) {
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if state.model.as_deref().and_then(|m| m.as_tree()).is_none() {
            return;
        }
        let prev_node = current_selected_node(state);
        let (count, kept) = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.set_filter(query);
            (
                tree.count(),
                prev_node.and_then(|n| tree.visible_index_of(n)),
            )
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        match kept {
            Some(index) => state.selection.select_single(index),
            None => {
                state.selection.clear_selection();
                state.tree.last_selected_node = None;
            }
        }
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// ツリーが絞り込み中か（#1447）。
    pub fn tree_filter_active(&self) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .is_some_and(|m| m.as_tree().is_some() && m.is_filtered())
    }

    /// `set_filter` / `set_held_filter` の共通本体（#2229）。
    fn set_filter_impl(&self, query: Option<&str>, keep_dirs: bool) {
        // 絞り込みで行が隠れると編集中の表示 index が別項目を指す。畳む（#899）。
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // フラットモデルのみ対応（ツリーは [`set_tree_filter`](Self::set_tree_filter) #1447）。
        if state.model.as_deref().and_then(|m| m.as_tree()).is_some() || state.model.is_none() {
            return;
        }

        let entering = query.map(|q| !q.trim().is_empty()).unwrap_or(false);

        // 適用前モデル基準で現在の可視選択を安定 ID 化する。
        let cur = {
            let model = state.model.as_deref();
            let to_sids = |idxs: Vec<usize>| -> Vec<usize> {
                idxs.into_iter()
                    .filter_map(|i| model.and_then(|m| m.stable_id(i)))
                    .collect()
            };
            FilterSelBackup {
                selected: to_sids(state.selection.selected_indices()),
                checked: to_sids(state.selection.checked_indices()),
                current: state
                    .selection
                    .current()
                    .and_then(|i| model.and_then(|m| m.stable_id(i))),
                anchor: state
                    .selection
                    .anchor()
                    .and_then(|i| model.and_then(|m| m.stable_id(i))),
            }
        };

        // backup = フィルターが無いものとした全選択（安定 ID）。
        // 「前 backup のうち現在不可視のもの（隠れた選択）」＋「現在の可視選択」の和を取る。
        // これで (a) 隠れた選択の保持、(b) フィルター中の新規選択の保持、(c) 可視項目の選択解除の反映、
        // のすべてを満たす。解除時（entering=false）も同じマージを行い、フィルター中に新規選択した
        // 項目を取りこぼさない。
        let backup: FilterSelBackup = {
            let prev = state.filter_sel_backup.take().unwrap_or_default();
            let m = state.model.as_deref();
            let merge = |cur_visible: Vec<usize>, prev_all: Vec<usize>| -> Vec<usize> {
                let mut out: Vec<usize> = prev_all
                    .into_iter()
                    .filter(|s| m.and_then(|mm| mm.visible_index_of(*s)).is_none())
                    .collect();
                for s in cur_visible {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
                out
            };
            FilterSelBackup {
                selected: merge(cur.selected, prev.selected),
                checked: merge(cur.checked, prev.checked),
                current: cur.current.or(prev.current),
                anchor: cur.anchor.or(prev.anchor),
            }
        };
        // フィルター継続中のみ backup を保持。解除時は破棄（選択は全件へ復元済みになる）。
        state.filter_sel_backup = entering.then(|| backup.clone());

        // フィルターをモデルへ適用。keep_dirs（保持フィルター, #2229）ならフォルダーを常に表示する。
        if let Some(flat) = state.model.as_deref_mut().and_then(|m| m.as_flat_mut()) {
            match query {
                Some(q) if keep_dirs => flat.set_filter_keeping_dirs(q),
                _ => flat.set_filter(query),
            }
        }

        // backup の安定 ID を新しい表示 index へ再マップ（不可視は None で脱落）。解除時は全件が
        // 可視になるため、隠していた選択もここで復元される。
        let count = state.model.as_deref().map_or(0, |m| m.count());
        let m2 = state.model.as_deref();
        let to_idx = |sids: &[usize]| -> Vec<usize> {
            sids.iter()
                .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
                .collect()
        };
        let selected = to_idx(&backup.selected);
        let checked = to_idx(&backup.checked);
        let current = backup
            .current
            .and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
        let anchor = backup
            .anchor
            .and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

        state
            .selection
            .remap(count, selected, checked, current, anchor);
        sync_model_layout(state);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 即時フィルターが有効か（#642）。
    pub fn filter_active(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        state.model.as_deref().is_some_and(|m| m.is_filtered())
    }

    /// フィルターを無視した `..` を除く全件数（状態バー「N / M」表示の分母 M, #642）。
    pub fn total_item_count(&self) -> usize {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return 0;
        };
        state.model.as_deref().map_or(0, |m| m.total_count())
    }

    /// ビュー内プレースホルダー（#897）の状態を設定する。
    ///
    /// コントローラーが列挙のライフサイクル（開始 → `Loading`、完了 → `EmptyFolder` /
    /// `NoSearchResults` / `None`、失敗 → `Error`）に応じて呼ぶ。行が 1 件でもあれば
    /// 描画側が黙るため、件数を気にせず「状態」だけを伝えてよい。フィルター 0 件は
    /// ビュー側がモデルから導出するのでここでは扱わない。
    ///
    /// 値が変わったときだけ再描画する（自動 refresh のたびに全面再描画しない）。
    pub fn set_placeholder(&self, placeholder: ViewPlaceholder) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if state.placeholder == placeholder {
            return;
        }
        state.placeholder = placeholder;
        self.invalidate();
    }
}

/// [`ItemListView::reorder_with_selection`] の本体（ウィンドウハンドル版）。
///
/// `WndProc` 側（グループ見出しのクリック, #880）からも呼ぶため、`&self` メソッドではなく
/// ハンドルを取る自由関数にしてある。選択の退避・再マップを 2 か所へ書くと、片方だけが
/// 「畳んで消えた項目の選択を落とす」といった食い違いを起こす。
pub(super) fn reorder_with_selection<F>(handle: HWND, mutate: F)
where
    F: FnOnce(&mut dyn ItemModel) -> bool,
{
    apply_view_change(handle, |model| {
        if mutate(model) {
            ViewChange::Rows
        } else {
            ViewChange::Unchanged
        }
    });
}

/// [`reorder_with_selection`] の一般形。`mutate` が表示の変わり方（[`ViewChange`]）を返す。
///
/// [`ViewChange::Layout`]（行の並びは同じで見出しだけが変わった, #2570）は、可視 index と行の
/// 対応が保たれるので**編集中のインラインリネームを畳まない**。見出しの増減で行の縦位置は
/// ずれうるので、レイアウトを同期した後に EDIT を新しい行位置へ追従させる（PR#2576 レビュー）。
///
/// 即時フィルター中（`filter_sel_backup` あり）は、**変更前に不可視だった**バックアップ側の選択・
/// チェックも再マップの候補へ足す（#2572）。メタデータ条件は走査完了で初めて行が現れるため、
/// 現れた行のマークを足さないと、未チェックで現れたあとフィルター解除の合流（前 backup の不可視分
/// ＋現在の可視選択）からも落ちて失われる。変更前に可視だった分は足さない（フィルター中に
/// 利用者が外した選択を復活させない）。まだ不可視のものは `to_idx` で自然に落ちる。
/// `filter_sel_backup` 自体は書き換えない。
pub(super) fn apply_view_change<F>(handle: HWND, mutate: F)
where
    F: FnOnce(&mut dyn ItemModel) -> ViewChange,
{
    // 変更前の選択状態を安定 ID で退避してから適用する（並べ替えで全 index がずれるため、
    // 退避は必ず `mutate` の前）。`mutate` が `Unchanged`（フラットモデル以外／並びが変わらな
    // かった）なら**ここで終わり**——後始末は 1 つも行わない。
    let Some((change, mut sel_sids, mut chk_sids, cur_sid, anc_sid, hidden_sel, hidden_chk)) = ({
        let Some(state) = (unsafe { state_mut(handle) }) else {
            return;
        };
        let model_ref = state.model.as_deref();
        let to_sids = |idxs: Vec<usize>, m: Option<&dyn ItemModel>| -> Vec<usize> {
            idxs.into_iter()
                .filter_map(|i| m.and_then(|m| m.stable_id(i)))
                .collect()
        };
        let sel_sids = to_sids(state.selection.selected_indices(), model_ref);
        let chk_sids = to_sids(state.selection.checked_indices(), model_ref);
        let cur_sid = state
            .selection
            .current()
            .and_then(|i| model_ref.and_then(|m| m.stable_id(i)));
        let anc_sid = state
            .selection
            .anchor()
            .and_then(|i| model_ref.and_then(|m| m.stable_id(i)));
        let hidden_of = |sids: Option<&Vec<usize>>| -> Vec<usize> {
            sids.map_or_else(Vec::new, |v| {
                v.iter()
                    .copied()
                    .filter(|&s| model_ref.is_none_or(|m| m.visible_index_of(s).is_none()))
                    .collect()
            })
        };
        let hidden_sel = hidden_of(state.filter_sel_backup.as_ref().map(|b| &b.selected));
        let hidden_chk = hidden_of(state.filter_sel_backup.as_ref().map(|b| &b.checked));
        let change = match state.model.as_deref_mut() {
            Some(model) => mutate(model),
            None => ViewChange::Unchanged,
        };
        (change != ViewChange::Unchanged).then_some((
            change, sel_sids, chk_sids, cur_sid, anc_sid, hidden_sel, hidden_chk,
        ))
    }) else {
        return;
    };

    // 並べ替えで全 index がずれるので、編集中のインラインリネーム（#899）は畳む。
    //
    // **畳むのは行が実際に動いたときだけ**（#1426）。`mutate` の前に無条件で畳むと、並びを 1 つも
    // 変えなかった呼び出し——計算済みフォルダーサイズの反映で位置が変わらなかった、自然順の
    // 設定が同値だった、見出しだけが変わった（#2570）——でも入力中の改名が黙って捨てられる。
    // `state` の借用を手放してから呼ぶこと（`inline_edit::finish` が自分で取り直す）。取り消しは
    // 表示 index を見ないので、並べ替えた後に呼んでも結果は変わらない。
    if change == ViewChange::Rows {
        inline_edit::cancel(handle);
    }

    let Some(state) = (unsafe { state_mut(handle) }) else {
        return;
    };
    // 退避した安定 ID を新しい表示 index へ再マップする。グループを畳んで可視 index から
    // 消えた項目は `visible_index_of` が `None` を返し、選択から自然に脱落する（#880）。
    for (dst, extra) in [(&mut sel_sids, hidden_sel), (&mut chk_sids, hidden_chk)] {
        for s in extra {
            if !dst.contains(&s) {
                dst.push(s);
            }
        }
    }
    let count = state.model.as_deref().map_or(0, |m| m.count());
    let m2 = state.model.as_deref();
    let to_idx = |sids: &[usize]| -> Vec<usize> {
        sids.iter()
            .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
            .collect()
    };
    let selected = to_idx(&sel_sids);
    let checked = to_idx(&chk_sids);
    let current = cur_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
    let anchor = anc_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

    state
        .selection
        .remap(count, selected, checked, current, anchor);

    // 件数とグループ行構成を同期し、offset を保ったままスクロールバー・描画を更新する。
    sync_model_layout(state);
    update_scrollbar(handle, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(handle), None, false);
    }
    if change == ViewChange::Layout {
        // 見出しの増減で編集中の行の縦位置が動きうる。`state` の借用はここで終わっている。
        inline_edit::reposition(handle);
    }
}

/// グループ見出し行のクリックで折りたたみ/展開を反転する（#880）。見出し行でなければ `false` を
/// 返し、呼び出し側は通常の行クリック処理へ進む。
///
/// 折りたたみは可視 index 空間そのものを変えるため、選択の追従は
/// [`reorder_with_selection`] と共用する。
pub(super) fn toggle_group_header_at(handle: HWND, x: i32, y: i32) -> bool {
    let Some(g) =
        (unsafe { state_mut(handle) }).and_then(|state| state.layouter.hit_test_group_header(x, y))
    else {
        return false;
    };
    reorder_with_selection(handle, |model| model.toggle_group_collapsed(g));
    true
}
