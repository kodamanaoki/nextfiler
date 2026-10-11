//! ツリーを「展開状態を持つフラットな可視リスト」に畳む `ItemModel` 実装 `TreeItemModel`
//! （Dolphin の `KFileItemModel` の expansion 機能相当）。
//!
//! ネイティブ TreeView の `HTREEITEM` ツリーに代わり、ノードをアリーナ（`Vec<Node>`）で保持し、
//! 展開されているノードだけをプレオーダーで並べた可視リスト (`visible`) を別に持つ。
//! ビュー（presentation 側 `ItemListView` のツリーモード）は
//! 他のフラットリストと同じく `count` / `data(index)` だけでツリーを描画でき、`level` による
//! インデントと `expandable` / `expanded` による展開トグルを `ItemRoles` から読む。
//!
//! **遅延 populate（子取得）はモデル自身では行わない。** モデルは IO を持たず、展開されたが
//! 未ロードのノードを [`TreeItemModel::pending_load`] で示すだけにとどめる。実際の子取得は駆動側
//! （デモ、将来の app 配線では `tree_controller`）が担い、結果を [`TreeItemModel::set_children`]
//! で戻す。ノードの同一性は折り畳んでも不変な不透明ハンドル（アリーナ index）で識別するため、
//! 非同期完了が可視リストの並び替え後に届いても正しいノードへ反映できる。

use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::application::item_model::{IconRef, ItemModel, ItemRoles, SortRole, file_item_roles};
use crate::application::name_sort;
use crate::domain::file_system::FileItem;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// アリーナに格納する 1 ノード。
struct Node {
    /// 表示元データ（名前・種別・サイズ・更新日時・パス）。
    item: FileItem,
    /// 子ノードのアリーナ index 列（表示順 = ソート適用後）。
    children: Vec<usize>,
    /// 親ノードのアリーナ index（ルートは `None`）。ツリー上の所属セクションを引くために持つ
    /// （`pinned://` 直下のピン留め項目は改名不可 #1050 のように、**パスだけでは判別できない**
    /// 親由来の性質がある）。`children` の逆引き走査を避けるため実体で保持する。
    parent: Option<usize>,
    /// 階層（ルートが 0）。インデント描画に使う。
    level: u16,
    /// 子を持ち得るノードか（ディレクトリ）。展開トグルを表示するか。
    expandable: bool,
    /// 現在展開されているか。
    expanded: bool,
    /// 子取得が完了済みか。`expandable && !loaded` のとき展開で遅延ロードが要る。
    loaded: bool,
    /// 子を与えた順序のまま保つか（クラウドセクション等の固定配置, #656）。
    /// `true` のノードの子は attach/append/update でも並べ替えない。
    fixed_order: bool,
}

/// [`TreeItemModel::selection_landing`] の答え。
///
/// 選択そのものは**表示 index** で持ち、「直前に選ばれていたノード」の記録は**ノードハンドル**で
/// 持つ。片方だけ更新すると、着地した行が次のユーザー選択変更として扱われる（PR #1825）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SelectionLanding {
    /// 着地したノードハンドル。
    pub node: usize,
    /// そのノードの表示順 index。
    pub index: usize,
}

/// ツリーを可視ノードのフラットリストとして供給する `ItemModel`。
pub struct TreeItemModel {
    /// 全ノード。アリーナ index がノードハンドルと一致する。削除しない（折り畳みは可視から外すだけ）。
    nodes: Vec<Node>,
    /// ルートノードの index 列（表示順）。
    roots: Vec<usize>,
    /// 表示順 index → アリーナ index。展開ノードのプレオーダー。
    visible: Vec<usize>,
    /// 兄弟の並び替え基準。
    sort: SortRole,
    /// 名前を自然順（連番を数値として比較）で並べるか（#1357）。構築時に
    /// [`name_sort::natural_sort_enabled`] から読む。設定変更の反映は
    /// [`set_natural_sort`](Self::set_natural_sort)。
    ///
    /// 一覧（`FileItemModel`）と違い照合キーは持たない。ツリーの並べ替えは兄弟単位で、
    /// 1 回あたりの件数が小さいためキャッシュの得が小さいのと、既に比較ごとに
    /// `to_lowercase()` している既存実装（#540 の対象外）に合わせるため。
    natural: bool,
    /// 非同期に解決された実アイコン（アリーナ index → iIcon ＋ シェルのオーバーレイ索引, #898）。
    ///
    /// ツリーは展開/折り畳みで表示順 index が動くため、List のような表示 index キーではなく
    /// **安定なノードハンドル（アリーナ index）キー**で保持する。`data()` が placeholder へ優先適用する。
    icon_overrides: HashMap<usize, IconRef>,
    /// 絞り込み（照合語, 条件）。`None` なら未絞り込み（#1447）。
    ///
    /// #1447: 絞り込みは**表示だけ**を変え、展開フラグは変えない。探索は**ロード済みノードのみ**
    /// （未ロードの子は列挙せず、ロード要求も出さない）。絞り込み中は展開フラグを無視して
    /// 「自身が一致、または一致する子孫を持つ」ノードだけを `visible` に積む。
    filter: Option<(String, ItemCondition)>,
    /// 絞り込み中に「表示中の子を 1 つ以上持つ」ノード（`rebuild_visible` で前計算）。
    /// 未絞り込み時は空。
    filter_parents: HashSet<usize>,
}

impl TreeItemModel {
    /// ルート群を指定して生成する。各ルートはディレクトリなら展開可能・未ロード。
    /// ルートは**与えた順序を保つ**（並べ替えない）。表示順ハンドルは [`Self::root_nodes`] が返す。
    pub fn new(roots: Vec<FileItem>) -> Self {
        let mut model = Self {
            nodes: Vec::new(),
            roots: Vec::new(),
            visible: Vec::new(),
            sort: SortRole::default(),
            natural: name_sort::natural_sort_enabled(),
            icon_overrides: HashMap::new(),
            filter: None,
            filter_parents: HashSet::new(),
        };
        let root_indices: Vec<usize> = roots
            .into_iter()
            .map(|item| model.push_node(item, 0, None))
            .collect();
        model.roots = root_indices;
        model.sort_all();
        model.rebuild_visible();
        model
    }

    /// 新規ノードをアリーナに積み、その index を返す。子・展開状態は空で初期化する。
    fn push_node(&mut self, item: FileItem, level: u16, parent: Option<usize>) -> usize {
        let expandable = item.file_type.is_dir();
        let idx = self.nodes.len();
        self.nodes.push(Node {
            item,
            children: Vec::new(),
            parent,
            level,
            expandable,
            expanded: false,
            loaded: false,
            fixed_order: false,
        });
        idx
    }

    /// 与えられた兄弟 index 列を現在のソート基準で並べ替える（ディレクトリ優先 → ロール → 名前）。
    fn sort_order(&self, indices: &mut [usize]) {
        let sort = self.sort;
        let natural = self.natural;
        indices.sort_by(|&a, &b| {
            let ia = &self.nodes[a].item;
            let ib = &self.nodes[b].item;
            compare_items(ia, ib, sort, natural)
        });
    }

    /// 全ノードの子リストを現在のソート基準で並べ替える。
    ///
    /// **ルートは並べ替えない**。ルートは呼び出し側が与えた意図的な順序（シェル名前空間ルートや
    /// クラウドルートの固定配置）を保つ必要があるため。子（フォルダーの中身）のみソートする。
    fn sort_all(&mut self) {
        for i in 0..self.nodes.len() {
            if self.nodes[i].fixed_order {
                continue;
            }
            let mut children = std::mem::take(&mut self.nodes[i].children);
            self.sort_order(&mut children);
            self.nodes[i].children = children;
        }
    }

    /// 展開ノードをプレオーダーでたどり `visible` を作り直す。
    fn rebuild_visible(&mut self) {
        let mut visible = Vec::new();
        let mut parents = HashSet::new();
        if let Some((_, cond)) = &self.filter {
            let matcher = cond.matcher();
            for &root in &self.roots {
                self.push_filtered(root, &matcher, &mut visible, &mut parents);
            }
        } else {
            for &root in &self.roots {
                self.push_visible(root, &mut visible);
            }
        }
        self.visible = visible;
        self.filter_parents = parents;
    }

    /// 絞り込み用の `push_visible`（#1447）。展開フラグを無視してロード済みの子を全部辿り、
    /// 自身が一致または一致する子孫を持つときだけ積む。積んだら `true`。
    /// 子を積んだノードは `parents` へ記録する。
    fn push_filtered(
        &self,
        node: usize,
        cond: &ItemConditionMatcher<'_>,
        out: &mut Vec<usize>,
        parents: &mut HashSet<usize>,
    ) -> bool {
        let item = &self.nodes[node].item;
        let self_match = cond.matches(item, &item.name.to_lowercase());
        let pos = out.len();
        out.push(node);
        for &child in &self.nodes[node].children {
            self.push_filtered(child, cond, out, parents);
        }
        let has_shown_child = out.len() > pos + 1;
        if has_shown_child {
            parents.insert(node);
        }
        if !self_match && !has_shown_child {
            out.truncate(pos);
            return false;
        }
        true
    }

    /// 絞り込みを設定する（#1447）。`query` が `None`・空白のみ・解釈後に条件が 1 つも残らない
    /// ときは解除（`FileItemModel::set_filter` と同じ判定）。展開フラグは変えない。
    pub fn set_filter(&mut self, query: Option<&str>) {
        self.filter = query.and_then(|q| {
            let trimmed = q.trim();
            if trimmed.is_empty() {
                return None;
            }
            let condition = ItemCondition::parse(trimmed).condition;
            (!condition.is_empty()).then_some((trimmed.to_string(), condition))
        });
        self.rebuild_visible();
    }

    /// 現在の照合語（trim 済み）。絞り込み無効なら `None`。
    pub fn filter_query(&self) -> Option<&str> {
        self.filter.as_ref().map(|(text, _)| text.as_str())
    }

    /// ノード `node` が構造上可視か（存在し、全祖先が展開済み。ルートは常に真）。
    /// 絞り込みとは無関係で、未絞り込み時は `visible_index_of(node).is_some()` と一致する。
    pub fn is_structurally_visible(&self, node: usize) -> bool {
        let Some(mut n) = self.nodes.get(node) else {
            return false;
        };
        while let Some(parent) = n.parent {
            n = &self.nodes[parent];
            if !n.expanded {
                return false;
            }
        }
        true
    }

    /// `node` を可視へ積み、展開済みなら子も再帰的に積む。
    fn push_visible(&self, node: usize, out: &mut Vec<usize>) {
        out.push(node);
        if self.nodes[node].expanded {
            for &child in &self.nodes[node].children {
                self.push_visible(child, out);
            }
        }
    }

    /// 表示順 `index` のアリーナ index を返す。
    fn arena_index(&self, index: usize) -> Option<usize> {
        self.visible.get(index).copied()
    }

    /// 表示順 `index` の展開状態をトグルする。`set_expanded` のショートカット。
    pub fn toggle(&mut self, index: usize) {
        let expanded = self.is_expanded(index);
        self.set_expanded(index, !expanded);
    }

    /// `node`（アリーナ index）へ子 `children` を取り付ける実体。ロード済みにし、子をソートして
    /// 可視リストを作り直す。ノードが既に展開済みなら子が可視に現れる。
    ///
    /// 戻り値は取り付けた子ノードのハンドル列を**入力 `children` と同じ順**で返す（表示は
    /// ソート順だが、駆動側が入力メタデータ（VirtualPath 等）とジップして登録できるよう
    /// 入力順を保つ）。表示順の子ハンドルは [`Self::node_children`] で得る。
    fn attach_children(&mut self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        let Some(n) = self.nodes.get(node) else {
            return Vec::new();
        };
        let level = n.level.saturating_add(1);
        // 入力順でアリーナへ積む（戻り値はこの順）。
        let pushed: Vec<usize> = children
            .into_iter()
            .map(|item| self.push_node(item, level, Some(node)))
            .collect();
        // 表示用の子リストはソート順で保持する（固定順ノードは入力順のまま, #656）。
        let mut sorted = pushed.clone();
        if !self.nodes[node].fixed_order {
            self.sort_order(&mut sorted);
        }
        let n = &mut self.nodes[node];
        n.children = sorted;
        n.loaded = true;
        self.rebuild_visible();
        pushed
    }

    // ========================================================
    // node ハンドル基準の公開 API（#480 Phase G-3 実アプリ配線用）
    //
    // 駆動側（tree_controller）は HTREEITEM の代わりに**安定なノードハンドル（アリーナ index）**で
    // ツリーを操作する。展開/折り畳み/ソートで表示順 index が動いてもハンドルは不変のため、
    // node→VirtualPath 対応・非同期ロール解決の bookkeeping を controller 側で安全に保持できる。
    // ========================================================

    /// ルートノードのハンドル列（表示順）。
    pub fn root_nodes(&self) -> Vec<usize> {
        self.roots.clone()
    }

    /// ノード `node` の直下の子ハンドル列（表示順）。未ロード/範囲外なら空。
    pub fn node_children(&self, node: usize) -> Vec<usize> {
        self.nodes
            .get(node)
            .map(|n| n.children.clone())
            .unwrap_or_default()
    }

    /// ノード `node` の表示テキスト（`FileItem.name`）。範囲外なら `None`。
    pub fn node_text(&self, node: usize) -> Option<String> {
        self.nodes.get(node).map(|n| n.item.name.clone())
    }

    /// ノード `node` の親ハンドル（ルートは `None`）。
    ///
    /// ノードの性質にはパスからは判別できず**所属セクションで決まる**ものがある（`pinned://`
    /// 直下のピン留め項目は実フォルダーのパスを持つが改名させたくない #1050）。駆動側がそれを
    /// 判定するための入口。
    pub fn node_parent(&self, node: usize) -> Option<usize> {
        self.nodes.get(node).and_then(|n| n.parent)
    }

    /// ノード `node` が子取得済みか。`expandable && !loaded` のとき展開で遅延ロードが要る。
    pub fn is_node_loaded(&self, node: usize) -> bool {
        self.nodes.get(node).is_some_and(|n| n.loaded)
    }

    /// ノード `node` が現在展開されているか。
    pub fn is_node_expanded(&self, node: usize) -> bool {
        self.nodes.get(node).is_some_and(|n| n.expanded)
    }

    /// 表示順 `index` のアリーナ index（ノードハンドル）を返す。範囲外なら `None`。
    pub fn node_at_visible(&self, index: usize) -> Option<usize> {
        self.arena_index(index)
    }

    /// ノード `node` の現在の表示順 index を返す。可視（展開済み祖先の配下）でなければ `None`。
    pub fn visible_index_of(&self, node: usize) -> Option<usize> {
        self.visible.iter().position(|&n| n == node)
    }

    /// ノード `node` の展開状態をハンドル指定で設定する。可視リストを作り直す。
    pub fn set_node_expanded(&mut self, node: usize, expanded: bool) {
        let Some(n) = self.nodes.get_mut(node) else {
            return;
        };
        if !n.expandable || n.expanded == expanded {
            return;
        }
        n.expanded = expanded;
        self.rebuild_visible();
    }

    /// **すべての**ノードを折り畳む（#1752）。1 つでも畳んだら `true`。
    ///
    /// ノードごとに [`set_node_expanded`](Self::set_node_expanded) を呼ぶ形にしないのは、
    /// あちらが 1 回ごとに可視リストを作り直すため。ここは全ノードを走ってから
    /// [`rebuild_visible`](Self::rebuild_visible) を **1 回**だけ回す。
    ///
    /// 畳むのは展開状態だけで、`loaded` と子は落とさない——落とすと再展開のたびに
    /// 列挙が走り、`reset_node_children`（クラウドルートの refresh）と意味が混ざる。
    pub fn collapse_all(&mut self) -> bool {
        let mut changed = false;
        for node in &mut self.nodes {
            if node.expanded {
                node.expanded = false;
                changed = true;
            }
        }
        if changed {
            self.rebuild_visible();
        }
        changed
    }

    /// 構造変更のあと、`node` に置いていた選択を落ち着かせる先（PR #1825 のレビュー P2）。
    ///
    /// - 変更後も可視なら、そのノード自身
    /// - 不可視になった（祖先が畳まれた・自身が取り除かれた）なら、**最寄りの可視祖先**
    /// - どれも可視でなければ `None`（呼び出し側は選択を捨てる）
    ///
    /// **「不可視なら据え置き」にしてはいけない。** 選択は表示 index で持つので、据え置くと
    /// **その index へ繰り上がってきた別のノード**が選択された状態になる。範囲外の index は
    /// `SelectionManager::set_count` が落とすが、範囲内なら残るので**畳んだ結果ちょうど収まる
    /// ときだけ静かに別ノードへ移る**——`Shift+F10` や矢印の対象もそちらへ変わる。
    ///
    /// 最寄りの可視祖先へ落とすのは、畳んだ張本人の行がそこに居るため（ネイティブ TreeView と
    /// 同じ着地）。ルートは常に可視なので、実際にはほぼ必ず `Some` になる。
    ///
    /// **index だけでなくノードも返す。** 呼び出し側は選択（表示 index）と「直前に選ばれて
    /// いたノード」の記録（ノードハンドル）の**両方**を更新する必要がある——後者を置き去りに
    /// すると、着地した祖先が次のユーザー選択変更と読まれて余計なナビゲーションが起きる。
    pub fn selection_landing(&self, node: usize) -> Option<SelectionLanding> {
        let mut candidate = Some(node);
        while let Some(current) = candidate {
            if let Some(index) = self.visible_index_of(current) {
                return Some(SelectionLanding {
                    node: current,
                    index,
                });
            }
            candidate = self.node_parent(current);
        }
        None
    }

    /// ノード `node` の解決済み実アイコンを設定する（非同期ロール解決の反映）。
    pub fn set_node_icon(&mut self, node: usize, icon: IconRef) {
        if node < self.nodes.len() {
            self.icon_overrides.insert(node, icon);
        }
    }

    /// ノード `node` へ子 `children` を取り付け、取り付けた子ハンドル列を返す（[`Self::set_children`]
    /// のハンドル返却版）。駆動側は返したハンドルで node→VirtualPath 対応を登録する。
    pub fn set_node_children(&mut self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.attach_children(node, children)
    }

    /// `node` に子を**与えた順序のまま**取り付け、以後もこのノードの子を並べ替えない（#656）。
    /// セクション見出し直下の固定配置用（クラウドは SharePoint→OneDrive→GD→Dropbox→Box、
    /// ピン留めは config の登録順 #657、WSL は列挙側で確定済みの順 #658）。
    pub fn set_node_children_ordered(
        &mut self,
        node: usize,
        children: Vec<FileItem>,
    ) -> Vec<usize> {
        if let Some(n) = self.nodes.get_mut(node) {
            n.fixed_order = true;
        }
        self.attach_children(node, children)
    }

    /// 展開済み・ロード済みの `parent` へ子 `item` を 1 件追加し、そのハンドルを返す。
    /// 既存の子は保持したまま表示順へソート挿入する（SharePoint サイト/ライブラリの動的追加用）。
    pub fn append_child(&mut self, parent: usize, item: FileItem) -> Option<usize> {
        let p = self.nodes.get(parent)?;
        let level = p.level.saturating_add(1);
        let idx = self.push_node(item, level, Some(parent));
        let n = &mut self.nodes[parent];
        n.children.push(idx);
        n.loaded = true;
        // 表示順を保つため子をソートし直す（固定順ノードは末尾追加のまま, #656）。
        if !self.nodes[parent].fixed_order {
            let mut children = std::mem::take(&mut self.nodes[parent].children);
            self.sort_order(&mut children);
            self.nodes[parent].children = children;
        }
        self.rebuild_visible();
        Some(idx)
    }

    /// `parent` の子から `child` を取り除く（ツリー差分更新の REMOVED 用 #549）。除去できたら
    /// `true`。`child` ノードはアリーナに残るが参照されなくなる（[`Self::reset_node_children`] と
    /// 同じ方針）。可視リストを作り直す。`parent` の子でない/範囲外なら `false`。
    pub fn remove_child(&mut self, parent: usize, child: usize) -> bool {
        let Some(p) = self.nodes.get_mut(parent) else {
            return false;
        };
        let Some(pos) = p.children.iter().position(|&c| c == child) else {
            return false;
        };
        p.children.remove(pos);
        self.rebuild_visible();
        true
    }

    /// `parent` の子 `child` を、現在の並びで `slot` 番目の子の**手前**へ移す（`slot == 子の数`
    /// は末尾）。並びが変わったら `true`（ピン留めの D&D 並べ替え #1899）。
    ///
    /// **ノードは作り直さない。** 動かすのは `children` の並びだけなので、`child` とその子孫の
    /// 展開状態・ロード状態・アイコン・`item_map` の対応はすべてそのまま残る。セクションごと
    /// 作り直す（`refresh_tag_section` の形）と、展開済みのピンの下がすべて畳まれる。
    ///
    /// `slot` は [`PinnedFolderManager::reorder`] と同じく**取り除く前**の並びで数える
    /// （前方への移動だけ index が 1 つずれる調整はここに閉じ込める）。
    ///
    /// 呼び出し先は `fixed_order` のノード（セクション見出し直下）を想定している。名前で並ぶ
    /// 兄弟に使うと、次の `append_child` / `update_child` のソートで並びが戻る。
    ///
    /// `parent`/`child` が範囲外、`child` が `parent` の子でない、動かない `slot` なら `false`。
    ///
    /// [`PinnedFolderManager::reorder`]: crate::application::pinned_folder_manager::PinnedFolderManager::reorder
    pub fn move_child(&mut self, parent: usize, child: usize, slot: usize) -> bool {
        let Some(p) = self.nodes.get_mut(parent) else {
            return false;
        };
        let Some(from) = p.children.iter().position(|&c| c == child) else {
            return false;
        };
        let slot = slot.min(p.children.len());
        if slot == from || slot == from + 1 {
            return false;
        }
        let node = p.children.remove(from);
        let to = if slot > from { slot - 1 } else { slot };
        p.children.insert(to, node);
        self.rebuild_visible();
        true
    }

    /// `parent` の子 `child` の表示元データを `item` へ差し替え、`parent` の子をソートし直して
    /// 表示位置を再配置する（ツリー差分更新の RENAMED 用 #549）。`child` の展開状態・ロード状態・
    /// 子ノードはそのまま保持する。可視リストを作り直す。`parent`/`child` が範囲外、または
    /// `child` が `parent` の子でなければ何もしない。
    pub fn update_child(&mut self, parent: usize, child: usize, item: FileItem) {
        if parent >= self.nodes.len() || child >= self.nodes.len() {
            return;
        }
        if !self.nodes[parent].children.contains(&child) {
            return;
        }
        self.nodes[child].item = item;
        // 表示順を保つため親の子をソートし直す（固定順ノードは並び不変, #656）。
        if !self.nodes[parent].fixed_order {
            let mut children = std::mem::take(&mut self.nodes[parent].children);
            self.sort_order(&mut children);
            self.nodes[parent].children = children;
        }
        self.rebuild_visible();
    }

    /// ノード `node` の表示テキストだけを差し替える（ロケール切替の載せ直し用 #1675）。
    /// 変化があったら `true`。範囲外・同一テキストなら `false`。
    ///
    /// [`update_child`](Self::update_child) と違い**並べ替えない**。ロケール切替で名前が変わる
    /// のはセクション見出し（ルート）とその直下の固定順ノードだけで、どちらも並びが名前に
    /// 依存しない——ルートは [`sort_all`](Self::sort_all) の対象外、クラウド直下は
    /// `fixed_order`。並べ替えてしまうと、言語を変えただけで見出しの並び（ホーム→ピン留め→
    /// ドライブ…）が入れ替わる。**名前で並ぶ兄弟には使わないこと**（そちらは `update_child`）。
    ///
    /// 可視リストも作り直さない（表示順も可視集合も変わらない）。再描画は呼び出し側の責務。
    pub fn set_node_text(&mut self, node: usize, text: String) -> bool {
        let Some(n) = self.nodes.get_mut(node) else {
            return false;
        };
        if n.item.name == text {
            return false;
        }
        n.item.name = text;
        true
    }

    /// 自然順（#1357）の有効/無効を切り替える。変化があったら `true`。
    ///
    /// 全ノードの子を並べ替え直して可視リストを作り直す。ルートは
    /// [`sort_all`](Self::sort_all) と同じく並べ替えない（与えられた固定配置を保つ）。
    pub fn set_natural_sort(&mut self, natural: bool) -> bool {
        if self.natural == natural {
            return false;
        }
        self.natural = natural;
        self.sort_all();
        self.rebuild_visible();
        true
    }

    /// ノード `node` を「未展開・未ロード・子なし」へ戻す（クラウドルートの refresh 用）。
    /// 旧子ノードはアリーナに残るが参照されなくなる。可視リストを作り直す。
    pub fn reset_node_children(&mut self, node: usize) {
        let Some(n) = self.nodes.get_mut(node) else {
            return;
        };
        n.children.clear();
        n.loaded = false;
        n.expanded = false;
        self.rebuild_visible();
    }
}

/// ディレクトリ優先 → ソートロール → 名前、の順で 2 アイテムを比較する。
/// `natural` が真なら名前は自然順（連番を数値として比較, #1357）。
fn compare_items(a: &FileItem, b: &FileItem, sort: SortRole, natural: bool) -> Ordering {
    if a.is_dir() != b.is_dir() {
        return b.is_dir().cmp(&a.is_dir());
    }
    let name_cmp = || {
        let (la, lb) = (a.name.to_lowercase(), b.name.to_lowercase());
        if natural {
            name_sort::natural_cmp(&la, &lb)
        } else {
            la.cmp(&lb)
        }
    };
    let by_role = match sort {
        // ツリーはフォルダーのみでメタデータを持たない（#1385）ので名前で比べる。
        SortRole::Name | SortRole::Metadata(_) => name_cmp(),
        SortRole::Size => a.size.cmp(&b.size),
        SortRole::ModifiedTime => a.last_modified.cmp(&b.last_modified),
        SortRole::CreatedTime => a.created.cmp(&b.created),
        SortRole::Type => {
            let ea = a.path.extension().map(|e| e.to_ascii_lowercase());
            let eb = b.path.extension().map(|e| e.to_ascii_lowercase());
            ea.cmp(&eb)
        }
    };
    by_role.then_with(name_cmp)
}

impl ItemModel for TreeItemModel {
    fn count(&self) -> usize {
        self.visible.len()
    }

    fn data(&self, index: usize) -> Option<ItemRoles> {
        let arena = self.arena_index(index)?;
        let node = &self.nodes[arena];
        // 展開トグル（▶）を出すか: ディレクトリで、かつ「未ロード（中身不明）」または
        // 「ロード済みで子あり」のとき。ロード済みで子が 0 件なら末端として三角を出さない
        // （ネイティブ TreeView と同じ）。
        let (has_expander, expanded) = if self.filter.is_some() {
            // 絞り込み中（#1447）: 表示中の子があるノードだけ、祖先として展開済みに描く。
            let shown = self.filter_parents.contains(&arena);
            (shown, shown)
        } else {
            (
                node.expandable && (!node.loaded || !node.children.is_empty()),
                node.expanded,
            )
        };
        // ツリーは「場所」列（#653）を持たないため show_location は常に false。
        let mut roles = file_item_roles(&node.item, node.level, has_expander, expanded, false);
        // 非同期解決済みの実アイコンがあれば placeholder へ優先適用する。
        if let Some(&icon) = self.icon_overrides.get(&arena) {
            roles.icon = icon;
        }
        Some(roles)
    }

    fn item_at(&self, index: usize) -> Option<&FileItem> {
        let arena = self.arena_index(index)?;
        Some(&self.nodes[arena].item)
    }

    fn sort_role(&self) -> SortRole {
        self.sort
    }

    fn set_sort_role(&mut self, role: SortRole) {
        self.sort = role;
        self.sort_all();
        self.rebuild_visible();
    }

    fn set_natural_sort(&mut self, natural: bool) -> bool {
        TreeItemModel::set_natural_sort(self, natural)
    }

    fn is_filtered(&self) -> bool {
        self.filter.is_some()
    }

    fn is_expanded(&self, index: usize) -> bool {
        // 絞り込み中は常に false（←キーが親へ移れるように, #1447）。
        self.filter.is_none()
            && self
                .arena_index(index)
                .is_some_and(|arena| self.nodes[arena].expanded)
    }

    fn set_expanded(&mut self, index: usize, expanded: bool) {
        if self.filter.is_some() {
            return;
        }
        let Some(arena) = self.arena_index(index) else {
            return;
        };
        let node = &mut self.nodes[arena];
        if !node.expandable || node.expanded == expanded {
            return;
        }
        node.expanded = expanded;
        self.rebuild_visible();
    }

    fn pending_load(&self, index: usize) -> Option<usize> {
        let arena = self.arena_index(index)?;
        let node = &self.nodes[arena];
        (node.expandable && node.expanded && !node.loaded).then_some(arena)
    }

    fn node_load_path(&self, node: usize) -> Option<std::path::PathBuf> {
        self.nodes.get(node).map(|n| n.item.path.clone())
    }

    fn set_children(&mut self, node: usize, children: Vec<FileItem>) {
        self.attach_children(node, children);
    }

    fn as_tree(&self) -> Option<&TreeItemModel> {
        Some(self)
    }

    fn as_tree_mut(&mut self) -> Option<&mut TreeItemModel> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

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

    fn file(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::File,
            size,
            None,
            0,
        )
    }

    fn names(model: &TreeItemModel) -> Vec<String> {
        (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect()
    }

    #[test]
    fn roots_only_when_collapsed() {
        let model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        assert_eq!(model.count(), 2);
        assert_eq!(names(&model), vec!["a", "b"]);
        // ルートは展開可能・未展開。
        let roles = model.data(0).unwrap();
        assert!(roles.expandable);
        assert!(!roles.expanded);
        assert_eq!(roles.level, 0);
    }

    #[test]
    fn expand_marks_pending_load_until_children_set() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        // 展開直後は子未ロード → pending_load が立つ。可視件数は変わらない。
        model.set_expanded(0, true);
        assert!(model.data(0).unwrap().expanded);
        assert_eq!(model.count(), 1);
        let node = model.pending_load(0).expect("should need load");
        // 子を取り付けると可視に現れ、pending は解消する。
        model.set_children(node, vec![dir("a1"), file("a2.txt", 10)]);
        assert_eq!(names(&model), vec!["a", "a1", "a2.txt"]);
        assert!(model.pending_load(0).is_none());
        // 子の level は親+1。
        assert_eq!(model.data(1).unwrap().level, 1);
    }

    /// #1752: `collapse_all` は**深いところまで**畳む。
    ///
    /// ルートだけを畳む実装だと、見た目は同じでも子孫の `expanded` が残るので、次にルートを
    /// 開いた瞬間にサブツリーが丸ごと戻ってくる（「すべて折りたたむ」と言えない）。ツリー監視
    /// （#537）が「可視かつ展開中」で対象を決めるのも同じ理由で、残った歯は見えないまま効く。
    #[test]
    fn collapse_all_collapses_descendants_too() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let a = model.root_nodes()[0];
        model.set_node_expanded(a, true);
        let a_children = model.set_node_children(a, vec![dir("a1")]);
        let a1 = a_children[0];
        model.set_node_expanded(a1, true);
        model.set_node_children(a1, vec![dir("a1x")]);
        assert_eq!(names(&model), vec!["a", "a1", "a1x", "b"]);

        assert!(model.collapse_all(), "1 つでも畳んだら true");
        assert_eq!(names(&model), vec!["a", "b"]);
        assert!(!model.is_node_expanded(a));
        assert!(
            !model.is_node_expanded(a1),
            "孫まで畳まないと、親を開き直した瞬間にサブツリーが戻る"
        );

        // 畳むのは展開状態だけ。子は落とさないので、開き直しても再列挙は要らない。
        model.set_node_expanded(a, true);
        assert_eq!(names(&model), vec!["a", "a1", "b"]);
        assert!(model.pending_load(0).is_none());
    }

    /// PR #1825 レビュー P2: 畳んで不可視になった選択は**最寄りの可視祖先**へ落とす。
    ///
    /// 「不可視なら据え置き」だと、選択は表示 index で持つので**その index へ繰り上がってきた
    /// 別のノード**が選択された状態になる。ここでは `a1x`（畳む前は index 2）を選んだ状態で
    /// 全部畳むと可視は `a`(0) / `b`(1) の 2 行——index 2 は範囲外なので `set_count` が落として
    /// くれるが、**セクションが 8 つ並ぶ実機では範囲内に収まって静かに別ノードへ移る**。
    /// 落とす先を index ではなくノードから決めれば、件数に依らず正しい行に着く。
    ///
    /// **ノードも一緒に返すこと**を併せて押さえる（PR #1825 再レビュー）。呼び出し側は選択
    /// （表示 index）と「直前に選ばれていたノード」の記録の両方を進める必要があり、index だけ
    /// では後者を正しく更新できない。
    #[test]
    fn selection_lands_on_the_nearest_visible_ancestor_after_collapsing() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let a = model.root_nodes()[0];
        model.set_node_expanded(a, true);
        let a1 = model.set_node_children(a, vec![dir("a1")])[0];
        model.set_node_expanded(a1, true);
        let a1x = model.set_node_children(a1, vec![dir("a1x")])[0];
        assert_eq!(names(&model), vec!["a", "a1", "a1x", "b"]);
        assert_eq!(
            model.selection_landing(a1x),
            Some(SelectionLanding {
                node: a1x,
                index: 2
            }),
            "可視なら自分自身"
        );

        // `a1` だけ畳む → `a1x` は不可視。着地は最寄りの可視祖先＝`a1`（index 1）。
        model.set_node_expanded(a1, false);
        assert_eq!(
            model.selection_landing(a1x),
            Some(SelectionLanding { node: a1, index: 1 }),
            "畳んだ張本人の行（a1）へ落ちること。据え置くと index 2 の `b` が選ばれる"
        );

        // 全部畳む → `a1` も不可視。さらに上の `a`（index 0）まで遡る。
        model.collapse_all();
        assert_eq!(names(&model), vec!["a", "b"]);
        assert_eq!(
            model.selection_landing(a1x),
            Some(SelectionLanding { node: a, index: 0 }),
            "祖先を 1 段だけ見るのでは足りない（a1 も不可視）"
        );
    }

    /// ルートは常に可視なので、ルート自身の着地は自分（＝据え置きと同じ）。
    #[test]
    fn selection_landing_of_a_root_is_itself() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        model.collapse_all();
        let b = model.root_nodes()[1];
        assert_eq!(
            model.selection_landing(b),
            Some(SelectionLanding { node: b, index: 1 })
        );
    }

    /// 何も展開していなければ `collapse_all` は `false`（呼び出し側が再レイアウトを省ける）。
    #[test]
    fn collapse_all_reports_no_change_when_already_collapsed() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        assert!(!model.collapse_all());
        assert_eq!(names(&model), vec!["a", "b"]);
    }

    /// #1675: 見出しの載せ直しは**名前だけ**を差し替え、ルートの並びも展開状態も動かさない。
    /// 並べ替えてしまうと、言語を変えただけで見出しの順序（ホーム→ドライブ）が入れ替わる。
    #[test]
    fn set_node_text_replaces_only_the_name() {
        let mut model = TreeItemModel::new(vec![dir("ホーム"), dir("ドライブ")]);
        model.set_expanded(0, true);
        let home = model.root_nodes()[0];
        model.set_children(home, vec![dir("child")]);

        assert!(model.set_node_text(home, "Home".to_string()));
        assert_eq!(
            names(&model),
            vec!["Home", "child", "ドライブ"],
            "名前以外（ルートの並び・展開状態・子）まで動いた"
        );
        assert!(model.is_node_expanded(home));

        assert!(
            !model.set_node_text(home, "Home".to_string()),
            "同じテキストなら変化なしを返す（無駄な再描画を呼ばない）"
        );
        assert!(
            !model.set_node_text(9999, "x".to_string()),
            "範囲外は無視する"
        );
    }

    // #656: 固定順ノードの子は与えた順序を保つ（名前ソートされない）。
    #[test]
    fn ordered_children_keep_insertion_order() {
        let mut model = TreeItemModel::new(vec![dir("cloud")]);
        model.set_expanded(0, true);
        let node = model.pending_load(0).unwrap();
        // 名前昇順（Box < Dropbox < ... < SharePoint）とは異なる固定順で与える。
        model.set_node_children_ordered(
            node,
            vec![
                dir("SharePoint"),
                dir("OneDrive"),
                dir("Google Drive"),
                dir("Dropbox"),
                dir("Box"),
            ],
        );
        assert_eq!(
            names(&model),
            vec![
                "cloud",
                "SharePoint",
                "OneDrive",
                "Google Drive",
                "Dropbox",
                "Box"
            ]
        );
        // 通常の set_node_children（ソートあり）で再取り付けしても固定順は維持される
        // （非同期 populate 経路の set_children 合流を想定）。
        model.set_node_children(node, vec![dir("SharePoint"), dir("OneDrive"), dir("Box")]);
        assert_eq!(
            names(&model),
            vec!["cloud", "SharePoint", "OneDrive", "Box"]
        );
    }

    #[test]
    fn collapse_hides_descendants_but_keeps_them_loaded() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        model.set_expanded(0, true);
        let node = model.pending_load(0).unwrap();
        model.set_children(node, vec![dir("a1")]);
        assert_eq!(model.count(), 2);
        // 折り畳むと子孫は可視から消える。
        model.set_expanded(0, false);
        assert_eq!(names(&model), vec!["a"]);
        // 再展開でロード済みなので即座に子が出る（pending は立たない）。
        model.set_expanded(0, true);
        assert_eq!(names(&model), vec!["a", "a1"]);
        assert!(model.pending_load(0).is_none());
    }

    #[test]
    fn nested_expansion_increments_level() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        model.set_expanded(0, true);
        let a = model.pending_load(0).unwrap();
        model.set_children(a, vec![dir("a1")]);
        model.set_expanded(1, true); // a1
        let a1 = model.pending_load(1).unwrap();
        model.set_children(a1, vec![file("a1x.txt", 1)]);
        // a/a1/a1x.txt が縦に並ぶ。
        assert_eq!(names(&model), vec!["a", "a1", "a1x.txt"]);
        assert_eq!(model.data(0).unwrap().level, 0);
        assert_eq!(model.data(1).unwrap().level, 1);
        assert_eq!(model.data(2).unwrap().level, 2);
    }

    #[test]
    fn loaded_empty_dir_is_not_expandable() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        // 未ロードのうちは展開可能（中身不明なので三角を出す）。
        assert!(model.data(0).unwrap().expandable);
        model.set_node_expanded(0, true);
        let node = model.pending_load(0).unwrap();
        // 空の子を取り付ける（ロード済み・子0件）。
        model.set_children(node, vec![]);
        // ロード済みで子が無いので末端＝展開トグルを出さない。
        assert!(!model.data(0).unwrap().expandable);
    }

    #[test]
    fn files_are_not_expandable() {
        let model = TreeItemModel::new(vec![file("x.txt", 1)]);
        let roles = model.data(0).unwrap();
        assert!(!roles.expandable);
        let mut model = model;
        model.set_expanded(0, true); // 何も起きない
        assert_eq!(model.count(), 1);
        assert!(model.pending_load(0).is_none());
    }

    #[test]
    fn node_id_is_stable_across_collapse() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        model.set_expanded(0, true);
        let a = model.pending_load(0).unwrap();
        // b を先に展開してから a の子を遅れて入れても、NodeId で正しく a に入る。
        model.set_expanded(1, true);
        let b = model.pending_load(1).unwrap();
        model.set_children(b, vec![dir("b1")]);
        // この時点で表示順は a, b, b1。a の子取得が今届く。
        model.set_children(a, vec![dir("a1")]);
        assert_eq!(names(&model), vec!["a", "a1", "b", "b1"]);
    }

    #[test]
    fn children_sorted_dirs_first_then_by_role() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        model.set_expanded(0, true);
        let id = model.pending_load(0).unwrap();
        model.set_children(
            id,
            vec![
                file("zfile.txt", 0),
                dir("mdir"),
                file("afile.txt", 0),
                dir("adir"),
            ],
        );
        // ディレクトリ(名前順) → ファイル(名前順)。
        assert_eq!(
            names(&model),
            vec!["root", "adir", "mdir", "afile.txt", "zfile.txt"]
        );
    }

    /// 展開済みの `root` に連番の子を持たせたツリー。
    fn numbered_tree() -> TreeItemModel {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        model.set_expanded(0, true);
        let id = model.pending_load(0).unwrap();
        model.set_children(
            id,
            vec![
                file("img10.png", 0),
                file("img2.png", 0),
                file("img1.png", 0),
            ],
        );
        model
    }

    /// ツリーの子も自然順で並ぶ（#1357）。一覧と同じ規則にしないと、同じフォルダーが
    /// 左ペインと一覧で違う順に見える。
    #[test]
    fn natural_sort_orders_children_numerically() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let model = numbered_tree();
        assert_eq!(
            names(&model),
            vec!["root", "img1.png", "img2.png", "img10.png"]
        );
    }

    /// 自然順 OFF は #1357 以前の素の辞書順。
    #[test]
    fn plain_sort_orders_children_lexicographically() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let model = numbered_tree();
        assert_eq!(
            names(&model),
            vec!["root", "img1.png", "img10.png", "img2.png"]
        );
    }

    /// `set_natural_sort` が子を並べ替え直す。同値なら何もしない。
    #[test]
    fn set_natural_sort_reorders_children_only_when_it_changes() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut model = numbered_tree();
        assert!(model.set_natural_sort(true));
        assert_eq!(
            names(&model),
            vec!["root", "img1.png", "img2.png", "img10.png"]
        );
        assert!(!model.set_natural_sort(true), "同値なら false");
        assert!(model.set_natural_sort(false));
        assert_eq!(
            names(&model),
            vec!["root", "img1.png", "img10.png", "img2.png"]
        );
    }

    #[test]
    fn set_sort_role_reorders_visible_tree() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        model.set_expanded(0, true);
        let id = model.pending_load(0).unwrap();
        model.set_children(
            id,
            vec![file("big", 300), file("small", 100), file("mid", 200)],
        );
        model.set_sort_role(SortRole::Size);
        assert_eq!(names(&model), vec!["root", "small", "mid", "big"]);
    }

    #[test]
    fn toggle_flips_expansion() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        model.toggle(0);
        assert!(model.is_expanded(0));
        model.toggle(0);
        assert!(!model.is_expanded(0));
    }

    #[test]
    fn roots_preserve_insertion_order_not_sorted() {
        // ルートは与えた順序を保つ（アルファベット順に並べ替えない）。
        // シェル名前空間ルートやクラウドルートの固定配置を崩さないため。
        let model = TreeItemModel::new(vec![dir("zebra"), dir("apple"), dir("mango")]);
        assert_eq!(names(&model), vec!["zebra", "apple", "mango"]);
        // root_nodes() の順序も挿入順（入力順 push）と一致する。
        let roots = model.root_nodes();
        assert_eq!(model.node_text(roots[0]).as_deref(), Some("zebra"));
        assert_eq!(model.node_text(roots[1]).as_deref(), Some("apple"));
        assert_eq!(model.node_text(roots[2]).as_deref(), Some("mango"));
    }

    #[test]
    fn children_are_sorted_even_though_roots_are_not() {
        // ルートは未ソートでも、子（フォルダーの中身）はソートされる。
        let mut model = TreeItemModel::new(vec![dir("zroot"), dir("aroot")]);
        let roots = model.root_nodes();
        model.set_node_expanded(roots[0], true);
        model.set_node_children(roots[0], vec![dir("zchild"), dir("achild")]);
        // ルートは zroot, aroot のまま。zroot の子は achild, zchild（ソート済み）。
        assert_eq!(names(&model), vec!["zroot", "achild", "zchild", "aroot"]);
    }

    #[test]
    fn root_nodes_and_set_node_children_return_stable_handles() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let roots = model.root_nodes();
        assert_eq!(roots.len(), 2);
        // ルートは未ロード（展開で遅延ロードが要る）。
        assert!(!model.is_node_loaded(roots[0]));
        // ノード a を展開し子を取り付ける。返ったハンドルは入力順で安定。
        model.set_node_expanded(roots[0], true);
        let children = model.set_node_children(roots[0], vec![file("a2.txt", 1), dir("a1")]);
        assert_eq!(children.len(), 2);
        assert!(model.is_node_loaded(roots[0]));
        // 戻り値は入力順（a2.txt, a1）。
        assert_eq!(model.node_text(children[0]).as_deref(), Some("a2.txt"));
        assert_eq!(model.node_text(children[1]).as_deref(), Some("a1"));
        // node_children は表示（ソート）順: ディレクトリ優先で a1 → a2.txt。
        let display = model.node_children(roots[0]);
        assert_eq!(display.len(), 2);
        assert_eq!(model.node_text(display[0]).as_deref(), Some("a1"));
        assert_eq!(model.node_text(display[1]).as_deref(), Some("a2.txt"));
    }

    #[test]
    fn node_icon_override_applies_to_data() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        let node = model.root_nodes()[0];
        let before = model.data(0).unwrap().icon;
        let resolved = IconRef {
            index: before.index + 999,
            // シェルのオーバーレイ索引もノードキーで保持されること（#898）。
            overlay: 3,
        };
        model.set_node_icon(node, resolved);
        assert_eq!(model.data(0).unwrap().icon, resolved);
    }

    #[test]
    fn visible_index_of_tracks_expansion() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let roots = model.root_nodes();
        // b は折り畳み時は表示順 1。
        assert_eq!(model.visible_index_of(roots[1]), Some(1));
        // a を展開し子を入れると b は後ろへずれるがハンドルは不変。
        model.set_node_expanded(roots[0], true);
        let kids = model.set_node_children(roots[0], vec![dir("a1")]);
        assert_eq!(model.visible_index_of(roots[1]), Some(2));
        assert_eq!(model.node_at_visible(1), Some(kids[0]));
    }

    #[test]
    fn remove_child_drops_node_from_visible() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        let root = model.root_nodes()[0];
        model.set_node_expanded(root, true);
        let kids = model.set_node_children(root, vec![dir("a"), dir("b"), dir("c")]);
        // kids は入力順（a, b, c）。表示も a, b, c。
        assert_eq!(names(&model), vec!["root", "a", "b", "c"]);
        // 真ん中の b を除去。
        assert!(model.remove_child(root, kids[1]));
        assert_eq!(names(&model), vec!["root", "a", "c"]);
        // 子でないハンドルや範囲外は false。
        assert!(!model.remove_child(root, kids[1]));
        assert!(!model.remove_child(root, 999));
    }

    /// `move_child` は並びだけを動かし、動かしたノードの**展開状態と子孫**を保つ（#1899）。
    /// セクションごと作り直す形にすると、展開済みのピンの下がすべて畳まれる。
    #[test]
    fn move_child_reorders_while_keeping_expanded_subtree() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        let root = model.root_nodes()[0];
        model.set_node_expanded(root, true);
        let kids = model.set_node_children_ordered(root, vec![dir("a"), dir("b"), dir("c")]);
        // c を展開して子を持たせる（並べ替えで失われないことを見る）。
        model.set_node_expanded(kids[2], true);
        model.set_node_children(kids[2], vec![dir("c1")]);
        assert_eq!(names(&model), vec!["root", "a", "b", "c", "c1"]);

        // 後方へ: a を c の手前（slot=2）へ。取り除くと c は index 1 なので、`slot` をそのまま
        // insert に渡すと b, c, a になる。
        assert!(model.move_child(root, kids[0], 2));
        assert_eq!(names(&model), vec!["root", "b", "a", "c", "c1"]);

        // 前方へ: c を先頭（slot=0）へ。展開状態と子 c1 はそのまま付いてくる。
        assert!(model.move_child(root, kids[2], 0));
        assert_eq!(names(&model), vec!["root", "c", "c1", "b", "a"]);
        assert!(model.data(1).unwrap().expanded);

        // 動かない slot（自分の位置とその次）・子でないハンドル・範囲外は false。
        assert!(!model.move_child(root, kids[2], 0));
        assert!(!model.move_child(root, kids[2], 1));
        assert!(!model.move_child(root, 999, 0));
        assert!(!model.move_child(999, kids[0], 0));
        assert_eq!(names(&model), vec!["root", "c", "c1", "b", "a"]);
    }

    #[test]
    fn update_child_renames_and_reorders() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        let root = model.root_nodes()[0];
        model.set_node_expanded(root, true);
        let kids = model.set_node_children(root, vec![dir("a"), dir("c")]);
        assert_eq!(names(&model), vec!["root", "a", "c"]);
        // a を z へリネーム → ソートで c の後ろへ再配置される。ハンドルは不変。
        model.update_child(root, kids[0], dir("z"));
        assert_eq!(names(&model), vec!["root", "c", "z"]);
        assert_eq!(model.node_text(kids[0]).as_deref(), Some("z"));
    }

    #[test]
    fn update_child_preserves_expansion_of_renamed_node() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        let root = model.root_nodes()[0];
        model.set_node_expanded(root, true);
        let kids = model.set_node_children(root, vec![dir("a"), dir("b")]);
        // a を展開して子を入れる。
        model.set_node_expanded(kids[0], true);
        model.set_node_children(kids[0], vec![dir("a1")]);
        assert_eq!(names(&model), vec!["root", "a", "a1", "b"]);
        // a を c へリネーム → b の前のまま（c < b ではないので c は b の後ろ）。展開・子は保持。
        model.update_child(root, kids[0], dir("c"));
        assert_eq!(names(&model), vec!["root", "b", "c", "a1"]);
        assert!(model.is_node_expanded(kids[0]));
        assert!(model.is_node_loaded(kids[0]));
    }

    #[test]
    fn reset_node_children_collapses_and_unloads() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        let node = model.root_nodes()[0];
        model.set_node_expanded(node, true);
        model.set_node_children(node, vec![dir("a1")]);
        assert_eq!(model.count(), 2);
        model.reset_node_children(node);
        // 折り畳み・未ロードへ戻り、子は可視から消える。
        assert_eq!(model.count(), 1);
        assert!(!model.is_node_loaded(node));
        assert!(!model.is_node_expanded(node));
    }

    /// root( a( a1.txt, a2.log ), b( b1.txt ), c.log ) を全展開で組む。
    fn filter_fixture() -> (TreeItemModel, usize, usize, usize) {
        let mut m = TreeItemModel::new(vec![dir("root")]);
        let root = m.root_nodes()[0];
        m.set_node_expanded(root, true);
        let k = m.set_node_children(root, vec![dir("a"), dir("b"), file("c.log", 1)]);
        let (a, b) = (k[0], k[1]);
        m.set_node_expanded(a, true);
        m.set_node_children(a, vec![file("a1.txt", 1), file("a2.log", 1)]);
        m.set_node_expanded(b, true);
        m.set_node_children(b, vec![file("b1.txt", 1)]);
        (m, root, a, b)
    }

    #[test]
    fn tree_filter_shows_matches_and_their_ancestors_only() {
        let (mut m, ..) = filter_fixture();
        m.set_filter(Some("a1"));
        assert_eq!(names(&m), vec!["root", "a", "a1.txt"]);
    }

    #[test]
    fn tree_filter_searches_collapsed_but_loaded_subtrees() {
        let (mut m, _root, a, _b) = filter_fixture();
        m.set_node_expanded(a, false);
        assert!(!names(&m).contains(&"a1.txt".to_string()));
        m.set_filter(Some("a1"));
        assert_eq!(names(&m), vec!["root", "a", "a1.txt"]);
        assert!(!m.is_node_expanded(a), "展開フラグは変えない");
    }

    #[test]
    fn tree_filter_does_not_search_unloaded_children() {
        let mut m = TreeItemModel::new(vec![dir("a"), dir("zzz")]);
        m.set_filter(Some("zzz"));
        assert_eq!(names(&m), vec!["zzz"]);
        assert!(m.pending_load(0).is_none());
        m.set_filter(Some("q"));
        assert_eq!(m.count(), 0);
    }

    #[test]
    fn clearing_tree_filter_restores_the_previous_visible_list() {
        let (mut m, root, a, b) = filter_fixture();
        m.set_node_expanded(b, false);
        let before = names(&m);
        let flags: Vec<bool> = [root, a, b]
            .iter()
            .map(|&n| m.is_node_expanded(n))
            .collect();
        m.set_filter(Some("b1"));
        assert_ne!(names(&m), before);
        m.set_filter(None);
        assert_eq!(names(&m), before);
        let after: Vec<bool> = [root, a, b]
            .iter()
            .map(|&n| m.is_node_expanded(n))
            .collect();
        assert_eq!(flags, after);
    }

    #[test]
    fn set_children_while_filtered_reveals_new_matches() {
        let (mut m, _root, _a, b) = filter_fixture();
        m.set_filter(Some("new"));
        assert_eq!(m.count(), 0);
        m.set_node_children(b, vec![file("new.txt", 1)]);
        assert_eq!(names(&m), vec!["root", "b", "new.txt"]);
    }

    #[test]
    fn set_expanded_is_a_no_op_while_filtered() {
        let (mut m, _root, a, _b) = filter_fixture();
        m.set_filter(Some("a1"));
        m.set_expanded(1, false);
        m.toggle(1);
        assert!(m.is_node_expanded(a));
        assert_eq!(names(&m), vec!["root", "a", "a1.txt"]);
    }

    #[test]
    fn is_expanded_is_false_while_filtered() {
        let (mut m, ..) = filter_fixture();
        assert!(m.is_expanded(0));
        m.set_filter(Some("a1"));
        assert!(!m.is_expanded(0));
        assert!(!m.is_expanded(1));
    }

    #[test]
    fn data_reports_expander_only_for_nodes_with_shown_children_while_filtered() {
        let (mut m, ..) = filter_fixture();
        m.set_filter(Some("a1"));
        let roles: Vec<_> = (0..m.count()).map(|i| m.data(i).unwrap()).collect();
        assert!(roles[0].expandable && roles[0].expanded);
        assert!(roles[1].expandable && roles[1].expanded);
        assert!(!roles[2].expandable && !roles[2].expanded);
        // 一致するが表示中の子を持たないフォルダーには展開記号を出さない。
        let mut m2 = TreeItemModel::new(vec![dir("x")]);
        m2.set_filter(Some("x"));
        let r = m2.data(0).unwrap();
        assert!(!r.expandable && !r.expanded);
    }

    #[test]
    fn structural_visibility_ignores_the_filter() {
        let (mut m, root, a, b) = filter_fixture();
        let a1 = m.node_children(a)[0];
        let b1 = m.node_children(b)[0];
        m.set_node_expanded(b, false);
        m.set_filter(Some("zzz"));
        assert_eq!(m.count(), 0);
        assert!(m.is_structurally_visible(root));
        assert!(
            m.is_structurally_visible(a1),
            "絞り込みで隠れても構造上は可視"
        );
        assert!(m.is_structurally_visible(b));
        assert!(!m.is_structurally_visible(b1), "畳まれた配下は偽");
        assert!(!m.is_structurally_visible(9999));
        m.set_filter(None);
        for n in [root, a, b, a1, b1] {
            assert_eq!(
                m.is_structurally_visible(n),
                m.visible_index_of(n).is_some()
            );
        }
    }

    #[test]
    fn empty_condition_is_unfiltered() {
        let (mut m, ..) = filter_fixture();
        let all = names(&m);
        m.set_filter(Some("content:x"));
        assert!(!m.is_filtered());
        assert_eq!(names(&m), all);
    }

    #[test]
    fn is_filtered_reflects_query() {
        let (mut m, ..) = filter_fixture();
        assert!(!m.is_filtered());
        assert_eq!(m.filter_query(), None);
        m.set_filter(Some("  a1 "));
        assert!(m.is_filtered());
        assert_eq!(m.filter_query(), Some("a1"));
        m.set_filter(Some("   "));
        assert!(!m.is_filtered());
        m.set_filter(Some("a1"));
        m.set_filter(None);
        assert!(!m.is_filtered());
    }
}
