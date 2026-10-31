//! The MEGA node tree (#2536). A pure data structure with no HTTP.
//!
//! Decrypts the raw response of `f` (the node list) ([`RawFetch`]) with the session's master key
//! and turns it into a tree with a handle index. **The server response is not trusted**: a failure
//! to decrypt the attributes, a missing name `n` and a missing key only leave that node kept as "no
//! name" or "no key", without panicking (to prevent a recurrence of the incident in which the mega
//! crate panicked on a node with no name).
//!
//! **Nodes with the same name can sit side by side** under the same parent (MEGA does not impose
//! unique names), so every query for children returns nodes of the same name without collapsing
//! them.

use std::collections::HashMap;
use std::time::Instant;

use serde_json::Value;

use super::client::{MegaSession, RawFetch, RawNode};
use super::crypto::{
    FileKey, aes_ecb_decrypt, b64_decode, decrypt_attributes, rsa_raw_decrypt_csid, unpack_file_key,
};

/// The kind of a node (`t`: 0 file / 1 folder / 2 root / 3 Vault / 4 trash; the SDK's
/// `nodetype_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Folder,
    Root,
    Vault,
    Rubbish,
}

impl NodeKind {
    fn from_type(t: i64) -> Option<NodeKind> {
        match t {
            0 => Some(NodeKind::File),
            1 => Some(NodeKind::Folder),
            2 => Some(NodeKind::Root),
            3 => Some(NodeKind::Vault),
            4 => Some(NodeKind::Rubbish),
            _ => None,
        }
    }

    /// Whether it can have children as a folder (including the root, Vault and trash).
    pub fn is_container(self) -> bool {
        !matches!(self, NodeKind::File)
    }
}

/// A decrypted node key.
#[derive(Clone, PartialEq, Eq)]
pub enum NodeKey {
    /// File: the 32-byte key and what it is broken down into.
    File { packed: [u8; 32], key: FileKey },
    /// Folder: a 16-byte AES key.
    Folder([u8; 16]),
}

impl std::fmt::Debug for NodeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Do not put the key values in the log.
        match self {
            NodeKey::File { .. } => f.write_str("NodeKey::File(..)"),
            NodeKey::Folder(_) => f.write_str("NodeKey::Folder(..)"),
        }
    }
}

impl NodeKey {
    /// The AES key used to encrypt the attributes.
    pub fn attribute_key(&self) -> [u8; 16] {
        match self {
            NodeKey::File { key, .. } => key.aes_key,
            NodeKey::Folder(key) => *key,
        }
    }
}

/// A single node of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct MegaNode {
    pub handle: String,
    pub parent: Option<String>,
    pub kind: NodeKind,
    /// The name that could be decrypted. `None` when the attributes cannot be decrypted or `n` is
    /// missing (the display uses [`display_name`]).
    pub name: Option<String>,
    pub size: u64,
    /// The modification time (UNIX seconds). Taken from the attribute `c` (the fingerprint).
    /// `None` if absent.
    pub mtime: Option<i64>,
    /// The creation time (`ts`).
    pub created: i64,
    pub key: Option<NodeKey>,
    /// The whole of the decrypted attributes. Kept whole because a rename replaces only `n` and
    /// writes it back.
    pub attributes: Option<Value>,
}

/// The name for display. A node whose name could not be decrypted is substituted with its handle.
pub fn display_name(node: &MegaNode) -> String {
    node.name.clone().unwrap_or_else(|| node.handle.clone())
}

/// Takes the modification time from the attribute `c` (the fingerprint) (the SDK's
/// `FileFingerprint::unserializefingerprint`).
///
/// The content of the base64url is `crc(16 bytes) || byte count(1) || mtime(little-endian)`
/// (`Serialize64`). `None` if the shape is malformed.
fn mtime_from_fingerprint(text: &str) -> Option<i64> {
    let bytes = b64_decode(text).ok()?;
    let rest = bytes.get(16..)?;
    let (count, value) = rest.split_first()?;
    let count = usize::from(*count);
    if count > 8 || count >= rest.len() {
        return None;
    }
    let mut mtime: u64 = 0;
    for byte in value[..count].iter().rev() {
        mtime = (mtime << 8) | u64::from(*byte);
    }
    i64::try_from(mtime).ok()
}

/// From a composite key `<handle>:<key>/<handle>:<key>…`, picks the key of one's own user handle
/// (the SDK's `Node::applykey`). Without a colon the whole is the key. Keys of shared handles are
/// out of scope.
fn select_key_text<'a>(k: &'a str, me: &str) -> Option<&'a str> {
    if k.is_empty() {
        return None;
    }
    if !k.contains(':') {
        return Some(k);
    }
    k.split('/')
        .filter_map(|segment| segment.split_once(':'))
        .find(|(handle, _)| *handle == me)
        .map(|(_, key)| key)
}

/// Decrypts the text of a key (the SDK's `MegaClient::decryptkey`). One longer than 43 characters
/// (a 32-byte base64url) is RSA-encrypted (MPI); anything up to that is AES-ECB with the master key.
fn decrypt_node_key(text: &str, kind: NodeKind, session: &MegaSession) -> Option<NodeKey> {
    let want = if kind == NodeKind::File { 32 } else { 16 };
    let raw: Vec<u8> = if text.len() > 43 {
        let rsa = session.rsa.as_ref()?;
        let decrypted = rsa_raw_decrypt_csid(rsa, &b64_decode(text).ok()?).ok()?;
        decrypted.get(..want)?.to_vec()
    } else {
        let mut bytes = b64_decode(text).ok()?;
        if bytes.len() != want {
            return None;
        }
        aes_ecb_decrypt(&session.master_key, &mut bytes).ok()?;
        bytes
    };
    if kind == NodeKind::File {
        let packed: [u8; 32] = raw.try_into().ok()?;
        Some(NodeKey::File {
            packed,
            key: unpack_file_key(&packed),
        })
    } else {
        Some(NodeKey::Folder(raw.try_into().ok()?))
    }
}

/// Builds a [`MegaNode`] from a raw node. An unknown kind gives `None`.
fn build_node(raw: &RawNode, session: &MegaSession) -> Option<MegaNode> {
    let kind = NodeKind::from_type(raw.t)?;
    let mut node = MegaNode {
        handle: raw.h.clone(),
        parent: (!raw.p.is_empty()).then(|| raw.p.clone()),
        kind,
        name: None,
        size: if kind == NodeKind::File { raw.s } else { 0 },
        mtime: None,
        created: raw.ts,
        key: None,
        attributes: None,
    };
    if matches!(kind, NodeKind::File | NodeKind::Folder) {
        node.key = select_key_text(&raw.k, &session.user_handle)
            .and_then(|text| decrypt_node_key(text, kind, session));
        if let Some(key) = &node.key
            && !raw.a.is_empty()
            && let Some(attributes) = b64_decode(&raw.a)
                .ok()
                .and_then(|cipher| decrypt_attributes(&key.attribute_key(), &cipher).ok())
        {
            apply_attribute_fields(&mut node, &attributes);
            node.attributes = Some(attributes);
        }
    }
    Some(node)
}

/// Reflects the name and the modification time from the attributes.
fn apply_attribute_fields(node: &mut MegaNode, attributes: &Value) {
    node.name = attributes
        .get("n")
        .and_then(Value::as_str)
        .map(str::to_string);
    if node.kind == NodeKind::File {
        node.mtime = attributes
            .get("c")
            .and_then(Value::as_str)
            .and_then(mtime_from_fingerprint);
    }
}

/// A collection of nodes.
#[derive(Debug, Clone)]
pub struct MegaTree {
    nodes: HashMap<String, MegaNode>,
    /// Parent handle → child handles (in fetch order).
    children: HashMap<String, Vec<String>>,
    root: Option<String>,
    vault: Option<String>,
    rubbish: Option<String>,
    /// The successor of a node replaced by an overwrite (old handle → new handle). With MEGA the
    /// handle changes on an overwrite and the old node disappears from the listing, but a boundary
    /// path built before the write keeps being used with the old handle (PR#2754 review P2). The FS
    /// side carries it over so that it is not lost when the tree is fetched again.
    successors: HashMap<String, String>,
    /// The sequence number of the server state the tree reflects (it starts with the response of `f`
    /// and advances as `sc` is applied; #2757).
    pub sn: String,
    /// The time it last caught up with the server (the fetch of `f`, or the time `sc` was drained).
    /// The origin of the TTL of the fallback route.
    pub synced_at: Instant,
    /// The time it last tried to catch up (regardless of success). The origin of the interval at
    /// which `sc` is pulled; it exists so that, even when failures continue, the wait for a retry is
    /// not stacked on every access.
    pub checked_at: Instant,
}

impl MegaTree {
    /// Builds the tree from the response of `f`. It uses only the key of one's own user handle, and
    /// the keys of shared nodes are out of scope (`key` becomes `None`). A key longer than 44
    /// characters is decrypted with RSA if `session.rsa` is present.
    pub fn from_fetch(raw: RawFetch, session: &MegaSession) -> MegaTree {
        let now = Instant::now();
        let mut tree = MegaTree {
            nodes: HashMap::with_capacity(raw.nodes.len()),
            children: HashMap::new(),
            root: None,
            vault: None,
            rubbish: None,
            successors: HashMap::new(),
            sn: raw.sn,
            synced_at: now,
            checked_at: now,
        };
        tree.insert_raw_nodes(&raw.nodes, session);
        tree
    }

    /// Adds a raw node (such as a new node from the response of `p`). If the same handle already
    /// exists it is replaced.
    pub fn insert_raw_nodes(&mut self, raw: &[RawNode], session: &MegaSession) {
        for raw_node in raw {
            if let Some(node) = build_node(raw_node, session) {
                self.insert(node);
            }
        }
    }

    fn insert(&mut self, node: MegaNode) {
        if self.nodes.contains_key(&node.handle) {
            self.detach(&node.handle);
        }
        match node.kind {
            NodeKind::Root => self.root = Some(node.handle.clone()),
            NodeKind::Vault => self.vault = Some(node.handle.clone()),
            NodeKind::Rubbish => self.rubbish = Some(node.handle.clone()),
            _ => {}
        }
        if let Some(parent) = &node.parent {
            self.children
                .entry(parent.clone())
                .or_default()
                .push(node.handle.clone());
        }
        self.nodes.insert(node.handle.clone(), node);
    }

    /// Removes it only from the parent's child list.
    fn detach(&mut self, handle: &str) {
        let Some(parent) = self.nodes.get(handle).and_then(|n| n.parent.clone()) else {
            return;
        };
        if let Some(list) = self.children.get_mut(&parent) {
            list.retain(|h| h != handle);
        }
    }

    // ─── Queries ─────────────────────────────────────────────────────

    pub fn get(&self, handle: &str) -> Option<&MegaNode> {
        self.nodes.get(handle)
    }

    /// The number of nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The direct children (in fetch order). Returns **all of them, without collapsing same names**.
    pub fn children(&self, handle: &str) -> Vec<&MegaNode> {
        self.children
            .get(handle)
            .map(|list| list.iter().filter_map(|h| self.nodes.get(h)).collect())
            .unwrap_or_default()
    }

    /// All the direct children whose name satisfies `eq(the child's name, name)`. Children whose name
    /// cannot be decrypted are not included.
    pub fn children_named(
        &self,
        parent: &str,
        name: &str,
        eq: impl Fn(&str, &str) -> bool,
    ) -> Vec<&MegaNode> {
        self.children(parent)
            .into_iter()
            .filter(|node| node.name.as_deref().is_some_and(|n| eq(n, name)))
            .collect()
    }

    /// The root of the Cloud Drive.
    pub fn root_handle(&self) -> Option<&str> {
        self.root.as_deref()
    }

    pub fn rubbish_handle(&self) -> Option<&str> {
        self.rubbish.as_deref()
    }

    pub fn vault_handle(&self) -> Option<&str> {
        self.vault.as_deref()
    }

    /// Whether `ancestor` is a **proper ancestor** of `node` (`ancestor == node` is false). Used to
    /// check whether the move destination is under oneself (a move onto oneself is rejected
    /// separately by the caller).
    pub fn is_ancestor(&self, ancestor: &str, node: &str) -> bool {
        let mut current = self.nodes.get(node).and_then(|n| n.parent.as_deref());
        // Cut off by the number of levels so that a cycle in a broken response does not keep it from
        // stopping.
        for _ in 0..=self.nodes.len() {
            let Some(handle) = current else {
                return false;
            };
            if handle == ancestor {
                return true;
            }
            current = self.nodes.get(handle).and_then(|n| n.parent.as_deref());
        }
        false
    }

    /// The chain of handles from directly under the Cloud Drive root to `handle` (including `handle`
    /// itself). The root itself is an empty `Vec`. `None` if it is not under the Cloud Drive (trash,
    /// Vault, shared, unknown).
    pub fn handle_chain(&self, handle: &str) -> Option<Vec<String>> {
        let root = self.root.as_deref()?;
        let mut chain = Vec::new();
        let mut current = handle;
        for _ in 0..=self.nodes.len() {
            if current == root {
                chain.reverse();
                return Some(chain);
            }
            let node = self.nodes.get(current)?;
            chain.push(node.handle.clone());
            current = node.parent.as_deref()?;
        }
        None
    }

    // ─── Successors (handle changes on an overwrite) ─────────────────

    /// Remembers that `old` was replaced by `new` through an overwrite.
    pub fn record_successor(&mut self, old: &str, new: &str) {
        if old != new {
            self.successors.insert(old.to_string(), new.to_string());
        }
    }

    /// The latest successor of `handle` (follows the chain). `None` if there is no successor. It
    /// stops by the number of levels even with a cycle.
    pub fn successor_of(&self, handle: &str) -> Option<&str> {
        let mut current = self.successors.get(handle)?.as_str();
        for _ in 0..self.successors.len() {
            match self.successors.get(current) {
                Some(next) if next != handle => current = next.as_str(),
                _ => break,
            }
        }
        Some(current)
    }

    /// The whole successor table (for carrying over to the next tree when fetched again).
    pub fn successors(&self) -> &HashMap<String, String> {
        &self.successors
    }

    /// Replaces the successor table.
    pub fn set_successors(&mut self, successors: HashMap<String, String>) {
        self.successors = successors;
    }

    // ─── Applying differences ────────────────────────────────────────

    /// Moves the node under `new_parent` (after `m` succeeds). `false` if there is no such node.
    pub fn apply_move(&mut self, handle: &str, new_parent: &str) -> bool {
        if !self.nodes.contains_key(handle) {
            return false;
        }
        self.detach(handle);
        if let Some(node) = self.nodes.get_mut(handle) {
            node.parent = Some(new_parent.to_string());
        }
        self.children
            .entry(new_parent.to_string())
            .or_default()
            .push(handle.to_string());
        true
    }

    /// Removes the node and everything under it (after `d` succeeds). Returns the number removed.
    pub fn remove_subtree(&mut self, handle: &str) -> usize {
        if !self.nodes.contains_key(handle) {
            return 0;
        }
        self.detach(handle);
        let mut removed = 0;
        let mut stack = vec![handle.to_string()];
        while let Some(current) = stack.pop() {
            if let Some(list) = self.children.remove(&current) {
                stack.extend(list);
            }
            if self.nodes.remove(&current).is_some() {
                removed += 1;
            }
        }
        removed
    }

    /// Replaces the attributes (after `a` succeeds). The name and the modification time are also
    /// updated from the attributes. `false` if there is no such node.
    pub fn apply_attributes(&mut self, handle: &str, attributes: Value) -> bool {
        let Some(node) = self.nodes.get_mut(handle) else {
            return false;
        };
        apply_attribute_fields(node, &attributes);
        node.attributes = Some(attributes);
        true
    }

    // ─── Action packets (sc; #2757) ──────────────────────────────────

    /// Applies one batch of `sc` action packets in array order, and advances the sequence number if
    /// there is a `new_sn` (the SDK's `procsc` → `sc_newnodes` / `sc_updatenode` / `sc_deltree`).
    ///
    /// - `t` (`t.f` and the versions' `t.f2`): an unknown handle is added. For a known handle it
    ///   **only re-parents**, and does not overwrite the attributes (it is rebuilt only for a node
    ///   with no key). The caller's own operations also arrive as echoes, so this is so that the `t`
    ///   of a node renamed right after it was created does not roll the name back.
    /// - `u`: decrypts the attribute `at` and reflects the name and the modification time, and `ts`
    ///   into the creation time. A node that is not at hand is ignored.
    /// - `d`: only puts it on the **schedule** for deletion, and the actual removal is at the end of
    ///   the batch. A move arrives in the form of a `t` of the whole moved subtree right after `d`
    ///   (`m: 1`) (measurement), so if that `t` takes it off the schedule it is not removed.
    /// - Anything else (`ua` / `fa` / `ph` / `s` / `s2` / `k` …) is skipped because it does not
    ///   concern the shape of the tree.
    ///
    /// Applying the same batch twice does not change the result (it does not break even if a
    /// re-fetch and a difference overlap).
    pub fn apply_actions(
        &mut self,
        packets: &[Value],
        new_sn: Option<String>,
        session: &MegaSession,
    ) -> ApplySummary {
        let mut summary = ApplySummary::default();
        let mut doomed: Vec<String> = Vec::new();
        for packet in packets {
            match packet.get("a").and_then(Value::as_str) {
                Some("t") => {
                    for list in ["f", "f2"] {
                        let Some(items) = packet["t"].get(list).and_then(Value::as_array) else {
                            continue;
                        };
                        for raw in items.iter().filter_map(RawNode::from_value) {
                            doomed.retain(|h| *h != raw.h);
                            self.apply_new_node(&raw, session, &mut summary);
                        }
                    }
                }
                Some("u") => {
                    if self.apply_update(packet, session) {
                        summary.updated += 1;
                    }
                }
                Some("d") => {
                    if let Some(handle) = packet.get("n").and_then(Value::as_str)
                        && self.nodes.contains_key(handle)
                        && !doomed.iter().any(|h| h == handle)
                    {
                        doomed.push(handle.to_string());
                    }
                }
                _ => summary.ignored += 1,
            }
        }
        for handle in doomed {
            summary.removed += self.remove_subtree(&handle);
        }
        if let Some(sn) = new_sn {
            self.sn = sn;
        }
        summary
    }

    /// A single node of `t`.
    fn apply_new_node(&mut self, raw: &RawNode, session: &MegaSession, summary: &mut ApplySummary) {
        let Some(existing) = self.nodes.get(&raw.h) else {
            if let Some(node) = build_node(raw, session) {
                self.insert(node);
                summary.added += 1;
            }
            return;
        };
        if existing.key.is_none()
            && let Some(node) = build_node(raw, session)
            && node.key.is_some()
        {
            // Only a node that had no key is rebuilt (SDK: `a` / `k` are updated only for NO_KEY).
            self.insert(node);
            summary.updated += 1;
            return;
        }
        if !raw.p.is_empty() && existing.parent.as_deref() != Some(raw.p.as_str()) {
            self.apply_move(&raw.h, &raw.p);
            summary.moved += 1;
        }
    }

    /// A single `u`. `true` if it was reflected.
    fn apply_update(&mut self, packet: &Value, session: &MegaSession) -> bool {
        let Some(handle) = packet.get("n").and_then(Value::as_str) else {
            return false;
        };
        let Some(node) = self.nodes.get_mut(handle) else {
            return false;
        };
        if node.key.is_none()
            && matches!(node.kind, NodeKind::File | NodeKind::Folder)
            && let Some(k) = packet.get("k").and_then(Value::as_str)
        {
            node.key = select_key_text(k, &session.user_handle)
                .and_then(|text| decrypt_node_key(text, node.kind, session));
        }
        if let Some(ts) = packet.get("ts").and_then(Value::as_i64) {
            node.created = ts;
        }
        if let Some(key) = &node.key
            && let Some(at) = packet.get("at").and_then(Value::as_str)
            && let Some(attributes) = b64_decode(at)
                .ok()
                .and_then(|cipher| decrypt_attributes(&key.attribute_key(), &cipher).ok())
        {
            apply_attribute_fields(node, &attributes);
            node.attributes = Some(attributes);
        }
        true
    }
}

/// The result of [`MegaTree::apply_actions`] (for logging and measurement).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ApplySummary {
    /// Nodes newly added.
    pub added: usize,
    /// Nodes whose parent was changed.
    pub moved: usize,
    /// Nodes whose attributes (or key) were updated.
    pub updated: usize,
    /// Nodes removed (including those beneath).
    pub removed: usize,
    /// Packets skipped because they do not concern the tree.
    pub ignored: usize,
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
