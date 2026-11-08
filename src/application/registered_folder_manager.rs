use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::application::location_alias::is_valid_alias;
use crate::domain::config::RegisteredFolder;

/// The reason [`RegisteredFolderManager::set_alias`] did not accept it.
#[derive(Debug, PartialEq, Eq)]
pub enum AliasRejection {
    /// A spelling that cannot be used as an alias ([`is_valid_alias`] is false).
    Invalid,
    /// Another row has the same alias, ignoring case.
    Duplicate,
}

/// Trims leading and trailing whitespace, and if empty clears it (`None`).
fn normalized_alias(alias: Option<String>) -> Option<String> {
    alias
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
}

/// Whether `alias` may be given to row `index`. The spelling rules, and duplication with other rows
/// ignoring case.
fn check_alias(
    folders: &[RegisteredFolder],
    index: usize,
    alias: Option<&str>,
) -> Result<(), AliasRejection> {
    let Some(name) = alias else {
        return Ok(());
    };
    if !is_valid_alias(name) {
        return Err(AliasRejection::Invalid);
    }
    let wanted = name.to_lowercase();
    let taken = folders.iter().enumerate().any(|(i, f)| {
        i != index
            && f.alias
                .as_deref()
                .is_some_and(|a| a.to_lowercase() == wanted)
    });
    if taken {
        return Err(AliasRejection::Duplicate);
    }
    Ok(())
}

/// One accepted change of a dialog that edits a copy of the bookmarks (#2947).
///
/// A row is identified by its path (paths are unique in the list), not by its index: the list can
/// change elsewhere while the copy is being edited, so an index taken from the copy may point at a
/// different bookmark by the time the change is applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookmarkEdit {
    /// Appends a bookmark, unless that path is already one.
    Add { path: String, label: Option<String> },
    /// Replaces `path` and `label` of the bookmark at `from`, keeping its position, `cascade` and
    /// `alias`. Skipped when `from` is gone, or when the new path is already another bookmark.
    Update {
        from: String,
        path: String,
        label: Option<String>,
    },
    /// Removes the bookmark at that path, if there is one.
    Remove { path: String },
    /// Swaps the bookmark at that path with the one before it in the current list (#3002).
    /// Skipped when it is gone or already first.
    MoveUp { path: String },
    /// Swaps the bookmark at that path with the one after it in the current list (#3002).
    /// Skipped when it is gone or already last.
    MoveDown { path: String },
    /// Sets the "Expand as cascading menu" flag (#1359) of the bookmark at that path (#3002).
    SetCascade { path: String, cascade: bool },
    /// Sets the alias (#1461) of the bookmark at that path (#3002), by the rules of
    /// [`RegisteredFolderManager::set_alias`]. Skipped when the alias is rejected against the
    /// current list (another row took that name meanwhile).
    SetAlias { path: String, alias: Option<String> },
}

pub struct RegisteredFolderManager {
    folders: Mutex<Vec<RegisteredFolder>>,
    /// The generation of the list (#1431). It advances only on a change that actually changed the
    /// contents. The permanent bar keeps this and rebuilds only when it differs. A drop destination
    /// also carries this value together with the bookmark's index, and rejects the drop if the list
    /// changed during the drag (because the index may point to a different folder).
    ///
    /// It is advanced while still holding the lock on `folders` — [`Self::snapshot`] reads the list
    /// and the generation under the same lock, so the pair "a new list with an old generation" is
    /// never made.
    generation: AtomicU64,
}

impl Default for RegisteredFolderManager {
    fn default() -> Self {
        Self::new()
    }
}

impl RegisteredFolderManager {
    pub fn new() -> Self {
        Self {
            folders: Mutex::new(Vec::new()),
            generation: AtomicU64::new(0),
        }
    }

    /// The generation of the list (#1431). It advances every time the contents change.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Reads the list and the generation under the same lock (#1431).
    pub fn snapshot(&self) -> (u64, Vec<RegisteredFolder>) {
        let folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        (self.generation.load(Ordering::Acquire), folders.clone())
    }

    /// Records that the contents changed. Called from a section that holds the lock on `folders`.
    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Adds a bookmark. If the same path already exists, it is not added.
    pub fn add(&self, path: String) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if !folders.iter().any(|f| f.path == path) {
            folders.push(RegisteredFolder::new(path));
            self.bump();
        }
    }

    /// Adds a bookmark with a display name. If the same path already exists, it is not added.
    pub fn add_with_label(&self, path: String, label: Option<String>) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if !folders.iter().any(|f| f.path == path) {
            let mut folder = RegisteredFolder::new(path);
            folder.label = label;
            folders.push(folder);
            self.bump();
        }
    }

    /// Returns the list of bookmarks.
    pub fn get(&self) -> Vec<RegisteredFolder> {
        self.folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Deletes the bookmark of the given path. If it does not exist, nothing happens.
    pub fn remove(&self, path: &str) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        let before = folders.len();
        folders.retain(|f| f.path != path);
        if folders.len() != before {
            self.bump();
        }
    }

    /// Sets the label of the bookmark of the given path. Passing None clears the label.
    /// If the path is not found, nothing happens.
    pub fn rename(&self, path: &str, label: Option<String>) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(folder) = folders.iter_mut().find(|f| f.path == path)
            && folder.label != label
        {
            folder.label = label;
            self.bump();
        }
    }

    /// Sets the "Expand as cascading menu" flag (#1359) of the bookmark at the given index.
    /// If out of range, does nothing and returns false. true on success.
    pub fn set_cascade(&self, index: usize, cascade: bool) -> bool {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        match folders.get_mut(index) {
            Some(folder) => {
                if folder.cascade != cascade {
                    folder.cascade = cascade;
                    self.bump();
                }
                true
            }
            None => false,
        }
    }

    /// Sets the alias (#1461) at the given index. `None` (or a string that becomes empty after
    /// trimming whitespace) clears it. If out of range, does nothing and returns `Ok(())`.
    ///
    /// A name that duplicates another row ignoring case is rejected (`/name` takes the first match,
    /// so allowing a duplicate would silently make the later row unreachable). The same name as a
    /// built-in folder name is allowed — a user-defined one takes priority over a built-in one, so
    /// that becomes the way to override.
    pub fn set_alias(&self, index: usize, alias: Option<String>) -> Result<(), AliasRejection> {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if index >= folders.len() {
            return Ok(());
        }
        let alias = normalized_alias(alias);
        check_alias(&folders, index, alias.as_deref())?;
        if folders[index].alias != alias {
            folders[index].alias = alias;
            self.bump();
        }
        Ok(())
    }

    /// Only checks whether [`Self::set_alias`] would accept it (does not save). Used for validation
    /// while typing in the settings field — so that a half-typed spelling (the `my` partway through
    /// typing `my docs`) is not saved.
    pub fn check_alias(&self, index: usize, alias: Option<String>) -> Result<(), AliasRejection> {
        let folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if index >= folders.len() {
            return Ok(());
        }
        check_alias(&folders, index, normalized_alias(alias).as_deref())
    }

    /// Loads the state from settings. Replaces the existing contents.
    ///
    /// Aliases (#1461) are re-read by the same rules as [`Self::set_alias`]. Leading and trailing
    /// whitespace in a hand-edited settings file is trimmed, and spellings that cannot be used and
    /// names that duplicate an earlier row are discarded (`None`) — if kept, a name that never
    /// matches and an unreachable row would silently remain, and only `  /` would show in the list.
    pub fn load_state(&self, folders: &[RegisteredFolder]) {
        let mut guard = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        for f in folders {
            let mut folder = f.clone();
            let alias = normalized_alias(folder.alias.take());
            let index = guard.len();
            match check_alias(&guard, index, alias.as_deref()) {
                Ok(()) => folder.alias = alias,
                Err(rejection) => log::warn!(
                    "Ignoring the alias of bookmark {}: {:?} ({:?})",
                    folder.path,
                    alias,
                    rejection
                ),
            }
            guard.push(folder);
        }
        // A re-read always advances the generation without taking a diff (this lets settings import
        // and saving a cloud connection through. It is infrequent, and even with the same contents
        // it only adds one rebuild).
        self.bump();
    }

    /// Applies a dialog's edits to the **current** list, in order, under one lock (#2947).
    ///
    /// Unlike [`Self::load_state`] it does not replace the list, so a change made elsewhere while
    /// the dialog was open (another main window, a SharePoint site registration) survives. An edit
    /// whose premise no longer holds is skipped by the same rules as the dialog's own duplicate
    /// check (see [`BookmarkEdit`]). Returns whether the contents changed; the generation advances
    /// only then.
    ///
    /// A later edit names a row by the path the **dialog** gave it, which is not always where that
    /// row is in the current list: when an Add or Update was skipped, the path the dialog moved on
    /// with is held by another registration (made elsewhere) or by nothing. `rows` follows each
    /// path the dialog has used to the current row it stands for (`None`: no row), so a Delete or
    /// Edit that follows a skipped edit never reaches a registration the dialog did not make.
    /// A path the dialog has not touched stands for the row with that path.
    pub fn apply_edits(&self, edits: &[BookmarkEdit]) -> bool {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        // Compared as a whole afterwards: an Add removed again is no change, while a Remove
        // followed by an Add of the same path is one (the row loses its `cascade` and `alias`).
        let before = folders.clone();
        apply_edits_to(&mut folders, edits);
        let changed = *folders != before;
        if changed {
            self.bump();
        }
        changed
    }

    /// The list [`Self::apply_edits`] would make of the current one, without changing anything
    /// (#3002). The settings dialog writes this into the config before the save, and applies the
    /// same edits only once the save succeeded.
    pub fn preview_edits(&self, edits: &[BookmarkEdit]) -> Vec<RegisteredFolder> {
        let mut folders = self.get();
        apply_edits_to(&mut folders, edits);
        folders
    }
}

/// The body of [`RegisteredFolderManager::apply_edits`], on a plain list (#3002).
fn apply_edits_to(folders: &mut Vec<RegisteredFolder>, edits: &[BookmarkEdit]) {
    {
        let mut rows: HashMap<String, Option<String>> = HashMap::new();
        let resolve = |rows: &HashMap<String, Option<String>>, path: &String| {
            rows.get(path)
                .cloned()
                .unwrap_or_else(|| Some(path.clone()))
        };
        for edit in edits {
            match edit {
                BookmarkEdit::Add { path, label } => {
                    if folders.iter().any(|f| &f.path == path) {
                        // The dialog's row was not created; the existing one is not its.
                        rows.insert(path.clone(), None);
                    } else {
                        let mut folder = RegisteredFolder::new(path.clone());
                        folder.label = label.clone();
                        folders.push(folder);
                        rows.insert(path.clone(), Some(path.clone()));
                    }
                }
                BookmarkEdit::Update { from, path, label } => {
                    let current = resolve(&rows, from);
                    rows.insert(from.clone(), None);
                    let index = current
                        .and_then(|c| folders.iter().position(|f| f.path == c).map(|i| (c, i)));
                    let Some((current, index)) = index else {
                        rows.insert(path.clone(), None);
                        continue;
                    };
                    if *path != current && folders.iter().any(|f| &f.path == path) {
                        // Skipped: the row stays where it is, under the dialog's new name.
                        rows.insert(path.clone(), Some(current));
                        continue;
                    }
                    folders[index].path = path.clone();
                    folders[index].label = label.clone();
                    rows.insert(path.clone(), Some(path.clone()));
                }
                BookmarkEdit::Remove { path } => {
                    if let Some(current) = resolve(&rows, path) {
                        folders.retain(|f| f.path != current);
                    }
                    rows.insert(path.clone(), None);
                }
                BookmarkEdit::MoveUp { path } => {
                    if let Some(i) = current_index(folders, &rows, path)
                        && i > 0
                    {
                        folders.swap(i - 1, i);
                    }
                }
                BookmarkEdit::MoveDown { path } => {
                    if let Some(i) = current_index(folders, &rows, path)
                        && i + 1 < folders.len()
                    {
                        folders.swap(i, i + 1);
                    }
                }
                BookmarkEdit::SetCascade { path, cascade } => {
                    if let Some(i) = current_index(folders, &rows, path) {
                        folders[i].cascade = *cascade;
                    }
                }
                BookmarkEdit::SetAlias { path, alias } => {
                    if let Some(i) = current_index(folders, &rows, path) {
                        let alias = normalized_alias(alias.clone());
                        match check_alias(folders, i, alias.as_deref()) {
                            Ok(()) => folders[i].alias = alias,
                            Err(rejection) => log::warn!(
                                "Skipping the alias {:?} of bookmark {}: {:?}",
                                alias,
                                path,
                                rejection
                            ),
                        }
                    }
                }
            }
        }
    }
}

/// Where the row the dialog calls `path` is in the current list (`rows`: see
/// [`RegisteredFolderManager::apply_edits`]). `None` when the dialog's row is not there.
fn current_index(
    folders: &[RegisteredFolder],
    rows: &HashMap<String, Option<String>>,
    path: &String,
) -> Option<usize> {
    let current = rows
        .get(path)
        .cloned()
        .unwrap_or_else(|| Some(path.clone()))?;
    folders.iter().position(|f| f.path == current)
}

impl RegisteredFolderManager {
    /// Moves the element at the given index one place earlier. Does nothing at position 0.
    pub fn move_up(&self, index: usize) {
        if index == 0 {
            return;
        }
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if index < folders.len() {
            folders.swap(index - 1, index);
            self.bump();
        }
    }

    /// Moves the element at the given index one place later. Does nothing at the end.
    pub fn move_down(&self, index: usize) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if index + 1 < folders.len() {
            folders.swap(index, index + 1);
            self.bump();
        }
    }

    /// Returns the current state as a Vec<RegisteredFolder> (for saving settings).
    pub fn to_vec(&self) -> Vec<RegisteredFolder> {
        self.folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every operation that changes the contents advances the generation (#1431. If an operation
    /// did not advance it, the permanent bar would not follow).
    #[test]
    fn every_mutation_bumps_generation() {
        let m = RegisteredFolderManager::new();
        let mut last = m.generation();
        let mut step = |name: &str, m: &RegisteredFolderManager| {
            let now = m.generation();
            assert!(now > last, "{name} does not advance the generation");
            last = now;
        };
        m.add("C:\\A".into());
        step("add", &m);
        m.add_with_label("C:\\B".into(), Some("b".into()));
        step("add_with_label", &m);
        m.rename("C:\\A", Some("a".into()));
        step("rename", &m);
        m.set_cascade(0, true);
        step("set_cascade", &m);
        m.set_alias(0, Some("x".into())).unwrap();
        step("set_alias", &m);
        m.move_up(1);
        step("move_up", &m);
        m.move_down(0);
        step("move_down", &m);
        m.remove("C:\\A");
        step("remove", &m);
        m.load_state(&[]);
        step("load_state", &m);
        m.apply_edits(&[BookmarkEdit::Add {
            path: "C:\\E".into(),
            label: None,
        }]);
        step("apply_edits", &m);
    }

    fn paths(m: &RegisteredFolderManager) -> Vec<String> {
        m.get().into_iter().map(|f| f.path).collect()
    }

    /// A bookmark added elsewhere while the dialog was open survives its close (#2947). Replacing
    /// the list with the dialog's copy (`load_state`) loses `B`.
    #[test]
    fn apply_edits_keeps_concurrent_add() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        // The dialog opens here, then another window adds B.
        m.add("B".into());
        assert!(m.apply_edits(&[BookmarkEdit::Add {
            path: "C".into(),
            label: Some("c".into()),
        }]));
        assert_eq!(paths(&m), ["A", "B", "C"]);
        assert_eq!(m.get()[2].label.as_deref(), Some("c"));
    }

    /// The settings panel's edits (#3002) find their row by path in the current list: a move,
    /// a cascade and an alias land on the row the dialog meant even though another window added a
    /// row in front of it meanwhile, and that row survives.
    #[test]
    fn apply_edits_moves_and_flags_rows_by_path() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add("B".into());
        // The dialog opens here, then another window registers X.
        m.add("X".into());
        let edits = [
            BookmarkEdit::MoveUp { path: "B".into() },
            BookmarkEdit::SetCascade {
                path: "A".into(),
                cascade: true,
            },
            BookmarkEdit::SetAlias {
                path: "B".into(),
                alias: Some(" b ".into()),
            },
            BookmarkEdit::MoveDown { path: "A".into() },
        ];
        let preview = m.preview_edits(&edits);
        let generation = m.generation();
        assert_eq!(m.generation(), generation, "a preview changes nothing");
        assert!(m.apply_edits(&edits));
        assert_eq!(m.get(), preview, "the preview is what applying makes");
        assert_eq!(paths(&m), ["B", "X", "A"]);
        assert!(m.get()[2].cascade);
        assert_eq!(m.get()[0].alias.as_deref(), Some("b"));
    }

    /// An alias another row took meanwhile is skipped rather than made a duplicate (#3002), and an
    /// edit of a row removed elsewhere does nothing.
    #[test]
    fn apply_edits_skips_a_taken_alias_and_a_gone_row() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add("B".into());
        m.set_alias(1, Some("w".into())).unwrap();
        m.remove("A");
        m.add("C".into());
        let changed = m.apply_edits(&[
            BookmarkEdit::SetAlias {
                path: "C".into(),
                alias: Some("W".into()),
            },
            BookmarkEdit::MoveUp { path: "A".into() },
            BookmarkEdit::SetCascade {
                path: "A".into(),
                cascade: true,
            },
        ]);
        assert!(!changed);
        assert_eq!(paths(&m), ["B", "C"]);
        assert_eq!(m.get()[1].alias, None);
    }

    /// A bookmark removed elsewhere while the dialog was open is not brought back (#2947).
    #[test]
    fn apply_edits_does_not_resurrect_concurrent_remove() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add("B".into());
        m.remove("A");
        m.apply_edits(&[BookmarkEdit::Add {
            path: "C".into(),
            label: None,
        }]);
        assert_eq!(paths(&m), ["B", "C"]);
    }

    /// Update is keyed by the old path and keeps the row's position, `cascade` and `alias`, even
    /// when the row moved because of a change made elsewhere.
    #[test]
    fn apply_edits_update_keeps_position_cascade_alias() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add("B".into());
        m.set_cascade(1, true);
        m.set_alias(1, Some("bee".into())).unwrap();
        // Elsewhere: a row is inserted in front, so B's index in the dialog's copy is stale.
        m.load_state(&[
            RegisteredFolder::new("Z".into()),
            m.get()[0].clone(),
            m.get()[1].clone(),
        ]);
        assert!(m.apply_edits(&[BookmarkEdit::Update {
            from: "B".into(),
            path: "B2".into(),
            label: Some("b2".into()),
        }]));
        let folders = m.get();
        assert_eq!(paths(&m), ["Z", "A", "B2"]);
        assert_eq!(folders[2].label.as_deref(), Some("b2"));
        assert!(folders[2].cascade);
        assert_eq!(folders[2].alias.as_deref(), Some("bee"));
    }

    /// An Update whose source was removed elsewhere is skipped; it does not touch another row.
    #[test]
    fn apply_edits_skips_update_whose_source_vanished() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add("B".into());
        m.remove("B");
        assert!(!m.apply_edits(&[BookmarkEdit::Update {
            from: "B".into(),
            path: "B2".into(),
            label: None,
        }]));
        assert_eq!(paths(&m), ["A"]);
    }

    /// An Add or Update onto a path that became a bookmark elsewhere is skipped, as the dialog's
    /// own duplicate check would have done.
    #[test]
    fn apply_edits_skips_update_and_add_onto_taken_path() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add_with_label("X".into(), Some("other".into()));
        assert!(!m.apply_edits(&[
            BookmarkEdit::Add {
                path: "X".into(),
                label: Some("mine".into()),
            },
            BookmarkEdit::Update {
                from: "A".into(),
                path: "X".into(),
                label: Some("mine".into()),
            },
        ]));
        assert_eq!(paths(&m), ["A", "X"]);
        assert_eq!(m.get()[0].label, None);
        assert_eq!(m.get()[1].label.as_deref(), Some("other"));
    }

    /// The dialog adds X and deletes it again while another window registers X: the Add is skipped
    /// as a duplicate, and the Delete that follows must not remove the other window's X (#2952
    /// review).
    #[test]
    fn apply_edits_remove_after_skipped_add_keeps_other_registration() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add_with_label("X".into(), Some("theirs".into()));
        assert!(!m.apply_edits(&[
            BookmarkEdit::Add {
                path: "X".into(),
                label: None,
            },
            BookmarkEdit::Remove { path: "X".into() },
        ]));
        assert_eq!(paths(&m), ["A", "X"]);
        assert_eq!(m.get()[1].label.as_deref(), Some("theirs"));
    }

    /// Same, with an Edit after the skipped Add: it must not rename the other window's X.
    #[test]
    fn apply_edits_update_after_skipped_add_keeps_other_registration() {
        let m = RegisteredFolderManager::new();
        m.add_with_label("X".into(), Some("theirs".into()));
        assert!(!m.apply_edits(&[
            BookmarkEdit::Add {
                path: "X".into(),
                label: None,
            },
            BookmarkEdit::Update {
                from: "X".into(),
                path: "Y".into(),
                label: Some("mine".into()),
            },
        ]));
        assert_eq!(paths(&m), ["X"]);
        assert_eq!(m.get()[0].label.as_deref(), Some("theirs"));
    }

    /// An Update skipped because its new path X became another registration leaves the dialog's
    /// row at its old path. Edits that follow under X act on that row, never on the other X.
    #[test]
    fn apply_edits_follows_row_of_skipped_update() {
        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add_with_label("X".into(), Some("theirs".into()));
        assert!(m.apply_edits(&[
            BookmarkEdit::Update {
                from: "A".into(),
                path: "X".into(),
                label: None,
            },
            BookmarkEdit::Update {
                from: "X".into(),
                path: "Y".into(),
                label: Some("y".into()),
            },
        ]));
        assert_eq!(paths(&m), ["Y", "X"]);
        assert_eq!(m.get()[1].label.as_deref(), Some("theirs"));

        let m = RegisteredFolderManager::new();
        m.add("A".into());
        m.add_with_label("X".into(), Some("theirs".into()));
        assert!(m.apply_edits(&[
            BookmarkEdit::Update {
                from: "A".into(),
                path: "X".into(),
                label: None,
            },
            BookmarkEdit::Remove { path: "X".into() },
        ]));
        assert_eq!(paths(&m), ["X"]);
        assert_eq!(m.get()[0].label.as_deref(), Some("theirs"));
    }

    /// Edits that cancel out (an Add removed again, an Update to the same values) change nothing:
    /// `false`, and the generation does not advance.
    #[test]
    fn apply_edits_reports_no_change_and_keeps_generation() {
        let m = RegisteredFolderManager::new();
        m.add_with_label("A".into(), Some("a".into()));
        let g = m.generation();
        assert!(!m.apply_edits(&[
            BookmarkEdit::Add {
                path: "C".into(),
                label: None,
            },
            BookmarkEdit::Remove { path: "C".into() },
            BookmarkEdit::Update {
                from: "A".into(),
                path: "A".into(),
                label: Some("a".into()),
            },
        ]));
        assert_eq!(m.generation(), g);
        assert!(!m.apply_edits(&[]));
        assert_eq!(m.generation(), g);
    }

    /// Delete then Add of the same path in the dialog drops the row's `cascade` and `alias`; that
    /// is a change, even though path and label end up the same.
    #[test]
    fn apply_edits_remove_then_add_reports_lost_attributes() {
        let m = RegisteredFolderManager::new();
        m.add_with_label("A".into(), Some("a".into()));
        m.set_cascade(0, true);
        m.set_alias(0, Some("ay".into())).unwrap();
        let g = m.generation();
        assert!(m.apply_edits(&[
            BookmarkEdit::Remove { path: "A".into() },
            BookmarkEdit::Add {
                path: "A".into(),
                label: Some("a".into()),
            },
        ]));
        assert!(m.generation() > g);
        let folder = &m.get()[0];
        assert!(!folder.cascade);
        assert_eq!(folder.alias, None);
    }

    /// A call that changes nothing does not advance the generation (no needless rebuild).
    #[test]
    fn noop_mutation_keeps_generation() {
        let m = RegisteredFolderManager::new();
        m.add("C:\\A".into());
        m.set_alias(0, Some("x".into())).unwrap();
        let g = m.generation();
        m.add("C:\\A".into());
        m.add_with_label("C:\\A".into(), None);
        m.remove("C:\\Z");
        m.rename("C:\\Z", Some("z".into()));
        m.rename("C:\\A", None);
        m.set_cascade(0, false);
        m.set_cascade(5, true);
        m.set_alias(0, Some("x".into())).unwrap();
        let _ = m.set_alias(0, Some("a b".into()));
        m.move_up(0);
        m.move_down(0);
        assert_eq!(m.generation(), g);
        let (sg, list) = m.snapshot();
        assert_eq!((sg, list.len()), (g, 1));
    }

    #[test]
    fn set_alias_validates_and_rejects_duplicates() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\A".to_string());
        manager.add("C:\\B".to_string());
        assert_eq!(manager.set_alias(0, Some("Proj".into())), Ok(()));
        assert_eq!(manager.get()[0].alias.as_deref(), Some("Proj"));
        assert_eq!(
            manager.set_alias(1, Some("a b".into())),
            Err(AliasRejection::Invalid)
        );
        assert_eq!(
            manager.set_alias(1, Some("pROJ".into())),
            Err(AliasRejection::Duplicate)
        );
        assert_eq!(manager.get()[1].alias, None);
        // Re-setting onto itself is not a duplicate. The same name as a built-in name is also
        // allowed.
        assert_eq!(manager.set_alias(0, Some("PROJ".into())), Ok(()));
        assert_eq!(manager.set_alias(1, Some("downloads".into())), Ok(()));
    }

    /// Validation while typing does not save.
    #[test]
    fn check_alias_does_not_store() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\A".to_string());
        assert_eq!(manager.check_alias(0, Some("my".into())), Ok(()));
        assert_eq!(manager.get()[0].alias, None);
        assert_eq!(
            manager.check_alias(0, Some("my d".into())),
            Err(AliasRejection::Invalid)
        );
    }

    /// An alias read from the settings file is also tidied by the same rules (whitespace is
    /// trimmed, and invalid ones and duplicates are discarded).
    #[test]
    fn load_state_sanitizes_aliases() {
        let folder = |path: &str, alias: &str| {
            let mut f = RegisteredFolder::new(path.to_string());
            f.alias = Some(alias.to_string());
            f
        };
        let manager = RegisteredFolderManager::new();
        manager.load_state(&[
            folder("C:\\A", " docs "),
            folder("C:\\B", "DOCS"),
            folder("C:\\C", "$x"),
            folder("C:\\D", ""),
            folder("C:\\E", "ok"),
        ]);
        let aliases: Vec<Option<String>> = manager.get().into_iter().map(|f| f.alias).collect();
        assert_eq!(
            aliases,
            vec![Some("docs".into()), None, None, None, Some("ok".into())]
        );
    }

    #[test]
    fn set_alias_clears_on_none_blank_and_ignores_out_of_range() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\A".to_string());
        manager.set_alias(0, Some("x".into())).unwrap();
        assert_eq!(manager.set_alias(0, None), Ok(()));
        assert_eq!(manager.get()[0].alias, None);
        manager.set_alias(0, Some("x".into())).unwrap();
        assert_eq!(manager.set_alias(0, Some("   ".to_string())), Ok(()));
        assert_eq!(manager.get()[0].alias, None);
        assert_eq!(manager.set_alias(9, Some("y".into())), Ok(()));
    }

    #[test]
    fn set_cascade_flips_only_the_target() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\A".to_string());
        manager.add("C:\\B".to_string());
        manager.add("C:\\C".to_string());

        assert!(manager.set_cascade(1, true));
        let flags: Vec<bool> = manager.get().iter().map(|f| f.cascade).collect();
        assert_eq!(flags, vec![false, true, false]);

        assert!(manager.set_cascade(1, false));
        assert!(manager.get().iter().all(|f| !f.cascade));

        // Out of range returns false, and nothing changes.
        assert!(!manager.set_cascade(3, true));
        assert!(manager.get().iter().all(|f| !f.cascade));
    }

    #[test]
    fn test_add_and_get() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.add("D:\\Data".to_string());

        let folders = manager.get();
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, "C:\\Projects");
        assert_eq!(folders[1].path, "D:\\Data");
    }

    #[test]
    fn test_add_deduplication() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.add("C:\\Projects".to_string());

        let folders = manager.get();
        assert_eq!(folders.len(), 1);
    }

    #[test]
    fn test_empty_initially() {
        let manager = RegisteredFolderManager::new();
        assert!(manager.get().is_empty());
    }

    #[test]
    fn test_remove() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.remove("C:\\a");

        let folders = manager.get();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, "C:\\b");
    }

    #[test]
    fn test_remove_nonexistent_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.remove("C:\\nonexistent");

        assert_eq!(manager.get().len(), 1);
    }

    #[test]
    fn test_rename_sets_label() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.rename("C:\\Projects", Some("仕事".to_string()));

        let folders = manager.get();
        assert_eq!(folders[0].label, Some("仕事".to_string()));
    }

    #[test]
    fn test_rename_clears_label() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.rename("C:\\Projects", Some("仕事".to_string()));
        manager.rename("C:\\Projects", None);

        let folders = manager.get();
        assert_eq!(folders[0].label, None);
    }

    #[test]
    fn test_rename_nonexistent_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.rename("C:\\nonexistent", Some("test".to_string()));
        assert!(manager.get().is_empty());
    }

    #[test]
    fn test_load_state_replaces_existing() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\old".to_string());

        let new_folders = vec![
            RegisteredFolder::new("C:\\new1".to_string()),
            RegisteredFolder::new("C:\\new2".to_string()),
        ];
        manager.load_state(&new_folders);

        let folders = manager.get();
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, "C:\\new1");
        assert_eq!(folders[1].path, "C:\\new2");
    }

    #[test]
    fn test_to_vec_roundtrip() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.rename("C:\\Projects", Some("プロジェクト".to_string()));

        let vec = manager.to_vec();
        assert_eq!(vec.len(), 1);
        assert_eq!(vec[0].path, "C:\\Projects");
        assert_eq!(vec[0].label, Some("プロジェクト".to_string()));
    }

    #[test]
    fn test_order_preserved() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\a");
        assert_eq!(folders[1].path, "C:\\b");
        assert_eq!(folders[2].path, "C:\\c");
    }

    // ─────────────────────────────────────────────────────────────────────
    // move_up / move_down tests
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn test_move_down_swaps_with_next() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        manager.move_down(0);

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\b");
        assert_eq!(folders[1].path, "C:\\a");
        assert_eq!(folders[2].path, "C:\\c");
    }

    #[test]
    fn test_move_up_swaps_with_prev() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        manager.move_up(2);

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\a");
        assert_eq!(folders[1].path, "C:\\c");
        assert_eq!(folders[2].path, "C:\\b");
    }

    #[test]
    fn test_move_up_at_first_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());

        manager.move_up(0);

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\a");
        assert_eq!(folders[1].path, "C:\\b");
    }

    #[test]
    fn test_move_down_at_last_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());

        manager.move_down(1);

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\a");
        assert_eq!(folders[1].path, "C:\\b");
    }

    #[test]
    fn test_move_down_out_of_bounds_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());

        manager.move_down(5);

        assert_eq!(manager.get()[0].path, "C:\\a");
    }

    #[test]
    fn test_move_up_out_of_bounds_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());

        manager.move_up(5);

        assert_eq!(manager.get()[0].path, "C:\\a");
    }

    // ─────────────────────────────────────────────────────────────────────
    // VirtualPath round-trip test
    // Confirm that load_state → to_vec → VirtualPath::from_string restores correctly
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn test_load_state_roundtrip_sharepoint() {
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let manager = RegisteredFolderManager::new();
        manager.load_state(&[RegisteredFolder::new(url.to_string())]);

        let folders = manager.to_vec();
        assert_eq!(folders.len(), 1);
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::SharePoint {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_load_state_roundtrip_onedrive() {
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
        let manager = RegisteredFolderManager::new();
        manager.load_state(&[RegisteredFolder::new(url.to_string())]);

        let folders = manager.to_vec();
        assert_eq!(folders.len(), 1);
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::OneDrive {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_load_state_roundtrip_mixed_paths() {
        // Even when local, SharePoint and OneDrive are mixed, all are restored correctly
        use crate::domain::virtual_path::VirtualPath;
        let local = "C:\\Users\\foo\\Documents";
        let sp = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let od = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents";
        let manager = RegisteredFolderManager::new();
        manager.load_state(&[
            RegisteredFolder::new(local.to_string()),
            RegisteredFolder::new(sp.to_string()),
            RegisteredFolder::new(od.to_string()),
        ]);

        let folders = manager.to_vec();
        assert_eq!(folders.len(), 3);
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::Physical(std::path::PathBuf::from(local))
        );
        assert_eq!(
            VirtualPath::from_string(&folders[1].path),
            VirtualPath::SharePoint {
                url: sp.to_string()
            }
        );
        assert_eq!(
            VirtualPath::from_string(&folders[2].path),
            VirtualPath::OneDrive {
                url: od.to_string()
            }
        );
    }
}
