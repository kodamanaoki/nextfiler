use crate::application::item_model::ItemModel;
use crate::domain::file_system::FileItem;
use crate::domain::tag::TagColor;
use crate::presentation::components::address_bar::word_delete_range;
use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, StatusBarOperation,
    TabControlOperation, ToolbarOperation, TreeViewOperation,
};
use crate::presentation::components::toolbar::CommandContext;
use crate::presentation::components::view_factory::ViewFactory;
use crate::presentation::itemviews::columns::ColumnId;
use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode, ViewPlaceholder};
use crate::presentation::theme::Theme;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// `MockListView::apply_tip_thumbnail` が受けた `(安定 ID, 生ハンドル値)` の記録（#1435）。
pub type AppliedTipThumbnails = Arc<Mutex<Vec<(usize, Option<isize>)>>>;
/// `MockListView::take_pending_tip_thumbnail` が返す `(表示 index, 安定 ID)` の仕込み口（#1435）。
pub type PendingTipThumbnail = Arc<Mutex<Option<(usize, usize)>>>;

pub struct MockListView {
    pub handle: HWND,
    pub items: Arc<Mutex<Vec<String>>>,
    /// `set_model` で取り込んだ表示順の `FileItem`（#625 単一ソース化で `item_at`/`for_each_item`
    /// を提供するため保持する）。即時フィルター有効時は**可視分のみ**（本物のビューと同じ）。
    pub model_items: Arc<Mutex<Vec<FileItem>>>,
    /// `set_model` で取り込んだフィルター非適用の全 `FileItem`（#861）。フォルダー比較の相手側は
    /// 隠れている項目も含めて索引する必要があるため、可視分とは別に保持する。
    pub unfiltered_items: Arc<Mutex<Vec<FileItem>>>,
    pub calls: Arc<Mutex<Vec<String>>>,
    pub item_count: Arc<Mutex<i32>>,
    pub selected_index: Arc<Mutex<Option<i32>>>,
    pub checked_indices: Arc<Mutex<Vec<i32>>>,
    pub visible: Arc<Mutex<bool>>,
    /// `set_placeholder` で設定されたビュー内プレースホルダーの状態（#897）。実ビューと同じく
    /// 「最後に設定された値」を保持し、列挙のライフサイクルに沿って遷移したかを検証できる。
    pub placeholder: Arc<Mutex<ViewPlaceholder>>,
    /// `begin_inline_rename` が要求された表示 index（#899）。未要求は `None`。
    pub inline_rename_at: Arc<Mutex<Option<usize>>>,
    /// `begin_inline_rename` へ渡された初期テキストの上書き（#2414）。未要求・上書き無しは `None`。
    pub inline_rename_initial: Arc<Mutex<Option<String>>>,
    /// 中クリックされた行の表示 index（#1418）。実ビューは `WM_MBUTTONUP` で立てる値で、
    /// `take_pending_middle_click` が取り出すとクリアされる。テストはここへ仕込んでから
    /// `ILVN_MIDDLE_CLICK` を送る。
    pub pending_middle_click: Arc<Mutex<Option<usize>>>,
    /// インフォチップ用に生成を頼むサムネイルの `(表示 index, 安定 ID)`（#1435）。テストはここへ
    /// 仕込んでから `ILVN_TIP_THUMBNAIL_WANTED` を送る（または `request_tip_thumbnail` を呼ぶ）。
    pub pending_tip_thumbnail: PendingTipThumbnail,
    /// `apply_tip_thumbnail` で届いた `(安定 ID, 生ハンドル値)`（#1435）。`None` は「作れなかった」。
    pub tip_thumbnails: AppliedTipThumbnails,
    /// 内部 D&D のドロップ確定情報（#587）。`take_pending_drop` が取り出すとクリアされる。
    /// テストはここへ仕込んでから `ILVN_DROP` を送る（#2463）。
    pub pending_drop: Mutex<Option<crate::presentation::components::specs::PendingDrop>>,
    /// `take_pending_rename` が返す確定内容 `(表示 index, 新しい名前)`（#899）。テストはここへ
    /// 仕込んでから `ILVN_RENAME_COMMIT` を送る。
    pub pending_rename: Arc<Mutex<Option<(usize, String)>>>,
    /// `take_pending_advance` が返す隣の行の表示 index（#1453）。`Tab` での確定を模すときに
    /// [`Self::pending_rename`] と対で仕込む。
    pub pending_advance: Arc<Mutex<Option<usize>>>,
    /// 可視範囲の窓（表示 index の半開区間 `[start, end)`）。既定 `None`（#1116）。
    ///
    /// `None` は `viewport_range()` が `ViewportRange::default()`（空）を返す従来どおりの
    /// 振る舞いで、`ensure_visible` はスクロールを模さない。実ビューは行数分の窓しか持たず
    /// **プログラム的スクロールで窓が動く**ため、ロール解決の投入範囲を検証するテストは
    /// [`Self::set_viewport`] で窓を絞る。窓を持たせないと `viewport_range()` が常に
    /// `{0, 0}`＝先頭固定になり、実ビューでは起きる取りこぼし（#1116）がテストを素通りする
    /// （[`MockTreeView`] の窓と同じ趣旨）。
    ///
    /// `Box<dyn ListViewOperation>` へ入れた後は中を覗けないため、`inline_rename_at` と同じく
    /// 差し込む前にこのハンドルを複製して観測する。
    pub viewport: Arc<Mutex<Option<(usize, usize)>>>,
    /// 安定 ID の起点（既定 0 ＝表示 index 恒等）。`stable_id` / `for_each_item` はこの値を足した
    /// 値を返す（#1121）。
    ///
    /// 実モデルの安定 ID は source index（アリーナ index）で、保存済みソート適用後や
    /// `append_items` 後は**表示 index と一致しない**。恒等のままだと、呼び出し側が安定 ID の
    /// 代わりに表示 index を使ってしまう取り違え（#548 が避けた誤適用）がテストを素通りする。
    /// 非 0 を入れると両者が食い違う状況を作れる。
    pub stable_id_base: Arc<Mutex<usize>>,
    /// `set_visible_columns` で適用された可視カラム（#836/#1105）。`None` は未設定＝既定表示。
    /// 実ビューと同じく Name 必須・正準順へ正規化して保持し、レジストリの規則をテストからも
    /// 借りる（モックが独自規則を持つと本番と食い違う, #976）。
    pub visible_columns: Arc<Mutex<Option<Vec<ColumnId>>>>,
    /// 表示モード（#535）。既定は詳細（List）＝列を持つ状態。列トグルや「状態」列の解決ゲート
    /// （#1105）は List のときだけ効くため、既定を `None` にするとその配線がテストを素通りする。
    pub view_mode: Arc<Mutex<Option<ViewMode>>>,
    /// グリッドのアイコンサイズ段（#883）。既定は実ビューと同じ中サイズ。表示モードと同じく、
    /// Grid 以外のモードでも保持し続ける。
    pub icon_size: Arc<Mutex<IconSize>>,
    /// グループ表示の基準（#880）。既定はグループ化なし。実ビューではモデルが持つ状態だが、
    /// モックはモデルを保持しない（`set_model` で件数と名前へ畳む）ため、ここへ記録して
    /// 「ビューへ適用されたか」を観測できるようにする。
    pub group_role: Arc<Mutex<Option<crate::application::item_model::SortRole>>>,
    /// モデルへ適用されたソート（`set_sort`、#1480）。既定は名前・昇順。`group_role` と同じく
    /// モックはモデルを保持しないので、ここへ記録して「適用されたか」を観測する。
    pub sort: Arc<Mutex<crate::application::item_model::SortSpec>>,
    /// 最後に要求されたソート（`note_requested_sort`、#1480）。実ビューの `sort.requested`。
    pub requested_sort: Arc<Mutex<Option<crate::application::item_model::SortSpec>>>,
    /// `apply_resolved_cell_text` で反映された非同期セルテキスト（#1105）。キーは
    /// **(安定 ID, 列)** で実ビューの `cell_overrides` と同じ。空文字は削除として扱う。
    pub cell_texts: Arc<Mutex<HashMap<(usize, ColumnId), String>>>,
    /// `apply_cached_cell_text` で反映された永続キャッシュ（#1415）由来のセルテキスト。
    /// `cell_texts`（実測・resolved 側）とは別に持つ——実ビューの `stale` 印と対応し、
    /// テストは「キャッシュ由来として書かれたか」と「実測で上書きされたか」を区別して見る。
    pub cached_cells: Arc<Mutex<HashMap<(usize, ColumnId), String>>>,
    /// `apply_measured_sizes` で渡された計算済みフォルダーサイズ（#1426）。`(安定 ID, バイト数)`。
    pub measured_sizes: Arc<Mutex<Vec<(usize, u64)>>>,
    /// `apply_measured_sizes` が「並べ替えが起きた」と答えるか（#1426）。既定 `false`。
    ///
    /// 実ビューはモデルの現在のソートがサイズ列のときだけ `true` を返す。モックはモデルを
    /// 保持しないので、そのロールにいる状況は [`Self::set_measured_sizes_reorder`] で作る。
    pub measured_sizes_reorder: Arc<Mutex<bool>>,
    /// `set_model` で渡された実モデルそのもの（#1385）。メタデータ走査の比較キー
    /// （`unscanned_metadata_ids` / `apply_item_metadata`）と `set_sort` はこの実モデルへ当て、
    /// 「ソート指定にメタデータを含むときだけ並べ直す」実ビューと同じ振る舞いを保つ。
    /// 表示用の控え（`model_items` 等）は `set_model` 時点のまま動かさない。
    pub real_model: std::rc::Rc<RefCell<Option<Box<dyn ItemModel>>>>,
    /// `set_inactive_dim` で配られた減光量（#1429）。既定 0＝減光なし。
    ///
    /// `Box<dyn ListViewOperation>` へ入れた後は中を覗けないため、差し込む前にこのハンドルを
    /// 複製して観測する（`inline_rename_at` と同じ）。
    pub inactive_dim: Arc<Mutex<u8>>,
    /// 即時フィルター（#642）が掛かっているか。実ビューの `filter_active()` はモデルの
    /// `is_filtered()` そのものなので、`set_model` は渡されたモデルの値を、`set_filter` は
    /// 適用した照合語を写す（空白のみ・空は解除＝`NameMatcher::parse` と同じ扱い）。
    ///
    /// トレイトの既定（常に `false`）のままにすると、フィルター中かどうかで分岐する経路
    /// （#1442 の「上へ」2 段階）がモック越しでは**常に非フィルター側**を通り、実装を壊しても
    /// テストが緑のままになる。
    pub filtered: Arc<Mutex<bool>>,
    /// `set_search_highlight` で配られた照合器（#1469 M2）。既定 `None`。
    ///
    /// `inactive_dim` と同じ理由（`Box<dyn ListViewOperation>` へ入れた後は中を覗けない）で
    /// 差し込む前にこのハンドルを複製して観測する。
    pub search_highlight:
        Arc<Mutex<Option<Arc<crate::application::incremental_matcher::IncrementalMatcher>>>>,
    /// `set_search_highlight` で配られた `marked_only`（#2293 M2）。既定 `false`。
    pub search_highlight_marked_only: Arc<Mutex<bool>>,
    /// `folder_index_at` が返す表示 index（#2745）。座標は見ない。既定 `None`（余白・ファイル行）。
    pub folder_hit: Arc<Mutex<Option<usize>>>,
}

impl MockListView {
    pub fn new() -> Self {
        Self {
            handle: HWND(null_mut()),
            items: Arc::new(Mutex::new(Vec::new())),
            model_items: Arc::new(Mutex::new(Vec::new())),
            folder_hit: Arc::new(Mutex::new(None)),
            unfiltered_items: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
            item_count: Arc::new(Mutex::new(0)),
            selected_index: Arc::new(Mutex::new(None)),
            checked_indices: Arc::new(Mutex::new(Vec::new())),
            visible: Arc::new(Mutex::new(true)),
            placeholder: Arc::new(Mutex::new(ViewPlaceholder::None)),
            inline_rename_at: Arc::new(Mutex::new(None)),
            inline_rename_initial: Arc::new(Mutex::new(None)),
            pending_middle_click: Arc::new(Mutex::new(None)),
            pending_tip_thumbnail: Arc::new(Mutex::new(None)),
            tip_thumbnails: Arc::new(Mutex::new(Vec::new())),
            pending_drop: Mutex::new(None),
            pending_rename: Arc::new(Mutex::new(None)),
            pending_advance: Arc::new(Mutex::new(None)),
            viewport: Arc::new(Mutex::new(None)),
            stable_id_base: Arc::new(Mutex::new(0)),
            visible_columns: Arc::new(Mutex::new(None)),
            view_mode: Arc::new(Mutex::new(Some(ViewMode::List))),
            icon_size: Arc::new(Mutex::new(IconSize::default())),
            group_role: Arc::new(Mutex::new(None)),
            sort: Arc::new(Mutex::new(Default::default())),
            requested_sort: Arc::new(Mutex::new(None)),
            cell_texts: Arc::new(Mutex::new(HashMap::new())),
            cached_cells: Arc::new(Mutex::new(HashMap::new())),
            measured_sizes: Arc::new(Mutex::new(Vec::new())),
            measured_sizes_reorder: Arc::new(Mutex::new(false)),
            real_model: std::rc::Rc::new(RefCell::new(None)),
            inactive_dim: Arc::new(Mutex::new(0)),
            filtered: Arc::new(Mutex::new(false)),
            search_highlight: Arc::new(Mutex::new(None)),
            search_highlight_marked_only: Arc::new(Mutex::new(false)),
        }
    }

    /// 表示モードを固定する（#535）。列を持つのは詳細（List）だけなので、列トグルや
    /// 「状態」列の解決ゲート（#1105）を検証するテストはここを使い分ける。
    pub fn set_mode(&self, mode: Option<ViewMode>) {
        *self.view_mode.lock().unwrap() = mode;
    }

    /// 安定 ID を「表示 index + `base`」にする（#1121）。表示 index と安定 ID を意図的に食い違わせ、
    /// 呼び出し側がどちらをキーに使っているかをテストで固定するために使う。
    pub fn set_stable_id_base(&self, base: usize) {
        *self.stable_id_base.lock().unwrap() = base;
    }

    /// 計算済みフォルダーサイズの反映（#1426）で並べ替えが起きる状態にする。実ビューは現在の
    /// ソートがサイズ列のときだけ並べ替えるので、その分岐の呼び出し側（`roles_updater` の
    /// 再 seed）を検証するテストはこれを立てる。
    pub fn set_measured_sizes_reorder(&self, reorder: bool) {
        *self.measured_sizes_reorder.lock().unwrap() = reorder;
    }

    /// 実モデルがあれば、`checked_indices` を写した `SelectionManager` に `f` を当てて書き戻す。
    fn with_real_selection(
        &self,
        f: impl FnOnce(
            &mut crate::presentation::itemviews::selection_manager::SelectionManager,
            &dyn ItemModel,
        ),
    ) {
        let guard = self.real_model.borrow();
        let Some(model) = guard.as_deref() else {
            return;
        };
        let mut sel = crate::presentation::itemviews::selection_manager::SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        f(&mut sel, model);
        *self.checked_indices.lock().unwrap() = sel
            .checked_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect();
    }

    /// 実モデルの現在の表示順の名前（#1385）。`set_sort` / `apply_item_metadata` による並べ替えを
    /// 観測する。`model_items` は `set_model` 時点の順のままなので、並びはこちらで見る。
    pub fn real_model_names(&self) -> Vec<String> {
        let guard = self.real_model.borrow_mut();
        let Some(model) = guard.as_deref() else {
            return Vec::new();
        };
        (0..model.count())
            .filter_map(|i| model.item_at(i).map(|item| item.name.clone()))
            .collect()
    }

    /// 可視範囲を表示 index の半開区間 `[start, end)` に固定する（#1116）。以後
    /// `viewport_range()` はこの窓を返し、`ensure_visible` は実ビューの `offset_to_reveal` と
    /// 同じく対象行が入るまで窓をずらす。
    pub fn set_viewport(&self, start: usize, end: usize) {
        *self.viewport.lock().unwrap() = Some((start, end));
    }
}

impl Default for MockListView {
    fn default() -> Self {
        Self::new()
    }
}

impl ListViewOperation for MockListView {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn set_visible(&self, visible: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_visible({})", visible));
        *self.visible.lock().unwrap() = visible;
    }
    fn set_columns(&self, _: &Theme) {
        self.calls.lock().unwrap().push("set_columns".to_string());
    }
    fn update_column_headers(&self, _: &Theme) {
        self.calls
            .lock()
            .unwrap()
            .push("update_column_headers".to_string());
    }
    /// 支援技術向けの名前の載せ直し（#1667）。実ビューは `SetWindowTextW` を呼ぶだけなので、
    /// モックは呼ばれたことだけを記録する。
    fn apply_accessible_name(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("apply_accessible_name".to_string());
    }
    fn set_model(&self, model: Box<dyn ItemModel>) {
        // 一覧反映: 旧状態をクリアし、モデルから件数・表示名・FileItem を取り込む。
        self.calls.lock().unwrap().push("set_model".to_string());
        // 実ビューと同じく、新しい一覧ではソートの要求を捨て、並びは渡されたモデルの指定に従う
        // （保存済みソートを適用したモデルなら、その指定。#1385: 保存済みのメタデータソートで
        // 全件走査が起きるかを `current_sort` 越しに見るため）。
        *self.requested_sort.lock().unwrap() = None;
        *self.sort.lock().unwrap() = model.sort_spec();
        // グループ基準もモデルの指定に従う（実ビューの `group_role()` はモデルを読む。#2570: 保存済みの
        // メタデータのグループ化で全件走査が起きるかを `group_role` 越しに見るため）。
        *self.group_role.lock().unwrap() = model.group_role();
        let mut items = self.items.lock().unwrap();
        let mut model_items = self.model_items.lock().unwrap();
        items.clear();
        model_items.clear();
        for i in 0..model.count() {
            if let Some(roles) = model.data(i) {
                items.push(roles.name);
            }
            if let Some(item) = model.item_at(i) {
                model_items.push(item.clone());
            }
        }
        // フィルター非適用の全項目も別に控える（#861 フォルダー比較の相手側用）。
        let mut unfiltered = self.unfiltered_items.lock().unwrap();
        unfiltered.clear();
        model.for_each_unfiltered(&mut |item| unfiltered.push(item.clone()));
        *self.item_count.lock().unwrap() = model.count() as i32;
        // 実ビューと同じく、一覧を差し替えたら選択・フォーカスは**先頭行**へ落ちる
        // （`ItemListView::set_model` の `selection.reset()` → `select_single(0)`）。ここを `None`
        // にしていたため、ストリーミング初回バッチが選択を潰す #1049 の不具合をテストで
        // 再現できていなかった。0 件のときだけ選択なし。
        *self.selected_index.lock().unwrap() = (model.count() > 0).then_some(0);
        self.checked_indices.lock().unwrap().clear();
        // スクロールも実ビューと同じく先頭へ戻す（`ItemListView::set_model` の
        // `set_scroll_offset(0)`）。戻さないと、再列挙でスクロール位置が失われる #1407 の不具合が
        // モック越しでは起きず、復元を消しても緑のままになる。
        {
            let mut viewport = self.viewport.lock().unwrap();
            if let Some((start, end)) = *viewport {
                *viewport = Some((0, end.saturating_sub(start)));
            }
        }
        // 実ビューの `filter_active()` はモデルの `is_filtered()` を読むだけなので、ここで写す。
        *self.filtered.lock().unwrap() = model.is_filtered();
        drop(items);
        drop(model_items);
        drop(unfiltered);
        *self.real_model.borrow_mut() = Some(model);
    }
    fn append_streaming_batch(&self, items: Vec<FileItem>) {
        // 実ビュー（#533）と同じく**到着順のまま末尾へ追記**し、件数だけ増やす（選択・可視範囲の
        // 窓は動かさない）。既定の no-op のままにすると、後続バッチの行がロール解決層へ登録されない
        // 取りこぼし（#1121）がテストを素通りする。
        self.calls
            .lock()
            .unwrap()
            .push(format!("append_streaming_batch({})", items.len()));
        let mut names = self.items.lock().unwrap();
        let mut model_items = self.model_items.lock().unwrap();
        let mut unfiltered = self.unfiltered_items.lock().unwrap();
        for item in items {
            names.push(item.name.clone());
            unfiltered.push(item.clone());
            model_items.push(item);
        }
        *self.item_count.lock().unwrap() = model_items.len() as i32;
    }
    fn total_item_count(&self) -> usize {
        // 実ビュー（`ItemListView::total_item_count` → `ItemModel::total_count`）と同じく、
        // **フィルターを無視した `..` 以外の全件数**。トレイトの既定（常に 0）のままにすると、
        // 件数を材料にする経路——自動更新の項目数閾値（#1375）やステータスバーの「N / M」——が
        // モック越しでは常に 0 件のフォルダーを見ることになり、実装を壊しても緑のまま通る
        // （#1104 の「モックが実ビューより優しい」型）。
        self.unfiltered_items
            .lock()
            .unwrap()
            .iter()
            .filter(|item| item.file_type != crate::domain::file_system::FileType::ParentDir)
            .count()
    }
    fn item_at(&self, index: usize) -> Option<FileItem> {
        self.model_items.lock().unwrap().get(index).cloned()
    }
    fn folder_index_at(&self, _x: i32, _y: i32) -> Option<usize> {
        *self.folder_hit.lock().unwrap()
    }
    fn metadata_at(&self, index: usize) -> Option<crate::application::item_model::MetadataKey> {
        // 値は実モデル（表示順）から、項目は `model_items`（`set_model` 時点の順）から引くので、
        // 実モデルを並べ替えたテストでは同じ index が別の行を指しうる。行が食い違うときは値を
        // 返さない（項目と別の行の値を組ませない——取り違えは「未走査」として表に出る）。
        let path = self.model_items.lock().unwrap().get(index)?.path.clone();
        let model = self.real_model.borrow();
        let model = model.as_deref()?;
        if model.item_at(index).map(|item| &item.path) != Some(&path) {
            return None;
        }
        model.metadata_at(index).cloned()
    }
    fn stable_id(&self, index: usize) -> Option<usize> {
        // 安定 ID は表示 index + `stable_id_base`（既定 0 ＝恒等）。既定の `None` を返したままだと、
        // 呼び出し側の `unwrap_or(i)` フォールバックに隠れて安定 ID の取り違えが観測できない。
        let base = *self.stable_id_base.lock().unwrap();
        (index < self.model_items.lock().unwrap().len()).then(|| index + base)
    }
    fn for_each_unfiltered_item_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        // フィルターで隠れた行も渡す。実モデルがあればその安定 ID（source index）で、無ければ
        // `set_model` 時の全項目を表示 index + `stable_id_base` で渡す。
        if let Some(model) = self.real_model.borrow_mut().as_deref() {
            model.for_each_unfiltered_with_id(f);
            return;
        }
        let base = *self.stable_id_base.lock().unwrap();
        for (i, item) in self.unfiltered_items.lock().unwrap().iter().enumerate() {
            f(i + base, item);
        }
    }
    fn for_each_item(&self, f: &mut dyn FnMut(usize, usize, &FileItem)) {
        // 即時フィルター中は実モデルの可視行だけを渡す（実ビューと同じ。#1385）。
        if *self.filtered.lock().unwrap()
            && let Some(model) = self.real_model.borrow_mut().as_deref()
        {
            for i in 0..model.count() {
                if let (Some(id), Some(item)) = (model.stable_id(i), model.item_at(i)) {
                    f(i, id, item);
                }
            }
            return;
        }
        // 安定 ID（実モデルの source index 相当）は表示 index + `stable_id_base` で渡す。
        let base = *self.stable_id_base.lock().unwrap();
        for (i, item) in self.model_items.lock().unwrap().iter().enumerate() {
            f(i, i + base, item);
        }
    }
    /// 即時フィルター（#642）の適用/解除。実ビューと同じく、空・空白のみは解除として扱う
    /// （`NameMatcher::parse` の規約）。隠れる行そのものは模さず、掛かっているかだけを持つ。
    fn set_filter(&self, query: Option<&str>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_filter({query:?})"));
        if let Some(flat) = self
            .real_model
            .borrow_mut()
            .as_deref_mut()
            .and_then(|m| m.as_flat_mut())
        {
            flat.set_filter(query);
        }
        *self.filtered.lock().unwrap() = query.map(str::trim).is_some_and(|q| !q.is_empty());
    }
    fn filter_active(&self) -> bool {
        *self.filtered.lock().unwrap()
    }
    /// 保持フィルター（#1347）用の適用（#2229）。フォルダー免除の効果までは模さず（隠れる行
    /// そのものは模さない方針に合わせる）、`set_filter` と区別できる記録だけを残す。
    fn set_held_filter(&self, query: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_held_filter({query:?})"));
        if let Some(flat) = self
            .real_model
            .borrow_mut()
            .as_deref_mut()
            .and_then(|m| m.as_flat_mut())
        {
            flat.set_filter_keeping_dirs(query);
        }
        *self.filtered.lock().unwrap() = !query.trim().is_empty();
    }
    /// パターン一括マーク（#860）。どの一覧に届いたかを記録し、実モデル（`real_model`）があれば
    /// 本番（[`ItemListController::on_mark_by_pattern`]）へ委譲してチェックも動かす（#2578:
    /// メタデータ条件の待ちが解けたとき、どの行にマークが付いたかを見る）。
    ///
    /// [`ItemListController::on_mark_by_pattern`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_mark_by_pattern
    fn mark_by_pattern(&self, spec: &crate::application::mark_pattern::MarkPatternSpec) {
        use crate::presentation::itemviews::controller::ItemListController;
        self.calls
            .lock()
            .unwrap()
            .push("mark_by_pattern".to_string());
        self.with_real_selection(|sel, model| {
            ItemListController::on_mark_by_pattern(sel, model, spec)
        });
    }
    /// パターン一括マークのトグル（#860）。[`mark_by_pattern`](Self::mark_by_pattern) と同じく、
    /// 実モデルがあれば本番へ委譲する（呼び出しの記録は残さない）。
    fn toggle_mark_by_pattern(&self, spec: &crate::application::mark_pattern::MarkPatternSpec) {
        use crate::presentation::itemviews::controller::ItemListController;
        self.with_real_selection(|sel, model| {
            ItemListController::on_toggle_mark_by_pattern(sel, model, spec)
        });
    }
    fn for_each_unfiltered_item(&self, f: &mut dyn FnMut(&FileItem)) {
        // 可視分（`model_items`）ではなく `set_model` 時に控えた全項目を返す。フィルター済みの
        // モデルを渡したテストで、両者の食い違いがそのまま観測できる。
        for item in self.unfiltered_items.lock().unwrap().iter() {
            f(item);
        }
    }
    /// インラインリネーム（#899）の開始要求を記録し、開始できたことにする。呼ばれたか / どの
    /// 行かを `inline_rename_at` で検証できる（`..` では**そもそも呼ばれない**ことも見たい）。
    fn begin_inline_rename(&self, index: usize, initial: Option<&str>) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(format!("begin_inline_rename({index})"));
        *self.inline_rename_at.lock().unwrap() = Some(index);
        *self.inline_rename_initial.lock().unwrap() = initial.map(str::to_string);
        true
    }
    fn take_pending_middle_click(&self) -> Option<usize> {
        self.pending_middle_click.lock().unwrap().take()
    }
    fn take_pending_tip_thumbnail(&self) -> Option<(usize, usize)> {
        self.pending_tip_thumbnail.lock().unwrap().take()
    }
    fn apply_tip_thumbnail(
        &self,
        source_id: usize,
        thumb: Option<Box<dyn crate::application::roles_updater::ThumbBitmap>>,
    ) {
        self.tip_thumbnails
            .lock()
            .unwrap()
            .push((source_id, thumb.map(|t| t.hbitmap())));
    }
    fn take_pending_drop(&self) -> Option<crate::presentation::components::specs::PendingDrop> {
        self.pending_drop.lock().unwrap().take()
    }
    fn take_pending_rename(&self) -> Option<(usize, String)> {
        self.pending_rename.lock().unwrap().take()
    }
    fn take_pending_advance(&self) -> Option<usize> {
        self.pending_advance.lock().unwrap().take()
    }
    fn set_placeholder(&self, placeholder: ViewPlaceholder) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_placeholder({:?})", placeholder));
        *self.placeholder.lock().unwrap() = placeholder;
    }
    /// 自然順ソートの切り替え（#1357）。モックはモデルを保持しない（`set_model` で表示順の
    /// スナップショットだけ控える）ので並べ替えは再現せず、**呼ばれたことだけ**記録する。
    /// 並べ替えの中身は `FileItemModel::set_natural_sort` 側のテストが受け持つ。
    fn set_natural_sort(&self, natural: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_natural_sort({natural})"));
    }
    /// 常時オートフィット（#1829）の合わせ直し要求。実際の合わせ直しは実ウィンドウが要るので、
    /// **呼ばれたことだけ**記録する（幅の決まり方は `autofit` 側のテストが受け持つ）。
    fn request_auto_fit(&self) {
        self.calls.lock().unwrap().push("request_auto_fit".into());
    }
    /// 列の自動非表示（#1422）の判定し直し。実際の判定は実ウィンドウが要るので、**呼ばれた
    /// ことだけ**記録する（判定規則は `auto_hide` 側のテストが受け持つ）。
    fn refresh_column_layout(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("refresh_column_layout".into());
    }
    /// 保存済み列幅（#834）の適用。設定を off へ戻したときの引き直し（#1829）が
    /// **どのタブへ、どの値で**届いたかを見るため、列名と幅まで記録する。
    fn apply_saved_column_widths(&self, widths: &std::collections::BTreeMap<String, i32>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("apply_saved_column_widths({widths:?})"));
    }
    /// 計算済みフォルダーサイズの比較キーへの反映（#1426）。並べ替えの中身は
    /// `FileItemModel::set_measured_sizes` 側のテストが受け持つので、モックは渡された値を
    /// 控え、並べ替えの有無は [`MockListView::set_measured_sizes_reorder`] の設定で答える。
    fn apply_measured_sizes(&self, sizes: &[(usize, u64)]) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(format!("apply_measured_sizes({sizes:?})"));
        self.measured_sizes.lock().unwrap().extend_from_slice(sizes);
        *self.measured_sizes_reorder.lock().unwrap()
    }
    /// 走査していない行の安定 ID（#1385）。実モデルへ問い合わせる。
    fn unscanned_metadata_ids(&self) -> Vec<usize> {
        self.real_model
            .borrow_mut()
            .as_deref()
            .and_then(|m| m.as_flat())
            .map(|flat| flat.unscanned_metadata_ids())
            .unwrap_or_default()
    }
    /// 走査したメタデータの比較キーへの反映（#1385）。実モデルへ当て、行の並びが変わったかを返す
    /// （実ビューと同じく、見出しだけの変化は `false`）。
    fn apply_item_metadata(
        &self,
        entries: &[(
            usize,
            Option<Arc<crate::domain::item_metadata::ItemMetadata>>,
        )],
    ) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(format!("apply_item_metadata({})", entries.len()));
        self.real_model
            .borrow_mut()
            .as_deref_mut()
            .and_then(|m| m.as_flat_mut())
            .is_some_and(|flat| {
                flat.set_item_metadata(entries.iter().cloned())
                    == crate::application::item_model::ViewChange::Rows
            })
    }
    /// キャッシュ由来（stale）のサイズ列上書きの取り消し（#2327）。SIZE 列の `cached_cells` に
    /// あった `source_ids` だけを除き、比較キーの控え（`measured_sizes`）からも同じ行を除く
    /// （実ビューが stale でない上書きに触らないのと同じく、`cell_texts` の行は対象外）。並べ替えの
    /// 有無は [`apply_measured_sizes`](Self::apply_measured_sizes) と同じ設定で答える。
    fn discard_cached_sizes(&self, source_ids: &[usize]) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(format!("discard_cached_sizes({source_ids:?})"));
        let mut cells = self.cached_cells.lock().unwrap();
        let cleared: Vec<usize> = source_ids
            .iter()
            .copied()
            .filter(|&id| {
                cells
                    .remove(&(id, crate::presentation::itemviews::columns::SIZE))
                    .is_some()
            })
            .collect();
        if cleared.is_empty() {
            return false;
        }
        self.measured_sizes
            .lock()
            .unwrap()
            .retain(|(id, _)| !cleared.contains(id));
        *self.measured_sizes_reorder.lock().unwrap()
    }
    fn apply_resolved_icon(&self, index: usize, icon: crate::application::item_model::IconRef) {
        self.calls.lock().unwrap().push(format!(
            "apply_resolved_icon({}, {}, overlay={})",
            index, icon.index, icon.overlay
        ));
    }
    fn apply_resolved_cell_text(&self, source_id: usize, column: ColumnId, text: String) {
        self.calls.lock().unwrap().push(format!(
            "apply_resolved_cell_text({}, {}, {:?})",
            source_id,
            column.as_str(),
            text
        ));
        // 実ビューと同じく、空文字は「値なし」としてエントリを消す。
        let mut cells = self.cell_texts.lock().unwrap();
        if text.is_empty() {
            cells.remove(&(source_id, column));
        } else {
            cells.insert((source_id, column), text);
        }
    }
    /// 永続キャッシュ（#1415）から復元した値の反映。実測（`apply_resolved_cell_text`）とは
    /// 別のハンドル（`cached_cells`）へ控える——実ビューの `stale` 印に相当し、テストは
    /// 「キャッシュ由来として書かれたか」を実測側と区別して見る。
    fn apply_cached_cell_text(&self, source_id: usize, column: ColumnId, text: String) {
        self.calls.lock().unwrap().push(format!(
            "apply_cached_cell_text({}, {}, {:?})",
            source_id,
            column.as_str(),
            text
        ));
        let mut cells = self.cached_cells.lock().unwrap();
        if text.is_empty() {
            cells.remove(&(source_id, column));
        } else {
            cells.insert((source_id, column), text);
        }
    }
    fn view_mode(&self) -> Option<ViewMode> {
        *self.view_mode.lock().unwrap()
    }
    fn set_view_mode(&self, mode: ViewMode) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_view_mode({:?})", mode));
        *self.view_mode.lock().unwrap() = Some(mode);
    }
    fn icon_size(&self) -> Option<IconSize> {
        Some(*self.icon_size.lock().unwrap())
    }
    fn set_icon_size(&self, size: IconSize) -> Vec<usize> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_icon_size({:?})", size));
        *self.icon_size.lock().unwrap() = size;
        // モックはサムネイル LRU を持たないので破棄キーは無い。
        Vec::new()
    }
    fn group_role(&self) -> Option<crate::application::item_model::SortRole> {
        *self.group_role.lock().unwrap()
    }
    fn filter_reads_metadata(&self) -> bool {
        self.real_model
            .borrow()
            .as_deref()
            .is_some_and(|m| m.filter_reads_metadata())
    }
    fn mark_awaits_metadata(&self) -> bool {
        self.real_model
            .borrow()
            .as_deref()
            .is_some_and(crate::application::item_model::has_unscanned_visible_row)
    }
    fn set_sort(&self, spec: crate::application::item_model::SortSpec) {
        // 単一キーは従来どおり `set_sort(Role, desc)`、副キーがあれば全キーを並べる。
        let keys = spec
            .keys()
            .iter()
            .map(|(role, descending)| format!("{role:?}:{descending}"))
            .collect::<Vec<_>>();
        let (role, descending) = spec.primary();
        let text = if spec.secondary().is_empty() {
            format!("set_sort({role:?}, {descending})")
        } else {
            format!("set_sort([{}])", keys.join(", "))
        };
        self.calls.lock().unwrap().push(text);
        *self.sort.lock().unwrap() = spec;
        if let Some(model) = self.real_model.borrow_mut().as_deref_mut() {
            model.set_sort(spec);
        }
    }
    fn current_sort(&self) -> crate::application::item_model::SortSpec {
        self.requested_sort
            .lock()
            .unwrap()
            .unwrap_or(*self.sort.lock().unwrap())
    }
    fn note_requested_sort(&self, spec: crate::application::item_model::SortSpec) {
        *self.requested_sort.lock().unwrap() = Some(spec);
    }
    fn forget_requested_sort(&self) {
        *self.requested_sort.lock().unwrap() = None;
    }
    #[cfg(test)]
    fn model_sort(&self) -> Option<crate::application::item_model::SortSpec> {
        Some(*self.sort.lock().unwrap())
    }
    fn set_group_role(&self, role: Option<crate::application::item_model::SortRole>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_group_role({:?})", role));
        *self.group_role.lock().unwrap() = role;
        // 実ビューと同じくモデルへも当てる（`set_sort` と同じ扱い。#2570: 走査完了での組み直しを
        // 実モデルのグループ境界で見るため）。
        if let Some(model) = self.real_model.borrow_mut().as_deref_mut() {
            model.set_group_role(role);
        }
    }
    fn set_visible_columns(&self, columns: Option<Vec<ColumnId>>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_visible_columns({:?})", columns));
        // 正規化規則（Name 必須・正準順・場所列除外）は実ビューと同じレジストリから借りる。
        *self.visible_columns.lock().unwrap() = columns.map(|set| {
            crate::presentation::itemviews::columns::toggleable_columns()
                .filter(|c| *c == crate::presentation::itemviews::columns::NAME || set.contains(c))
                .collect()
        });
    }
    fn visible_columns(&self) -> Vec<ColumnId> {
        self.visible_columns
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| crate::presentation::itemviews::columns::default_columns().collect())
    }
    fn get_selected_item_index(&self) -> Option<i32> {
        *self.selected_index.lock().unwrap()
    }
    fn get_selected_item_indices(&self) -> Vec<i32> {
        self.checked_indices.lock().unwrap().clone()
    }
    fn get_focused_item_index(&self) -> Option<i32> {
        *self.selected_index.lock().unwrap()
    }
    fn ensure_visible(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("ensure_visible({})", index));
        // 窓を持たせたテストでは実ビューと同じくスクロールを模す（#1116）。窓の行数は保ったまま、
        // 対象行が入る最小の移動だけを行う（`Layouter::offset_to_reveal` 相当）。
        let index = index.max(0) as usize;
        let mut viewport = self.viewport.lock().unwrap();
        if let Some((start, end)) = *viewport {
            let rows = end.saturating_sub(start);
            if rows == 0 {
                return;
            }
            if index < start {
                *viewport = Some((index, index + rows));
            } else if index >= end {
                let new_start = index + 1 - rows;
                *viewport = Some((new_start, new_start + rows));
            }
        }
    }
    /// 現在の可視範囲（#1116）。窓未設定なら従来どおり空（`ViewportRange::default()`）。
    /// 設定済みなら件数でクランプした窓を返す（実ビューも件数を超えた行は見せない）。
    fn viewport_range(&self) -> crate::application::roles_updater::ViewportRange {
        let Some((start, end)) = *self.viewport.lock().unwrap() else {
            return crate::application::roles_updater::ViewportRange::default();
        };
        let count = self.model_items.lock().unwrap().len();
        crate::application::roles_updater::ViewportRange {
            start: start.min(count),
            end: end.min(count),
        }
    }
    fn set_selected_item(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_selected_item({})", index));
        *self.selected_index.lock().unwrap() = Some(index);
    }
    fn get_item_count(&self) -> i32 {
        *self.item_count.lock().unwrap()
    }
    fn is_selected(&self, index: i32) -> bool {
        self.checked_indices.lock().unwrap().contains(&index)
    }
    fn toggle_selection(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("toggle_selection({})", index));
        let mut checked = self.checked_indices.lock().unwrap();
        if checked.contains(&index) {
            checked.retain(|&x| x != index);
        } else {
            checked.push(index);
        }
    }
    fn select_all(&self, select: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("select_all({})", select));
        let mut checked = self.checked_indices.lock().unwrap();
        checked.clear();
        if select {
            for i in 1..*self.item_count.lock().unwrap() {
                checked.push(i);
            }
        }
    }
    fn remove_selection_and_focus(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove_selection_and_focus({})", index));
    }
    fn has_any_checked(&self) -> bool {
        !self.checked_indices.lock().unwrap().is_empty()
    }
    fn single_checked_index(&self) -> Option<usize> {
        let checked = self.checked_indices.lock().unwrap();
        match checked.as_slice() {
            [only] => usize::try_from(*only).ok(),
            _ => None,
        }
    }
    /// チェック中の行の実体パス（#1407）。実ビューと同じく**表示中の行**から引く。
    fn checked_paths(&self) -> Vec<std::path::PathBuf> {
        let items = self.model_items.lock().unwrap();
        self.checked_indices
            .lock()
            .unwrap()
            .iter()
            .filter_map(|&i| items.get(usize::try_from(i).ok()?))
            .map(|item| item.path.clone())
            .collect()
    }
    /// パスで指定された行だけをチェックした状態にする（#1407）。
    ///
    /// **判定は本番（[`ItemListController::on_set_checks_by_path`]）へ委譲する。** ここへ同じ
    /// 規則を書き写すと、本番のキーを名前へ戻すような変更をモック越しのテストが素通りさせる
    /// （実際に PR#1648 レビュー P2 の対照で、純粋部だけが赤くなりここは緑のままだった）。
    ///
    /// [`ItemListController::on_set_checks_by_path`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_set_checks_by_path
    fn set_checks_by_path(&self, paths: &std::collections::HashSet<std::path::PathBuf>) {
        use crate::presentation::itemviews::controller::ItemListController;
        use crate::presentation::itemviews::selection_manager::SelectionManager;

        self.calls
            .lock()
            .unwrap()
            .push("set_checks_by_path".to_string());
        let items = self.model_items.lock().unwrap().clone();
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        ItemListController::on_set_checks_by_path(&mut sel, &model, paths);
        *self.checked_indices.lock().unwrap() = sel
            .checked_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect();
    }
    /// スクロール位置（#1407）。モックは px ではなく**可視範囲の窓の先頭行**で模す
    /// （`ensure_visible` が窓をずらす単位と揃える）。窓を持たせていなければ常に 0。
    fn scroll_offset(&self) -> i32 {
        self.viewport
            .lock()
            .unwrap()
            .map_or(0, |(start, _)| start as i32)
    }
    fn set_scroll_offset(&self, offset: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_scroll_offset({})", offset));
        let start = offset.max(0) as usize;
        let mut viewport = self.viewport.lock().unwrap();
        if let Some((old_start, end)) = *viewport {
            let rows = end.saturating_sub(old_start);
            *viewport = Some((start, start + rows));
        }
    }
    /// チェック中の行の名前（#1459 M3）。実ビューと同じく**表示中の行**から引く。
    ///
    /// **採取は本番（[`ItemListController::checked_names`]）へ委譲する**（`mark_by_names` と
    /// 同じ方針。モックが独自に書き写すと、本番の規則を変えてもモック越しのテストが素通りする）。
    ///
    /// [`ItemListController::checked_names`]:
    ///     crate::presentation::itemviews::controller::ItemListController::checked_names
    fn checked_names(&self) -> Vec<String> {
        use crate::presentation::itemviews::controller::ItemListController;
        use crate::presentation::itemviews::selection_manager::SelectionManager;

        let items = self.model_items.lock().unwrap().clone();
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        ItemListController::checked_names(&sel, &model)
    }
    /// 名前キーが載っている表示中の行を加算でチェックする（#1459 M3）。
    ///
    /// **判定は本番（[`ItemListController::on_mark_by_names`]）へ委譲する**（`set_checks_by_path`
    /// と同じ方針。モックが独自に書き写すと、本番の規則を変えてもモック越しのテストが素通りする）。
    ///
    /// [`ItemListController::on_mark_by_names`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_mark_by_names
    fn mark_by_names(
        &self,
        keys: &std::collections::HashSet<String>,
        case: crate::domain::file_system::NameEquivalence,
    ) -> usize {
        use crate::presentation::itemviews::controller::ItemListController;
        use crate::presentation::itemviews::selection_manager::SelectionManager;

        self.calls.lock().unwrap().push("mark_by_names".to_string());
        let items = self.model_items.lock().unwrap().clone();
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        let matched = ItemListController::on_mark_by_names(&mut sel, &model, keys, case);
        *self.checked_indices.lock().unwrap() = sel
            .checked_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect();
        matched
    }
    /// 表示順インデックスが載っている行を加算でチェックする（#2293、検索中の全マーク）。
    ///
    /// **判定は本番（[`ItemListController::on_mark_indices`]）へ委譲する**（`mark_by_names`
    /// と同じ方針）。
    ///
    /// [`ItemListController::on_mark_indices`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_mark_indices
    fn mark_indices(&self, indices: &[usize]) -> usize {
        use crate::presentation::itemviews::controller::ItemListController;
        use crate::presentation::itemviews::selection_manager::SelectionManager;

        self.calls.lock().unwrap().push("mark_indices".to_string());
        let items = self.model_items.lock().unwrap().clone();
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        let matched = ItemListController::on_mark_indices(&mut sel, &model, indices);
        *self.checked_indices.lock().unwrap() = sel
            .checked_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect();
        matched
    }
    fn mark_by_compare(
        &self,
        other: &crate::application::folder_compare::FolderIndex,
        criteria: crate::application::folder_compare::CompareCriteria,
    ) {
        // 本番（`ItemListController::on_mark_by_compare`）と同じく `..` を除外し、既存の
        // チェックを保持したまま該当分を足す。
        self.calls
            .lock()
            .unwrap()
            .push("mark_by_compare".to_string());
        let items = self.model_items.lock().unwrap();
        let mut checked = self.checked_indices.lock().unwrap();
        for (i, item) in items.iter().enumerate() {
            if item.file_type == crate::domain::file_system::FileType::ParentDir {
                continue;
            }
            let index = i as i32;
            if other.diff_of(item).matches(criteria) && !checked.contains(&index) {
                checked.push(index);
            }
        }
    }
    fn clear_all_selection_and_focus(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("clear_all_selection_and_focus".to_string());
    }
    /// 選択の要約（#680 / #2424）。**操作の対象と同じ集合**を数える——チェック
    /// （`checked_indices`）が 1 件でもあればそれ、無ければフォーカス行（`selected_index`、
    /// モックの [`get_focused_item_index`](Self::get_focused_item_index) と同じ値）の 1 件。
    ///
    /// 実ビューの [`ItemListView::selection_summary`] と同じ規則で、`Pane::get_selected_file_items`
    /// が操作へ渡す集合とも一致する。#2424 より前はハイライトだけを数えていた（5 行マークしても
    /// 「1 個選択」）。ここを旧規則のままにすると、モック越しのテストだけが別の量を見る。
    ///
    /// **畳み込みは本番（[`summarize_selection`]）へ委譲する。** `..` を落とすか・サイズを
    /// ディレクトリ以外だけ足すかといった規則をここへ書き写すと、本番の規則を変えたときに
    /// モック越しのテストが素通りする（`set_checks_by_path` と同じ方針）。
    ///
    /// **呼ばれたことを記録する。** ステータスバー Part 0 の合成は必ずここを通るため、実 Win32 の
    /// ステータスバーを持てないテストからは、この記録が「Part 0 を組み立て直したか」の観測点に
    /// なる（#1667 のロケール切替）。
    ///
    /// [`ItemListView::selection_summary`]:
    ///     crate::presentation::itemviews::item_list_view::ItemListView::selection_summary
    /// [`summarize_selection`]: crate::presentation::utils::summarize_selection
    fn selection_summary(&self) -> crate::presentation::utils::SelectionSummary {
        self.calls
            .lock()
            .unwrap()
            .push("selection_summary".to_string());
        let checked = self.checked_indices.lock().unwrap().clone();
        let selected = *self.selected_index.lock().unwrap();
        let items = self.model_items.lock().unwrap();
        let at = |i: i32| usize::try_from(i).ok().and_then(|i| items.get(i));
        if checked.is_empty() {
            crate::presentation::utils::summarize_selection(selected.and_then(at).into_iter())
        } else {
            crate::presentation::utils::summarize_selection(checked.into_iter().filter_map(at))
        }
    }
    /// マーク集合の世代。実ビューの `check_epoch` の代わりに、チェック集合の内容そのものから
    /// 導く（テストが `checked_indices` を直接書き換えても追随する）。
    fn mark_epoch(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.checked_indices.lock().unwrap().hash(&mut hasher);
        hasher.finish()
    }
    /// ファイルタイプサマリー（#1467）。全件は**可視分**（`model_items`）、選択は
    /// **チェック集合**（`checked_indices`）から数える。
    ///
    /// **ハイライト（`selected_index`）ではない。** 実ビューの
    /// [`ItemListView::file_type_summaries`] がチェックを見るのと同じで、ここへ
    /// [`selection_summary`](Self::selection_summary) と同じハイライトを書くと、モック越しの
    /// テストだけが「カーソル 1 行を選択と数える」実装を通してしまう。
    ///
    /// **畳み込みは本番（[`summarize`]）へ委譲する。** `..` を落とす・フォルダーを 1 行に
    /// まとめる・拡張子を小文字へ畳むといった規則をここへ書き写すと、本番の規則を変えたときに
    /// モック越しのテストだけが素通りする（`selection_summary` と同じ方針）。
    ///
    /// [`ItemListView::file_type_summaries`]:
    ///     crate::presentation::itemviews::item_list_view::ItemListView::file_type_summaries
    /// [`summarize`]: crate::application::file_type_summary::summarize
    fn file_type_summaries(
        &self,
    ) -> (
        crate::application::file_type_summary::FileTypeSummary,
        Option<crate::application::file_type_summary::FileTypeSummary>,
    ) {
        use crate::application::file_type_summary::summarize;

        let items = self.model_items.lock().unwrap();
        let all = summarize(items.iter());
        let checked = self.checked_indices.lock().unwrap();
        let selected = summarize(
            checked
                .iter()
                .filter_map(|i| usize::try_from(*i).ok())
                .filter_map(|i| items.get(i)),
        );
        let selected = (!selected.is_empty()).then_some(selected);
        (all, selected)
    }
    /// 一覧エクスポート（#1366）の対象。実ビューと同じく**チェック集合**（`checked_indices`）
    /// を見て、空なら可視分（`model_items`）の全行。ハイライト（`selected_index`）は見ない
    /// ——見ると「カーソル 1 行だけを書き出す」実装がモック越しのテストを通ってしまう。
    fn export_targets(&self) -> (Vec<crate::domain::FileItem>, bool) {
        use crate::domain::file_system::FileType;

        let items = self.model_items.lock().unwrap();
        let mut checked: Vec<usize> = self
            .checked_indices
            .lock()
            .unwrap()
            .iter()
            .filter_map(|i| usize::try_from(*i).ok())
            .collect();
        checked.sort_unstable();
        let keep = |item: &&crate::domain::FileItem| item.file_type != FileType::ParentDir;
        let from_checked: Vec<_> = checked
            .iter()
            .filter_map(|i| items.get(*i))
            .filter(keep)
            .cloned()
            .collect();
        if !from_checked.is_empty() {
            return (from_checked, true);
        }
        (items.iter().filter(keep).cloned().collect(), false)
    }
    fn apply_theme(&self, _: &Theme, _: HFONT) {}
    fn set_inactive_dim(&self, alpha: u8) {
        *self.inactive_dim.lock().unwrap() = alpha;
    }
    fn set_search_highlight(
        &self,
        matcher: Option<Arc<crate::application::incremental_matcher::IncrementalMatcher>>,
        marked_only: bool,
    ) {
        *self.search_highlight.lock().unwrap() = matcher;
        *self.search_highlight_marked_only.lock().unwrap() = marked_only;
    }
    /// 先頭/末尾へのフォーカス移動（#1390）。`calls` へ記録するだけ（コマンドハンドラーのテストが
    /// これを読む）。
    fn navigate_to_edge(&self, to_end: bool, extend: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("navigate_to_edge({to_end},{extend})"));
    }
}

pub struct MockTabControl {
    pub handle: HWND,
    pub calls: Arc<Mutex<Vec<String>>>,
    pub tabs: Arc<Mutex<Vec<String>>>,
    pub current_sel: Arc<Mutex<usize>>,
    /// タブごとの「読み込み中」（#679）。本物と同じく**項目に紐づく**ので、挿入・削除・
    /// 並べ替えでキャプションと一緒に動く。
    pub loading: Arc<Mutex<Vec<bool>>>,
    /// タブロック（#1395）。`loading` と同じく**項目に紐づく**ので、挿入・削除・並べ替えで
    /// キャプションと一緒に動く。
    pub locked: Arc<Mutex<Vec<bool>>>,
    /// タブの色分け（#1437）。`locked` と同じく**項目に紐づく**ので、挿入・削除・並べ替えで
    /// キャプションと一緒に動く。
    pub color: Arc<Mutex<Vec<Option<TagColor>>>>,
    /// 右クリックメニューが対象にしているタブ（#1734）。開く前に立ち、閉じた後に倒れる。
    pub menu_target: Arc<Mutex<Option<usize>>>,
}

impl MockTabControl {
    pub fn new() -> Self {
        Self {
            handle: HWND(null_mut()),
            calls: Arc::new(Mutex::new(Vec::new())),
            tabs: Arc::new(Mutex::new(Vec::new())),
            current_sel: Arc::new(Mutex::new(0)),
            loading: Arc::new(Mutex::new(Vec::new())),
            locked: Arc::new(Mutex::new(Vec::new())),
            color: Arc::new(Mutex::new(Vec::new())),
            menu_target: Arc::new(Mutex::new(None)),
        }
    }
}

impl Default for MockTabControl {
    fn default() -> Self {
        Self::new()
    }
}

impl TabControlOperation for MockTabControl {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn apply_accessible_name(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("apply_accessible_name".to_string());
    }
    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn insert_tab(&mut self, index: usize, text: &str, _icon: Option<HICON>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("insert_tab({}, {})", index, text));
        self.tabs.lock().unwrap().insert(index, text.to_string());
        self.loading.lock().unwrap().insert(index, false);
        self.locked.lock().unwrap().insert(index, false);
        self.color.lock().unwrap().insert(index, None);
        // 本物（`TabControl::insert_tab`）と同じく、選択と右クリックメニューの対象は
        // **挿し込みより後ろなら 1 つずれる**。末尾へ足すだけだった頃は差が出なかったが、
        // 任意位置への挿入（#1994）が入ってからは、ここを写さないとモックのほうが
        // 優しくなって「帯だけ別のタブを指す」欠陥を素通りさせる。
        let mut sel = self.current_sel.lock().unwrap();
        if index <= *sel {
            *sel += 1;
        }
        let mut target = self.menu_target.lock().unwrap();
        if let Some(t) = *target
            && index <= t
        {
            *target = Some(t + 1);
        }
    }
    fn set_menu_target(&mut self, index: Option<usize>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_menu_target({index:?})"));
        *self.menu_target.lock().unwrap() = index;
    }
    fn set_tab_icon(&mut self, _tab_index: usize, _icon: HICON) {}
    fn set_tab_loading(&mut self, tab_index: usize, loading: bool) {
        let mut flags = self.loading.lock().unwrap();
        let Some(slot) = flags.get_mut(tab_index) else {
            return;
        };
        if *slot == loading {
            return;
        }
        *slot = loading;
        // 本物は値が変わったときだけ再描画する。呼ばれた回数ではなく**変化**を記録する。
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_tab_loading({}, {})", tab_index, loading));
    }
    fn set_tab_locked(&mut self, tab_index: usize, locked: bool) {
        let mut flags = self.locked.lock().unwrap();
        let Some(slot) = flags.get_mut(tab_index) else {
            return;
        };
        if *slot == locked {
            return;
        }
        *slot = locked;
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_tab_locked({}, {})", tab_index, locked));
    }
    fn set_tab_color(&mut self, tab_index: usize, color: Option<TagColor>) {
        let mut colors = self.color.lock().unwrap();
        let Some(slot) = colors.get_mut(tab_index) else {
            return;
        };
        if *slot == color {
            return;
        }
        *slot = color;
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_tab_color({}, {:?})", tab_index, color));
    }
    fn refresh_animation_setting(&mut self) {
        self.calls
            .lock()
            .unwrap()
            .push("refresh_animation_setting".to_string());
    }
    fn delete_tab(&mut self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("delete_tab({})", index));
        let mut tabs = self.tabs.lock().unwrap();
        if index < tabs.len() {
            tabs.remove(index);
            self.loading.lock().unwrap().remove(index);
            self.locked.lock().unwrap().remove(index);
            self.color.lock().unwrap().remove(index);
        }
    }
    fn move_tab(&mut self, from: usize, to: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("move_tab({}, {})", from, to));
        let mut tabs = self.tabs.lock().unwrap();
        if from >= tabs.len() || to >= tabs.len() || from == to {
            return;
        }
        let tab = tabs.remove(from);
        tabs.insert(to, tab);
        {
            let mut flags = self.loading.lock().unwrap();
            let flag = flags.remove(from);
            flags.insert(to, flag);
        }
        {
            let mut flags = self.locked.lock().unwrap();
            let flag = flags.remove(from);
            flags.insert(to, flag);
        }
        {
            let mut colors = self.color.lock().unwrap();
            let color = colors.remove(from);
            colors.insert(to, color);
        }
        let mut sel = self.current_sel.lock().unwrap();
        *sel = crate::presentation::components::tab_control::drag::follow_index(*sel, from, to);
    }
    fn set_item_text(&mut self, index: usize, text: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_item_text({}, {})", index, text));
        let mut tabs = self.tabs.lock().unwrap();
        if index < tabs.len() {
            tabs[index] = text.to_string();
        }
    }
    fn caption(&self, index: usize) -> Option<String> {
        self.tabs.lock().unwrap().get(index).cloned()
    }
    fn get_current_sel(&self) -> Option<usize> {
        Some(*self.current_sel.lock().unwrap())
    }
    fn set_current_sel(&mut self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_current_sel({})", index));
        *self.current_sel.lock().unwrap() = index;
    }
    fn apply_theme(&mut self, _theme: &Theme, _font: HFONT) {}
    fn set_dpi(&mut self, _dpi: u32) {}
    fn hit_test(&self, _pt: POINT) -> Option<usize> {
        None
    }
}

/// 実データ構造 [`TreeItemModel`](crate::application::tree_item_model::TreeItemModel) を
/// 裏打ちにしたステートフルなツリービューモック。Win32 非依存の同モデルへ委譲するため、
/// `set_children` / `append_child` / `remove_child` / `update_child` / `is_node_loaded` /
/// `is_node_expanded` / `is_node_visible` などが本物のツリー意味論どおりに動く
/// （`tree_controller` の監視差分適用テスト #701 用）。
///
/// 選択は可視 index 経由の実ビューと違い、ノードハンドルを直接保持する
/// （差分適用テストで `select_node` → `selected_node` が往復すれば十分なため）。
pub struct MockTreeView {
    pub handle: HWND,
    pub model: RefCell<crate::application::tree_item_model::TreeItemModel>,
    pub selected: RefCell<Option<usize>>,
    /// ビューポート（スクロール範囲内）に入っている表示 index の半開区間（#1104）。
    ///
    /// `None` は可視ツリー全体をビューポート扱いにする（＝スクロールしない無限の高さ）。
    /// 実ビューは行数分の窓しか持たず、`visible_nodes()` が返すのは**その窓の中**だけなので、
    /// ロール解決の投入範囲を検証するテストは [`Self::set_viewport`] で窓を絞る。
    /// 窓を持たせないと「可視ツリー上にある」だけで投入対象になり、実ビューでは起きる
    /// 取りこぼし（#1104）がテストを素通りしてしまう。
    ///
    /// `Box<dyn TreeViewOperation>` へ入れた後は中を覗けないため、`inline_rename_at` と同じく
    /// 差し込む前にこのハンドルを複製して観測する（スクロールで窓が動いたことの確認用）。
    pub viewport: Arc<Mutex<Option<(usize, usize)>>>,
    /// `begin_inline_rename_node` が要求されたノードハンドル（#1050）。未要求は `None`。
    /// 疑似ノードでは**そもそも要求されない**ことも検証できる。`Box<dyn ...>` へ入れた後は
    /// 中を覗けないため、差し込む前にこのハンドルを複製して観測する（`MockListView` と同じ流儀）。
    pub inline_rename_at: Arc<Mutex<Option<usize>>>,
    /// `take_pending_rename_node` が返す確定内容（#1050）。確定経路のテストが仕込む。
    pub pending_rename: Arc<Mutex<Option<(usize, String)>>>,
    /// 中クリックされたノードハンドル（#1418）。実ビューは `WM_MBUTTONUP` で立てる値で、
    /// `take_pending_middle_click_node` が取り出すとクリアされる。
    pub pending_middle_click: Arc<Mutex<Option<usize>>>,
    /// 修飾キー付きで左クリックされたノードハンドルと意図（#1468）。実ビューは
    /// `WM_LBUTTONDOWN` のクリック確定時に立てる値で、`take_pending_modifier_click_node` が
    /// 取り出すとクリアされる。
    pub pending_modifier_click: Arc<
        Mutex<
            Option<(
                usize,
                crate::presentation::itemviews::item_list_view::ModifierClickAction,
            )>,
        >,
    >,
    /// `apply_accessible_name` が呼ばれた回数（#1667）。ロケール切替で「フォルダーツリー」の
    /// 名前を載せ直しているかを、`Box<dyn TreeViewOperation>` へ入れた後も観測するためのハンドル。
    pub accessible_name_calls: Arc<Mutex<usize>>,
    /// `custom_icon_from_svg` へ渡された `(res_id, tint)` の列（#1771）。
    ///
    /// **既定実装（`-1` を返す）のままにしてはいけない。** アイコンを当てる側はどこも
    /// `if icon.index >= 0` で守っているので、`-1` を返すモックでは適用の分岐が常に偽になり、
    /// 「色を焼き分けている」ことを検証する経路がテストから消える。
    pub svg_icon_requests: SvgIconRequests,
    /// `custom_icon_from_svg` が (res_id, tint) ごとに払い出した iIcon（#1771）。
    /// 実ビューのビュー内キャッシュと同じく、**同じ対には同じ値・違う対には違う値**を返す。
    svg_icon_indices: Arc<Mutex<HashMap<SvgIconKey, i32>>>,
    /// `apply_resolved_icon_for_node` の呼び出し記録（ノード, 当てたアイコン）（#1771）。
    ///
    /// モデルの `icon_overrides` は `Box<dyn TreeViewOperation>` へ入れた後は覗けないので、
    /// 「当て直したか」を外から見るための口。**当て直しの有無そのものが検証対象**なので、
    /// 最終状態ではなく呼び出しの列で持つ（同じ値で当て直したのか、そもそも呼ばれなかったのかを
    /// 区別する必要がある）。
    pub applied_node_icons: AppliedNodeIcons,
    /// `navigate_to_edge` の呼び出し記録（#1390）。`format!("navigate_to_edge({to_end},{extend})")`
    /// を積む（`MockListView::calls` と同じ流儀）。
    pub calls: Arc<Mutex<Vec<String>>>,
}

/// `custom_icon_from_svg` のキー——SVG リソースと焼く色（`0xRRGGBB`、`None` は元色）（#1771）。
pub type SvgIconKey = (u16, Option<u32>);

/// [`MockTreeView::svg_icon_requests`] の共有ハンドル。
pub type SvgIconRequests = Arc<Mutex<Vec<SvgIconKey>>>;

/// [`MockTreeView::applied_node_icons`] の共有ハンドル。
pub type AppliedNodeIcons = Arc<Mutex<Vec<(usize, crate::application::item_model::IconRef)>>>;

impl MockTreeView {
    /// ルート群を与えてモックを生成する。各ルートはディレクトリなら展開可能・未ロード。
    pub fn new(roots: Vec<FileItem>) -> Self {
        Self {
            handle: HWND(null_mut()),
            model: RefCell::new(crate::application::tree_item_model::TreeItemModel::new(
                roots,
            )),
            selected: RefCell::new(None),
            viewport: Arc::new(Mutex::new(None)),
            inline_rename_at: Arc::new(Mutex::new(None)),
            pending_rename: Arc::new(Mutex::new(None)),
            pending_middle_click: Arc::new(Mutex::new(None)),
            pending_modifier_click: Arc::new(Mutex::new(None)),
            accessible_name_calls: Arc::new(Mutex::new(0)),
            svg_icon_requests: Arc::new(Mutex::new(Vec::new())),
            svg_icon_indices: Arc::new(Mutex::new(HashMap::new())),
            applied_node_icons: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// ビューポートを表示 index の半開区間 `[start, end)` に固定する（#1104）。
    /// 以後 `visible_nodes()` はこの窓の中のノードだけを返し、`select_node` は実ビューの
    /// `offset_to_reveal` と同じく対象行が入るまで窓をずらす。
    pub fn set_viewport(&self, start: usize, end: usize) {
        *self.viewport.lock().unwrap() = Some((start, end));
    }
}

impl TreeViewOperation for MockTreeView {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn apply_accessible_name(&self) {
        *self.accessible_name_calls.lock().unwrap() += 1;
    }
    /// フォーカスの移動先をテストが見られるよう `calls` へ記録する（`MockListView` と同じ流儀。
    /// ツリー絞り込み #1447 の `Enter` / 解除がツリーへフォーカスを戻すことの固定に使う）。
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn invalidate(&self) {}
    fn set_visible(&self, _: bool) {}
    fn set_model(&self, _: Box<dyn ItemModel>) {}
    fn root_nodes(&self) -> Vec<usize> {
        self.model.borrow().root_nodes()
    }
    fn set_children(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.model.borrow_mut().set_node_children(node, children)
    }
    fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.model
            .borrow_mut()
            .set_node_children_ordered(node, children)
    }
    fn append_child(&self, parent: usize, item: FileItem) -> Option<usize> {
        self.model.borrow_mut().append_child(parent, item)
    }
    fn remove_child(&self, parent: usize, child: usize) -> bool {
        self.model.borrow_mut().remove_child(parent, child)
    }
    fn move_child(&self, parent: usize, child: usize, slot: usize) -> bool {
        self.model.borrow_mut().move_child(parent, child, slot)
    }
    /// クライアント座標を**行 2 単位**として読む（#1899）。`y / 2` が表示 index、`y % 2` が
    /// 行の下半分か。実ビューは `row_rect` の高さから求めるが、モックは行の幾何を持たないので
    /// 1 行 = 2 単位という固定の尺で置き換える。
    ///
    /// 座標をそのまま値として返すのではなくモデルを引くのは、**並べ替えで行が動いたことが
    /// 次のヒットテストへ効く**のを再現するため（返り値を仕込む形にすると、並べ替え後も
    /// 古い行を指し続けるモックになる）。
    fn node_half_at(&self, _x: i32, y: i32) -> Option<(usize, usize, bool)> {
        if y < 0 {
            return None;
        }
        let row = (y / 2) as usize;
        let node = self.model.borrow().node_at_visible(row)?;
        Some((row, node, y % 2 == 1))
    }
    /// [`node_half_at`](Self::node_half_at) と**同じ尺**（1 行 = 2 単位）でカーソル下のノードを返す。
    ///
    /// 既定実装は `None` を返す＝「ツリーの上にノードが無い」なので、これを持たないと
    /// `resolve_drop_target` のツリー分岐が必ず `None` へ落ち、**ツリーを宛先とするドロップが
    /// 一切成立しないモック**になる。それだと「ドロップが起きなかった」の理由が門番なのか
    /// ヒットテストなのか区別が付かず、可否のテストが理由を取り違えたまま緑になる。
    fn node_at(&self, _x: i32, y: i32) -> Option<usize> {
        if y < 0 {
            return None;
        }
        self.model.borrow().node_at_visible((y / 2) as usize)
    }
    fn update_child(&self, parent: usize, child: usize, item: FileItem) {
        self.model.borrow_mut().update_child(parent, child, item)
    }
    fn node_children(&self, node: usize) -> Vec<usize> {
        self.model.borrow().node_children(node)
    }
    fn node_text(&self, node: usize) -> Option<String> {
        self.model.borrow().node_text(node)
    }
    fn set_node_text(&self, node: usize, text: String) {
        self.model.borrow_mut().set_node_text(node, text);
    }
    fn node_parent(&self, node: usize) -> Option<usize> {
        self.model.borrow().node_parent(node)
    }
    fn is_node_loaded(&self, node: usize) -> bool {
        self.model.borrow().is_node_loaded(node)
    }
    fn is_node_expanded(&self, node: usize) -> bool {
        self.model.borrow().is_node_expanded(node)
    }
    fn is_node_visible(&self, node: usize) -> bool {
        self.model.borrow().is_structurally_visible(node)
    }
    fn set_tree_filter(&self, query: Option<&str>) {
        self.model.borrow_mut().set_filter(query);
    }
    fn tree_filter_active(&self) -> bool {
        use crate::application::item_model::ItemModel;
        self.model.borrow().is_filtered()
    }
    fn reset_node_children(&self, node: usize) {
        self.model.borrow_mut().reset_node_children(node)
    }
    fn expand_node(&self, node: usize) {
        self.model.borrow_mut().set_node_expanded(node, true)
    }
    fn collapse_node(&self, node: usize) {
        self.model.borrow_mut().set_node_expanded(node, false)
    }
    fn collapse_all_nodes(&self) {
        self.model.borrow_mut().collapse_all();
    }
    fn select_node(&self, node: usize) {
        // 実ビューと同じく、絞り込み中（#1447）に表示外のノードを選ぶと選択を外す。
        {
            let model = self.model.borrow();
            if model.filter_query().is_some() && model.visible_index_of(node).is_none() {
                *self.selected.borrow_mut() = None;
                return;
            }
        }
        *self.selected.borrow_mut() = Some(node);
        // 実ビューの `select_node` は対象行が見えるまでスクロールする（`offset_to_reveal`）。
        // ビューポート窓を持つときは同じだけ窓をずらし、スクロールで初めて可視になる行を
        // 再現する（#1104）。窓の外にある行を選んでも窓が動かないと、この経路の取りこぼしが
        // テストに現れない。
        let Some(index) = self.model.borrow().visible_index_of(node) else {
            return;
        };
        let mut viewport = self.viewport.lock().unwrap();
        if let Some((start, end)) = *viewport {
            let rows = end.saturating_sub(start);
            if rows == 0 {
                return;
            }
            if index < start {
                *viewport = Some((index, index + rows));
            } else if index >= end {
                let new_start = index + 1 - rows;
                *viewport = Some((new_start, new_start + rows));
            }
        }
    }
    fn selected_node(&self) -> Option<usize> {
        *self.selected.borrow()
    }
    /// (res_id, tint) ごとに別の iIcon を払い出す（#1771）。実ビューのビュー内キャッシュと
    /// 同じ意味論——同じ対は 1 回だけ「登録」し、以後は同じ値を返す。
    fn custom_icon_from_svg(&self, res_id: u16, tint: Option<u32>) -> i32 {
        self.svg_icon_requests.lock().unwrap().push((res_id, tint));
        let mut indices = self.svg_icon_indices.lock().unwrap();
        let next = indices.len() as i32;
        *indices.entry((res_id, tint)).or_insert(next)
    }
    fn apply_resolved_icon_for_node(
        &self,
        node: usize,
        icon: crate::application::item_model::IconRef,
    ) {
        self.applied_node_icons.lock().unwrap().push((node, icon));
        self.model.borrow_mut().set_node_icon(node, icon)
    }
    fn add_custom_icon(&self, _: HICON) -> i32 {
        -1
    }
    fn take_pending_expand(&self) -> Option<usize> {
        None
    }
    /// インラインリネーム（#1050）の開始要求を記録し、可視ノードなら開始できたことにする。
    fn begin_inline_rename_node(&self, node: usize) -> bool {
        *self.inline_rename_at.lock().unwrap() = Some(node);
        self.model.borrow().visible_index_of(node).is_some()
    }
    fn take_pending_rename_node(&self) -> Option<(usize, String)> {
        self.pending_rename.lock().unwrap().take()
    }
    fn take_pending_middle_click_node(&self) -> Option<usize> {
        self.pending_middle_click.lock().unwrap().take()
    }
    fn take_pending_modifier_click_node(
        &self,
    ) -> Option<(
        usize,
        crate::presentation::itemviews::item_list_view::ModifierClickAction,
    )> {
        self.pending_modifier_click.lock().unwrap().take()
    }
    fn visible_nodes(&self) -> Vec<usize> {
        let model = self.model.borrow();
        let (start, end) = match *self.viewport.lock().unwrap() {
            Some((start, end)) => (start.min(model.count()), end.min(model.count())),
            None => (0, model.count()),
        };
        (start..end)
            .filter_map(|i| model.node_at_visible(i))
            .collect()
    }
    fn apply_theme(&self, _: &Theme, _: HFONT) {}
    /// 先頭/末尾へのフォーカス移動（#1390）。`calls` へ記録するだけ（コマンドハンドラーのテストが
    /// これを読む）。
    fn navigate_to_edge(&self, to_end: bool, extend: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("navigate_to_edge({to_end},{extend})"));
    }
}

/// アドレスバー（Omnibar #644）のモック。`set_path` に渡された文字列を保持し、
/// `refresh_address_drive_bar` が表示名とドライブバー選択を現在パスへ同期する結線を
/// 検証できるようにする（#983）。本物は `CreateWindowExW` で実 HWND を要求するため、
/// `UIComponents::address_bar` は trait object で持つ。
///
/// `Clone` は内部状態を**共有**する（`MockDriveBar` と同じ流儀）。`Box<dyn AddressBarOperation>`
/// へ入れた後は中を覗けないので、差し込む前に観測用ハンドルを取っておく。
#[derive(Clone, Default)]
pub struct MockAddressBar {
    /// 帯のウィンドウハンドル。既定は null。`Tab` 巡回（#1532）はフォーカスのある `HWND` で
    /// 現在地を判定するため、巡回を検証するテストはここへ他のモックと重ならない値を入れる。
    pub handle: HWND,
    path: Arc<Mutex<String>>,
    /// 編集フィールドの選択範囲（UTF-16 単位の `[start, end)`）。本物の `EM_GETSEL` が返す値に
    /// 相当する。`start == end` は選択なし＝その位置のキャレットを表す（#1547）。
    selection: Arc<Mutex<(usize, usize)>>,
    /// `apply_accessible_name` が呼ばれた回数（#1667）。本物は動的アノテーション
    /// （`IAccPropServices`）で名前を持ち、クロスプロセスでは読めないため、配線の有無は
    /// ここで固定する。
    pub accessible_name_calls: Arc<Mutex<usize>>,
    /// ドロップダウンに投入されている行（`clear_items` / `add_plain_item` の結果）。
    /// コマンドパレット（#42）が並べる候補と、`rebuild_history_items` が戻すパス履歴にあたる。
    items: Arc<Mutex<Vec<String>>>,
    /// ドロップダウンが開いているか。`show_dropdown` / `close_dropdown` の最後の呼び出しを写す。
    dropdown_open: Arc<Mutex<bool>>,
    /// 履歴ドロップダウンで選ばれている移動先（`get_selected_history`）。既定は「未選択」。
    history_selection: Arc<Mutex<Option<String>>>,
    /// `set_path` で書き込んだが未照合の文字列（本物の `pending_set_text`）。本物と同じく
    /// `edit_changed_by_user` の照合 1 回で使い切る（#1377）。[`type_text`] で打鍵を模すと
    /// これと食い違い、照合が真になる。
    ///
    /// [`type_text`]: MockAddressBar::type_text
    last_set: Arc<Mutex<Option<String>>>,
    /// `show_dropdown_keeping_text` が呼ばれた回数（#1377）。
    pub keeping_text_shows: Arc<Mutex<usize>>,
    /// リストの選択行（`get_cur_sel`）。既定は未選択。
    cur_sel: Arc<Mutex<Option<usize>>>,
}

impl MockAddressBar {
    pub fn new() -> Self {
        Self::default()
    }

    /// ドロップダウンへ投入された行（表示順）。
    pub fn items(&self) -> Vec<String> {
        self.items.lock().unwrap().clone()
    }

    /// ドロップダウンが開いているか。
    pub fn dropdown_open(&self) -> bool {
        *self.dropdown_open.lock().unwrap()
    }

    /// 履歴ドロップダウンで移動先が選ばれている状態にする。
    ///
    /// 既定の「常に `None`」のままだと、**履歴ナビゲートを抑止しているかを測れない**
    /// ——抑止が外れていても移動先が無いので何も起きず、テストは緑のまま通る（#1487）。
    pub fn select_history(&self, path: &str) {
        *self.history_selection.lock().unwrap() = Some(path.to_string());
    }

    /// 最後に `set_path` で設定された文字列。トレイトの `get_path` と同じ値を、
    /// トレイトを import せずに読むための別名。
    pub fn path(&self) -> String {
        self.path.lock().unwrap().clone()
    }

    /// 利用者の打鍵で EDIT が `text` になった状態を作る（`set_path` と違い、書き込みの控えを
    /// 更新しない）。キャレットは末尾。
    pub fn type_text(&self, text: &str) {
        *self.path.lock().unwrap() = text.to_string();
        let end = text.encode_utf16().count();
        *self.selection.lock().unwrap() = (end, end);
    }

    /// ドロップダウンの `index` 行を矢印で選んだ状態にする。本物の CBS_DROPDOWN と同じく、
    /// EDIT はその行の文字列になる（控えは更新しない＝プログラムの `set_path` ではない）。
    pub fn select_item(&self, index: usize) {
        let text = self.items()[index].clone();
        *self.path.lock().unwrap() = text;
        *self.cur_sel.lock().unwrap() = Some(index);
    }

    /// 現在の選択範囲（UTF-16 単位）。本物へ `EM_GETSEL` を送って得る値に対応する。
    pub fn selection(&self) -> (usize, usize) {
        *self.selection.lock().unwrap()
    }

    fn text_len_utf16(&self) -> usize {
        self.path.lock().unwrap().encode_utf16().count()
    }
}

impl AddressBarOperation for MockAddressBar {
    fn apply_accessible_name(&self) {
        *self.accessible_name_calls.lock().unwrap() += 1;
    }
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {}
    fn invalidate(&self) {}
    /// 本物は `SetWindowTextW` で書き込むため、**選択は消えてキャレットは末尾**に来る。
    /// ここを「選択を保つ」実装にすると、パス流し込みより先に `select_all` を呼ぶ順序の誤りを
    /// テストが見逃す（#1547 の `activate_edit` はこの順序に依存している）。
    fn set_path(&self, path: &str) {
        *self.last_set.lock().unwrap() = Some(path.to_string());
        *self.path.lock().unwrap() = path.to_string();
        let end = path.encode_utf16().count();
        *self.selection.lock().unwrap() = (end, end);
    }
    fn get_path(&self) -> String {
        self.path.lock().unwrap().clone()
    }
    fn get_selected_history(&self) -> Option<String> {
        self.history_selection.lock().unwrap().clone()
    }
    fn set_caret_to_end(&self) {
        let end = self.text_len_utf16();
        *self.selection.lock().unwrap() = (end, end);
    }
    fn add_history(&self, _: &str) {}
    /// 候補リストの投入は本物と同じく「全部消してから足す」。
    fn clear_items(&self) {
        self.items.lock().unwrap().clear();
        *self.cur_sel.lock().unwrap() = None;
    }
    fn add_plain_item(&self, text: &str) {
        self.items.lock().unwrap().push(text.to_string());
    }
    fn show_dropdown(&self) {
        *self.dropdown_open.lock().unwrap() = true;
    }
    fn close_dropdown(&self) {
        *self.dropdown_open.lock().unwrap() = false;
    }
    /// 本物は開いた拍子の自動選択を `CB_SETCURSEL(-1)` で外し（EDIT が空になる）、元の文字列を
    /// `set_path` で書き戻す。控えの更新まで本物にそろえる（揃えないと、控えが打鍵の照合を
    /// 誤らせる退行をテストが見逃す）。
    fn show_dropdown_keeping_text(&self) {
        *self.keeping_text_shows.lock().unwrap() += 1;
        self.show_dropdown();
        *self.cur_sel.lock().unwrap() = None;
        let (text, selection) = (self.path(), self.selection());
        self.set_path(&text);
        *self.selection.lock().unwrap() = selection;
    }
    fn is_dropdown_open(&self) -> bool {
        self.dropdown_open()
    }
    fn edit_changed_by_user(&self) -> bool {
        let pending = self.last_set.lock().unwrap().take();
        pending.as_deref() != Some(self.path().as_str())
    }
    fn get_cur_sel(&self) -> Option<usize> {
        *self.cur_sel.lock().unwrap()
    }
    fn select_all(&self) {
        // `path` と `selection` を同時に握らない（`delete_word_backwards` と逆順に取ると
        // デッドロックの余地が残る）。長さを先に確定させてからロックを取り直す。
        let len = self.text_len_utf16();
        *self.selection.lock().unwrap() = (0, len);
    }
    fn apply_font(&self, _: HFONT) {}
    fn set_item_height(&self, _: i32, _: i32) {}
    /// 保持している選択範囲を `EM_GETSEL` の代わりに読み、本番と同じ `word_delete_range` で
    /// 削る（#1139）。区切り規則をここで書き直すと本番との乖離をテストが検出できなくなる
    /// （`MockDriveBar` が `drive_index_for_path` を共有するのと同じ流儀）。
    ///
    /// 削除後のキャレット位置も本番（`EM_SETSEL(from, from)`）に合わせる。
    fn delete_word_backwards(&self) {
        let (start, end) = self.selection();
        let caret = {
            let mut path = self.path.lock().unwrap();
            let text: Vec<u16> = path.encode_utf16().collect();
            let Some((from, to)) = word_delete_range(&text, start, end) else {
                return;
            };
            let mut kept = text[..from].to_vec();
            kept.extend_from_slice(&text[to..]);
            *path = String::from_utf16_lossy(&kept);
            from
        };
        // `path` を離してから `selection` を取る（`select_all` と握る順序を交差させない）。
        *self.selection.lock().unwrap() = (caret, caret);
    }
}

/// DriveBar（#832）のモック。項目列と選択インデックスを保持し、`refresh_drive_bar_items`
/// （#661 のホットプラグ再構築）が「`list_drives()` の文字列をそのまま項目にし、現在パスの
/// ドライブを選び直す」結線を守っているか検証できるようにする（#976）。
///
/// 選択規則は本番 [`DriveBar`] と**同じ** `drive_index_for_path` を呼ぶ。ここで規則を書き
/// 直すと本番との乖離をテストが検出できなくなるため。
///
/// `Clone` は内部状態を**共有**する。`Box<dyn ToolbarOperation>` へ入れた後は中を覗けない
/// ので、差し込む前に観測用ハンドルを取っておく用途（`MockToolbar::contexts` と同じ流儀）。
///
/// [`DriveBar`]: crate::presentation::components::drive_bar::DriveBar
#[derive(Clone, Default)]
pub struct MockDriveBar {
    /// ドライブ帯のウィンドウハンドル。既定は null。**本番では帯（コマンドバー）の子ではなく
    /// 兄弟**（#822 の制約。[`MainWindowLayout::band_windows`] 参照）なので、帯と別の値を
    /// 入れて「両方が表示切替の対象に入っているか」を観測できるようにしてある。
    ///
    /// [`MainWindowLayout::band_windows`]: crate::presentation::windows::main_window_layout::MainWindowLayout::band_windows
    pub handle: HWND,
    /// `add_drive` に渡された文字列を受け取った順に保持する。`clear_drives` で空になる。
    drives: Arc<Mutex<Vec<String>>>,
    /// 選択中の項目インデックス。未選択は `None`。
    selected: Arc<Mutex<Option<usize>>>,
    /// `apply_accessible_name` が呼ばれた回数（#1667）。ドライブバーはコマンドバーの内側に
    /// あり、ロケール切替の呼び出しはそちらの委譲でしか届かないので、別に数える。
    pub accessible_name_calls: Arc<Mutex<usize>>,
}

impl MockDriveBar {
    pub fn new() -> Self {
        Self::default()
    }

    /// 現在の項目列（`add_drive` に渡された文字列そのもの）。
    pub fn added_drives(&self) -> Vec<String> {
        self.drives.lock().unwrap().clone()
    }

    /// 選択中の項目インデックス。
    pub fn selected_index(&self) -> Option<usize> {
        *self.selected.lock().unwrap()
    }

    /// 選択中の項目文字列。トレイトの `get_selected_drive` と同じ値を、
    /// トレイトを import せずに読むための別名。
    pub fn selected_drive(&self) -> Option<String> {
        let index = (*self.selected.lock().unwrap())?;
        self.drives.lock().unwrap().get(index).cloned()
    }
}

impl DriveBarOperation for MockDriveBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn apply_accessible_name(&self) {
        *self.accessible_name_calls.lock().unwrap() += 1;
    }
    fn set_focus(&self) {}
    fn invalidate(&self) {}
    fn resize(&self, _: i32, _: i32, _: i32, _: i32) {}
    fn add_drive(&self, drive: &str) {
        self.drives.lock().unwrap().push(drive.to_string());
    }
    fn clear_drives(&self) {
        self.drives.lock().unwrap().clear();
        *self.selected.lock().unwrap() = None;
    }
    fn get_selected_drive(&self) -> Option<String> {
        self.selected_drive()
    }
    fn select_drive_from_path(&self, path: &str) {
        // 本番と同じく、ディスク配下でないパスや一覧に無いドライブでは選択を変えない。
        let index = {
            let drives = self.drives.lock().unwrap();
            crate::presentation::components::drive_bar::drive_index_for_path(&drives, path)
        };
        if let Some(index) = index {
            *self.selected.lock().unwrap() = Some(index);
        }
    }
    fn set_cur_sel(&self, index: usize) {
        if index < self.drives.lock().unwrap().len() {
            *self.selected.lock().unwrap() = Some(index);
        }
    }
    fn set_item_height(&self, _: i32, _: i32) {}
    fn apply_font(&self, _: HFONT) {}
}

pub struct MockStatusBar {
    pub text: Arc<Mutex<String>>,
}
impl StatusBarOperation for MockStatusBar {
    fn get_handle(&self) -> HWND {
        HWND(null_mut())
    }
    fn set_parts(&self, _widths: &[i32]) {}
    fn set_part_text(&self, _part: usize, text: &str) {
        *self.text.lock().unwrap() = text.to_string();
    }
    fn set_text(&self, text: &str) {
        *self.text.lock().unwrap() = text.to_string();
    }
    fn apply_font(&self, _: HFONT) {}
}

/// コマンドバー（#677）のモック。反映されたコマンド可否を記録し、フォーカス遷移などで
/// 可否が追随することを検証できるようにする。
#[derive(Default)]
pub struct MockToolbar {
    /// 帯のウィンドウハンドル。既定は null。`Tab` 巡回（#827）はフォーカスのある `HWND` で
    /// 現在地を判定するため、巡回を検証するテストはここへ他のモックと重ならない値を入れる。
    pub handle: HWND,
    /// `set_command_context` に渡された文脈を受け取った順に保持する。
    pub contexts: Arc<Mutex<Vec<CommandContext>>>,
    /// `set_focus` が呼ばれた回数（#827）。`Box<dyn ToolbarOperation>` へ入れた後は中を
    /// 覗けないため、差し込む前にこのハンドルを複製して観測する。
    pub focus_calls: Arc<Mutex<usize>>,
    /// 本番と同じく DriveBar を内包する（#976）。観測したいテストは `Box` へ入れる前に
    /// `toolbar.drive_bar.clone()` でハンドルを取る。
    pub drive_bar: MockDriveBar,
    /// `apply_accessible_name` が呼ばれた回数（#1667）。ロケール切替で名前を載せ直しているか
    /// （＝スクリーンリーダーが旧言語を読み続けないか）を外から観測するためのハンドル。
    pub accessible_name_calls: Arc<Mutex<usize>>,
    /// `set_layout` に渡された構成を受け取った順に保持する（#2604）。
    pub layouts:
        Arc<Mutex<Vec<crate::presentation::components::toolbar::commands::CommandBarLayout>>>,
}

impl MockToolbar {
    pub fn new() -> Self {
        Self::default()
    }

    /// 最後に反映されたコマンド可否。一度も更新されていなければ `None`。
    pub fn last_context(&self) -> Option<CommandContext> {
        self.contexts.lock().unwrap().last().copied()
    }
}

impl ToolbarOperation for MockToolbar {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {
        *self.focus_calls.lock().unwrap() += 1;
    }
    /// 本番（`Toolbar`）と同じく**帯自身の名前だけ**を載せる（#1667）。内側の DriveBar は
    /// 呼び出し側が `get_drive_bar()` 越しに載せ直す——ここで委譲すると、その配線を落としても
    /// モックが肩代わりして緑のままになる（実際に変異検証で素通りした）。
    fn apply_accessible_name(&self) {
        *self.accessible_name_calls.lock().unwrap() += 1;
    }
    fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation> {
        Some(&self.drive_bar)
    }
    fn resize(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn apply_theme(
        &mut self,
        _: crate::presentation::theme::CommandBarColors,
        _: crate::presentation::theme::DriveBarColors,
        _: crate::presentation::components::popup_menu::MenuPopupStyle,
        _: u32,
        _: HFONT,
    ) {
    }
    fn set_command_context(&mut self, context: CommandContext) {
        self.contexts.lock().unwrap().push(context);
    }
    fn overflow_items(
        &self,
    ) -> Vec<crate::presentation::components::toolbar::commands::OverflowItem> {
        Vec::new()
    }
    fn set_layout(
        &mut self,
        layout: crate::presentation::components::toolbar::commands::CommandBarLayout,
    ) {
        self.layouts.lock().unwrap().push(layout);
    }
}

/// [`MockFolderBar::folders`] の中身: 最後に受け取った (世代, 一覧)。
pub type FolderBarSnapshot = Option<(
    u64,
    Vec<crate::presentation::components::specs::FolderBarItem>,
)>;

/// フォルダーバー（#1431）のモック。張り替えられた一覧を外から観測できるよう `Arc` で持つ。
#[derive(Default)]
pub struct MockFolderBar {
    /// 帯のウィンドウハンドル（`Tab` 巡回の当たり判定用）。
    pub handle: HWND,
    /// 最後に `set_folders` で受け取った (世代, 一覧)。
    pub folders: Arc<Mutex<FolderBarSnapshot>>,
}

impl crate::presentation::components::specs::FolderBarOperation for MockFolderBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_folders(
        &mut self,
        generation: u64,
        folders: Vec<crate::presentation::components::specs::FolderBarItem>,
    ) {
        *self.folders.lock().unwrap() = Some((generation, folders));
    }
    fn generation(&self) -> Option<u64> {
        self.folders.lock().unwrap().as_ref().map(|(g, _)| *g)
    }
    fn hidden_indices(&self) -> Vec<usize> {
        Vec::new()
    }
    fn resize(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn set_visible(&self, _: bool) {}
    fn apply_theme(&mut self, _: &Theme, _: HFONT, _: u32) {}
    fn set_mica_active(&mut self, _: bool) {}
    fn invalidate(&self) {}
}

pub struct MockViewFactory;
impl ViewFactory for MockViewFactory {
    fn create_list_view(
        &self,
        _parent: HWND,
        _id: i32,
        _theme: &Theme,
    ) -> anyhow::Result<Box<dyn ListViewOperation>> {
        Ok(Box::new(MockListView::new()))
    }
    fn create_tab_control(
        &self,
        _parent: HWND,
        _id: i32,
    ) -> anyhow::Result<Box<dyn TabControlOperation>> {
        Ok(Box::new(MockTabControl::new()))
    }
}
