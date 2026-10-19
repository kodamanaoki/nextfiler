use crate::application::job_manager::JobId;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::TreeViewOperation;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// ログイン後にナビゲートする OneDrive の種別
#[derive(Clone, PartialEq)]
pub enum OneDrivePending {
    Personal,
    Business,
}

/// ツリーのノードハンドル。`#480` Phase G-3 で本番ビューがオーナードロー統一ビュー
/// （`ItemListView` tree モード）へ移行し、ノード識別子はネイティブ TreeView の `HTREEITEM`
/// （`isize`）から [`TreeItemModel`](crate::application::tree_item_model::TreeItemModel) の
/// **安定なアリーナ index**（`usize`）になった。展開/折り畳み/ソートでも不変。
pub type NodeHandle = usize;

#[derive(Default)]
pub struct TreeViewState {
    pub view: Option<Box<dyn TreeViewOperation>>,
    pub ignore_selection_change: bool,
    /// ツリー選択のロック（#1898）。立っている間はツリーの選択とナビゲーションを切り離す
    /// ——選択は動くがアクティブペインは移動せず（移動は Enter）、ペインの移動にツリーも
    /// 追随しない。セッション限りで config へは保存しない（次の起動が「選んでも開かない」
    /// 状態から始まると、壊れていると読まれる）。読み書きは `TreeController` の
    /// `is_locked` / `set_locked` / `toggle_lock` を通す。
    pub locked: bool,
    pub item_map: HashMap<NodeHandle, VirtualPath>,
    pub pending_selection_path: Option<VirtualPath>,
    /// 「ロード済みの祖先を再取得した」記録の対象となる遷移先（正規 URL, #1306）。
    /// 遷移先が変わると [`reloaded_ancestors`](Self::reloaded_ancestors) を捨てる。
    pub reload_target: Option<String>,
    /// 現在の遷移先に対して既に子を取り直した祖先ノード（#1306）。
    ///
    /// 監視の無い FS では「ロード済みの親の下に、取り付け後に作られた子」がツリーへ現れない
    /// ため、祖先チェーンの補完で取り直す。ただし取り直しても現れない子（非表示設定の隠し
    /// フォルダー等）があるので、同じ遷移先では 1 ノード 1 回に抑えて往復の無限ループを断つ。
    pub reloaded_ancestors: std::collections::HashSet<NodeHandle>,
    /// ツリーの選択ノードを対象に投入した操作の「そのノードの親」を JobId ごとに控える（#1306）。
    ///
    /// 操作元は**投入時にしか分からない**ので投入時に控える。完了時のフォーカスで判定すると、
    /// 投入後にフォーカスが一覧へ移っただけで取りこぼす。保持するのはノードハンドルではなく
    /// `VirtualPath`——親の取り直しやツリー再構築でハンドルは無効化・再利用されるため。
    ///
    /// **単一スロットにはできない。** 操作は同時に走るので、先のツリー操作が完了する前に
    /// 別のジョブを投入すると記録が上書きされ、最初の完了で親を取り直せなくなる。エントリは
    /// 対応する完了で必ず取り除く（`handle_file_op_complete`）。
    pub pending_parent_reloads: HashMap<JobId, VirtualPath>,
    /// 実行中のツリー展開ジョブ ID。node → JobId。
    /// - 二重ロード防止: 新規投入時に既存エントリがあれば `request_cancel(old_id)` で
    ///   旧ジョブを止め、新ジョブで上書きする。
    /// - 古い completion の破棄: 受信側は `completion.job_id == self[node]` の場合のみ
    ///   ツリーを更新し、不一致 (キャンセル済み/上書き済み) なら payload を破棄する。
    pub in_flight_expansions: HashMap<NodeHandle, JobId>,
    /// 起動時に開き直す予定のフォルダーノード（#1456）。**浅い順**で、
    /// [`TreeController::apply_pending_expansions`](super::TreeController::apply_pending_expansions)
    /// が 1 件ずつ消化する。
    ///
    /// 保存側（config の `window.expanded_tree_nodes`）が**ローカルの実パスだけ**に絞るのと
    /// 同じ条件で、積む側でも絞る。手で config へクラウドのパスを書かれても、アプリを開いた
    /// だけで OAuth のリフレッシュや SFTP の接続が走らないようにするため。
    pub pending_expansions: Vec<VirtualPath>,
    /// SharePoint ログイン後に登録するサイト (url, label)
    pub pending_sharepoint_site: Option<(String, String)>,
    /// OneDrive ログイン後にナビゲートする種別
    pub pending_onedrive_nav: Option<OneDrivePending>,
    /// アドレスバー等からログイン後にナビゲートするクラウドパス
    pub pending_cloud_nav: Option<VirtualPath>,
    /// SharePoint ログイン後に SP ルートノードを展開するフラグ
    pub pending_sharepoint_root_expand: bool,
    /// アイコン解決済みのノード集合 (#477)。次回スクロール時に再投入しないためのフラグ。
    /// 該当ノードが削除された場合は `gc_role_bookkeeping` で掃除する。
    pub resolved_role_handles: HashSet<NodeHandle>,
    /// 投入済み未完了のロール解決ジョブ (node → JobId)。スクロールで可視範囲外に
    /// なったものは `request_cancel` してから削除し、可視範囲内に戻ったら再投入する。
    pub in_flight_role_jobs: HashMap<NodeHandle, JobId>,
    /// 子ノードの取り付け（`set_children`）世代 (#1206)。**親ディレクトリごと**に持ち、その親の
    /// 子を差し替えるたびに進む。背景 stat の結果を当てる前に、ドレイン時点の値と一致するかを
    /// 確かめるために使う。キーは監視対象と同じ実ローカル絶対パス（クラウド等は監視されないので
    /// 持たない）。
    ///
    /// ノードの在否・展開/ロード済みを引き直すだけでは、stat 中に**同じノードが畳まれて再展開
    /// された**場合を見逃す。再展開後の子は権威的なので、そこへ古い `Added` を入れると存在しない
    /// ノードが生え、古い `Removed` は生き残っているノードを消す（一覧側の
    /// [`sort_generation`](super::tab::Tab::sort_generation) と同じ論点）。
    ///
    /// **ツリー全体で 1 個にしてはいけない**（PR#1213 再レビュー指摘）。1 個だと、結果に含まれる
    /// 親とは無関係なノードの展開完了でも全バッチが捨てられ、ドレイン済みイベントが失われる
    /// （追加の通知が来なければその変更は二度と反映されない）。
    pub population_generations: HashMap<PathBuf, u64>,
    /// [`population_generations`](Self::population_generations) へ配る単調増加のトークン
    /// （PR#1213 再々レビュー指摘）。
    ///
    /// **親ごとに 1 から数え直す実装にしてはいけない。** 監視を外れた親のエントリは
    /// `reconcile_tree_watchers` が落とすので、「stat 中に畳む → エントリ消滅 → 再展開で 1 から」
    /// を辿ると、元の値と同じ値へ戻る（ABA）。stat 中に畳んで再展開したという、まさに検出したい
    /// ケースを取り逃がす。値をここから配れば、同じ親が watcher の生死をまたいでも二度と同じ値に
    /// ならない。
    population_clock: u64,
}

impl TreeViewState {
    pub fn new(_fs: std::sync::Arc<dyn crate::domain::FileSystem>) -> Self {
        Self::default()
    }

    /// `node` の子を差し替えたことを記録する (#1206)。`set_children` を呼ぶ経路で必ず呼ぶ。
    ///
    /// 実ローカル絶対パスに解決できないノード（クラウド/疑似 FS）は監視対象外＝背景 stat の
    /// バッチも来ないので何もしない。
    pub fn bump_population_generation(&mut self, node: NodeHandle) {
        let Some(dir) = self
            .item_map
            .get(&node)
            .and_then(|vp| vp.as_physical_path())
            .filter(|p| p.is_absolute())
            .map(|p| p.to_path_buf())
        else {
            return;
        };
        self.population_clock += 1;
        self.population_generations
            .insert(dir, self.population_clock);
    }

    /// `dir` の現在の子取り付け世代。未記録（未 population、または監視を外れて落とされた）は 0 で、
    /// クロックは 1 から配るのでどのバッチの控えとも一致しない。
    pub fn population_generation_of(&self, dir: &std::path::Path) -> u64 {
        self.population_generations.get(dir).copied().unwrap_or(0)
    }
}
