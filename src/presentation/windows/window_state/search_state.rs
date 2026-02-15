use std::time::Instant;

pub struct SearchState {
    pub is_searching: bool,
    pub query: String,
    pub last_input: Instant,
    pub last_match_index: Option<i32>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            is_searching: false,
            query: String::new(),
            last_input: Instant::now(),
            last_match_index: None,
        }
    }
}
