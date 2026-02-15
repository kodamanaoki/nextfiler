use crate::presentation::windows::window_state::FocusedPane;

pub struct LayoutState {
    pub pane_splitter_pos: f32,
    pub is_dragging_pane_splitter: bool,
    pub tree_splitter_pos: f32,
    pub is_dragging_tree_splitter: bool,
    pub show_tree_view: bool,
    pub last_focused_pane: FocusedPane,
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
        }
    }
}
