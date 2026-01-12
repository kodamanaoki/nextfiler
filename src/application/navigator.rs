use crate::domain::{FileItem, FileSystem};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Navigator {
    file_system: Arc<dyn FileSystem>,
    current_path: PathBuf,
    history: Vec<PathBuf>,
    history_index: usize,
}

impl Navigator {
    pub fn new(file_system: Arc<dyn FileSystem>, start_path: PathBuf) -> Self {
        Self {
            file_system,
            current_path: start_path.clone(),
            history: vec![start_path],
            history_index: 0,
        }
    }

    pub fn get_current_path(&self) -> &PathBuf {
        &self.current_path
    }

    pub fn set_path(&mut self, path: PathBuf) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        if !self.file_system.exists(&path) {
            return Err(format!("Path does not exist: {:?}", path).into());
        }

        // Future improvement: handle history properly if this is a new navigation vs back/forward
        // For now, simple append
        if self.history_index < self.history.len() - 1 {
            self.history.truncate(self.history_index + 1);
        }
        self.history.push(path.clone());
        self.history_index = self.history.len() - 1;
        self.current_path = path;

        self.list_current()
    }

    pub fn list_current(&self) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        self.file_system.list_directory(&self.current_path)
    }

    pub fn go_up(&mut self) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        if let Some(parent) = self.file_system.parent(&self.current_path) {
            self.set_path(parent)
        } else {
            // Already at root or error
            Ok(self.list_current()?)
        }
    }

    pub fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        self.file_system.list_drives()
    }
    
    // Future: go_back, go_forward
}
