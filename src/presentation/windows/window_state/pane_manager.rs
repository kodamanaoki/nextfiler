use crate::presentation::components::pane::Pane;

pub struct PaneManager {
    pub panes: Vec<Pane>,
    pub active_pane_index: usize,
}

impl PaneManager {
    pub fn new(initial_pane: Pane) -> Self {
        Self {
            panes: vec![initial_pane],
            active_pane_index: 0,
        }
    }
}
