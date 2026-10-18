//! `ItemListView` のツリーノード公開 API と、非同期解決アイコン/サムネイル反映・リスト差分適用。
//!
//! 元「ツリーモードの node ハンドル公開 API」節（#480 Phase G-3 実アプリ配線用）。駆動側
//! （tree_controller）は HTREEITEM の代わりに安定なノードハンドル（アリーナ index）でツリーを
//! 操作する。いずれもツリーモデル以外（List）では空/no-op に縮退する。状態アクセサ（`state_mut`
//! 等）・自由関数・定数へは `use super::*` 経由で本体（[`super`]）に依存する。

use super::*;

/// 安定 ID `source_id` の項目が可視なら、その 1 件だけ部分再描画する（O(viewport)）。
///
/// 非同期に解決した値（アイコン・サムネイル・セルテキスト）をビューへ入れた**直後**に呼ぶ。
/// 不可視なら何もしない——値は側テーブルに残り、スクロールで可視化されたときに描かれる
/// （露出した帯が `WM_PAINT` を呼ぶため, #1661）。
///
/// 同じ走査を書いていた 3 経路を 1 か所へ寄せてある。散らしておくと、値を入れる経路を足した
/// ときに再描画だけ書き忘れ、**次に何かが全面を無効化するまで古い絵が残る**——実際
/// `apply_resolved_thumbnail` がその状態で、毎ノッチの全面再描画に隠れていた（#1661）。
fn invalidate_resolved(hwnd: HWND, state: &ViewState, source_id: usize) {
    let (start, end) = state.layouter.visible_range();
    let model = state.model.as_deref();
    for i in start..end {
        if model.and_then(|m| m.stable_id(i)) == Some(source_id) {
            invalidate_item(hwnd, state, i);
            break;
        }
    }
}

/// `Insert` の本体（[`ItemListView::apply_diff`]）。既に同名があれば重複挿入を避けて内容更新として
/// 扱い（ADDED の重複/競合救済）、無ければ挿入する。返り値は `(結果, override 破棄, 内容依存の
/// 解決値の破棄)`。旧名の無い `Rename`（列挙フィルタで落ちていた名前からの改名）も同じ経路を通る。
fn insert_or_update(
    flat: &mut crate::application::item_model::FileItemModel,
    item: FileItem,
) -> Option<(ListDiffApplied, bool, bool)> {
    let name = item.name.clone();
    if let Some(source_id) = flat.source_id_of(&name) {
        let old_disp = flat.visible_index_of(source_id);
        flat.update_item(&name, item)?;
        let new_disp = flat.visible_index_of(source_id);
        // 内容更新扱い: アイコンは維持、サムネイルは無効化。
        Some((
            ListDiffApplied {
                old_pos: old_disp,
                new_pos: new_disp,
                source_id,
            },
            false,
            true,
        ))
    } else {
        let pos = flat.insert_item(item);
        // `pos` は `order` 上の位置。フィルター有効時は表示順 index と食い違うため、
        // 表示順依存の stable_id ではなく order 直参照で安定 ID を得る（#642）。
        let source_id = flat.source_id_at_order(pos)?;
        let new_disp = flat.visible_index_of(source_id);
        // 新規追加: 旧アイコン・旧サムネイルは存在しないので無効化不要。
        Some((
            ListDiffApplied {
                old_pos: None,
                new_pos: new_disp,
                source_id,
            },
            false,
            false,
        ))
    }
}

/// `UpsertPath` の本体（[`ItemListView::apply_diff`]）。`insert_or_update` の path 版（#2250）。
/// 既に同じ `path` の行があれば内容更新として扱い、無ければ挿入する。
fn insert_or_update_by_path(
    flat: &mut crate::application::item_model::FileItemModel,
    item: FileItem,
) -> Option<(ListDiffApplied, bool, bool)> {
    let path = item.path.clone();
    if let Some(source_id) = flat.source_id_of_path(&path) {
        let old_disp = flat.visible_index_of(source_id);
        flat.update_item_by_path(&path, item)?;
        let new_disp = flat.visible_index_of(source_id);
        Some((
            ListDiffApplied {
                old_pos: old_disp,
                new_pos: new_disp,
                source_id,
            },
            false,
            true,
        ))
    } else {
        let pos = flat.insert_item(item);
        let source_id = flat.source_id_at_order(pos)?;
        let new_disp = flat.visible_index_of(source_id);
        Some((
            ListDiffApplied {
                old_pos: None,
                new_pos: new_disp,
                source_id,
            },
            false,
            false,
        ))
    }
}

impl ItemListView {
    /// ルートノードのハンドル列（表示順）。`set_model` 直後に呼び root→VirtualPath を登録する。
    pub fn root_nodes(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .map(|t| t.root_nodes())
            .unwrap_or_default()
    }

    /// ノード `node` の直下の子ハンドル列（表示順）。
    pub fn node_children(&self, node: usize) -> Vec<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .map(|t| t.node_children(node))
            .unwrap_or_default()
    }

    /// ノード `node` の表示テキスト（`gdrive://{id}` 等パスと乖離する表示名も保持）。
    pub fn node_text(&self, node: usize) -> Option<String> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_text(node))
    }

    /// ノード `node` の表示テキストを差し替える（ロケール切替の載せ直し用 #1675）。
    ///
    /// ツリーの文字列は HWND ではなくモデルが持ち、描画のたびに読まれる。よってモデルを
    /// 書き換えて**その行だけ**再描画すれば足り、ノードを作り直さないので展開状態・選択・
    /// スクロール位置は一切動かない（`apply_resolved_icon_for_node` と同じ形）。
    ///
    /// 並べ替えは起きない（[`TreeItemModel::set_node_text`] の制約）。
    ///
    /// [`TreeItemModel::set_node_text`]: crate::application::tree_item_model::TreeItemModel::set_node_text
    pub fn set_node_text(&self, node: usize, text: String) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let visible_index = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            if !tree.set_node_text(node, text) {
                return;
            }
            tree.visible_index_of(node)
        };
        // 可視行のみ部分再描画。不可視なら新しい名前はモデルに保持され、可視化時に描画される。
        if let Some(index) = visible_index {
            invalidate_item(self.handle, state, index);
        }
    }

    /// ノード `node` の親ハンドル（ルートは `None`）。所属セクションで決まる性質（`pinned://`
    /// 直下は改名不可 #1050）を駆動側が判定するのに使う。
    pub fn node_parent(&self, node: usize) -> Option<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_parent(node))
    }

    /// ノード `node` が子取得済みか。未ロードのコンテナ展開時に遅延ロードが要る判定に使う
    /// （ネイティブ TreeView の「ダミー子あり」判定の置き換え）。
    pub fn is_node_loaded(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.is_node_loaded(node))
    }

    /// ノード `node` が現在展開されているか（ツリー監視 #537 の対象収集に使う）。
    pub fn is_node_expanded(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.is_node_expanded(node))
    }

    /// ノード `node` が構造上可視か（全祖先が展開済み。ビューポート可視とは別 #537）。
    /// 即時絞り込み（#1447）とは無関係——監視対象収集と展開状態の永続化が使う。
    pub fn is_node_visible(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.is_structurally_visible(node))
    }

    /// 現在ユーザー選択（フォーカス）されているノードハンドル。ネイティブ TreeView の
    /// `get_selected_item` 相当。
    pub fn selected_node(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        let index = state.selection.current()?;
        state
            .model
            .as_deref()
            .and_then(|m| m.as_tree())?
            .node_at_visible(index)
    }

    /// ノード `node` の解決済み実アイコンを反映する（ロール解決完了時に親から呼ぶ）。
    /// 表示順 index ではなく安定なノードハンドルで **モデルへ** 保持するため、展開/折り畳みで
    /// 行が動いても正しいノードへ反映できる。可視なら部分再描画する。
    ///
    /// **View 側の index キー override（`icon_overrides`）は使わない**。ツリーは展開/折り畳みで
    /// 表示順 index が動き、index キーだと別ノードへ誤適用されるため。描画時は `data()` が
    /// モデルの node キー override を畳んで返す。
    pub fn apply_resolved_icon_for_node(&self, node: usize, icon: IconRef) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let visible_index = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.set_node_icon(node, icon);
            tree.visible_index_of(node)
        };
        // 可視行のみ部分再描画。不可視ならアイコンはモデルに保持され、可視化時に描画される。
        if let Some(index) = visible_index {
            invalidate_item(self.handle, state, index);
        }
    }

    /// ノード `node` を展開する（プログラム的展開。`sync_tree_with_current_path` 等から呼ぶ）。
    /// 子取得（populate）は駆動側が別途行うため、ここでは可視状態のみ更新する。
    pub fn expand_node(&self, node: usize) {
        self.set_node_expanded(node, true);
    }

    /// ノード `node` を折り畳む。
    pub fn collapse_node(&self, node: usize) {
        self.set_node_expanded(node, false);
    }

    /// すべてのノードを折り畳む（#1752。ツリーの余白メニューの「すべて折りたたむ」）。
    ///
    /// 後始末は [`Self::collapse_node`] と同じ——違うのはモデルを 1 回だけ走る点だけなので、
    /// 畳むノードが 0 件なら再レイアウトも再描画も起こさない。
    ///
    /// 選択の着地は `restore_selection_to_node` に任せる——畳んだ結果不可視になったノードの
    /// 扱いは 1 件ずつ畳んだときと同じで、ここに固有の規則は無い（最寄りの可視祖先へ落ちる）。
    pub fn collapse_all_nodes(&self) {
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
            return;
        };
        if !tree.collapse_all() {
            return;
        }
        let count = tree.count();
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    fn set_node_expanded(&self, node: usize, expanded: bool) {
        // 展開/折り畳みで表示 index がずれる。編集中のインラインリネームは畳む（#1050）。
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // 展開/折り畳みで子の表示 index がズレても選択を同じノードへ維持する。
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.set_node_expanded(node, expanded);
            tree.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// ノード `node` を単独選択・フォーカスし、可視へスクロールする（プログラム的選択）。
    /// `ILVN_TREE_SELECTION_CHANGED` は**送出しない**（ナビのループ防止）。`last_selected_node`
    /// を更新し、直後のユーザー操作が同一ノードなら重複通知しないようにする。
    ///
    /// 対象が表示されていなければ何もしない。ただし絞り込み中（#1447）は選択と
    /// `last_selected_node` を外す（現在地が絞り込みで隠れるのは普通に起きるため）。
    pub fn select_node(&self, node: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let tree = state.model.as_deref().and_then(|m| m.as_tree());
        let filtered = tree.is_some_and(|t| t.filter_query().is_some());
        let Some(index) = tree.and_then(|t| t.visible_index_of(node)) else {
            // 絞り込み（#1447）で対象が表示外なら、前の選択を残さない。残すと強調が現在地と
            // 食い違い、その行をクリックしても `last_selected_node` と同じなので移動しない。
            if filtered {
                state.selection.clear_selection();
                state.tree.last_selected_node = None;
                self.invalidate();
            }
            return;
        };
        state.selection.select_single(index);
        state.tree.last_selected_node = Some(node);
        let offset = state.layouter.offset_to_reveal(index);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
            sync_scroll_pos(self.handle, state);
        } else {
            self.invalidate();
        }
    }

    /// 展開済みノード `parent` へ子 `item` を 1 件追加し、そのハンドルを返す（既存子は保持）。
    /// ネイティブ TreeView の単発 `insert_item` 相当（SharePoint サイト/ライブラリの動的追加用）。
    pub fn append_child(&self, parent: usize, item: FileItem) -> Option<usize> {
        // 挿入で表示 index がずれる。編集中のインラインリネームは畳む（#1050）。
        inline_edit::cancel(self.handle);
        let state = (unsafe { state_mut(self.handle) })?;
        let prev_selected = current_selected_node(state);
        let (handle, count) = {
            let tree = state.model.as_deref_mut().and_then(|m| m.as_tree_mut())?;
            let handle = tree.append_child(parent, item)?;
            (handle, tree.count())
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        Some(handle)
    }

    /// ノード `node` を「未展開・未ロード・子なし」へ戻す（クラウドルートの refresh 用）。
    /// ネイティブ TreeView の `delete_children` + ダミー再挿入の置き換え。
    pub fn reset_node_children(&self, node: usize) {
        // 子ごと消えるため編集中の行が別ノードを指しうる。畳む（#1050）。
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.reset_node_children(node);
            tree.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// ノード `parent` の子 `child` を取り除く（ツリー差分更新の REMOVED 用 #549）。除去できたら
    /// `true`。子削除で表示 index がズレても選択を同じノードへ維持する。
    pub fn remove_child(&self, parent: usize, child: usize) -> bool {
        // 除去で表示 index がずれる。編集中のインラインリネームは畳む（#1050）。
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        let prev_selected = current_selected_node(state);
        let (removed, count) = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return false;
            };
            let removed = tree.remove_child(parent, child);
            (removed, tree.count())
        };
        if !removed {
            return false;
        }
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        true
    }

    /// ノード `parent` の子 `child` を、現在の並びで `slot` 番目の子の**手前**へ移す（ピン留めの
    /// D&D 並べ替え #1899）。並びが変わったら `true`。並べ替えで表示 index がズレても選択を
    /// 同じノードへ維持する（`remove_child` と同じ定型）。
    pub fn move_child(&self, parent: usize, child: usize, slot: usize) -> bool {
        // 並べ替えで表示 index がずれる。編集中のインラインリネームは畳む（#1050）。
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        let prev_selected = current_selected_node(state);
        let (moved, count) = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return false;
            };
            let moved = tree.move_child(parent, child, slot);
            (moved, tree.count())
        };
        if !moved {
            return false;
        }
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        true
    }

    /// ツリーのクライアント座標 `(x, y)` にある `(表示 index, ノード, 行の下半分か)`
    /// （ピン留めの D&D 並べ替え #1899）。`true` が下半分。
    ///
    /// 表示 index も返すのは、**挿入線を描く行**がそれだから。ノードだけ返すと、描く側が
    /// もう一度ヒットテストを引くことになり、可否・投入と描画が別の行を指しうる。
    ///
    /// 上下の境目も枠と同じく `row_rect` から採る（挿入線を描くのも `row_rect` の上下辺）。
    pub fn node_half_at(&self, x: i32, y: i32) -> Option<(usize, usize, bool)> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode != ViewMode::Tree {
            return None;
        }
        let index = state.layouter.hit_test(x, y)?;
        let node = state
            .model
            .as_deref()
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_at_visible(index))?;
        let rect = state.layouter.row_rect(index)?;
        Some((index, node, y >= rect.y + rect.height / 2))
    }

    /// ノード `parent` の子 `child` の表示元データを `item` へ差し替え、表示位置を再ソートする
    /// （ツリー差分更新の RENAMED 用 #549）。並び替えで表示 index がズレても選択を同じノードへ維持する。
    pub fn update_child(&self, parent: usize, child: usize, item: FileItem) {
        // 並べ替えで表示 index がずれる。編集中のインラインリネームは畳む（#1050）。
        // 自分の改名結果が差分で返ってくる経路もここを通るが、そのときは既に編集は終わっている。
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.update_child(parent, child, item);
            tree.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// カスタムアイコン（クラウドルートの SVG 等）を専用イメージリストへ追加し、
    /// [`CUSTOM_ICON_BASE`] を加算した iIcon を返す（失敗時は -1）。
    ///
    /// システムイメージリストの複製（スナップショット）は使わない。複製後にシェルへ
    /// 新規登録されたファイル種別アイコンの index が複製の範囲外になり、以後その種別の
    /// 行アイコンが空白描画になるため、カスタム分だけを独立リストに保持し、描画時に
    /// iIcon のオフセットでどちらのリストか判別する（#656 レビュー）。
    pub fn add_custom_icon(&self, icon: HICON) -> i32 {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return -1;
        };
        let list = match state.custom_image_list {
            Some(list) => list,
            None => {
                let created =
                    unsafe { ImageList_Create(ICON_SIZE, ICON_SIZE, ILC_COLOR32 | ILC_MASK, 8, 8) };
                if created.0 == 0 {
                    return -1;
                }
                state.custom_image_list = Some(created);
                created
            }
        };
        let idx = unsafe { ImageList_ReplaceIcon(list, -1, icon) };
        if idx < 0 { -1 } else { CUSTOM_ICON_BASE + idx }
    }

    /// SVG リソースをカスタムアイコンとして登録し、その iIcon を返す（#656）。
    /// 同じリソース・同じ色はビューごとに 1 回だけラスタライズ・登録し、以後はキャッシュを
    /// 返す（cloud:// の再表示やツリー再構築でイメージリストが際限なく成長しないように）。
    /// `tint` は `0xRRGGBB`（`None` は SVG の元色のまま）。
    ///
    /// **キャッシュキーは `(res_id, tint)` の対。** res_id だけにすると、色違いを焼いた
    /// とき 2 色目が 1 色目のキャッシュを引いて別タグが同じ絵になる（#1771）。
    ///
    /// 失敗時は -1。
    pub fn custom_icon_from_svg(&self, res_id: u16, tint: Option<u32>) -> i32 {
        if let Some(state) = (unsafe { state_mut(self.handle) })
            && let Some(&idx) = state.svg_icon_cache.get(&(res_id, tint))
        {
            return idx;
        }
        let idx = match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(
            res_id, 16, 16, tint,
        ) {
            Ok(h_icon) => {
                let idx = self.add_custom_icon(h_icon);
                unsafe {
                    let _ = DestroyIcon(h_icon);
                }
                idx
            }
            Err(_) => -1,
        };
        // 成功(iIcon)・失敗(-1)ともキャッシュする。SVG はビルド埋め込みで結果が変わらない
        // ため、失敗リソースを毎回再ラスタライズしないよう -1 も記憶する。
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.svg_icon_cache.insert((res_id, tint), idx);
        }
        idx
    }

    /// 現在可視（スクロール範囲内）なノードハンドル列。ロール解決の対象収集に使う
    /// （ネイティブ TreeView の `viewport::get_visible_handles` 相当）。
    pub fn visible_nodes(&self) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        let Some(tree) = state.model.as_deref().and_then(|m| m.as_tree()) else {
            return Vec::new();
        };
        let (start, end) = state.layouter.visible_range();
        (start..end)
            .filter_map(|i| tree.node_at_visible(i))
            .collect()
    }

    /// 非同期に解決された実アイコンを 1 行へ反映する（解決完了時に親から呼ぶ）。
    ///
    /// ネイティブ ListView の `set_list_view_icon`（`LVM_SETITEMW`）相当。`source_id` は
    /// モデルの安定 ID（[`ItemModel::stable_id`]）で、差分で表示 index がずれても正しい行へ
    /// 反映できる (#548)。override へ保存し、可視範囲のみ走査して該当行を部分再描画する。
    pub fn apply_resolved_icon(&self, source_id: usize, icon: IconRef) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.icon_overrides.insert(source_id, icon);
        invalidate_resolved(self.handle, state, source_id);
    }

    /// 非同期に解決されたセルテキストを 1 行 1 列へ反映する（「状態」列, #1105）。
    ///
    /// [`apply_resolved_icon`](Self::apply_resolved_icon) のテキスト版。`source_id` は同じくモデルの
    /// 安定 ID で、差分で表示 index がずれても正しい行へ反映できる。`text` が空なら「値なし」として
    /// エントリを消す（非クラウド項目は空セルのままにし、サイドテーブルを空文字で膨らませない）。
    pub fn apply_resolved_cell_text(&self, source_id: usize, column: ColumnId, text: String) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if text.is_empty() {
            state.cell_overrides.remove(&(source_id, column));
        } else {
            state.cell_overrides.insert(
                (source_id, column),
                super::CellOverride { text, stale: false },
            );
        }
        // セルの中身が変わった＝常時オートフィット（#1829）の合わせ直しが要る。ここは
        // `sync_model_layout` を通らない唯一の内容変化なので、印はこの場で立てる。**列が今の
        // 表示に無くても立てる**——値は側テーブルに残り、その列を出した時点の幅に効く。
        autofit::mark_dirty(state);
        // 当該列が今の表示に無ければ再描画不要（値は保持され、列を出したときに描かれる）。
        if !state.metrics.columns.iter().any(|c| c.column == column) {
            return;
        }
        invalidate_resolved(self.handle, state, source_id);
    }

    /// 永続キャッシュ（#1415）から復元した値を 1 行 1 列へ反映する。
    ///
    /// [`apply_resolved_cell_text`](Self::apply_resolved_cell_text) と同じ入り口だが、値は
    /// その場で測ったものではなく永続キャッシュから復元したものである印（`stale`）を立てて
    /// 記録する。描画（`renderer`）は `stale` を見て文字色を薄くする。あとから実測
    /// （`apply_resolved_cell_text`）が同じセルへ届けば `stale` は `false` へ更新され、
    /// 薄い表示は消える。
    pub fn apply_cached_cell_text(&self, source_id: usize, column: ColumnId, text: String) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if text.is_empty() {
            state.cell_overrides.remove(&(source_id, column));
        } else {
            state.cell_overrides.insert(
                (source_id, column),
                super::CellOverride { text, stale: true },
            );
        }
        autofit::mark_dirty(state);
        if !state.metrics.columns.iter().any(|c| c.column == column) {
            return;
        }
        invalidate_resolved(self.handle, state, source_id);
    }

    /// 背景 stat（#2327）で陳腐化が分かった行について、サイズ列の**キャッシュ由来（stale）の
    /// 上書きだけ**を外し、比較キー（[`FileItemModel::clear_measured_sizes`](
    /// crate::application::item_model::FileItemModel::clear_measured_sizes)）も一緒に外す。
    /// その場で測った上書き（stale でない）や、上書きの無い行には触らない。
    ///
    /// 状態の借用と `reorder_with_selection` の借用が重ならないよう、先に対象 id を集めて
    /// 上書きを削除し、借用を手放してから並べ替えを呼ぶ。並びが変わらなくても、上書きを外した
    /// 行は再描画が必要（表示が変わるため）。フラットモデル以外（ツリー）は何もしない。
    pub fn discard_cached_sizes(&self, source_ids: &[usize]) -> bool {
        let mut cleared_ids: Vec<usize> = Vec::new();
        if let Some(state) = unsafe { state_mut(self.handle) } {
            for &id in source_ids {
                let is_stale_size = state
                    .cell_overrides
                    .get(&(id, columns::SIZE))
                    .is_some_and(|o| o.stale);
                if is_stale_size {
                    state.cell_overrides.remove(&(id, columns::SIZE));
                    cleared_ids.push(id);
                }
            }
        }
        if cleared_ids.is_empty() {
            return false;
        }

        let mut reordered = false;
        view_ops::reorder_with_selection(self.handle, |model| {
            let Some(flat) = model.as_flat_mut() else {
                return false;
            };
            reordered = flat.clear_measured_sizes(cleared_ids.iter().copied());
            reordered
        });

        if let Some(state) = unsafe { state_mut(self.handle) } {
            autofit::mark_dirty(state);
            if state
                .metrics
                .columns
                .iter()
                .any(|c| c.column == columns::SIZE)
            {
                for &id in &cleared_ids {
                    invalidate_resolved(self.handle, state, id);
                }
            }
        }
        reordered
    }

    /// 非同期に生成されたサムネイル（所有 `HBITMAP`）を安定 ID キーでビュー側 LRU キャッシュへ
    /// 格納し、**グリッド（#535）で可視ならそのセルだけ描き直す**。ビュー未初期化時は `thumb` を
    /// drop して `HBITMAP` を解放する。
    ///
    /// 描き直しは #534 Phase 3 の時点では無かった（実描画が #535 まで無く、詳細表示には出さない
    /// ため「格納のみ」で足りていた）。#535 の後も気付かなかったのは、**スクロールが毎ノッチ
    /// 全面を無効化していて、次のスクロールが必ず塗り直していた**ため。#1661 でそれを露出した帯
    /// だけに絞ったところ、可視セルに低解像度のプレースホルダーが残る形で表に出た。
    ///
    /// 戻り値は容量超過で退避された安定 ID の一覧。呼び出し側はこれを解決層の `resolved` から外し、
    /// 再可視化時に再投入できるようにする（キャッシュ miss で二度と復元できない事態を防ぐ, #534）。
    pub fn apply_resolved_thumbnail(
        &self,
        source_id: usize,
        thumb: Box<dyn crate::application::roles_updater::ThumbBitmap>,
    ) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            // ビュー破棄後など: thumb はここで drop され HBITMAP が解放される。
            return Vec::new();
        };
        let evicted = state.thumbnails.insert(source_id, thumb);
        // サムネイルを実際に描くのはグリッドだけ（詳細表示は出さない）。
        if state.mode == ViewMode::Grid {
            invalidate_resolved(self.handle, state, source_id);
        }
        evicted
    }

    /// 1 件のファイルシステム差分をモデル・選択・スクロール・解決済みアイコンへ反映する (#548)。
    ///
    /// 全 `set_model` 置換ではなく該当アイテムだけを更新し、スクロール offset と選択（安定 ID
    /// 基準）を保持する。フラットモデル以外（ツリー）や対象不在時は `None` を返す。受信側は戻り値の
    /// 表示位置で `roles_updater` を増分更新する。
    pub fn apply_diff(&self, diff: ListDiff) -> Option<ListDiffApplied> {
        // 追加/削除で表示 index がずれる。編集中のインラインリネーム（#899）は畳む。
        // 自分の改名結果が差分で返ってくる経路もここを通り、そのときは既に編集は終わっている。
        inline_edit::cancel(self.handle);
        let state = unsafe { state_mut(self.handle) }?;

        // 変更前のハイライト選択・チェック集合・フォーカス・アンカーを **安定 ID** で退避する。
        // 差分で全 index がずれても「同じアイテム」へ追従させる。特にチェック集合（ファイル操作
        // 対象）を index のまま残すと、先頭挿入等でユーザー未選択のファイルへ操作が向くため必須。
        let to_sids = |idxs: Vec<usize>, m: Option<&dyn ItemModel>| -> Vec<usize> {
            idxs.into_iter()
                .filter_map(|i| m.and_then(|m| m.stable_id(i)))
                .collect()
        };
        let model_ref = state.model.as_deref();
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

        // モデルを変更し、`(結果, 解決アイコン override を破棄すべきか)` を得る。model 借用は
        // このブロック内で完結させ、後段の icon_overrides / selection 借用と衝突させない。
        // `old_pos`/`new_pos` は **表示（フィルター後）インデックス**で返す。`PaneController` がこれを
        // `roles_updater` の表示リスト位置として使うため、フィルターで非表示の項目が前にあっても
        // ずれないよう `visible_index_of`（変更前後）で解決する（非該当は `None`）。フィルター無効時は
        // 表示 index == order 位置なので従来と同値（#642 レビュー指摘）。
        // `drop_override` はアイコン（拡張子依存）、`drop_content_derived` は内容/パス依存の解決値
        // ＝サムネイル（#534）と非同期セルテキスト（「状態」列, #1105）の無効化フラグ。内容更新
        // （サイズ/日時変化）はアイコン不変でも両者は変わり得る（ローカル編集で同期状態が
        // 「同期保留中」へ移る）ため独立させる。
        let (applied, drop_override, drop_content_derived): (ListDiffApplied, bool, bool) = {
            let flat = state.model.as_deref_mut()?.as_flat_mut()?;
            match diff {
                ListDiff::Insert(item) => insert_or_update(flat, item)?,
                ListDiff::Remove(name) => {
                    let source_id = flat.source_id_of(&name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.remove_item(&name)?;
                    // 削除アイテムの解決済みアイコン・サムネイルを破棄。
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: None,
                            source_id,
                        },
                        true,
                        true,
                    )
                }
                ListDiff::Update { name, item } => {
                    let source_id = flat.source_id_of(&name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.update_item(&name, item)?;
                    let new_disp = flat.visible_index_of(source_id);
                    // 内容更新（サイズ/日時）ではアイコンは不変なので override は維持。ただし内容依存の
                    // サムネイルは変わり得るため無効化する（#534）。
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: new_disp,
                            source_id,
                        },
                        false,
                        true,
                    )
                }
                ListDiff::Rename { old_name, item } => match flat.source_id_of(&old_name) {
                    Some(source_id) => {
                        let old_disp = flat.visible_index_of(source_id);
                        flat.rename_item(&old_name, item)?;
                        let new_disp = flat.visible_index_of(source_id);
                        // 拡張子が変わるとアイコンが変わり得るため override を破棄し再解決させる。
                        // パス変化でサムネイルも無効化する。
                        (
                            ListDiffApplied {
                                old_pos: old_disp,
                                new_pos: new_disp,
                                source_id,
                            },
                            true,
                            true,
                        )
                    }
                    // 旧名がモデルに無い＝列挙フィルタ（#835 / #1457）で落ちていた名前からの改名
                    // （`a.tmp` → `a.txt`）。新名は stat 済みで実在するので挿入として扱う。ここで
                    // `None` を返すと、フィルタから外れたファイルが次の再列挙まで現れない。
                    None => insert_or_update(flat, item)?,
                },
                ListDiff::UpsertPath(item) => insert_or_update_by_path(flat, item)?,
                ListDiff::RemovePath(path) => {
                    let source_id = flat.source_id_of_path(&path)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.remove_item_by_path(&path)?;
                    // 削除アイテムの解決済みアイコン・サムネイルを破棄。
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: None,
                            source_id,
                        },
                        true,
                        true,
                    )
                }
            }
        };

        if drop_override {
            state.icon_overrides.remove(&applied.source_id);
        }
        if drop_content_derived {
            // サムネイルは拡張子でなく内容/パスに依存する。削除・内容更新・改名で確実に無効化し、
            // 旧 HBITMAP を解放する。再解決は呼び出し側の remove_role_item→再投入で行われ、Icon
            // フォールバックで戻っても旧サムネイルが残らない（#534 PR レビュー指摘）。
            state.thumbnails.remove(applied.source_id);
            // チップのサムネイル（#1435）も内容/パス依存。
            state.tip_thumbs.remove(applied.source_id);
            // 変わる前に頼んだ生成の結果も受け取らない（届くと古い絵がキャッシュへ戻る）。
            state.tip_requested.forget_if(applied.source_id);
            // 非同期解決のセルテキスト（「状態」列, #1105）も同じ理由で無効化する。クラウド同期
            // 状態は内容更新でも変わる（編集直後は「同期保留中」）ため、古い値を残さない。
            state
                .cell_overrides
                .retain(|(sid, _), _| *sid != applied.source_id);
        }

        // 件数を更新。set_item_count は clamp_scroll のみでスクロール offset（px）を保持する。
        let count = state.model.as_deref().map_or(0, |m| m.count());
        sync_model_layout(state);

        // 退避した安定 ID を新しい表示 index へ再マップし、選択・チェック・フォーカス・アンカーを
        // 「同じアイテム」へ追従させる（削除されたアイテムは visible_index_of=None で自然に脱落）。
        let m2 = state.model.as_deref();
        let to_idx = |sids: &[usize]| -> Vec<usize> {
            sids.iter()
                .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
                .collect()
        };
        let mut selected = to_idx(&sel_sids);
        let checked = to_idx(&chk_sids);
        let mut current = cur_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
        let mut anchor = anc_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

        // 削除でフォーカス中アイテムが消えた場合、選択を失わず隣（削除位置に繰り上がった
        // アイテム、末尾削除なら直前）へ移す (#546)。Remove は old_pos=Some / new_pos=None で
        // 識別する。フル再列挙経路（refresh_pane の SelectionStrategy::Restore）が削除後も
        // 選択を残すのに揃え、差分適用でも同じ操作感にする。複数選択で生存項目が残る場合は
        // それらを維持し、フォーカスだけ隣へ寄せる。
        if let Some(old_pos) = applied.old_pos
            && applied.new_pos.is_none()
            && cur_sid == Some(applied.source_id)
            && let Some(neighbor) = removal_focus_neighbor(old_pos, count)
        {
            current = Some(neighbor);
            if selected.is_empty() {
                selected = vec![neighbor];
            }
            if anchor.is_none() {
                anchor = Some(neighbor);
            }
            // 新しい選択が画面外なら可視範囲へスクロールする（ensure_visible 相当をインライン
            // 展開。state を既に可変借用中のため自己メソッドは呼べない）。
            let offset = state.layouter.offset_to_reveal(neighbor);
            if offset != state.layouter.scroll_offset() {
                state.layouter.set_scroll_offset(offset);
            }
        }

        state
            .selection
            .remap(count, selected, checked, current, anchor);

        update_scrollbar(self.handle, state);
        self.invalidate();
        Some(applied)
    }
}
