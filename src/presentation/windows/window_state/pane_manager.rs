use super::closed_tabs::{ClosedTab, ClosedTabHistory};
use crate::presentation::components::pane::Pane;

pub struct PaneManager {
    pub panes: Vec<Pane>,
    /// 操作対象のペイン。**直接書き換えず [`set_active_pane_index`](Self::set_active_pane_index)
    /// を通す**（非アクティブペインの減光 #1429 がこの値から決まるため）。
    active_pane_index: usize,
    /// 非アクティブペインへ被せる地色ベールの不透明度（#1429）。**0 は減光しない**。
    ///
    /// 設定（`[panes]`）とハイコントラストから決まる値で、
    /// `LayoutController::apply_theme_all` が配る。「どのペインが非アクティブか」と掛け合わせて
    /// 各ビューへ配るのが [`apply_inactive_dim`](Self::apply_inactive_dim)。
    inactive_dim_alpha: u8,
    /// 閉じたタブの記録（#1343）。ウィンドウ単位で持つ——ペインに持たせると、ペインが畳まれた
    /// とき（`set_dual_mode(false)` の `panes.truncate(1)` 等）に一緒に消えてしまう。
    closed_tabs: ClosedTabHistory,
}

impl PaneManager {
    pub fn new(initial_pane: Pane) -> Self {
        Self {
            panes: vec![initial_pane],
            active_pane_index: 0,
            inactive_dim_alpha: 0,
            closed_tabs: ClosedTabHistory::default(),
        }
    }

    /// 閉じたタブの記録（#1343）。
    pub fn closed_tabs(&self) -> &ClosedTabHistory {
        &self.closed_tabs
    }

    /// 閉じたタブの記録の場所を書き換える（接続し直したエンドポイントのユーザーの追従、#2886）。
    pub fn closed_tabs_mut(&mut self) -> &mut ClosedTabHistory {
        &mut self.closed_tabs
    }

    /// 直近に閉じたタブの記録を取り出す（復元用、#1343）。
    pub fn pop_closed_tab(&mut self) -> Option<ClosedTab> {
        self.closed_tabs.pop()
    }

    /// 記録一覧の `index` 位置にある記録を取り出す（タブ一覧ポップアップから直接指定して開き直す
    /// #1392）。`pop_closed_tab` と違い LIFO の先頭に限らない。
    pub fn remove_closed_tab(&mut self, index: usize) -> Option<ClosedTab> {
        self.closed_tabs.remove(index)
    }

    /// `pane_index` の `tab_index` のタブを閉じ、記録へ積む（#1343）。実際に閉じたら `true`。
    ///
    /// **タブを閉じる本番の経路はすべてここを通す**（閉じたタブ履歴 #1343 の記録点）。
    /// [`Pane::remove_tab`](crate::presentation::components::pane::Pane::remove_tab) を直接呼ぶと
    /// 記録されない。
    ///
    /// **ロック中のタブ（#1395）は閉じない。** 上位の各入口（`close_tabs` / `close_active_tab` /
    /// `PaneLifecycleController::close_tab`）も個別に弾いているが、ここは記録点でもある
    /// 最後の防衛線——弾かずに `ClosedTab::capture` へ進むと、閉じていないのに履歴へ積んでしまう。
    pub fn remove_tab(&mut self, pane_index: usize, tab_index: usize) -> bool {
        self.remove_tab_inner(pane_index, tab_index, true)
    }

    /// `pane_index` の `tab_index` のタブを、閉じたタブ履歴（#1343）へ**残さず**取り除く。
    ///
    /// 「閉じた」のではなく居場所を変えただけの削除向け——移動（`tab_ops::transfer_tab`、
    /// #1417）・タブセットの自動タブ置き換え（`TabSetController`、#1396）のように、利用者が
    /// 「閉じた」と思っていない削除に使う。一度 [`remove_tab`](Self::remove_tab) で積んでから
    /// [`pop_closed_tab`](Self::pop_closed_tab) で取り除くやり方は、履歴が上限
    /// （[`CLOSED_TAB_HISTORY_LIMIT`](super::closed_tabs::CLOSED_TAB_HISTORY_LIMIT)）に達している
    /// と最古の本物の記録を押し出してしまうため使わない。
    ///
    /// ロック中のタブ（#1395）は閉じない・最後の 1 枚は閉じない、という規約は
    /// [`remove_tab`](Self::remove_tab) と共通。
    pub fn remove_tab_unrecorded(&mut self, pane_index: usize, tab_index: usize) -> bool {
        self.remove_tab_inner(pane_index, tab_index, false)
    }

    fn remove_tab_inner(&mut self, pane_index: usize, tab_index: usize, record: bool) -> bool {
        let Some(pane) = self.panes.get_mut(pane_index) else {
            return false;
        };
        if pane.tabs.len() <= 1 {
            return false;
        }
        let Some(tab) = pane.tabs.get(tab_index) else {
            return false;
        };
        if tab.attrs.locked {
            return false;
        }
        let closed = record.then(|| ClosedTab::capture(pane.id, tab_index, tab));
        if !pane.remove_tab(tab_index) {
            return false;
        }
        if let Some(closed) = closed {
            self.closed_tabs.push(closed);
        }
        true
    }

    /// `pane_index` のペインを丸ごと閉じ、全タブを記録へ積んでから取り除く（#1343）。
    ///
    /// **`set_dual_mode(false)` の `panes.truncate(1)` はここを通らない**——あちらは「閉じる」
    /// ではなくデュアルペイン⇔単一ペインのモード切替で、切り替えた分だけ記録されると、
    /// 右ペインの枚数ぶんで左ペインの履歴が押し流されてしまう。
    ///
    /// タブは **index 降順**で積む——`tab_ops::close_tabs` の一括クローズと同じ順で、復元は LIFO
    /// なので先頭のタブから順に戻り、元の位置へ 1 枚ずつ挿すと繰り返しで元の並びに戻る
    /// （`bulk_closed_tabs_reopen_in_their_original_order` が固定する契約）。昇順に積むと
    /// 末尾のタブから戻って既存のタブと交互に挟まる。今の呼び出し元は 1 枚のペインだけだが、
    /// 順序は呼び出し元でなくここの契約にしておく。
    ///
    /// ロール解決の後始末（`RolesController::cleanup_roles_for_view`）は呼ばない——このメソッドは
    /// `WindowState` を持たないため、呼び出し側の責務のまま残す。
    pub fn remove_pane(&mut self, pane_index: usize) {
        let Some(pane) = self.panes.get(pane_index) else {
            return;
        };
        let pane_id = pane.id;
        for (tab_index, tab) in pane.tabs.iter().enumerate().rev() {
            self.closed_tabs
                .push(ClosedTab::capture(pane_id, tab_index, tab));
        }
        self.panes.remove(pane_index);
    }

    /// 操作対象のペイン。
    pub fn active_pane_index(&self) -> usize {
        self.active_pane_index
    }

    /// 操作対象のペインを切り替え、減光（#1429）を配り直す。
    ///
    /// **アクティブペインの代入はすべてここを通す。** 切替の入口は 10 か所以上あり
    /// （フォーカス獲得・Tab 巡回・タブクリック・右クリック・ペイン開閉…）、入口ごとに
    /// 「減光も配り直す」を書くと入口を足すたびに漏れる（#1274 と同型）。値と派生表示を
    /// 同じ型に閉じ込めて、代入だけで整合が保たれるようにしてある。
    pub fn set_active_pane_index(&mut self, index: usize) {
        self.active_pane_index = index;
        self.apply_inactive_dim();
    }

    /// 減光の量（設定 × ハイコントラスト）を差し替えて配り直す（#1429）。
    pub fn set_inactive_dim_alpha(&mut self, alpha: u8) {
        self.inactive_dim_alpha = alpha;
        self.apply_inactive_dim();
    }

    /// 現在のアクティブペインと減光量を全ビューへ配る（#1429）。
    ///
    /// ペインやタブの増減で構成が変わったあとにも呼ぶ（新しく作ったビューは減光 0 で始まる
    /// ため、非アクティブ側に足したビューが 1 枚だけ明るいまま残る）。
    ///
    /// アクティブなタブだけでなく**全タブ**へ配るのは、隠れているタブが表に出るのは
    /// `set_visible` の一瞬で、そこから配り直すと切替の 1 フレームだけ明るい一覧が見えるため。
    /// 各ビュー側が「値が変わったときだけ再描画」に落とすので、余分に配っても描画は増えない。
    pub fn apply_inactive_dim(&self) {
        for (index, pane) in self.panes.iter().enumerate() {
            let alpha = if index == self.active_pane_index {
                0
            } else {
                self.inactive_dim_alpha
            };
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.set_inactive_dim(alpha);
                }
            }
            if let Some(hv) = &pane.home_view {
                hv.set_inactive_dim(alpha);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::WindowState;
    use super::super::pane_test_support::{create_test_state, push_second_pane};
    use crate::tests::mocks::MockListView;
    use std::sync::{Arc, Mutex};

    /// `pane_index` のアクティブタブへモック一覧を差し込み、減光量の観測ハンドルを返す。
    /// `Box<dyn ListViewOperation>` へ入れると中を覗けないため、差し込む前に複製する。
    fn attach_view(state: &mut WindowState, pane_index: usize) -> Arc<Mutex<u8>> {
        let mock = MockListView::new();
        let dim = mock.inactive_dim.clone();
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .list_view = Some(Box::new(mock));
        dim
    }

    /// #1429: 減光量は「非アクティブなペイン」にだけ配られる。アクティブ側は常に 0。
    #[test]
    fn dim_goes_to_the_inactive_pane_only() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        let left = attach_view(&mut state, 0);
        let right = attach_view(&mut state, 1);

        state.ui.pane_manager.set_inactive_dim_alpha(51);
        assert_eq!(*left.lock().unwrap(), 0, "アクティブ側は減光しない");
        assert_eq!(*right.lock().unwrap(), 51, "非アクティブ側へ配る");
    }

    /// #1429: アクティブペインの切替だけで減光が入れ替わる。**入口ごとに配り直しを書かない**
    /// ための性質で、`set_active_pane_index` が唯一の代入口であることを固定する。
    #[test]
    fn switching_the_active_pane_swaps_the_dim() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        let left = attach_view(&mut state, 0);
        let right = attach_view(&mut state, 1);
        state.ui.pane_manager.set_inactive_dim_alpha(51);

        state.ui.pane_manager.set_active_pane_index(1);

        assert_eq!(*left.lock().unwrap(), 51);
        assert_eq!(*right.lock().unwrap(), 0);
    }

    /// #1429: 減光量 0（設定オフ・ハイコントラスト）ではどのペインも減光しない。
    #[test]
    fn zero_alpha_dims_nothing() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        let left = attach_view(&mut state, 0);
        let right = attach_view(&mut state, 1);
        state.ui.pane_manager.set_inactive_dim_alpha(51);
        assert_eq!(*right.lock().unwrap(), 51, "前提: 減光が乗っている");

        state.ui.pane_manager.set_inactive_dim_alpha(0);

        assert_eq!(*left.lock().unwrap(), 0);
        assert_eq!(*right.lock().unwrap(), 0, "オフに戻すと元の明るさへ戻る");
    }

    /// #1429: 単一ペインでは減光する相手がいない（設定がオンでも見た目は変わらない）。
    #[test]
    fn single_pane_is_never_dimmed() {
        let mut state = create_test_state();
        let only = attach_view(&mut state, 0);

        state.ui.pane_manager.set_inactive_dim_alpha(51);

        assert_eq!(*only.lock().unwrap(), 0);
    }

    /// #1429: 非アクティブペインの**隠れているタブ**にも配る。切替の 1 フレームだけ明るい
    /// 一覧が見えるのを防ぐため、アクティブタブに限らず全タブへ届いていること。
    #[test]
    fn dim_reaches_background_tabs_of_the_inactive_pane() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        attach_view(&mut state, 0);

        // 右ペインへ 2 枚目のタブを足し、両方のタブへモックを据える。
        let path = crate::domain::virtual_path::VirtualPath::from_physical(
            std::path::PathBuf::from("C:\\"),
        );
        let second_tab = state.ui.pane_manager.panes[1].add_tab(path);
        let mut dims = Vec::new();
        for tab_index in [0, second_tab] {
            let mock = MockListView::new();
            dims.push(mock.inactive_dim.clone());
            state.ui.pane_manager.panes[1].tabs[tab_index].list_view = Some(Box::new(mock));
        }

        state.ui.pane_manager.set_inactive_dim_alpha(51);

        for dim in dims {
            assert_eq!(*dim.lock().unwrap(), 51);
        }
    }

    /// ペインごと閉じたときの記録は **index 降順**で積む（#1343）——`tab_ops::close_tabs` の
    /// 一括クローズと同じ順で、LIFO で取り出すと先頭のタブから戻る。今の呼び出し元は 1 枚の
    /// ペインだけなので、複数枚の順序はここで直接固定する（昇順に積むと末尾から戻る）。
    #[test]
    fn remove_pane_records_its_tabs_so_that_the_first_tab_pops_first() {
        use crate::domain::virtual_path::VirtualPath;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        for name in [r"D:\one", r"D:\two"] {
            state.ui.pane_manager.panes[1]
                .add_tab(VirtualPath::from_physical(std::path::PathBuf::from(name)));
        }
        let expected: Vec<VirtualPath> = state.ui.pane_manager.panes[1]
            .tabs
            .iter()
            .map(|tab| tab.navigator.get_current_path().clone())
            .collect();

        state.ui.pane_manager.remove_pane(1);

        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 3);
        let popped: Vec<(usize, VirtualPath)> = std::iter::from_fn(|| {
            state
                .ui
                .pane_manager
                .pop_closed_tab()
                .map(|closed| (closed.tab_index, closed.path))
        })
        .collect();
        assert_eq!(
            popped,
            expected.into_iter().enumerate().collect::<Vec<_>>(),
            "先頭のタブ（index 0）から順に取り出せる"
        );
    }

    /// ロック中のタブ（#1395）は `remove_tab` で消えない。閉じたタブ履歴にも積まれない
    /// ——最後の防衛線として、ここで拒否されたときは記録もされていないはずのため。
    #[test]
    fn remove_tab_refuses_locked_tab() {
        use crate::domain::virtual_path::VirtualPath;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(
            std::path::PathBuf::from(r"D:\one"),
        ));
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;

        let removed = state.ui.pane_manager.remove_tab(0, 1);

        assert!(!removed, "ロック中のタブは消えない");
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "枚数は変わらない"
        );
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "閉じていないので履歴にも積まれない"
        );
    }

    /// [`super::PaneManager::remove_tab_unrecorded`] は `remove_tab` と同じ規約
    /// （ロック中は拒否・最後の 1 枚は拒否）を守ったうえで、履歴には積まない。
    #[test]
    fn remove_tab_unrecorded_keeps_the_same_guards_but_does_not_record() {
        use crate::domain::virtual_path::VirtualPath;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(
            std::path::PathBuf::from(r"D:\one"),
        ));
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;

        assert!(
            !state.ui.pane_manager.remove_tab_unrecorded(0, 1),
            "ロック中のタブは消えない"
        );
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = false;

        // 残り 1 枚まで減らして「最後の 1 枚は拒否」を確かめる。
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 2);
        state.ui.pane_manager.remove_tab_unrecorded(0, 1);
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
        assert!(
            !state.ui.pane_manager.remove_tab_unrecorded(0, 0),
            "最後の 1 枚は消えない"
        );
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "どちらの削除も履歴には積まれていない"
        );
    }
}
