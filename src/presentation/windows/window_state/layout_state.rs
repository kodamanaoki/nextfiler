use crate::presentation::windows::window_state::FocusedPane;

pub struct LayoutState {
    pub pane_splitter_pos: f32,
    pub is_dragging_pane_splitter: bool,
    pub tree_splitter_pos: f32,
    pub is_dragging_tree_splitter: bool,
    pub show_tree_view: bool,
    pub last_focused_pane: FocusedPane,
    /// ヘッダー帯へ Mica を延長できているか（#822）。`apply_window_frame_attributes` が
    /// システムバックドロップの受理可否から決め、親 WM_PAINT の帯スキップと子 renderer の
    /// グラス描画切替に使う。非対応 OS では false のまま＝従来の不透明帯。
    pub header_mica_active: bool,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            pane_splitter_pos: 0.5,
            is_dragging_pane_splitter: false,
            tree_splitter_pos: 0.2,
            is_dragging_tree_splitter: false,
            show_tree_view: false,
            last_focused_pane: FocusedPane::ListView,
            header_mica_active: false,
        }
    }
}
