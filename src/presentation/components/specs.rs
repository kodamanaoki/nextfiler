use crate::application::item_model::{IconRef, ItemModel, SortSpec};
use crate::application::mark_pattern::MarkPatternSpec;
use crate::application::roles_updater::ViewportRange;
use crate::domain::file_system::{FileItem, NameEquivalence};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::breadcrumb::BreadcrumbSegment;
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::toolbar::CommandContext;
use crate::presentation::theme::{CommandBarColors, DriveBarColors, Theme};
use windows::Win32::Foundation::{COLORREF, HWND, POINT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// ListView 操作の抽象インターフェース（プレゼンテーション層のポート）。
///
/// アプリ層（pane_controller / command_handler / keyboard 等）はこのトレイト越しに
/// リストビューを駆動する。本番実装はオーナードロー統一ビュー
/// [`ItemListView`](crate::presentation::itemviews::item_list_view::ItemListView)。
/// データは行単位の `add_item` ではなく [`ItemModel`] を `set_model` で渡す（#480）。
///
/// 選択の二系統語彙: ハイライト選択／フォーカス（`set_selected_item` /
/// `get_selected_item_index(es)` / `get_focused_item_index` / `remove_selection_and_focus` /
/// `clear_all_selection_and_focus`）と、ファイル操作の対象となるチェック集合
/// （`is_selected` ＝チェック判定 / `toggle_selection` / `select_all` / `has_any_checked`）。
/// リスト差分更新（#548）の 1 操作。ファイル監視イベントを正規化した [`FileItem`] 単位の変更。
pub enum ListDiff {
    /// 追加（ソート順を保って挿入）。
    Insert(FileItem),
    /// 削除（名前で特定）。
    Remove(String),
    /// 内容更新（名前は不変、サイズ/更新日時のみ変化）。
    Update { name: String, item: FileItem },
    /// リネーム（`old_name` を `item`(新名/パス) へ）。
    Rename { old_name: String, item: FileItem },
    /// 追加/更新を `item.path` で特定する（#2250）。既に同じ path の行があれば置換して
    /// 再配置し、無ければソート順を保って挿入する。検索結果一覧は同名の行が複数並び得るため、
    /// 名前キー（[`Insert`](Self::Insert) / [`Update`](Self::Update)）では指す行が一意に
    /// 決まらない。
    UpsertPath(FileItem),
    /// `path` の行を 1 件除く（#2250）。名前キー（[`Remove`](Self::Remove)）の path 版。
    RemovePath(std::path::PathBuf),
}

/// [`ListViewOperation::apply_diff`] の結果。受信側が `roles_updater` を増分更新するための表示
/// 位置と安定 ID。`old_pos` は除去/移動元、`new_pos` は挿入/移動先の表示インデックス。
pub struct ListDiffApplied {
    pub old_pos: Option<usize>,
    pub new_pos: Option<usize>,
    pub source_id: usize,
}

/// 内部 D&D（#587）のドロップで採用する操作種別。ソースビューが修飾キーから決め、
/// `Default` は宛先解決後に親が「同一ボリュームなら move・別ボリュームなら copy」へ確定する。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropEffectKind {
    /// `Ctrl` 押下 ＝ コピー。
    Copy,
    /// `Shift` 押下 ＝ 移動。
    Move,
    /// `Ctrl+Shift` 押下 ＝ ショートカット作成（#590）。ローカル宛先限定。
    Link,
    /// 修飾なし ＝ 同一ボリューム移動 / 別ボリュームコピー（親が確定）。
    Default,
}

/// 右ドラッグのドロップ時メニュー（#590）で選べる項目（#2447）。ドラッグ元が許す効果
/// （OLE の `dwOKEffects`）と、宛先・ソースの都合（ショートカットはローカル宛先限定）の両方で絞る。
/// 選べない項目は無効（淡色）表示にする。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DropMenuItems {
    pub copy: bool,
    pub move_: bool,
    pub link: bool,
}

/// 一覧（ツリーも同じビュー）からドラッグを始めるときの運び方（#2447）。
/// `FileOperationController::drag_start_plan` が選択から決め、`item_list_view::dnd` が従う。
#[derive(Debug, PartialEq, Eq)]
pub enum DragStartPlan {
    /// 全項目がローカル物理パス。`CF_HDROP`（シェル製 `IDataObject`）で OLE ドラッグを始め、
    /// ドラッグ元として `ok_effects` だけを許す（動かせない出所はコピーとリンクだけ）。
    Local {
        paths: Vec<std::path::PathBuf>,
        ok_effects: windows::Win32::System::Ole::DROPEFFECT,
    },
    /// 非ローカル（クラウド／アーカイブ）。遅延レンダリングの仮想ドラッグを試みる（#597）。
    Virtual,
    /// OLE を始めず手動の内部 D&D へ回す。
    Manual,
}

/// ドロップの宛先の指し方（#1730）。
///
/// D&D の門番（`FileOperationController` の `resolve_drop_target` とそれを引く 4 か所）は
/// もともと「ドロップ先ビューの HWND とクライアント座標」しか受け取れなかった。タブは
/// HWND も座標も持たない（帯の中の矩形にすぎない）ので、**宛先の指し方そのもの**をここで
/// 広げ、`(target_dir, dest_fs)` を作るところまでの違いに閉じ込める。可否判定
/// （`evaluate_drop`）と投入（`submit_transfer`）は両者で完全に共有される。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropDestination {
    /// アイテムビュー上の点（リストペイン or ツリー）。座標は `view` のクライアント座標。
    View { view: HWND, x: i32, y: i32 },
    /// ペイン `pane_index` のタブ `tab_index`（#1730）。**そのタブが開いている場所**が
    /// 宛先で、アクティブタブとは限らない（背面タブは別 FS を開いていることがある）。
    Tab { pane_index: usize, tab_index: usize },
    /// フォルダーバー（#1431）のボタン＝登録フォルダー `index`。`generation` は index を数えた
    /// ときの登録フォルダーの世代で、ドラッグ中に一覧が変わっていれば宛先にしない。
    RegisteredFolder { index: usize, generation: u64 },
}

/// ドラッグ中にカーソル脇へ出すドロップ説明（`CFSTR_DROPDESCRIPTION`, #2745）の宛先ラベル。
///
/// 宛先の**種類**と、文面に埋める**名前**だけを運ぶ。文面そのもの（「〜へ移動」など）は
/// 表示側が修飾キーの効果と組み合わせて作る。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropLabel {
    /// 転送先フォルダーの表示名。
    Into(String),
    /// タグノードへのドロップ（#1770）。タグ名。
    AssignTag(String),
    /// ピン留めセクション内の並べ替え（#1899）。転送ではないので名前を持たない。
    Reorder,
}

/// 内部 D&D（#587）のドロップ確定情報。ソースビューが `WM_LBUTTONUP` で確定して保持し、
/// 親は `ILVN_DROP` 受信時に `take_pending_drop()` で引き取って転送を投入する。
pub struct PendingDrop {
    /// ドロップ先。
    pub target: DropDestination,
    /// 修飾キーによる操作種別。
    pub effect: DropEffectKind,
}

pub trait ListViewOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn set_visible(&self, visible: bool);
    fn set_columns(&self, theme: &Theme);
    fn update_column_headers(&self, theme: &Theme);
    /// 表示するモデルを差し替える（一覧の反映）。ビューがモデルを所有する。
    fn set_model(&self, model: Box<dyn ItemModel>);
    /// ストリーミング列挙のバッチを到着順のまま末尾へ追記する (#533)。スクロール・選択を
    /// 保持し件数だけ増やす。フラットモデル以外では no-op。既定は no-op。
    ///
    /// 追記した行は呼び出し側が
    /// [`RolesController::append_role_items_for_pane`](crate::presentation::windows::window_state::RolesController::append_role_items_for_pane)
    /// でロール解決層へ登録すること（#1121）。登録しないと解決層の items が追記前のままで、
    /// 可視範囲へ入っても投入されず仮アイコンのまま残る。
    fn append_streaming_batch(&self, _items: Vec<FileItem>) {}
    /// 非同期に解決された実アイコンを 1 行へ反映する（`AppMessage::RoleResolved` 受信時）。
    /// `source_id` はモデルの安定 ID（差分で表示 index がずれても正しい行へ反映, #548）。
    /// `icon` はアイコン索引とシェルのオーバーレイ索引の対（#898）。
    fn apply_resolved_icon(&self, source_id: usize, icon: IconRef);
    /// 非同期に生成されたサムネイル（`HBITMAP` 所有ハンドル）を 1 行へ反映する
    /// （`AppMessage::RoleResolved` の Thumbnail 受信時, #534）。`source_id` はモデルの安定 ID。
    /// ビュー側のサムネイル LRU キャッシュへ格納するところまで（実描画は #535）。`_thumb` を
    /// 受理して格納も破棄もされる場合、`Box` の drop で `HBITMAP` は解放される。
    ///
    /// 戻り値は容量超過で退避された安定 ID の一覧（呼び出し側が解決層の `resolved` から外す）。
    /// 既定 no-op（サムネイル非対応ビュー）で空 `Vec` を返す。
    fn apply_resolved_thumbnail(
        &self,
        _source_id: usize,
        _thumb: Box<dyn crate::application::roles_updater::ThumbBitmap>,
    ) -> Vec<usize> {
        Vec::new()
    }
    /// 非同期に解決されたセルテキストを 1 行 1 列へ反映する（「状態」列 #1105 / サイズ列 #39）。
    /// `source_id` はモデルの安定 ID。空文字は「値なし」＝空セルとして扱う。
    ///
    /// 値を `ItemRoles` から同期的に導けない列（[`columns::resolved_role`] が `Some`）だけでなく、
    /// **後から求めた値で上書きしたい列**にも使う（フォルダーサイズ計算はサイズ列の ` <dir>` を
    /// 差し替える）。載せた値は再列挙（`set_model`）と差分適用で消える。既定は no-op。
    ///
    /// [`columns::resolved_role`]: crate::presentation::itemviews::columns::resolved_role
    fn apply_resolved_cell_text(
        &self,
        _source_id: usize,
        _column: crate::presentation::itemviews::columns::ColumnId,
        _text: String,
    ) {
    }
    /// 永続キャッシュ（フォルダーサイズ, #1415）から復元した値を 1 行 1 列へ反映する。
    /// `apply_resolved_cell_text` と同じ入り口だが、値は**その場で測っていない**という印
    /// （`stale`）付きで載せる。描画は薄い色になる（`ItemListView` の実装を参照）。既定は no-op。
    fn apply_cached_cell_text(
        &self,
        _source_id: usize,
        _column: crate::presentation::itemviews::columns::ColumnId,
        _text: String,
    ) {
    }
    /// SVG リソースをカスタムアイコンとして登録し iIcon を返す（#656）。同一リソースは
    /// ビュー内でキャッシュされ 1 回だけ登録される。`apply_resolved_icon` でこの iIcon を
    /// 行へ設定して使う。`tint` は `0xRRGGBB`（`None` は SVG の元色のまま）。既定は未対応（-1）。
    fn custom_icon_from_svg(&self, _res_id: u16, _tint: Option<u32>) -> i32 {
        -1
    }
    /// 1 件のファイルシステム差分をモデル・選択・スクロール・解決アイコンへ反映する (#548)。
    /// フラットモデル以外や対象不在なら `None`。既定は no-op。
    fn apply_diff(&self, _diff: ListDiff) -> Option<ListDiffApplied> {
        None
    }
    /// `prefixes` のどれか自身、またはその配下（区切り境界つき）にあたる行の path 一覧（#2250）。
    /// フラットモデル以外（ツリー）や未対応ビューでは空。既定は no-op。
    fn paths_under_any(
        &self,
        _prefixes: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// 現在の可視範囲（ロール解決の viewport 起動に使う）。
    fn viewport_range(&self) -> ViewportRange {
        ViewportRange::default()
    }
    /// 現在の表示モード（#535）。未対応ビュー・未初期化は `None`。
    fn view_mode(&self) -> Option<crate::presentation::itemviews::item_list_view::ViewMode> {
        None
    }
    /// コンテンツペインの表示モードを List ⇄ Grid で切り替える（#535）。未対応ビューは no-op。
    fn set_view_mode(&self, _mode: crate::presentation::itemviews::item_list_view::ViewMode) {}
    /// 現在のグリッドアイコンサイズ段（#883）。未対応ビュー・未初期化は `None`。
    fn icon_size(&self) -> Option<crate::presentation::itemviews::item_list_view::IconSize> {
        None
    }
    /// グリッドのアイコンサイズ段を設定する（#883）。枠の一辺が変わると旧サムネイルは要求サイズと
    /// 合わなくなるため破棄し、その安定 ID を返す（呼び出し側が解決層で未解決へ戻す）。
    /// 未対応ビューは no-op（空）。
    fn set_icon_size(
        &self,
        _size: crate::presentation::itemviews::item_list_view::IconSize,
    ) -> Vec<usize> {
        Vec::new()
    }
    /// 現在のグループ表示の基準（#880）。グループ化していない・未対応ビューは `None`。
    fn group_role(&self) -> Option<crate::application::item_model::SortRole> {
        None
    }
    /// グループ表示の基準を設定する（#880）。`None` で解除。表示順と件数（折りたたみ）が変わるため
    /// 選択は安定 ID で追従する。未対応ビュー（ツリー）は no-op。
    fn set_group_role(&self, _role: Option<crate::application::item_model::SortRole>) {}
    /// Ctrl+ホイールで確定した新しい表示段（#883）を取り出す。一度取ると `None` に戻る。
    /// 未対応ビューは常に `None`。
    fn take_pending_icon_size(
        &self,
    ) -> Option<(
        crate::presentation::itemviews::item_list_view::ViewMode,
        crate::presentation::itemviews::item_list_view::IconSize,
    )> {
        None
    }
    /// このビューがレイアウトに使っている DPI（#883）。論理 px の設定値を実ピクセルへ換算する
    /// 呼び出し側が使う。未対応ビュー・未初期化は `None`。
    fn dpi(&self) -> Option<u32> {
        None
    }
    /// ユーザーが選んだ「表示する列（可視カラム）」を適用する（#836）。`None` は既定表示の列
    /// （「状態」列は既定非表示, #1105）。List モードでのみ列構成へ反映し、他モードは記憶のみ。
    /// 件数・スクロール・選択は保持する。未対応ビューは no-op。
    fn set_visible_columns(
        &self,
        _columns: Option<Vec<crate::presentation::itemviews::columns::ColumnId>>,
    ) {
    }
    /// 現在の実効的な可視カラム（基本列の集合）を正準順で返す（#836）。既定は全基本列。列選択
    /// メニューのチェック状態やトグルの基準に親（`PaneController`）が使う。未対応ビューは空。
    fn visible_columns(&self) -> Vec<crate::presentation::itemviews::columns::ColumnId> {
        Vec::new()
    }
    /// スクリーン座標が List モードの列ヘッダー帯の内側かを返す（#836）。列選択メニュー（ヘッダー
    /// 右クリック）を出すべきかの判定に使う。未対応ビュー・ヘッダー無しモードは `false`。
    fn point_in_header(&self, _screen_x: i32, _screen_y: i32) -> bool {
        false
    }
    /// スクリーン座標の下にある行の表示 index（#884）。行の無い余白なら `None`。
    ///
    /// コンテキストメニューを「項目向け」と「フォルダー向け（新規作成・貼り付け）」のどちらで
    /// 出すかの判定に使う。フォーカス行では代用できない——余白を右クリックしてもフォーカスは
    /// 動かないので、常に項目向けメニューになってしまう。未対応ビューは `None`（＝余白扱い）。
    fn index_at_point(&self, _screen_x: i32, _screen_y: i32) -> Option<usize> {
        None
    }
    fn get_selected_item_index(&self) -> Option<i32>;
    fn get_selected_item_indices(&self) -> Vec<i32>;
    fn get_focused_item_index(&self) -> Option<i32>;
    /// `index` 行全体が見えるようにスクロールする。
    ///
    /// **このプログラム的スクロールは親へ `ILVN_VIEWPORT_CHANGED` を送らない**（#1116）。
    /// 可視範囲が変わるので、呼び出し側はビューの借用を手放したあとで
    /// [`RolesController::update_roles_viewport_for_active_tab`](crate::presentation::windows::window_state::RolesController::update_roles_viewport_for_active_tab)
    /// を呼び、現れた行のアイコン／サムネイル解決を投入すること。呼ばないと、ユーザーが手で
    /// スクロールするまで仮アイコンのまま残る。
    ///
    /// 通知を view 側から出せないのは、コントローラーが `&mut WindowState` を保持したまま呼ぶ
    /// 経路があるため（`SendMessage` で親ハンドラーへ入ると `WindowState` の再借用になる）。
    fn ensure_visible(&self, index: i32);
    fn set_selected_item(&self, index: i32);
    fn get_item_count(&self) -> i32;
    fn is_selected(&self, index: i32) -> bool;
    fn toggle_selection(&self, index: i32);
    fn select_all(&self, select: bool);
    fn remove_selection_and_focus(&self, index: i32);
    fn has_any_checked(&self) -> bool;
    /// チェックが**ちょうど 1 件**のとき、その表示順インデックス（#1501）。0 件でも 2 件以上でも
    /// `None`。既定は `None`。
    ///
    /// [`has_any_checked`](Self::has_any_checked) と組で「操作対象がちょうど 1 件か」を答える。
    /// [`get_selected_item_indices`](Self::get_selected_item_indices) では代用**できない**
    /// ——あちらが返すのはチェック集合ではなくハイライト選択で、`Vec` の確保も伴う。
    fn single_checked_index(&self) -> Option<usize> {
        None
    }
    /// チェック中の行の実体パス（表示順, #1407）。同一フォルダーの再列挙をまたいでマークを
    /// 持ち越すための採取口。復元は [`set_checks_by_path`](Self::set_checks_by_path)。
    ///
    /// 照合キーが安定 ID ではないのは、再列挙で作られる新しいモデルが番号を振り直すため。
    /// **名前ではなくパス**なのは、検索結果（`search://`）が複数フォルダーを平坦化するため
    /// ——名前で戻すと別の場所の同名ファイルまでマークされ、その後の削除・移動が意図より
    /// 広い集合へ向く。即時フィルター（#642）で隠れているチェックは含まない。既定は空。
    fn checked_paths(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// `paths` に載っている行だけをチェックした状態にする（#1407）。載っていない行のチェックは
    /// 落とす（加算ではなく置き換え）。`..` は常にチェックしない。既定は no-op。
    fn set_checks_by_path(&self, _paths: &std::collections::HashSet<std::path::PathBuf>) {}
    /// チェック中の行の**名前**（表示順, #1459 M3）。逆ペインへのマーク転写用の採取口。
    ///
    /// [`checked_paths`](Self::checked_paths) と違いパスでなく名前を使うのは、渡す先が
    /// **別のペイン**だから——別ペインのパスは指す実体が違い、クラウド（Google Drive / Box）
    /// ではパスが ID なので照合キーにできない。`..` は含まない。既定は空。
    fn checked_names(&self) -> Vec<String> {
        Vec::new()
    }
    /// `keys` に名前キーが載っている表示中の行を加算でチェックする（#1459 M3、逆ペインへの
    /// マーク転写）。既存のチェックは保持する。`..` は常にチェックしない。戻り値は該当した
    /// 行数（既にチェック済みの行を含む）。既定は 0（no-op）。
    fn mark_by_names(
        &self,
        _keys: &std::collections::HashSet<String>,
        _case: NameEquivalence,
    ) -> usize {
        0
    }
    /// `indices` に載っている**表示順インデックス**の行を加算でチェックする（#2293、検索中の
    /// 全マーク）。既存のチェックは保持する。`..` は常にチェックしない。範囲外の index は無視
    /// する。戻り値は該当した（保護行を除いた）行数。既定は 0（no-op）。
    ///
    /// [`mark_by_names`](Self::mark_by_names) と役割は同じ「加算マーク」だが、キーが名前で
    /// なく index なのは、`search://` のように複数フォルダーを平坦化するビューでは同名の
    /// 非該当行まで拾ってしまうため（呼び出し側が `SearchController::is_hit` で行単位に
    /// 判定した結果をそのまま渡す）。
    fn mark_indices(&self, _indices: &[usize]) -> usize {
        0
    }
    /// 現在のスクロール位置（px, #1407）。既定は 0。
    fn scroll_offset(&self) -> i32 {
        0
    }
    /// スクロール位置を戻す（px, #1407）。範囲外の値はビュー側でクランプされる。
    ///
    /// [`ensure_visible`](Self::ensure_visible) と同じく **`ILVN_VIEWPORT_CHANGED` は送らない**
    /// （#1116）。可視範囲が変わるので、呼び出し側はビューの借用を手放したあとでロール解決の
    /// viewport を更新すること。既定は no-op。
    fn set_scroll_offset(&self, _offset: i32) {}
    fn clear_all_selection_and_focus(&self);
    fn apply_theme(&self, theme: &Theme, font: HFONT);
    /// 非アクティブペインの減光量を設定する（#1429）。`alpha` は中身の上へ被せる地色ベールの
    /// 不透明度で、**0 は減光しない**（アクティブペイン・設定オフ・ハイコントラスト）。
    ///
    /// 「自分がアクティブか」をビューが判断することはできない（フォーカスの有無は代用に
    /// ならない——アプリの非アクティブ化で両ペインが失い、ツリーも同じビュー実装を使う）ため、
    /// [`PaneManager`](crate::presentation::windows::window_state::PaneManager) が配る。
    /// 値が変わったときだけ再描画すること。既定は no-op。
    fn set_inactive_dim(&self, _alpha: u8) {}
    /// インクリメンタルサーチの一致範囲ハイライトに使う照合器を設定する（#1469）。`None` は
    /// ハイライトしない。`marked_only` はマークサーチ中（#2293 M2）かどうかで、真のときは
    /// 未チェック行の一致箇所を塗らない。既定は no-op（未対応ビュー）。
    fn set_search_highlight(
        &self,
        _matcher: Option<
            std::sync::Arc<crate::application::incremental_matcher::IncrementalMatcher>,
        >,
        _marked_only: bool,
    ) {
    }
    /// 内部 D&D（#587）。クライアント座標 `(x, y)` の行がドロップ可能なフォルダー行なら表示
    /// インデックスを返す（`..` は除外）。ファイル行・余白は `None`（＝現在ディレクトリへのドロップ）。
    /// 既定 `None`。
    fn folder_index_at(&self, _x: i32, _y: i32) -> Option<usize> {
        None
    }
    /// 内部 D&D（#587）。ドロップ確定情報を取り出す（取り出すとクリアする）。既定 `None`。
    fn take_pending_drop(&self) -> Option<PendingDrop> {
        None
    }
    /// 列ヘッダークリックで確定したソート要求 [`SortSpec`] を取り出す（#540 Phase 2）。
    /// 取り出すとクリアする。既定 `None`。
    fn take_pending_sort(&self) -> Option<SortSpec> {
        None
    }
    /// 利用者から見た現在のソート [`SortSpec`]（#1480）。最後に要求したソートを
    /// モデルの値より優先する。既定は名前・昇順の単一キー。
    fn current_sort(&self) -> SortSpec {
        SortSpec::default()
    }
    /// ヘッダー以外の経路（ソートコマンド、#1480）で要求したソートを、次のヘッダークリックの
    /// トグル基準として記録する。既定 no-op。
    fn note_requested_sort(&self, _spec: SortSpec) {}
    /// 記録した要求を捨て、トグル基準とチェック表示をモデルの実際の並びへ戻す（#1480）。
    /// 背景ソートの結果が適用されずに捨てられたときに使う。既定 no-op。
    fn forget_requested_sort(&self) {}
    /// モデルが実際に持っているソート（要求の記録を見ない）。テスト専用。既定 `None`。
    #[cfg(test)]
    fn model_sort(&self) -> Option<SortSpec> {
        None
    }
    /// インラインリネーム（#899）を表示順 `index` の行で開始する。名前セルの矩形に `EDIT` を
    /// 重ね、拡張子を除く basename を選択した状態でフォーカスを移す。開始できたら `true`。
    /// ツリーモード・範囲外・`..` など開始できない場合は `false` を返し、呼び出し側は従来の
    /// リネームダイアログへフォールバックする。既定 `false`（インライン編集を持たないビュー）。
    ///
    /// `initial` があれば、行の表示名の代わりにそれを EDIT の初期テキスト（basename の選択範囲・
    /// 「変更なし」の比較元もそれ）にする（#2414）。行の表示名が実名でない一覧（Shell 一覧は
    /// 拡張子が落ちる・`desktop.ini` の別名になる）で、実名から編集を始めるための口。
    fn begin_inline_rename(&self, _index: usize, _initial: Option<&str>) -> bool {
        false
    }
    /// インラインリネームが確定した `(表示 index, 入力された新しい名前)` を取り出す（取り出すと
    /// クリアする）。`ILVN_RENAME_COMMIT` 受信時に呼ぶ。既定 `None`。
    fn take_pending_rename(&self) -> Option<(usize, String)> {
        None
    }
    /// `Tab` / `Shift+Tab` で続けて編集したい**隣の行の表示 index** を取り出す（取り出すと
    /// クリアする、#1453）。`ILVN_RENAME_COMMIT` 受信時に [`Self::take_pending_rename`] と対で
    /// 呼ぶ。呼び出し側は**その場で**名前と実体パスへ解決してからタブの保留値へ積み、改名が
    /// 着地して一覧が落ち着いた時点で編集を開く（表示 index は再列挙をまたぐと別の行を指す）。
    /// 既定 `None`。
    fn take_pending_advance(&self) -> Option<usize> {
        None
    }
    /// スプリングローディング（#902）が決めた遷移先の表示インデックスを取り出す（取り出すと
    /// クリアする）。`ILVN_SPRING_NAVIGATE` 受信時に呼ぶ。既定 `None`。
    fn take_pending_spring(&self) -> Option<usize> {
        None
    }
    /// 中クリックされた行の表示インデックスを取り出す（取り出すとクリアする、#1418）。
    /// `ILVN_MIDDLE_CLICK` 受信時に呼ぶ。未対応ビューは `None`（既定）。
    fn take_pending_middle_click(&self) -> Option<usize> {
        None
    }
    /// インフォチップ用に生成してほしいサムネイルの `(表示 index, 安定 ID)` を取り出す（取り出すと
    /// クリアする、#1435）。`ILVN_TIP_THUMBNAIL_WANTED` 受信時に呼ぶ。未対応ビューは `None`。
    fn take_pending_tip_thumbnail(&self) -> Option<(usize, usize)> {
        None
    }
    /// インフォチップ用のサムネイル生成（#1435）の結果を渡す。`None` は「作れなかった」。
    /// 既定は no-op（`thumb` は drop で解放される）。
    fn apply_tip_thumbnail(
        &self,
        _source_id: usize,
        _thumb: Option<Box<dyn crate::application::roles_updater::ThumbBitmap>>,
    ) {
    }
    /// 保存済みの列幅（#834・`ViewProperties.column_widths` 由来）を適用する。`widths` は列
    /// config キー（"name" 等）→ 96dpi 論理 px。未対応ビューは no-op。既定 no-op。
    fn apply_saved_column_widths(&self, _widths: &std::collections::BTreeMap<String, i32>) {}
    /// 列リサイズ確定時に親へ渡す列幅マップ（#834）を取り出す（取り出すとクリア）。値は保存対象
    /// 列の 96dpi 論理 px。`ILVN_COLUMN_RESIZED` 受信時に呼ぶ。既定 `None`。
    fn take_pending_column_widths(&self) -> Option<std::collections::BTreeMap<String, i32>> {
        None
    }
    /// 列の幅を内容へ合わせる（オートフィット、#1499）。`column` が `None` なら表示中の全列。
    /// 合わせられたら `true`。確定した幅は列ドラッグと同じ pending に載るので、呼び出し側は
    /// [`take_pending_column_widths`](Self::take_pending_column_widths) で引き取って保存する。
    /// 未対応ビュー・ヘッダー無しモードは `false`（既定）。
    fn autofit_columns(
        &self,
        _column: Option<crate::presentation::itemviews::columns::ColumnId>,
    ) -> bool {
        false
    }
    /// 常時オートフィット（#1829）の合わせ直しを要求する。設定を on にした直後に呼ぶ。
    /// 未対応ビューは何もしない（既定）。
    fn request_auto_fit(&self) {}
    /// 列の自動非表示（#1422）を判定し直す。設定を切り替えた直後に呼ぶ。未対応ビューは何も
    /// しない（既定）。
    fn refresh_column_layout(&self) {}
    /// スクリーン座標の下にある列の安定 ID（#1499）。ヘッダー帯の外・未対応ビューは `None`
    /// （既定）。ヘッダー右クリックのメニューが「押した列」を掴むために使う。
    fn column_at_point(
        &self,
        _screen_x: i32,
        _screen_y: i32,
    ) -> Option<crate::presentation::itemviews::columns::ColumnId> {
        None
    }
    /// ソート指定（主キー + 副キー）を **同期で** 適用し、表示順を再構築する（#540 Phase 2a）。選択・
    /// スクロールを保持する。フラットモデル以外では no-op。既定 no-op。
    fn set_sort(&self, _spec: SortSpec) {}
    /// 自然順ソート（#1357）の切り替えを適用し、表示順を再構築する。選択・スクロールを保持する。
    /// 一覧・ツリーの**両方**に効く。既定 no-op。
    fn set_natural_sort(&self, _natural: bool) {}
    /// オンデマンドで計算した配下の合計サイズ（#39）を比較キーへ載せる（#1426）。`sizes` は
    /// `(安定 ID, バイト数)`。現在のソートがサイズ列なら並べ替えが起きて `true` を返す（選択・
    /// スクロールは保持する）。既定 `false`（＝並べ替えなし）。
    fn apply_measured_sizes(&self, _sizes: &[(usize, u64)]) -> bool {
        false
    }
    /// まだメタデータを走査していない（比較キーが未走査の）行の安定 ID（#1385）。ディレクトリと
    /// `..` は作成時点で走査済み扱いなので含まない。フラットモデル以外・未対応ビューは空（既定）。
    fn unscanned_metadata_ids(&self) -> Vec<usize> {
        Vec::new()
    }
    /// 全件走査（#1385）で読んだメタデータを比較キーへ載せる。`entries` は `(安定 ID, 値)` で、
    /// 値 `None` は「持たない」（走査済みの空）。現在のソートにメタデータを含むなら並べ替えが起きて
    /// `true` を返す（選択・スクロールは保持する）。既定 `false`（＝並べ替えなし）。
    fn apply_item_metadata(
        &self,
        _entries: &[(
            usize,
            Option<std::sync::Arc<crate::domain::item_metadata::ItemMetadata>>,
        )],
    ) -> bool {
        false
    }
    /// 背景 stat（#2327）で陳腐化が分かった行について、サイズ列の**キャッシュ由来（stale）の
    /// 上書きだけ**を外し、比較キー（`apply_measured_sizes` が載せた計算値）も一緒に外す。
    /// その場で測った上書き（stale でない）や、上書きの無い行には触らない。`source_ids` は
    /// `(安定 ID)`。現在のソートがサイズ列で並べ替えが起きたら `true`（選択・スクロールは
    /// 保持する）。既定 `false`（＝並べ替えなし）。フラットモデル以外では no-op。
    fn discard_cached_sizes(&self, _source_ids: &[usize]) -> bool {
        false
    }
    /// 背景ソート（#540 Phase 2b 経路B）用に、現在のキー・表示順のスナップショットを取り出す。
    /// フラットモデルのみ `Some`。既定 `None`（背景ソート非対応＝同期にフォールバック）。
    fn sort_snapshot(&self) -> Option<crate::application::item_model::SortSnapshot> {
        None
    }
    /// 背景ソートが算出した新しい表示順 `order` を適用する（#540 Phase 2b 経路B）。選択・スクロールを
    /// 保持する。フラットモデル以外では no-op。既定 no-op。
    fn apply_sorted_order(&self, _spec: SortSpec, _order: Vec<usize>) {}
    /// 表示順 `index` の安定 ID（フラットモデルは source index）。ソート後の `roles_updater`
    /// 再登録で安定キーを揃えるのに使う（#540 Phase 2）。既定 `None`。
    fn stable_id(&self, _index: usize) -> Option<usize> {
        None
    }
    /// 表示順 `index` のアイテムを複製して返す（#625 単一ソース化）。消費側が表示 index から
    /// ドメインオブジェクトを引く入口。モデルは内部可変性の背後にあるため借用ではなく複製を返す。
    /// 範囲外・モデル未設定なら `None`。既定 `None`。
    fn item_at(&self, _index: usize) -> Option<FileItem> {
        None
    }
    /// 表示順 `index` の行の、メタデータの走査状態つきの値の複製（#2578）。タグ自動付与ルール・
    /// ユーザーコマンドの `when` が、選択項目の走査済みの値を引く入口。範囲外・モデル未設定・
    /// 値を持たないモデルは `None`。既定 `None`。
    fn metadata_at(&self, _index: usize) -> Option<crate::application::item_model::MetadataKey> {
        None
    }
    /// 全アイテムを表示順に走査し、各 `(表示 index, 安定 ID, &FileItem)` を `f` へ渡す
    /// （#625 単一ソース化）。全件 `item_at` の複製を避けつつ反復消費（roles 登録・名前解決・
    /// 件数集計）を行うための入口。`f` 内で再度ビューのメソッド（`state_mut`）を呼ぶと二重可変
    /// 借用になるため、roles 登録に必要な安定 ID は引数で渡す。object-safe にするため
    /// `&mut dyn FnMut` を取る。既定 no-op。
    fn for_each_item(&self, _f: &mut dyn FnMut(usize, usize, &FileItem)) {}
    /// 即時フィルター（#642）を無視して全アイテムを走査する（#861 フォルダー比較）。比較の相手側は
    /// 「表示中の行」ではなく「フォルダーに実在する項目」でなければならないため、`for_each_item`
    /// とは別の入口にしてある。既定 no-op。
    fn for_each_unfiltered_item(&self, _f: &mut dyn FnMut(&FileItem)) {}
    /// フィルターを無視した全項目を安定 ID つきで回す（#1385）。メタデータの全件走査は、即時
    /// フィルターで隠れた行にも値を載せる。既定 no-op。
    fn for_each_unfiltered_item_with_id(&self, _f: &mut dyn FnMut(usize, &FileItem)) {}
    /// 即時フィルター（#642）の照合語を適用する。非該当行を隠し選択は安定 ID で追従する。
    /// `query` が空 / `None` で解除。フラットモデル以外では no-op。既定 no-op。
    fn set_filter(&self, _query: Option<&str>) {}
    /// [`set_filter`](Self::set_filter) と同じだが、フォルダーを照合から免除して常に表示する
    /// （保持フィルター #1347 用、#2229）。フォルダー選択を辿り・選ぶ導線として残すため。
    /// 一時的な入力中の即時フィルターは `set_filter` を使い続けフォルダーも絞る。既定 no-op。
    fn set_held_filter(&self, _query: &str) {}
    /// 即時フィルターがメタデータ条件を含むか（#2572）。真なら全件走査の結果で評価する。既定は false。
    fn filter_reads_metadata(&self) -> bool {
        false
    }
    /// 表示中の（`..` 以外の）行に、メタデータが未走査のファイルがあるか（#2578）。パターン一括
    /// マークがメタデータ条件を評価する前に、走査を待つ必要があるかの判定に使う。既定は false。
    fn mark_awaits_metadata(&self) -> bool {
        false
    }
    /// パターン一括マーク（#860 / #1487）。`spec` に該当する表示中の行のチェックを、`spec` の
    /// 動作（付与 / 解除 / 反転）どおりに動かす。既定 no-op。
    ///
    /// 入力の解析は呼び出し側（Omnibar）が済ませてある——書式の誤りは利用者へ知らせる必要が
    /// あり、それができるのは解析した場所だけだから。
    fn mark_by_pattern(&self, _spec: &MarkPatternSpec) {}
    /// パターン一括マークのトグル（#860）。該当行が全てチェック済みなら解除、そうでなければ
    /// 付与する。`spec` の動作スイッチは見ない（対象の絞り込みだけを使う）。既定 no-op。
    fn toggle_mark_by_pattern(&self, _spec: &MarkPatternSpec) {}
    /// チェック反転（#860）。`..` を除く全行のチェックを各々反転する。既定 no-op。
    fn invert_checks(&self) {}
    /// カーソル以降をマーク（#1346）。表示中の行のうちカーソル行から末尾までを加算でマークする
    /// （`..` を除く）。既存のマークは保持する。既定 no-op。
    fn mark_to_end(&self) {}
    /// カーソル以前をマーク（#1346）。[`Self::mark_to_end`] と逆方向。既定 no-op。
    fn mark_to_start(&self) {}
    /// 直前のマーク位置からの範囲マーク（#1346）。起点からカーソル行までを加算でマークし、
    /// 適用できたら起点をカーソル行へ更新する。起点が無ければ何もせず `false` を返す。
    /// 既定 no-op（`false`）。
    fn mark_range_from_anchor(&self) -> bool {
        false
    }
    /// 同種マーク（#1459 M2）。カーソル行と `kind` の基準で同種の表示中の行をまとめて加算で
    /// マークする（`..` は除外）。カーソルが無い・カーソルが `..` のときは `None`。既定 no-op
    /// （`None`）。
    fn mark_similar(
        &self,
        _kind: crate::presentation::itemviews::controller::SimilarKind,
        _case: NameEquivalence,
    ) -> Option<usize> {
        None
    }
    /// フォルダー比較マーク（#861）。逆ペインの索引 `other` と突き合わせ、`criteria` に該当する
    /// 表示中の行をまとめてチェックする（既存のチェックは保持）。既定 no-op。
    fn mark_by_compare(
        &self,
        _other: &crate::application::folder_compare::FolderIndex,
        _criteria: crate::application::folder_compare::CompareCriteria,
    ) {
    }
    /// ビュー内プレースホルダー（#897）の状態を設定する。行が 1 件も無いときだけ、対応する
    /// グリフとメッセージがビュー中央へ描かれる（1 件でもあれば描画側が黙るため、呼び出し側は
    /// 件数を気にせず「状態」だけ伝えてよい）。即時フィルター 0 件はビュー側がモデルから導出する
    /// ためここでは扱わない。既定 no-op。
    fn set_placeholder(
        &self,
        _placeholder: crate::presentation::itemviews::item_list_view::ViewPlaceholder,
    ) {
    }
    /// 即時フィルターが有効か（#642）。既定 `false`。
    fn filter_active(&self) -> bool {
        false
    }
    /// フィルターを無視した `..` を除く全件数（状態バー「N / M」の分母 M, #642）。既定 0。
    fn total_item_count(&self) -> usize {
        0
    }
    /// 操作対象の要約（件数 / ファイルのみのサイズ合計 / ファイルを含むか, #680 / #2424）。
    ///
    /// 数えるのは `Pane::get_selected_file_items` と同じ集合——チェック（マーク）があれば
    /// チェック集合、無ければフォーカス行 1 件（`..` は数えない）。ハイライトではない。
    ///
    /// ステータスバーが選択変更のたびに呼ぶため、実装は `FileItem` を複製せずモデル上で
    /// 集計し、走査量をマーク件数に留めること（一覧の総件数に依存させない）。既定は空。
    fn selection_summary(&self) -> crate::presentation::utils::SelectionSummary {
        crate::presentation::utils::SelectionSummary::default()
    }
    /// マーク（チェック）集合の世代。チェックが書き換わるたびに変わる（実ビューは
    /// `SelectionManager::check_epoch`）。O(1) で、一覧を走査しない。詳細タブ（#1507）が
    /// 「マークの集合が変わったか」を全行走査なしで知るために使う。既定 0。
    fn mark_epoch(&self) -> u64 {
        0
    }
    /// ファイルタイプサマリー（#1467）の集計を、**表示中の一覧**と**チェック集合**の 2 本
    /// まとめて返す。チェックに数えられるものが無ければ 2 本目は `None`。既定は空。
    ///
    /// 2 本目がチェック（ハイライトではない）なのは、他のコマンドが「選択項目」と呼ぶものと
    /// 揃えるためである（ハイライトは実質カーソル行。`ItemListView::file_type_summaries` の
    /// doc を参照）。
    ///
    /// 1 呼び出しで両方返すのは、全件の走査中に選択を問い合わせる形にすると、実装側が
    /// 一覧の内部状態を二重に借りることになるため。
    fn file_type_summaries(
        &self,
    ) -> (
        crate::application::file_type_summary::FileTypeSummary,
        Option<crate::application::file_type_summary::FileTypeSummary>,
    ) {
        (
            crate::application::file_type_summary::FileTypeSummary::default(),
            None,
        )
    }
    /// 一覧エクスポート（#1366）の対象。チェック集合（`..` を除く）が空でなければそれ、
    /// 空なら表示中の全行（`..` を除く）。2 つ目はチェックから取ったか。既定は空。
    ///
    /// チェックを見る理由は [`file_type_summaries`](Self::file_type_summaries) と同じ。
    fn export_targets(&self) -> (Vec<crate::domain::FileItem>, bool) {
        (Vec::new(), false)
    }
    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。既定 no-op。
    ///
    /// 名前は `SetWindowTextW` で**一度置いてくる**ため、言語を変えても書き戻らない。
    /// 生成時と同じ関数を呼ぶ実装にすること（キーを 2 か所へ書くと片方だけ古くなる）。
    fn apply_accessible_name(&self) {}
    /// 先頭/末尾へフォーカスを移す（`Ctrl+Home` / `Ctrl+End` 等, #1390）。`extend` は範囲選択
    /// （チェック連動, #1423）。既定 no-op。
    ///
    /// **非同期**（自分の窓へ `PostMessage`）で実装すること。呼び出し側（コマンドハンドラー）は
    /// `WindowState` を借用中に呼ぶことがあり、同期に実行すると親通知（`ILVN_*`）が同じ借用へ
    /// 再入する。ポストされた側は実キー押下（`WM_KEYDOWN` の Home/End）と**同じ経路**を通って
    /// 移動を適用するため、ツリー選択通知（ナビゲーション駆動）・`ILVN_VIEWPORT_CHANGED`
    /// （ロール解決）も同じタイミングで非同期に出る。**呼び出し側は `update_roles_viewport` を
    /// 呼び直さなくてよい。**
    fn navigate_to_edge(&self, _to_end: bool, _extend: bool) {}
}

/// TabControl操作の抽象インターフェース
pub trait TabControlOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    /// タブを挿入する。`icon` が `Some` の場合はアイコンを表示する。
    /// `icon` の所有権はこのメソッドに移り、内部で `DestroyIcon` が呼ばれる。
    fn insert_tab(&mut self, index: usize, text: &str, icon: Option<HICON>);
    fn delete_tab(&mut self, index: usize);
    /// タブを `from` から `to` へ移す（ドラッグ並べ替え, #901）。
    ///
    /// `to` は **`from` を取り除いたあとの列**に対する挿入位置（`Vec::remove` → `Vec::insert`
    /// と同じ規約）。選択中タブは index ではなく同一性で追随する。
    fn move_tab(&mut self, from: usize, to: usize);
    fn set_item_text(&mut self, index: usize, text: &str);
    /// 表示順 `index` のタブが帯に今表示している見出し。範囲外なら `None`。
    /// FS に問い合わせない＝ドラッグ中に毎回引いてよい。
    fn caption(&self, index: usize) -> Option<String>;
    /// タブのアイコンを更新する。将来のフォルダー固有アイコン表示向け拡張ポイント。
    /// `icon` の所有権はこのメソッドに移り、内部で `DestroyIcon` が呼ばれる。
    fn set_tab_icon(&mut self, tab_index: usize, icon: HICON);
    /// タブが読み込み中（ディレクトリ列挙の進行中）かを設定する（#679）。
    ///
    /// 立っている間、そのタブのアイコンは回転するスピナーへ差し替わる。値の出どころは
    /// [`Tab::in_flight_listing`](crate::presentation::windows::window_state::Tab::in_flight_listing)
    /// で、[`Pane::sync_tab_loading`](crate::presentation::components::pane::Pane::sync_tab_loading)
    /// がまとめて押し込む。
    fn set_tab_loading(&mut self, tab_index: usize, loading: bool);
    /// タブロック（#1395）の表示状態を設定する。値の出どころは
    /// [`Tab::attrs`](crate::presentation::windows::window_state::Tab::attrs) の `locked` で、
    /// [`Pane::sync_tab_locks`](crate::presentation::components::pane::Pane::sync_tab_locks)
    /// と [`Pane::sync_tabs`](crate::presentation::components::pane::Pane::sync_tabs) が押し込む。
    /// 立っているタブは × の代わりに錠を描き、× の当たり判定を立てない。
    fn set_tab_locked(&mut self, tab_index: usize, locked: bool);
    /// タブの色分け（#1437）の表示状態を設定する。`None` は無色。値の出どころは
    /// `TabDecorationManager`（キーはタブが開いているパスの正規 URL）で、
    /// [`Pane::sync_tabs`](crate::presentation::components::pane::Pane::sync_tabs) と
    /// [`Pane::add_tab_at`](crate::presentation::components::pane::Pane::add_tab_at)、
    /// [`Pane::refresh_tab_label`](crate::presentation::components::pane::Pane::refresh_tab_label)、
    /// [`Pane::apply_decoration`](crate::presentation::components::pane::Pane::apply_decoration)
    /// が押し込む。
    fn set_tab_color(&mut self, tab_index: usize, color: Option<crate::domain::tag::TagColor>);
    /// アニメーション設定（`SPI_GETCLIENTAREAANIMATION`）を読み直してスピナーの回転を
    /// 合わせ直す（#679）。読み込み状態は変えない。
    ///
    /// 子ウィンドウには `WM_SETTINGCHANGE` が届かないため、トップレベル側
    /// （[`main_window::layout`](crate::presentation::windows::main_window::layout)）が
    /// `SPI_SETCLIENTAREAANIMATION` を受けて呼ぶ。呼ばないと、列挙中に設定を切り替えても
    /// 回りっぱなし／止まりっぱなしになる。
    fn refresh_animation_setting(&mut self);
    fn get_current_sel(&self) -> Option<usize>;
    fn set_current_sel(&mut self, index: usize);
    fn apply_theme(&mut self, theme: &Theme, font: HFONT);
    fn set_dpi(&mut self, dpi: u32);
    fn hit_test(&self, pt: POINT) -> Option<usize>;
    /// 右クリックメニューが対象にしているタブを立てる / 倒す（#1734）。
    ///
    /// 立っている間、そのタブは**ポインタが離れていても hover の見た目**で描かれる。
    /// メニューは押したタブを対象に取るが選択もアクティブ化もしないので、これが唯一の
    /// 「どれを基準に閉じようとしているか」の目印になる（ポップアップがキャプチャを取ると
    /// hover は `WM_MOUSELEAVE` で消える）。
    ///
    /// 呼ぶのは
    /// [`MainWindowActions::show_tab_context_menu`](crate::presentation::windows::main_window_actions::MainWindowActions)
    /// だけで、開く直前に `Some` を、閉じた直後に `None` を渡す**1 往復**。選ばれずに閉じても
    /// 倒すこと（倒し忘れると目印が居座る）。
    fn set_menu_target(&mut self, index: Option<usize>);
    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。既定 no-op。
    /// 詳細は [`ListViewOperation::apply_accessible_name`]。
    fn apply_accessible_name(&self) {}
}

/// TreeView 操作の抽象インターフェース（プレゼンテーション層のポート）。
///
/// アプリ層（tree_controller / treeview_notify_handler / keyboard 等）はこのトレイト越しに
/// ツリーを駆動する。本番実装はオーナードロー統一ビュー
/// [`ItemListView`](crate::presentation::itemviews::item_list_view::ItemListView) の tree モード。
///
/// ネイティブ TreeView の `HTREEITEM` に代わり、**安定なノードハンドル**（`usize` ＝
/// [`TreeItemModel`](crate::application::tree_item_model::TreeItemModel) のアリーナ index）で
/// ノードを識別する。展開/折り畳み/ソートで表示順が変わってもハンドルは不変のため、
/// node→VirtualPath 対応と非同期ロール解決の bookkeeping を駆動側（`tree_controller`）が安全に
/// 保持できる（List 側の roles_updater と同じ責務配置）。
pub trait TreeViewOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn set_visible(&self, visible: bool);
    /// ルート群を含むツリーモデルを差し替える（ビューがモデルを所有する）。
    fn set_model(&self, model: Box<dyn ItemModel>);
    /// ルートノードのハンドル列（表示順）。`set_model` 直後に root→VirtualPath を登録する。
    fn root_nodes(&self) -> Vec<usize>;
    /// ノード `node` へ遅延取得した子を取り付け、取り付けた子ハンドル列（表示順）を返す。
    fn set_children(&self, node: usize, children: Vec<FileItem>) -> Vec<usize>;
    /// `set_children` の固定順版（#656）。子を**与えた順序のまま**取り付け、以後もこのノードの
    /// 子を並べ替えない（セクション見出し直下の固定配置用。ピン留めは config の登録順 #657、
    /// クラウドはサービスの固定順 #656、WSL は列挙側で確定済みの順 #658）。既定は
    /// `set_children` に委譲。
    fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children(node, children)
    }
    /// 展開済みノード `parent` へ子 `item` を 1 件追加し、そのハンドルを返す（既存子は保持）。
    fn append_child(&self, parent: usize, item: FileItem) -> Option<usize>;
    /// `parent` の子 `child` を取り除く（ツリー差分更新の REMOVED 用 #549）。除去できたら `true`。
    fn remove_child(&self, parent: usize, child: usize) -> bool;
    /// `parent` の子 `child` を、現在の並びで `slot` 番目の子の**手前**へ移す（ピン留めの
    /// D&D 並べ替え #1899）。並びが変わったら `true`。
    ///
    /// ノードを作り直さないので、`child` とその子孫の展開状態・ロード状態・アイコンは残る
    /// （セクションごと作り直すと展開済みのピンの下が全部畳まれる）。`slot` は**取り除く前**
    /// の並びで数える。`set_children_ordered` で取り付けた固定順のノード向け。既定 `false`。
    fn move_child(&self, _parent: usize, _child: usize, _slot: usize) -> bool {
        false
    }
    /// `parent` の子 `child` の表示元データを `item` へ差し替え、表示位置を再ソートする
    /// （ツリー差分更新の RENAMED 用 #549）。展開状態・子ノードは保持する。
    fn update_child(&self, parent: usize, child: usize, item: FileItem);
    /// ノード `node` の直下の子ハンドル列（表示順）。
    fn node_children(&self, node: usize) -> Vec<usize>;
    /// ノード `node` の表示テキスト（`gdrive://{id}` 等パスと乖離する表示名も保持）。
    fn node_text(&self, node: usize) -> Option<String>;
    /// ノード `node` の表示テキストを差し替える（ロケール切替の載せ直し用 #1675）。
    ///
    /// ノードを作り直さないので**展開状態・選択・スクロール位置は動かない**。並べ替えも
    /// 起きないため、**並びが名前に依存しないノード**（セクション見出し＝ルート、および
    /// 固定順で取り付けた子）にだけ使うこと。名前で並ぶ兄弟の改名は `update_child`。
    fn set_node_text(&self, node: usize, text: String);
    /// ノード `node` の親ハンドル（ルートは `None`）。ノードの性質にはパスからは判別できず
    /// **所属セクションで決まる**ものがある（`pinned://` 直下のピン留め項目は実フォルダーの
    /// パスを持つが改名させない #1050）。その判定に使う。既定 `None`。
    fn node_parent(&self, _node: usize) -> Option<usize> {
        None
    }
    /// ノード `node` が子取得済みか（未ロードのコンテナ展開時に遅延ロードが要る判定）。
    fn is_node_loaded(&self, node: usize) -> bool;
    /// ノード `node` が現在展開されているか（ツリー監視の対象収集に使う #537）。
    fn is_node_expanded(&self, node: usize) -> bool;
    /// ノード `node` が可視ツリー上に存在するか（＝全祖先が展開済み。ビューポート可視とは別）。
    /// ツリー監視は「可視ツリー上かつ展開中」のノードだけを対象にする (#537)。
    fn is_node_visible(&self, node: usize) -> bool;
    /// ツリーの絞り込み照合語を設定する（`None` / 空で解除 #1447）。一致ノードとその祖先だけを
    /// 表示し、展開状態は変えない。選択は絞り込み後も表示されているノードに限って保つ。
    fn set_tree_filter(&self, query: Option<&str>);
    /// ツリーが絞り込み中か（#1447）。
    fn tree_filter_active(&self) -> bool;
    /// ノード `node` を「未展開・未ロード・子なし」へ戻す（クラウドルート refresh 用）。
    fn reset_node_children(&self, node: usize);
    /// ノード `node` をプログラム的に展開する（子取得は駆動側が別途行う）。
    fn expand_node(&self, node: usize);
    /// ノード `node` をプログラム的に折り畳む。
    fn collapse_node(&self, node: usize);
    /// すべてのノードを折り畳む（#1752）。
    ///
    /// 既定実装は置かない。no-op の既定を置くと、実装し忘れたビューでは**コンパイルも通り
    /// テストも緑のまま何も畳まれない**（実際、既定を置いた最初の版ではモックが素通りして
    /// コントローラーのテストが空振りした）。
    fn collapse_all_nodes(&self);
    /// ノード `node` を単独選択・フォーカスし可視へスクロールする（選択変化通知は送らない）。
    fn select_node(&self, node: usize);
    /// 現在ユーザー選択されているノードハンドル。ネイティブ TreeView の `get_selected_item` 相当。
    fn selected_node(&self) -> Option<usize>;
    /// ノード `node` の解決済み実アイコンを反映する（ロール解決完了時に呼ぶ）。
    /// `icon` はアイコン索引とシェルのオーバーレイ索引の対（#898）。
    fn apply_resolved_icon_for_node(&self, node: usize, icon: IconRef);
    /// カスタムアイコン（クラウドルートの SVG 等）を描画用イメージリストへ追加し iIcon を返す。
    /// `apply_resolved_icon_for_node` でこの iIcon をノードへ設定して使う。失敗時は -1。
    fn add_custom_icon(&self, icon: HICON) -> i32;
    /// SVG リソースをカスタムアイコンとして登録し iIcon を返す（#656）。同一リソースは
    /// ビュー内でキャッシュされ 1 回だけ登録される（ツリー再構築で成長しない）。`tint` は
    /// `0xRRGGBB`（`None` は SVG の元色のまま）。既定は -1。
    fn custom_icon_from_svg(&self, _res_id: u16, _tint: Option<u32>) -> i32 {
        -1
    }
    /// 展開され子取得待ちのノードハンドルを取り出す（`ILVN_EXPAND_NEEDED` 受信時）。
    fn take_pending_expand(&self) -> Option<usize>;
    /// 中クリックされたノードハンドルを取り出す（取り出すとクリアする、#1418）。
    /// `ILVN_MIDDLE_CLICK` 受信時に呼ぶ。未対応ビューは `None`（既定）。
    fn take_pending_middle_click_node(&self) -> Option<usize> {
        None
    }
    /// 修飾キー付きで左クリックされたノードハンドルと、その意図を取り出す（取り出すとクリア
    /// する、#1468）。`ILVN_TREE_MODIFIER_CLICK` 受信時に呼ぶ。未対応ビューは `None`（既定）。
    fn take_pending_modifier_click_node(
        &self,
    ) -> Option<(
        usize,
        crate::presentation::itemviews::item_list_view::ModifierClickAction,
    )> {
        None
    }
    /// インラインリネーム（#1050）をノード `node` の行で開始する。名前セルの矩形に `EDIT` を
    /// 重ね、拡張子を除く basename を選択した状態でフォーカスを移す。開始できたら `true`。
    /// 折り畳まれていて可視でない場合などは `false` を返し、呼び出し側は従来のリネーム
    /// ダイアログへフォールバックする。**改名してよいノードかの判断は呼び出し側の責務**
    /// （ビューは FS もセクション構成も知らない）。既定 `false`。
    fn begin_inline_rename_node(&self, _node: usize) -> bool {
        false
    }
    /// インラインリネームが確定した `(ノードハンドル, 入力された新しい名前)` を取り出す
    /// （取り出すとクリアする）。`ILVN_RENAME_COMMIT` 受信時に呼ぶ。表示 index ではなく
    /// ノードハンドルで返すのは、編集中の差分適用・遅延ロードで表示順が動くため。既定 `None`。
    fn take_pending_rename_node(&self) -> Option<(usize, String)> {
        None
    }
    /// 現在可視なノードハンドル列（ロール解決の対象収集に使う）。
    fn visible_nodes(&self) -> Vec<usize>;
    /// 現在の可視範囲（既定 default。将来の拡張用）。
    fn viewport_range(&self) -> ViewportRange {
        ViewportRange::default()
    }
    fn apply_theme(&self, theme: &Theme, font: HFONT);
    /// 内部 D&D（#587）。クライアント座標 `(x, y)` のツリーノードハンドルを返す。ノードが無ければ
    /// `None`。既定 `None`。
    fn node_at(&self, _x: i32, _y: i32) -> Option<usize> {
        None
    }
    /// クライアント座標 `(x, y)` の `(表示 index, ノードハンドル, 行の下半分か)`（#1899）。
    ///
    /// [`node_at`](Self::node_at) との違いは**行の中のどちら側か**を併せて返すこと。ピン留めの
    /// D&D 並べ替えは行と行の間へ落とすので、「どの行か」だけでは挿入位置が決まらない。表示
    /// index も返すのは、挿入線を描くのがその行だから（描く側が引き直すと可否・投入と別の行を
    /// 指しうる）。既定 `None`。
    fn node_half_at(&self, _x: i32, _y: i32) -> Option<(usize, usize, bool)> {
        None
    }
    /// **スクリーン**座標の下にあるツリーノードハンドル（#1742）。ノードの無い余白なら `None`。
    ///
    /// [`node_at`](Self::node_at) の座標系違いで、右クリックメニューの対象決定に使う——
    /// `WM_CONTEXTMENU` が運ぶのはスクリーン座標なので、変換をここへ寄せて呼び出し側が
    /// `ScreenToClient` を持たないようにする。一覧側の
    /// [`ListViewOperation::index_at_point`] と対称。
    ///
    /// **選択ノードでは代用できない**（#1742）。`WM_RBUTTONDOWN` はヒットテストが当たったときしか
    /// 選択を動かさないので、余白を右クリックすると離れた場所の選択ノードが対象になる。既定
    /// `None`（＝余白扱い）。
    fn node_at_point(&self, _screen_x: i32, _screen_y: i32) -> Option<usize> {
        None
    }
    /// 内部 D&D（#587）。ドロップ確定情報を取り出す（取り出すとクリアする）。既定 `None`。
    fn take_pending_drop(&self) -> Option<PendingDrop> {
        None
    }
    /// 自然順ソート（#1357）の切り替えを全ノードの子へ適用し、可視リストを作り直す。
    /// ルートは並べ替えない（固定配置を保つ）。既定 no-op。
    fn set_natural_sort(&self, _natural: bool) {}
    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。既定 no-op。
    /// 詳細は [`ListViewOperation::apply_accessible_name`]。
    fn apply_accessible_name(&self) {}
    /// 先頭/末尾へフォーカスを移す（`Ctrl+Home` / `Ctrl+End` 等, #1390）。ツリーは単独選択の
    /// ため `extend` は無視する。既定 no-op。詳細は
    /// [`ListViewOperation::navigate_to_edge`]。
    fn navigate_to_edge(&self, _to_end: bool, _extend: bool) {}
}

/// 登録フォルダー常設バー（#1431）に並べる 1 件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderBarItem {
    /// ボタンのラベル（`RegisteredFolder::display_label()`）。
    pub label: String,
    /// 登録パス（ツールチップに出す）。
    pub path: String,
}

/// 登録フォルダー常設バー操作の抽象インターフェース（#1431）。
///
/// 本番実装は [`FolderBar`](crate::presentation::components::folder_bar::FolderBar)。
/// 中身は `FolderBarController::sync` が登録フォルダーの世代と照合して張り替える。
pub trait FolderBarOperation {
    fn get_handle(&self) -> HWND;
    /// 並べる登録フォルダーと、その一覧の世代を渡す。世代も中身も同じなら何もしない。
    fn set_folders(&mut self, generation: u64, folders: Vec<FolderBarItem>);
    /// いま並べている一覧の世代。まだ受け取っていなければ `None`。
    fn generation(&self) -> Option<u64>;
    /// 入りきらず「»」へ回った登録の index（登録順）。
    fn hidden_indices(&self) -> Vec<usize>;
    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32);
    fn set_visible(&self, visible: bool);
    fn apply_theme(&mut self, theme: &Theme, font: HFONT, dpi: u32);
    /// ヘッダー帯の Mica 延長可否（#822）。
    fn set_mica_active(&mut self, active: bool);
    /// 支援技術向けの名前を現在のロケールで載せ直す（#1667）。既定 no-op。
    fn apply_accessible_name(&self) {}
    fn invalidate(&self);
}

/// パンくずバー操作の抽象インターフェース（#676）。
///
/// アドレスバー（COMBOBOX）と同じ矩形に重なり、パンくずモードでのみ可視になる。
/// 本番実装は [`BreadcrumbBar`](crate::presentation::components::breadcrumb_bar::BreadcrumbBar)。
pub trait BreadcrumbBarOperation {
    fn get_handle(&self) -> HWND;
    /// 表示するセグメント列を差し替える（最上位の祖先が先頭・カレントが末尾）。
    /// 同じ内容なら再レイアウトせず、ホバー状態を保つ。
    fn set_segments(&mut self, segments: Vec<BreadcrumbSegment>);
    /// `index` 番目のセグメントの移動先。範囲外なら `None`。
    fn segment_target(&self, index: usize) -> Option<VirtualPath>;
    /// 幅不足で省略した祖先（「…」に畳まれた先頭側）を、並び順のまま返す（#825）。
    /// 省略が無ければ空。
    fn hidden_ancestors(&self) -> Vec<BreadcrumbSegment>;
    /// 子一覧の取得を待っているシェブロンを設定する（#825）。待機中は押下状態で描く。
    fn set_pending_chevron(&mut self, segment_index: Option<usize>);
    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32);
    /// 可視/不可視を切り替える（編集モードでは COMBOBOX と入れ替わる）。
    fn set_visible(&self, visible: bool);
    fn apply_theme(&mut self, theme: &Theme, font: HFONT);
    fn set_dpi(&mut self, dpi: u32);
    fn invalidate(&self);
}

/// AddressBar操作の抽象インターフェース
pub trait AddressBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn set_path(&self, path: &str);
    fn get_path(&self) -> String;
    fn get_selected_history(&self) -> Option<String>;
    /// 可視/不可視を切り替える（#676）。パンくずモードでは隠れ、編集・フィルター・コマンド・
    /// 検索の各入力モードで可視になる。デフォルトは何もしない（テストモック等の後方互換）。
    fn set_visible(&self, _visible: bool) {}
    fn add_history(&self, path: &str);
    /// 表示テキスト（display）とナビゲーション値（nav）を分けて履歴に追加する。
    /// display はドロップダウンに表示する文字列、nav は from_string() でパース可能な文字列。
    /// デフォルト実装は nav のみを使う（後方互換）。
    fn add_history_display(&self, display: &str, nav: &str) {
        let _ = display;
        self.add_history(nav);
    }
    fn select_all(&self);
    /// 選択を解いてキャレットを末尾へ置く（#1356）。プリセットのトークンを入力欄へ足した後、
    /// フォーカスを戻すと COMBOBOX が全選択にするため、続けて打った 1 文字で足した分ごと
    /// 消えないよう末尾へ寄せる。デフォルトは何もしない（テストモック等の後方互換）。
    fn set_caret_to_end(&self) {}
    fn apply_font(&self, font: HFONT);
    fn set_item_height(&self, index: i32, height: i32);
    /// 直前のパスセグメントを削除する。Omnibar のパス編集モードで押された Ctrl+Backspace を
    /// `AddressBarKeyHandler` がここへ流す（#1139）。選択があるときは選択部分だけを削除する。
    fn delete_word_backwards(&self);
    /// プレースホルダ（cue banner）を設定/解除する（#644 Omnibar のモード表示）。
    /// COMBOBOX 自体は `EM_SETCUEBANNER` を受けないため、実装は EDIT 子へ転送する。
    /// デフォルトは何もしない（テストモック等の後方互換）。
    fn set_cue_banner(&self, _text: Option<&str>) {}
    /// 履歴ドロップダウンを閉じる（#644 フィルターモード中は履歴表示を抑止する）。
    /// デフォルトは何もしない。
    fn close_dropdown(&self) {}
    /// リスト項目を全消去する（#42 コマンドモードで候補を差し替える際に使う）。
    /// itemdata として保持する `Box<String>`（履歴の nav 値）があれば解放する。
    /// デフォルトは何もしない。
    fn clear_items(&self) {}
    /// itemdata を持たない素のリスト項目を末尾に追加する（#42 コマンド候補）。
    /// デフォルトは何もしない。
    fn add_plain_item(&self, _text: &str) {}
    /// ドロップダウンリストを開く（#42 コマンド候補の表示）。デフォルトは何もしない。
    fn show_dropdown(&self) {}
    /// 現在のリスト選択インデックス（未選択は `None`）。デフォルトは `None`。
    fn get_cur_sel(&self) -> Option<usize> {
        None
    }
    /// ドロップダウンを開き、**開いた拍子に書き換わった EDIT の文字列と選択を元へ戻す**
    /// （#1377 のパス補完）。COMBOBOX は開くときに EDIT の文字列で前方一致する行を選び、その行の
    /// 文字列で EDIT を置き換える——候補は打ちかけの文字列から始まるので、戻さないと打った
    /// 途中の語が先頭候補へ化ける。デフォルトは [`show_dropdown`](Self::show_dropdown)。
    fn show_dropdown_keeping_text(&self) {
        self.show_dropdown();
    }
    /// ドロップダウンが開いているか（`CB_GETDROPPEDSTATE`）。デフォルトは `false`。
    fn is_dropdown_open(&self) -> bool {
        false
    }
    /// EDIT の今の文字列が、[`set_path`](Self::set_path) で最後に書き込んだものと違うか（#1377）。
    ///
    /// `CBN_EDITCHANGE` が利用者の打鍵によるものか、プログラムの書き換え（履歴・登録フォルダーの
    /// 循環、`Esc` の復元）によるものかを分けるために使う。通知の有無ではなく**文字列で**比べる
    /// ので、`SetWindowTextW` が通知を出すかどうかに依らない。デフォルトは `true`。
    fn edit_changed_by_user(&self) -> bool {
        true
    }
    /// システム COMBOBOX をテーマへ追随させる（#833）。テーマ適用時に呼ばれる。
    ///
    /// `is_dark` は非クライアント（枠・ドロップダウンボタン）のダーク化、`field` は EDIT／リストの
    /// （文字色, 地の色）。`field` はライトでも渡し、編集時の地をパンくずの島（#2609）と同じ色に
    /// そろえる。`None`（ハイコントラスト）はシステム既定の描画に任せる。
    /// デフォルトは何もしない（テストモック等の後方互換）。
    fn apply_field_theme(&self, _is_dark: bool, _field: Option<(COLORREF, COLORREF)>) {}

    /// 選択フィールド（可視部）の実高さ（px, #2609）。`CB_SETITEMHEIGHT` 後の COMBOBOX は
    /// 指定値どおりの高さにならないため、重ねるパンくずの高さをこれに合わせて編集モードへの
    /// 切り替えで跳ばないようにする。取れないときは `None`（デフォルト）。
    fn visible_height(&self) -> Option<i32> {
        None
    }
    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。既定 no-op。
    ///
    /// **ここだけは `SetWindowTextW` ではなく動的アノテーション**（`IAccPropServices`）で
    /// 名前を持つ。ウィンドウテキストが「表示中のパス」そのものだからで、載せ方が違っても
    /// **1 度きり書き込む点は同じ**＝ローダーを差し替えても書き戻らない。
    /// 詳細は [`ListViewOperation::apply_accessible_name`]。
    fn apply_accessible_name(&self) {}
}

/// 日時入力欄（`DateTimeField`）操作の抽象インターフェース
pub trait DateTimeFieldOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn set_format(&self, format: &str);
    fn set_system_time(&self, st: windows::Win32::Foundation::SYSTEMTIME);
    fn get_system_time(&self) -> Option<windows::Win32::Foundation::SYSTEMTIME>;
    fn apply_font(&self, font: HFONT);
}

/// DriveBar操作の抽象インターフェース
pub trait DriveBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn add_drive(&self, drive: &str);
    /// リスト項目を全消去する（デバイスホットプラグ時の再構築用 #661）。デフォルトは no-op。
    fn clear_drives(&self) {}
    fn get_selected_drive(&self) -> Option<String>;
    fn select_drive_from_path(&self, path: &str);
    fn set_cur_sel(&self, index: usize);
    fn set_item_height(&self, index: i32, height: i32);
    fn apply_font(&self, font: HFONT);
    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。既定 no-op。
    /// 詳細は [`ListViewOperation::apply_accessible_name`]。
    fn apply_accessible_name(&self) {}
}

/// StatusBar操作の抽象インターフェース
pub trait StatusBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_parts(&self, widths: &[i32]);
    fn set_part_text(&self, part: usize, text: &str);
    fn set_text(&self, text: &str);
    fn apply_font(&self, font: HFONT);
}

/// コマンドバー（Toolbar）操作の抽象インターフェース。
///
/// #677 で帯を自前描画の単一ウィンドウにしたため、ボタンごとの `HWND` は無くなった
/// （`get_buttons` は廃止）。配色・DPI・フォントは `Theme` から一括で受け取り、
/// コマンドの実行可否は [`CommandContext`] で受け取る。
pub trait ToolbarOperation {
    fn get_handle(&self) -> HWND;
    /// 帯そのものへフォーカスを移す（#827 の `Tab` 巡回の入口）。
    ///
    /// バーは自前描画の 1 枚窓で、どのボタンを指しているかは帯自身が持つ（`WM_SETFOCUS` で
    /// 先頭の有効ボタンから始まる）。したがって移す先はボタンではなく常に帯。
    fn set_focus(&self);
    fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation>;
    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32);
    /// 配色・DPI・フォントを反映する。テーマ切替と DPI 変更の双方から呼ばれる。
    ///
    /// `&Theme` ではなく Copy な導出値を受け取る。呼び出し側（`LayoutController`）は
    /// `state.ui.theme_state` と `state.ui.ui_components.toolbar` を同時に借りるため、
    /// テーマへの参照を持ったままバーを可変借用できない。
    /// `drive_colors` は DriveBar（#832）用の別配色。DriveBar は Mica 帯上の不透明な島として
    /// 描くため、コマンドバー本体とは配色の導出が異なる。
    /// `menu_style` は DriveBar のドロップダウンを自前ポップアップ（#853）で描くためのテーマ。
    /// 導出元のトークンを丸ごと要るので、`DriveBarColors`（薄い導出ビュー）とは別に渡す。
    fn apply_theme(
        &mut self,
        colors: CommandBarColors,
        drive_colors: DriveBarColors,
        menu_style: MenuPopupStyle,
        dpi: u32,
        font: HFONT,
    );
    /// コマンドの実行可否を更新する。
    fn set_command_context(&mut self, context: CommandContext);
    /// 「…」オーバーフローに載せる行を、可否と区切り線を含めて順に返す（#2604）。
    fn overflow_items(
        &self,
    ) -> Vec<crate::presentation::components::toolbar::commands::OverflowItem>;
    /// 実効構成（`[command_bar]`、#2604）を差し替える。設定の変更で
    /// `binding::reload_from_config` の後に呼ぶ（ユーザー定義コマンドの slot を表と同じ版に揃える）。
    fn set_layout(
        &mut self,
        layout: crate::presentation::components::toolbar::commands::CommandBarLayout,
    );
    /// ヘッダー帯の Mica 延長可否（#822）を反映する。true のとき帯背景をグラスにし、
    /// アイコン・DriveBar 裏当てをアルファ付きで描く。既定は何もしない（テストモック用）。
    fn set_mica_active(&mut self, _active: bool) {}
    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。既定 no-op。
    ///
    /// **帯自身の名前だけを載せる。** 内側の DriveBar（#881）は呼び出し側が
    /// [`Self::get_drive_bar`] 越しに自分で載せ直す——ここで委譲すると、委譲そのものが
    /// 実装側（本番とモックの両方）に写り、呼び出し側のテストでは落とせなくなる。
    /// 詳細は [`ListViewOperation::apply_accessible_name`]。
    fn apply_accessible_name(&self) {}
}
