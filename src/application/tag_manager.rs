//! In-memory holding and querying of file tags (#641 / #1317).
//!
//! The implementation of [`TagStore`]. It holds the tag definitions (display order = creation
//! order) and the assignment table of "item (canonical URL) → set of tag IDs". Persistence is
//! handled by the infrastructure side (`tags.toml` =
//! [`TagRepository`](crate::infrastructure::tag_repository::TagRepository)), and this side hands
//! over and receives via [`load_state`](TagManager::load_state) /
//! [`snapshot`](TagManager::snapshot) (the same division of labor as
//! [`PinnedFolderManager`](super::pinned_folder_manager)).
//!
//! # Numbering of IDs
//!
//! The ID of a new tag is `t{counter}`. A deleted number is **not reused**. If it were reused, an
//! old ID left in the assignment table would revive as an assignment of the new tag (this does not
//! normally happen because assignments are also removed on deletion, but it is hit when `tags.toml`
//! is edited by hand or when the reflection of a deletion is interrupted partway).
//!
//! For that reason the counter ([`TagSnapshot::next_id`]) is **held as state and persisted**. If it
//! were worked out each time as "the maximum of the existing tags + 1", the moment the tag with the
//! largest ID is deleted that number would become free and be reused by the next creation. At load
//! time the larger of the saved value and "the existing maximum + 1" is taken, so that there is no
//! collision even with an old file that has no counter or when a large ID was added by hand
//! editing.
//!
//! # The key is the canonical URL
//!
//! The key of the assignment table is the string of `VirtualPath::to_canonical_url()`. A
//! hand-edited `tags.toml` may also contain a raw path (`C:\Users\foo\a.txt`), so
//! [`load_state`](TagManager::load_state) aligns it by going through `from_string` →
//! `to_canonical_url` (the same pattern as `load_state` of Pinned). If not aligned, the same file
//! ends up in the state of "attached but cannot be looked up".

use crate::application::tag_rule::{TagRule, TagRuleSet};
use crate::domain::file_system::FileItem;
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::tag::{Tag, TagColor, TagId, TagStore};
use crate::domain::virtual_path::VirtualPath;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The whole of what is held. Reading and writing go through the `Mutex` of [`TagManager`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagSnapshot {
    /// The tag definitions (display order = creation order).
    pub tags: Vec<Tag>,
    /// The item's canonical URL → assigned tag IDs (in assignment order). A key that became empty
    /// is not kept.
    pub assignments: HashMap<String, Vec<TagId>>,
    /// The number of the ID to assign next. Held as state so that deleted numbers are not reused
    /// (see "Numbering of IDs" in the module documentation). `0` is "unset", and at load time it is
    /// raised to the existing maximum + 1.
    pub next_id: u32,
    /// Automatic assignment rules (#1455). Evaluated in the order they were defined.
    ///
    /// The tags a rule hands out are [derived values](crate::application::tag_rule) and
    /// never appear in [`assignments`](Self::assignments).
    pub rules: Vec<TagRule>,
}

/// Extracts the number from an ID of the form `t12`. An ID not of this form (an arbitrary string
/// given by hand editing) is `None` and is not counted as a basis for numbering.
fn id_number(tag: &Tag) -> Option<u32> {
    tag.id.as_str().strip_prefix('t')?.parse::<u32>().ok()
}

/// Holds the tag definitions and the assignment table. The UI thread shares one through an `Arc`.
#[derive(Default)]
pub struct TagManager {
    state: Mutex<TagSnapshot>,
    /// The preprocessed rules (#1455). A dependent value derived from `rules` of
    /// [`state`](Self::state), and when those change it must always be rebuilt with
    /// [`rebuild_rules`](Self::rebuild_rules).
    ///
    /// Held separately so that the compilation of regular expressions is not repeated at every row
    /// draw. A reader can duplicate the `Arc`, release the lock and then evaluate, so attaching and
    /// detaching are not made to wait during decoration.
    compiled: Mutex<Arc<TagRuleSet>>,
    /// A per-session counter used for the automatically numbered names of temporary tags (#1769).
    /// Starts at 1 and is not persisted (it does not pass through `TagSnapshot`/`load_state`).
    /// After a restart it counts again from 1.
    temporary_name_counter: Mutex<u32>,
}

impl std::fmt::Debug for TagManager {
    /// [`compiled`](TagManager::compiled) is a dependent value derived from
    /// [`state`](TagManager::state), so it is not shown (`TagRuleSet` holds regular expressions,
    /// and printing them would not make anything readable).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TagManager")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl TagManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TagSnapshot> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Rebuilds the preprocessed rules. Every route that changed the rules must pass through here.
    ///
    /// **Call this after releasing the lock on `state`.** It re-fetches `state` inside, so calling
    /// it while still holding the lock would block on itself.
    fn rebuild_rules(&self) {
        let compiled = Arc::new(TagRuleSet::compile(&self.lock().rules));
        *self.compiled.lock().unwrap_or_else(|e| e.into_inner()) = compiled;
    }

    /// Takes out the preprocessed rules.
    fn rule_set(&self) -> Arc<TagRuleSet> {
        self.compiled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replaces with the persisted contents. Normalization of keys and removal of tag IDs not in
    /// the definitions are done at the same time.
    ///
    /// The reason for not leaving IDs that are not in the definitions is to prevent the assignment
    /// table from growing without limit when `tags.toml` is edited by hand and only the definition
    /// is deleted. If dropped at load time, they disappear at the next save.
    pub fn load_state(&self, snapshot: TagSnapshot) {
        {
            let mut guard = self.lock();
            Self::replace(&mut guard, snapshot);
        }
        self.rebuild_rules();
    }

    /// The body of [`load_state`](Self::load_state). If it were called from the side that does not
    /// hold the lock, rebuilding the preprocessing could be forgotten, so it is kept private.
    fn replace(guard: &mut TagSnapshot, snapshot: TagSnapshot) {
        guard.tags = Vec::new();
        for tag in snapshot.tags {
            // If there are two definitions with the same ID, which one takes effect depends on how
            // it is looked up. Fold them with first-wins.
            if !guard.tags.iter().any(|t| t.id == tag.id) {
                guard.tags.push(tag);
            }
        }
        let known: Vec<TagId> = guard.tags.iter().map(|t| t.id.clone()).collect();

        guard.assignments = HashMap::new();
        for (key, ids) in snapshot.assignments {
            let canonical = VirtualPath::from_string(&key).to_canonical_url();
            let entry = guard.assignments.entry(canonical).or_default();
            for id in ids {
                if known.contains(&id) && !entry.contains(&id) {
                    entry.push(id);
                }
            }
        }
        // A key that became empty through normalization (= it had only IDs not in the definitions)
        // is not kept.
        guard.assignments.retain(|_, ids| !ids.is_empty());

        // Take the larger of the saved counter and "the existing maximum + 1". An old file with no
        // counter has 0 for the former so the latter takes effect, and there is no collision even
        // when a large ID was added by hand editing.
        let highest = guard.tags.iter().filter_map(id_number).max().unwrap_or(0);
        guard.next_id = snapshot.next_id.max(highest + 1);

        // A rule that points to a tag not in the definitions is dropped (the same treatment as the
        // assignment table). If kept, the rules of deleted tags would keep piling up in
        // `tags.toml`, and since the same number is not reused they would never take effect.
        guard.rules = snapshot
            .rules
            .into_iter()
            .filter(|r| known.contains(&r.tag))
            .collect();
    }

    /// The current value of the automatic assignment rules (#1455).
    pub fn rules(&self) -> Vec<TagRule> {
        self.lock().rules.clone()
    }

    /// Replaces the automatic assignment rules. A rule that points to a tag not in the definitions
    /// is dropped.
    ///
    /// It receives the whole rather than a diff because the editing UI opens holding the whole list
    /// and confirms it on close (the same as the tag management dialog). The order itself is the
    /// evaluation order, so a form that can be passed with the order preserved is needed.
    pub fn set_rules(&self, rules: Vec<TagRule>) {
        {
            let mut guard = self.lock();
            let known: Vec<TagId> = guard.tags.iter().map(|t| t.id.clone()).collect();
            guard.rules = rules
                .into_iter()
                .filter(|r| known.contains(&r.tag))
                .collect();
        }
        self.rebuild_rules();
    }

    /// Returns the tag IDs that **only automatic assignment rules** hand out to this item (#1455).
    /// Manual assignments are not included.
    ///
    /// The effective assignments that [`TagStore::tags_for_item`] returns and the manual
    /// assignments that [`assigned_ids`](Self::assigned_ids) returns alone cannot tell apart a
    /// target that is "attached manually and also handed out by a rule" (both ports are true). That
    /// distinction is needed for whether a menu entry is enabled (`TagController::menu_state`), and
    /// it is fetched in order to disable **a target whose display would not change even if the
    /// manual assignment were removed**.
    ///
    /// IDs are returned as they are without arranging in display order because the question is only
    /// whether it is attached.
    ///
    /// What it receives is not the identity key but the **ancestor witness** (`scope_witness`) that
    /// decides the location limit. The reason is in the doc of
    /// [`TagRuleSet::tags_for`](crate::application::tag_rule::TagRuleSet::tags_for).
    pub fn rule_ids_for_item(
        &self,
        scope: Option<&str>,
        item: &FileItem,
        metadata: &dyn Fn() -> Option<MetadataSortValues>,
    ) -> Vec<TagId> {
        self.rule_set().tags_for(scope, item, metadata)
    }

    /// Whether it holds automatic assignment rules that read metadata conditions (#2578). If true,
    /// the list has a demand for a full scan ([`TagRuleSet::reads_metadata`]).
    pub fn has_metadata_rules(&self) -> bool {
        self.rule_set().reads_metadata()
    }

    /// Whether, among the rules that read metadata, there is one that can apply to `item` (`scope`
    /// is `scope_witness`). A question for narrowing the scan to only files whose tags could change
    /// by value ([`TagRuleSet::metadata_rules_apply_to`]).
    pub fn metadata_rules_apply_to(&self, scope: Option<&str>, item: &FileItem) -> bool {
        self.rule_set().metadata_rules_apply_to(scope, item)
    }

    /// Whether it holds automatic assignment rules that should be evaluated.
    ///
    /// Disabled rules and rules without a condition are not counted ([`TagRuleSet::compile`] drops
    /// them), so if true it means "there are rules that can actually affect a row".
    pub fn has_rules(&self) -> bool {
        !self.rule_set().is_empty()
    }

    /// Duplicates and returns the current value for persistence.
    ///
    /// **Temporary tags (#1769) are not carried over.** The definition itself is dropped, the tag's
    /// ID is also removed from the assignment table (an item whose key became empty as a result is
    /// dropped together with the key), and rules pointing to that tag are also removed. This is so
    /// that a working set to be thrown away within the life of the process does not remain in
    /// `tags.toml`, and this is the only gate that realizes the "not saved" of temporary tags —
    /// saving goes through only the one call here (`repo.save(&store.snapshot())` in
    /// `tag_controller.rs`), so once they are removed here the caller need not be conscious of
    /// whether a tag is temporary.
    ///
    /// `next_id` is left as it is, including the part for temporary tags. If it were removed, a
    /// normal tag after the next launch would reuse a number a temporary tag used, and an old
    /// reference left in a tab or history such as `tag://t7` would point to a different (unrelated)
    /// tag, which is an accident.
    pub fn snapshot(&self) -> TagSnapshot {
        let guard = self.lock();
        let temporary_ids: Vec<TagId> = guard
            .tags
            .iter()
            .filter(|t| t.temporary)
            .map(|t| t.id.clone())
            .collect();
        if temporary_ids.is_empty() {
            return guard.clone();
        }
        let mut snapshot = guard.clone();
        snapshot.tags.retain(|t| !t.temporary);
        for ids in snapshot.assignments.values_mut() {
            ids.retain(|id| !temporary_ids.contains(id));
        }
        snapshot.assignments.retain(|_, ids| !ids.is_empty());
        snapshot.rules.retain(|r| !temporary_ids.contains(&r.tag));
        snapshot
    }

    /// Creates a new tag and returns its definition. Leading and trailing whitespace of the name is
    /// trimmed.
    ///
    /// A tag of the same name is not prohibited. The name is an attribute only for display, and if
    /// the ID differs it behaves consistently as a separate tag — rejecting the same name would be
    /// worse, since the intermediate state of a rename (a swap) would not go through.
    pub fn create(&self, name: &str, color: TagColor) -> Tag {
        self.create_with(name, color, false)
    }

    /// The body of [`create`](Self::create). A version that can specify `temporary` explicitly
    /// (#1769).
    pub fn create_with(&self, name: &str, color: TagColor, temporary: bool) -> Tag {
        let mut guard = self.lock();
        // Raise it so that it starts from 1 even in the empty state (not having gone through
        // `load_state`).
        let highest = guard.tags.iter().filter_map(id_number).max().unwrap_or(0);
        let next = guard.next_id.max(highest + 1);
        guard.next_id = next + 1;
        let tag = Tag {
            id: TagId::new(format!("t{next}")),
            name: name.trim().to_string(),
            color,
            temporary,
        };
        guard.tags.push(tag.clone());
        tag
    }

    /// Creates a temporary tag (#1769), assigns it to all of `keys`, and returns it. If `keys` is
    /// empty nothing is created and `None` (the numbering counter is not advanced either — a number
    /// is not consumed for a working set that is not used).
    ///
    /// The automatic numbered name is `tag-temporary-default-name` (a per-session counter, starting
    /// at 1 and not persisted). The color is always Gray.
    pub fn create_temporary(&self, keys: &[String]) -> Option<Tag> {
        if keys.is_empty() {
            return None;
        }
        let n = {
            let mut counter = self
                .temporary_name_counter
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *counter += 1;
            *counter
        };
        let name = crate::fl!("tag-temporary-default-name", n = n);
        let tag = self.create_with(&name, TagColor::Gray, true);
        for key in keys {
            self.assign(key, &tag.id);
        }
        Some(tag)
    }

    /// Switches a tag between temporary and normal. `false` if the ID does not exist.
    ///
    /// Passing the same value as the current one is also `true` (it returns "whether it could be
    /// applied", not "whether it switched"). Passing `false` (= promoting a temporary tag to
    /// normal) makes the definition, the assignments and the automatic assignment rules go into
    /// `tags.toml` from the next save.
    pub fn set_temporary(&self, id: &TagId, temporary: bool) -> bool {
        let mut guard = self.lock();
        let Some(tag) = guard.tags.iter_mut().find(|t| &t.id == id) else {
            return false;
        };
        tag.temporary = temporary;
        true
    }

    /// Replaces the display name and color. `false` if the ID does not exist.
    ///
    /// The ID is not changed, so the assignment table is not touched at all (assignments do not get
    /// lost on a rename).
    pub fn update(&self, id: &TagId, name: &str, color: TagColor) -> bool {
        let mut guard = self.lock();
        let Some(tag) = guard.tags.iter_mut().find(|t| &t.id == id) else {
            return false;
        };
        tag.name = name.trim().to_string();
        tag.color = color;
        true
    }

    /// Deletes a tag. **Both the assignments of that tag and the automatic assignment rules are all
    /// dropped**. `false` if the ID does not exist.
    ///
    /// If assignments were left, IDs with no referent would keep piling up in `tags.toml`. The
    /// display side skips IDs that have no definition, so they look gone on the screen and there is
    /// no chance to notice the leftovers. Not leaving rules is for the same reason — numbers are
    /// not reused, so even if left they would never take effect again.
    pub fn delete(&self, id: &TagId) -> bool {
        {
            let mut guard = self.lock();
            let before = guard.tags.len();
            guard.tags.retain(|t| &t.id != id);
            if guard.tags.len() == before {
                return false;
            }
            for ids in guard.assignments.values_mut() {
                ids.retain(|i| i != id);
            }
            guard.assignments.retain(|_, ids| !ids.is_empty());
            guard.rules.retain(|r| &r.tag != id);
        }
        self.rebuild_rules();
        true
    }

    /// Whether there is not a single assignment or automatic assignment rule.
    ///
    /// The row decoration (`TagDecorator`) runs per visible row and per repaint. While neither
    /// exists, it is an entrance that drops here before building the canonical URL, so as to put no
    /// cost at all on a user who is not using tags. **Rules are counted as well because with 0
    /// assignments a tag can still appear from a rule alone** (#1455).
    pub fn is_empty(&self) -> bool {
        let no_assignments = self.lock().assignments.is_empty();
        no_assignments && !self.has_rules()
    }

    /// Returns the canonical URLs of the items that have assignments (in no fixed order).
    ///
    /// The supplier of the cross-cutting aggregate view (#1318). In P1 it is used only for checking
    /// the cleanup after deletion.
    pub fn items_with(&self, id: &TagId) -> Vec<String> {
        let guard = self.lock();
        guard
            .assignments
            .iter()
            .filter(|(_, ids)| ids.contains(id))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// All the keys the assignment table has (in no fixed order).
    ///
    /// Used as the scan source by the cleanup of leftovers (#1319). Searching for keys whose entity
    /// has disappeared starts from here.
    pub fn assigned_keys(&self) -> Vec<String> {
        self.lock().assignments.keys().cloned().collect()
    }

    /// Returns the tag IDs attached to `key` in **assignment order**. Empty if none are attached.
    ///
    /// This is different from [`TagStore::tags_for`]. That one returns [`Tag`]s in definition order
    /// for display, and drops IDs that disappeared from the definitions. What following (#1319)
    /// needs is a record of "what this operation moved", and if those were dropped, the targets to
    /// be restored by Undo would be missing.
    pub fn assigned_ids(&self, key: &str) -> Vec<TagId> {
        self.lock()
            .assignments
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    /// Assigns `ids` together. IDs that are already attached and IDs with no definition are
    /// skipped, and if even one gets attached it is `true`. The order of the already assigned is
    /// kept, and new IDs are added to the end.
    ///
    /// Following (#1319) does **not remove** the existing assignments of the destination. When tags
    /// were already attached to the destination by an overwriting copy, replacing them with the
    /// source's tags would silently erase the tags the user attached to the destination.
    pub fn assign_all(&self, key: &str, ids: &[TagId]) -> bool {
        let mut guard = self.lock();
        let known: Vec<TagId> = guard.tags.iter().map(|t| t.id.clone()).collect();
        // If there is not a single ID that can be attached, leave without creating an empty key
        // (`entry` would insert it).
        if !ids.iter().any(|id| known.contains(id)) {
            return false;
        }
        let entry = guard.assignments.entry(key.to_string()).or_default();
        let mut changed = false;
        for id in ids {
            if known.contains(id) && !entry.contains(id) {
                entry.push(id.clone());
                changed = true;
            }
        }
        changed
    }

    /// Unassigns `ids` together. A key that became empty is not kept. `true` if even one came off.
    pub fn unassign_all(&self, key: &str, ids: &[TagId]) -> bool {
        let mut guard = self.lock();
        let Some(entry) = guard.assignments.get_mut(key) else {
            return false;
        };
        let before = entry.len();
        entry.retain(|i| !ids.contains(i));
        let changed = entry.len() != before;
        // Do not leave an empty key (this prevents empty entries from increasing at every save).
        if entry.is_empty() {
            guard.assignments.remove(key);
        }
        changed
    }
}

impl TagStore for TagManager {
    fn tags(&self) -> Vec<Tag> {
        self.lock().tags.clone()
    }

    fn tags_for(&self, key: &str) -> Vec<Tag> {
        let guard = self.lock();
        let Some(ids) = guard.assignments.get(key) else {
            return Vec::new();
        };
        // The order is the **definition order**. If it were the order of assignment, the order of
        // badges would change from item to item even for the same set of tags, and it could not be
        // read as the same state when looking over the list.
        guard
            .tags
            .iter()
            .filter(|t| ids.contains(&t.id))
            .cloned()
            .collect()
    }

    /// Returns the manual assignments and the automatic assignment rules (#1455) combined.
    ///
    /// The evaluation of rules is done **after releasing the lock**. The row decoration runs per
    /// visible row and per repaint, so if the lock were held here, attaching, detaching and saving
    /// would be made to wait during scrolling.
    fn tags_for_item(
        &self,
        key: &str,
        scope: Option<&str>,
        item: &FileItem,
        metadata: &dyn Fn() -> Option<MetadataSortValues>,
    ) -> Vec<Tag> {
        let rules = self.rule_set();
        if rules.is_empty() {
            return self.tags_for(key); // If there are no rules, only the assignment table (the same route as the default implementation).
        }
        let from_rules = rules.tags_for(scope, item, metadata);
        let guard = self.lock();
        let assigned = guard.assignments.get(key);
        // The order is the **definition order**. If manual and rules had separate orders, then even
        // for the same set of tags the order of the badges and the "Tags" column would change
        // depending on "which one attached it", and it could not be read as a list.
        guard
            .tags
            .iter()
            .filter(|t| {
                assigned.is_some_and(|ids| ids.contains(&t.id)) || from_rules.contains(&t.id)
            })
            .cloned()
            .collect()
    }

    fn assign(&self, key: &str, tag: &TagId) -> bool {
        let mut guard = self.lock();
        if !guard.tags.iter().any(|t| &t.id == tag) {
            return false; // A tag with no definition is not attached.
        }
        let entry = guard.assignments.entry(key.to_string()).or_default();
        if entry.contains(tag) {
            return false;
        }
        entry.push(tag.clone());
        true
    }

    fn unassign(&self, key: &str, tag: &TagId) -> bool {
        let mut guard = self.lock();
        let Some(entry) = guard.assignments.get_mut(key) else {
            return false;
        };
        let before = entry.len();
        entry.retain(|i| i != tag);
        if entry.len() == before {
            return false;
        }
        // Do not leave an empty key (this prevents empty entries from increasing at every save).
        if entry.is_empty() {
            guard.assignments.remove(key);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "file:///C:/work/a.txt";

    fn manager_with_two_tags() -> (TagManager, TagId, TagId) {
        let mgr = TagManager::new();
        let red = mgr.create("作業中", TagColor::Red).id;
        let blue = mgr.create("あとで読む", TagColor::Blue).id;
        (mgr, red, blue)
    }

    /// The row of `a.txt` that `KEY` points to.
    fn item() -> crate::domain::file_system::FileItem {
        crate::domain::file_system::FileItem::new(
            "a.txt".to_string(),
            std::path::PathBuf::from(r"C:\work\a.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )
    }

    fn rule(tag: &TagId, condition: &str) -> TagRule {
        TagRule::new(tag.clone(), condition, "", true)
    }

    fn names(tags: &[Tag]) -> Vec<&str> {
        tags.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn created_ids_are_unique_and_survive_rename() {
        let (mgr, red, blue) = manager_with_two_tags();
        assert_ne!(red, blue);

        mgr.assign(KEY, &red);
        assert!(mgr.update(&red, "完了", TagColor::Green));

        // Assignments remain even after a rename (what the assignment table holds is the ID, not
        // the name).
        let tags = mgr.tags_for(KEY);
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "完了");
        assert_eq!(tags[0].color, TagColor::Green);
    }

    /// If a deleted number were reused, an old ID left in `tags.toml` would revive as a new tag.
    #[test]
    fn deleted_ids_are_not_reused() {
        let mgr = TagManager::new();
        let first = mgr.create("a", TagColor::Red).id;
        let second = mgr.create("b", TagColor::Blue).id;
        assert!(mgr.delete(&second));
        let third = mgr.create("c", TagColor::Green).id;
        assert_ne!(third, second);
        assert_ne!(third, first);
    }

    /// The number does not go back even across a restart. With an implementation that does not save
    /// the counter and works it out each time as "the existing maximum + 1", the moment the tag
    /// with the largest ID is deleted, saved and loaded, the number becomes free and is reused.
    #[test]
    fn the_counter_survives_a_save_and_load_cycle() {
        let mgr = TagManager::new();
        mgr.create("a", TagColor::Red);
        let second = mgr.create("b", TagColor::Blue).id;
        mgr.delete(&second);

        let reloaded = TagManager::new();
        reloaded.load_state(mgr.snapshot());
        assert_ne!(reloaded.create("c", TagColor::Green).id, second);
    }

    #[test]
    fn assign_and_unassign_are_idempotent() {
        let (mgr, red, _) = manager_with_two_tags();
        assert!(mgr.assign(KEY, &red));
        assert!(!mgr.assign(KEY, &red), "a second assignment is no change");
        assert!(mgr.unassign(KEY, &red));
        assert!(!mgr.unassign(KEY, &red), "unattached unassign: no change");
    }

    /// If an empty assignment key were left, `tags.toml` would grow every time something is
    /// attached and removed.
    #[test]
    fn unassigning_the_last_tag_drops_the_key() {
        let (mgr, red, _) = manager_with_two_tags();
        mgr.assign(KEY, &red);
        mgr.unassign(KEY, &red);
        assert!(mgr.snapshot().assignments.is_empty());
    }

    #[test]
    fn undefined_tags_are_never_assigned() {
        let (mgr, _, _) = manager_with_two_tags();
        assert!(!mgr.assign(KEY, &TagId::new("t99")));
        assert!(mgr.tags_for(KEY).is_empty());
    }

    /// When a tag is deleted, its assignments do not remain either. If left, IDs with no referent
    /// would keep piling up, and since the display side skips them it goes unnoticed.
    #[test]
    fn deleting_a_tag_removes_its_assignments() {
        let (mgr, red, blue) = manager_with_two_tags();
        mgr.assign(KEY, &red);
        mgr.assign(KEY, &blue);
        assert!(mgr.delete(&red));

        assert_eq!(mgr.items_with(&red), Vec::<String>::new());
        let remaining = mgr.tags_for(KEY);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, blue);
    }

    /// The order of badges is the **definition order**. If it were the assignment order, the order
    /// would change from item to item even for the same set of tags.
    #[test]
    fn tags_for_returns_definition_order_not_assignment_order() {
        let (mgr, red, blue) = manager_with_two_tags();
        // Attach first the blue that was defined later.
        mgr.assign(KEY, &blue);
        mgr.assign(KEY, &red);

        let ids: Vec<_> = mgr.tags_for(KEY).into_iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![red, blue]);
    }

    /// The record for following (#1319) is taken in **assignment order**. Unlike
    /// [`TagStore::tags_for`], which is in definition order, it does not drop IDs that disappeared
    /// from the definitions either — if dropped, the targets to be restored by Undo would be
    /// missing.
    #[test]
    fn assigned_ids_keeps_the_assignment_order() {
        let (mgr, red, blue) = manager_with_two_tags();
        // Attach first the blue that was defined later.
        mgr.assign(KEY, &blue);
        mgr.assign(KEY, &red);
        assert_eq!(mgr.assigned_ids(KEY), vec![blue.clone(), red.clone()]);
        // The display side is in definition order (the fact that the orders differ is pinned here).
        let shown: Vec<_> = mgr.tags_for(KEY).into_iter().map(|t| t.id).collect();
        assert_eq!(shown, vec![red, blue]);
    }

    /// Following does **not remove** the existing assignments of the destination. If it took the
    /// replacing form, tags that had been attached to the destination by an overwriting copy would
    /// silently vanish.
    #[test]
    fn assign_all_merges_into_the_destinations_existing_tags() {
        let (mgr, red, blue) = manager_with_two_tags();
        mgr.assign(KEY, &blue);
        assert!(mgr.assign_all(KEY, std::slice::from_ref(&red)));
        assert_eq!(mgr.assigned_ids(KEY), vec![blue, red.clone()]);
        // If there are only IDs that are already attached, no change.
        assert!(!mgr.assign_all(KEY, &[red]));
    }

    /// When only IDs with no definition are passed, it does not create an empty key. If it did,
    /// an empty entry would remain in `tags.toml` without going through `unassign_all`.
    #[test]
    fn assign_all_of_undefined_tags_leaves_no_key_behind() {
        let (mgr, _, _) = manager_with_two_tags();
        assert!(!mgr.assign_all(KEY, &[TagId::new("t99")]));
        assert!(mgr.snapshot().assignments.is_empty());
    }

    #[test]
    fn unassign_all_drops_the_key_when_it_empties() {
        let (mgr, red, blue) = manager_with_two_tags();
        mgr.assign(KEY, &red);
        mgr.assign(KEY, &blue);
        assert!(mgr.unassign_all(KEY, std::slice::from_ref(&red)));
        assert_eq!(mgr.assigned_ids(KEY), vec![blue.clone()]);
        assert!(mgr.unassign_all(KEY, &[blue]));
        assert!(mgr.snapshot().assignments.is_empty());
        // Unassigning an ID that is not attached is no change.
        assert!(!mgr.unassign_all(KEY, &[red]));
    }

    /// A raw path in a hand-edited `tags.toml` is also aligned to the canonical URL at load time.
    /// If not aligned, it ends up in the state of "attached but cannot be looked up".
    #[test]
    fn load_state_canonicalizes_raw_paths() {
        let mgr = TagManager::new();
        let tag = Tag {
            id: TagId::new("t1"),
            name: "作業中".to_string(),
            color: TagColor::Red,
            temporary: false,
        };
        let mut assignments = HashMap::new();
        assignments.insert(r"C:\work\a.txt".to_string(), vec![TagId::new("t1")]);
        mgr.load_state(TagSnapshot {
            tags: vec![tag],
            assignments,
            ..Default::default()
        });

        let canonical = VirtualPath::from_string(r"C:\work\a.txt").to_canonical_url();
        assert_eq!(mgr.tags_for(&canonical).len(), 1);
        // The side that is written back to save is also already normalized.
        assert!(mgr.snapshot().assignments.contains_key(&canonical));
    }

    /// IDs with no definition are dropped at load time. If kept, the assignment table would keep
    /// growing when only the definition is deleted by hand.
    #[test]
    fn load_state_drops_assignments_of_unknown_tags() {
        let mgr = TagManager::new();
        let mut assignments = HashMap::new();
        assignments.insert(KEY.to_string(), vec![TagId::new("t1"), TagId::new("t9")]);
        mgr.load_state(TagSnapshot {
            tags: vec![Tag {
                id: TagId::new("t1"),
                name: "a".to_string(),
                color: TagColor::Red,
                temporary: false,
            }],
            assignments,
            ..Default::default()
        });

        let ids: Vec<_> = mgr.tags_for(KEY).into_iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![TagId::new("t1")]);
    }

    /// A key that had **only** IDs with no definition is not left empty.
    #[test]
    fn load_state_drops_keys_left_empty() {
        let mgr = TagManager::new();
        let mut assignments = HashMap::new();
        assignments.insert(KEY.to_string(), vec![TagId::new("t9")]);
        mgr.load_state(TagSnapshot {
            tags: Vec::new(),
            assignments,
            ..Default::default()
        });
        assert!(mgr.snapshot().assignments.is_empty());
    }

    /// A `tags.toml` with two definitions of the same ID is folded with first-wins. If not folded,
    /// which one takes effect depends on how it is looked up (the order of `tags()` / the filter of
    /// `tags_for`), and they disagree.
    #[test]
    fn load_state_folds_duplicate_definitions() {
        let mgr = TagManager::new();
        mgr.load_state(TagSnapshot {
            tags: vec![
                Tag {
                    id: TagId::new("t1"),
                    name: "先".to_string(),
                    color: TagColor::Red,
                    temporary: false,
                },
                Tag {
                    id: TagId::new("t1"),
                    name: "後".to_string(),
                    color: TagColor::Blue,
                    temporary: false,
                },
            ],
            assignments: HashMap::new(),
            ..Default::default()
        });
        let tags = mgr.tags();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "先");
    }

    /// The ID of a tag created after loading does not collide with a loaded ID.
    #[test]
    fn create_after_load_continues_the_numbering() {
        let mgr = TagManager::new();
        mgr.load_state(TagSnapshot {
            tags: vec![Tag {
                id: TagId::new("t7"),
                name: "a".to_string(),
                color: TagColor::Red,
                temporary: false,
            }],
            assignments: HashMap::new(),
            ..Default::default()
        });
        assert_eq!(mgr.create("b", TagColor::Blue).id, TagId::new("t8"));
    }

    // ---- Automatic assignment rules (#1455) ----

    /// A tag derived from a rule appears in the effective list but **does not enter the assignment
    /// table**. If it were put in, old assignments would remain even after the rule is fixed, and
    /// move following and cleanup would get dragged in.
    #[test]
    fn a_rule_grants_a_tag_without_touching_the_assignment_table() {
        let (mgr, red, _blue) = manager_with_two_tags();
        mgr.set_rules(vec![rule(&red, "*.txt")]);

        assert_eq!(
            names(&mgr.tags_for_item(KEY, Some(KEY), &item(), &|| None)),
            vec!["作業中"]
        );
        assert!(mgr.tags_for(KEY).is_empty(), "assignment table stays empty");
        assert!(mgr.assigned_keys().is_empty());
        assert!(mgr.items_with(&red).is_empty(), "not in the aggregate view");
    }

    /// Manual assignments and rules merge, and the order is the **definition order**. If the order
    /// changed with the origin of the assignment, then even for the same set of tags the badge
    /// order would look different from row to row.
    #[test]
    fn manual_and_rule_tags_merge_in_definition_order() {
        let (mgr, red, blue) = manager_with_two_tags();
        mgr.assign(KEY, &blue); // First manually attach the tag that is second in definition order
        mgr.set_rules(vec![rule(&red, "*.txt")]);

        assert_eq!(
            names(&mgr.tags_for_item(KEY, Some(KEY), &item(), &|| None)),
            vec!["作業中", "あとで読む"]
        );
    }

    /// When the same tag is attached both manually and by a rule, it is folded into one. If not
    /// folded, the badge would be drawn twice.
    #[test]
    fn a_tag_granted_both_ways_appears_once() {
        let (mgr, red, _blue) = manager_with_two_tags();
        mgr.assign(KEY, &red);
        mgr.set_rules(vec![rule(&red, "*.txt")]);

        assert_eq!(
            names(&mgr.tags_for_item(KEY, Some(KEY), &item(), &|| None)),
            vec!["作業中"]
        );
    }

    /// A rule that points to a tag not in the definitions is not accepted. If accepted, rules that
    /// never take effect would pile up in `tags.toml` (numbers are not reused, so they would never
    /// revive later either).
    #[test]
    fn a_rule_pointing_at_an_unknown_tag_is_dropped() {
        let (mgr, _red, _blue) = manager_with_two_tags();
        mgr.set_rules(vec![rule(&TagId::new("t99"), "*.txt")]);
        assert!(mgr.rules().is_empty());
    }

    /// When a tag is deleted, the rules that hand out that tag are also deleted.
    #[test]
    fn deleting_a_tag_removes_the_rules_that_grant_it() {
        let (mgr, red, blue) = manager_with_two_tags();
        mgr.set_rules(vec![rule(&red, "*.txt"), rule(&blue, "*.md")]);
        assert!(mgr.delete(&red));

        assert_eq!(mgr.rules().len(), 1);
        assert_eq!(mgr.rules()[0].tag, blue);
        assert!(
            mgr.tags_for_item(KEY, Some(KEY), &item(), &|| None)
                .is_empty(),
            "a deleted tag is no longer handed out"
        );
    }

    /// At load time too, rules for tags not in the definitions are dropped (the entrance for a
    /// hand-edited `tags.toml`).
    #[test]
    fn loading_drops_rules_for_undefined_tags() {
        let mgr = TagManager::new();
        mgr.load_state(TagSnapshot {
            tags: vec![Tag {
                id: TagId::new("t1"),
                name: "作業中".to_string(),
                color: TagColor::Red,
                temporary: false,
            }],
            assignments: HashMap::new(),
            next_id: 2,
            rules: vec![
                TagRule::new(TagId::new("t1"), "*.txt", "", true),
                TagRule::new(TagId::new("t7"), "*.md", "", true),
            ],
        });
        assert_eq!(mgr.rules().len(), 1);
        assert_eq!(mgr.rules()[0].tag, TagId::new("t1"));
    }

    /// At load time the preprocessing is also rebuilt. If not rebuilt, rules would not take effect
    /// only right after startup.
    #[test]
    fn loading_rebuilds_the_compiled_rules() {
        let (mgr, red, _blue) = manager_with_two_tags();
        let mut snapshot = mgr.snapshot();
        snapshot.rules = vec![rule(&red, "*.txt")];
        mgr.load_state(snapshot);

        assert!(mgr.has_rules());
        assert_eq!(
            names(&mgr.tags_for_item(KEY, Some(KEY), &item(), &|| None)),
            vec!["作業中"]
        );
    }

    /// The early abort of the decorator (`is_empty`) also counts rules. A tag can appear from a
    /// rule alone even with 0 assignments, so if it left by looking only at assignments the rules
    /// would not take effect at all.
    #[test]
    fn is_empty_accounts_for_rules() {
        let (mgr, red, _blue) = manager_with_two_tags();
        assert!(mgr.is_empty(), "there are neither assignments nor rules");

        mgr.set_rules(vec![rule(&red, "*.txt")]);
        assert!(!mgr.is_empty());
        assert!(mgr.has_rules());
    }

    /// Disabled rules and rules without a condition are not counted as "rules to be evaluated". If
    /// counted, merely placing one rule that has no effect would take off the early abort.
    #[test]
    fn rules_that_cannot_match_are_not_counted() {
        let (mgr, red, _blue) = manager_with_two_tags();
        mgr.set_rules(vec![
            TagRule::new(red.clone(), "*.txt", "", false),
            TagRule::new(red, "", "", true),
        ]);
        assert_eq!(mgr.rules().len(), 2, "it is saved");
        assert!(!mgr.has_rules(), "it is not evaluated");
        assert!(mgr.is_empty());
    }

    /// The snapshot also carries the rules (the round-trip port to `tags.toml`).
    #[test]
    fn the_snapshot_carries_the_rules() {
        let (mgr, red, _blue) = manager_with_two_tags();
        mgr.set_rules(vec![rule(&red, "*.txt")]);
        assert_eq!(mgr.snapshot().rules.len(), 1);
    }

    // ---- Temporary tags (#1769) ----

    /// The definition of a temporary tag, its assignments, and the rules pointing to that tag do
    /// not leak from `snapshot` for saving. If both a normal tag and a temporary tag are attached
    /// to the same key, only the normal tag remains.
    #[test]
    fn snapshot_omits_temporary_tags_assignments_and_rules() {
        let (mgr, red, _blue) = manager_with_two_tags();
        mgr.assign(KEY, &red);
        let temp = mgr.create_temporary(&[KEY.to_string()]).unwrap();
        assert!(temp.temporary);
        mgr.set_rules(vec![rule(&temp.id, "*.txt")]);

        let snap = mgr.snapshot();
        assert!(
            snap.tags.iter().all(|t| t.id != temp.id),
            "the definition of a temporary tag does not go into the save"
        );
        let assigned = snap.assignments.get(KEY).cloned().unwrap_or_default();
        assert_eq!(assigned, vec![red], "only the normal tag remains assigned");
        assert!(
            snap.rules.iter().all(|r| r.tag != temp.id),
            "a rule pointing to a temporary tag does not go into the save"
        );
    }

    /// A number a temporary tag used is not reused even after save → reload. If reused,
    /// an old reference left in a tab or history such as `tag://t7` would point to a different tag.
    #[test]
    fn temporary_tag_number_is_not_reused_after_reload() {
        let mgr = TagManager::new();
        let temp = mgr.create_temporary(&[KEY.to_string()]).unwrap();

        let reloaded = TagManager::new();
        reloaded.load_state(mgr.snapshot());
        let created = reloaded.create("通常", TagColor::Blue).id;
        assert_ne!(created, temp.id);
    }

    /// If the key is empty nothing is created (the counter is not advanced either).
    #[test]
    fn create_temporary_with_no_keys_creates_nothing() {
        let mgr = TagManager::new();
        assert!(mgr.create_temporary(&[]).is_none());
        assert!(mgr.tags().is_empty());
    }

    /// Each creation yields a different temporary tag (the number of the automatic numbered name
    /// itself goes through `fl!`, so it is not looked at, for the reason below).
    ///
    /// `fl!` returns the key name (before argument expansion) in a test environment where `LOADER`
    /// is not initialized, so it cannot be pinned by an exact match of the name. Confirm that the
    /// IDs differ and that both are temporary tags.
    #[test]
    fn each_temporary_set_is_a_distinct_tag() {
        let mgr = TagManager::new();
        let first = mgr.create_temporary(&[KEY.to_string()]).unwrap();
        let second = mgr
            .create_temporary(&["file:///C:/work/b.txt".to_string()])
            .unwrap();
        assert_ne!(first.id, second.id, "they are created as separate tags");
        assert!(first.temporary);
        assert!(second.temporary);
    }

    /// Promoting to a normal tag with `set_temporary(false)` makes the definition and the
    /// assignment appear in later `snapshot`s.
    #[test]
    fn promoting_a_temporary_tag_persists_it() {
        let mgr = TagManager::new();
        let temp = mgr.create_temporary(&[KEY.to_string()]).unwrap();
        assert!(mgr.set_temporary(&temp.id, false));

        let snap = mgr.snapshot();
        assert!(snap.tags.iter().any(|t| t.id == temp.id));
        assert_eq!(
            snap.assignments.get(KEY).cloned().unwrap_or_default(),
            vec![temp.id]
        );
    }
}
