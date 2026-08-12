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
}

impl PaneManager {
    pub fn new(initial_pane: Pane) -> Self {
        Self {
            panes: vec![initial_pane],
            active_pane_index: 0,
            inactive_dim_alpha: 0,
        }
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
}
