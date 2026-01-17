use std::collections::VecDeque;
use std::sync::Mutex;

const MAX_HISTORY: usize = 20;

pub struct HistoryManager {
    history: Mutex<VecDeque<String>>, // Past entries
    registered: Mutex<Vec<String>>,   // Favorites (registered folders)
}

impl HistoryManager {
    pub fn new() -> Self {
        Self {
            history: Mutex::new(VecDeque::new()),
            registered: Mutex::new(Vec::new()),
        }
    }

    pub fn add_history(&self, path: String) {
        let mut hist = self.history.lock().unwrap();
        // Remove if exists to move to top
        if let Some(pos) = hist.iter().position(|x| *x == path) {
            hist.remove(pos);
        }
        hist.push_front(path);
        if hist.len() > MAX_HISTORY {
            hist.pop_back();
        }
    }

    pub fn get_history(&self) -> Vec<String> {
        let hist = self.history.lock().unwrap();
        hist.iter().cloned().collect()
    }

    #[allow(dead_code)]
    pub fn add_registered(&self, path: String) {
        let mut reg = self.registered.lock().unwrap();
        if !reg.contains(&path) {
            reg.push(path);
        }
    }

    pub fn get_registered(&self) -> Vec<String> {
        let reg = self.registered.lock().unwrap();
        reg.clone()
    }

    // For dialog navigation
    // We might need an iterator-like state, but usually the UI handles the index.
    // The manager just provides the data.
}
