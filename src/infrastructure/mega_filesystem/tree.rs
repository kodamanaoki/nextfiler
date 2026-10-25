//! MEGA のノードツリー（#2536）。HTTP を持たない純粋なデータ構造。
//!
//! `f`（ノード一覧）の素の応答（[`RawFetch`]）を、セッションのマスター鍵で復号して
//! ハンドル索引つきのツリーにする。**サーバー応答は信頼しない**: 属性の復号失敗・名前 `n` の欠如・
//! 鍵の欠如は、そのノードを「名前なし」「鍵なし」のまま保持するだけで panic しない
//! （mega crate が名前の無いノードで panic した事故の再発防止）。
//!
//! 同じ親に**同名のノードが並びうる**（MEGA は名前の一意性を課さない）ので、子の照会はすべて
//! 同名を潰さずに返す。

use std::collections::HashMap;
use std::time::Instant;

use serde_json::Value;

use super::client::{MegaSession, RawFetch, RawNode};
use super::crypto::{
    FileKey, aes_ecb_decrypt, b64_decode, decrypt_attributes, rsa_raw_decrypt_csid, unpack_file_key,
};

/// ノードの種別（`t`: 0 ファイル / 1 フォルダー / 2 ルート / 3 Vault / 4 ごみ箱。SDK `nodetype_t`）。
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

    /// フォルダーとして子を持てるか（ルート・Vault・ごみ箱を含む）。
    pub fn is_container(self) -> bool {
        !matches!(self, NodeKind::File)
    }
}

/// 復号済みのノード鍵。
#[derive(Clone, PartialEq, Eq)]
pub enum NodeKey {
    /// ファイル: 32 バイトの鍵と、それを分解したもの。
    File { packed: [u8; 32], key: FileKey },
    /// フォルダー: 16 バイトの AES 鍵。
    Folder([u8; 16]),
}

impl std::fmt::Debug for NodeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 鍵の値はログに出さない。
        match self {
            NodeKey::File { .. } => f.write_str("NodeKey::File(..)"),
            NodeKey::Folder(_) => f.write_str("NodeKey::Folder(..)"),
        }
    }
}

impl NodeKey {
    /// 属性の暗号化に使う AES 鍵。
    pub fn attribute_key(&self) -> [u8; 16] {
        match self {
            NodeKey::File { key, .. } => key.aes_key,
            NodeKey::Folder(key) => *key,
        }
    }
}

/// ツリーのノード 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct MegaNode {
    pub handle: String,
    pub parent: Option<String>,
    pub kind: NodeKind,
    /// 復号できた名前。属性が復号できない・`n` が無いときは `None`（表示は [`display_name`]）。
    pub name: Option<String>,
    pub size: u64,
    /// 更新時刻（UNIX 秒）。属性 `c`（フィンガープリント）から取る。無ければ `None`。
    pub mtime: Option<i64>,
    /// 作成時刻（`ts`）。
    pub created: i64,
    pub key: Option<NodeKey>,
    /// 復号した属性の全体。改名で `n` だけ差し替えて書き戻すため丸ごと保持する。
    pub attributes: Option<Value>,
}

/// 表示用の名前。名前が復号できなかったノードはハンドルで代用する。
pub fn display_name(node: &MegaNode) -> String {
    node.name.clone().unwrap_or_else(|| node.handle.clone())
}

/// 属性 `c`（フィンガープリント）から更新時刻を取る（SDK `FileFingerprint::unserializefingerprint`）。
///
/// base64url の中身は `crc(16 バイト) || バイト数(1) || mtime(リトルエンディアン)`
/// （`Serialize64`）。形が不正なら `None`。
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

/// 複合鍵 `<ハンドル>:<鍵>/<ハンドル>:<鍵>…` から、自分のユーザーハンドルの鍵を選ぶ
/// （SDK `Node::applykey`）。コロンが無ければ全体が鍵。共有ハンドルの鍵は対象外。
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

/// 鍵のテキストを復号する（SDK `MegaClient::decryptkey`）。43 文字（32 バイトの base64url）を
/// 超えるものは RSA 暗号化（MPI）、以下はマスター鍵の AES-ECB。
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

/// 素のノードから [`MegaNode`] を作る。未知の種別は `None`。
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

/// 属性から名前と更新時刻を反映する。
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

/// ノードの集まり。
#[derive(Debug, Clone)]
pub struct MegaTree {
    nodes: HashMap<String, MegaNode>,
    /// 親ハンドル → 子ハンドル（取得順）。
    children: HashMap<String, Vec<String>>,
    root: Option<String>,
    vault: Option<String>,
    rubbish: Option<String>,
    /// 上書きで置き換わったノードの後継（旧ハンドル → 新ハンドル）。MEGA は上書きでハンドルが変わり、
    /// 旧ノードは一覧から消えるが、書き込み前に組んだ境界パスは旧ハンドルのまま使われ続ける
    /// （PR#2754 レビュー P2）。ツリーを取り直しても失われないよう FS 側が引き継ぐ。
    successors: HashMap<String, String>,
    /// ツリーが反映しているサーバー状態の通し番号（`f` の応答で始まり、`sc` の適用で進む。#2757）。
    pub sn: String,
    /// サーバーに最後に追いついた時刻（`f` の取得、または `sc` で出し切った時刻）。退避路の TTL の起点。
    pub synced_at: Instant,
    /// 最後に追いつこうとした時刻（成否を問わない）。`sc` を引く間隔の起点で、失敗が続いても
    /// アクセスのたびに再送の待ちを重ねないためにある。
    pub checked_at: Instant,
}

impl MegaTree {
    /// `f` の応答からツリーを作る。自分のユーザーハンドルの鍵だけを使い、共有ノードの鍵は対象外
    /// （`key` が `None` になる）。44 文字超の鍵は `session.rsa` があれば RSA で復号する。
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

    /// 素のノードを加える（`p` の応答の新ノードなど）。同じハンドルが既にあれば置き換える。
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

    /// 親の子リストからだけ外す。
    fn detach(&mut self, handle: &str) {
        let Some(parent) = self.nodes.get(handle).and_then(|n| n.parent.clone()) else {
            return;
        };
        if let Some(list) = self.children.get_mut(&parent) {
            list.retain(|h| h != handle);
        }
    }

    // ─── 照会 ────────────────────────────────────────────────────────

    pub fn get(&self, handle: &str) -> Option<&MegaNode> {
        self.nodes.get(handle)
    }

    /// ノード数。
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// 直下の子（取得順）。**同名も潰さずすべて**返す。
    pub fn children(&self, handle: &str) -> Vec<&MegaNode> {
        self.children
            .get(handle)
            .map(|list| list.iter().filter_map(|h| self.nodes.get(h)).collect())
            .unwrap_or_default()
    }

    /// 直下の子のうち、名前が `eq(子の名前, name)` を満たすものすべて。名前の復号できない子は含めない。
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

    /// Cloud Drive のルート。
    pub fn root_handle(&self) -> Option<&str> {
        self.root.as_deref()
    }

    pub fn rubbish_handle(&self) -> Option<&str> {
        self.rubbish.as_deref()
    }

    pub fn vault_handle(&self) -> Option<&str> {
        self.vault.as_deref()
    }

    /// `ancestor` が `node` の**真の祖先**か（`ancestor == node` は偽）。移動先が自分の配下かの検査に使う
    /// （自分自身への移動は呼び出し側で別に弾く）。
    pub fn is_ancestor(&self, ancestor: &str, node: &str) -> bool {
        let mut current = self.nodes.get(node).and_then(|n| n.parent.as_deref());
        // 壊れた応答の循環で止まらなくならないよう、段数で打ち切る。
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

    /// Cloud Drive のルート直下から `handle` までのハンドルの連鎖（`handle` 自身を含む）。
    /// ルート自身は空 `Vec`。Cloud Drive の配下でない（ごみ箱・Vault・共有・不明）なら `None`。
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

    // ─── 後継（上書きでのハンドル変更） ──────────────────────────────

    /// 上書きで `old` が `new` に置き換わったことを覚える。
    pub fn record_successor(&mut self, old: &str, new: &str) {
        if old != new {
            self.successors.insert(old.to_string(), new.to_string());
        }
    }

    /// `handle` の最新の後継（連鎖を辿る）。後継が無ければ `None`。循環しても段数で止まる。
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

    /// 後継の表全体（取り直しで次のツリーへ引き継ぐ用）。
    pub fn successors(&self) -> &HashMap<String, String> {
        &self.successors
    }

    /// 後継の表を差し替える。
    pub fn set_successors(&mut self, successors: HashMap<String, String>) {
        self.successors = successors;
    }

    // ─── 差分適用 ────────────────────────────────────────────────────

    /// ノードを `new_parent` の配下へ移す（`m` の成功後）。ノードが無ければ `false`。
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

    /// ノードと配下のすべてを取り除く（`d` の成功後）。取り除いた数を返す。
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

    /// 属性を差し替える（`a` の成功後）。名前・更新時刻も属性から更新する。ノードが無ければ `false`。
    pub fn apply_attributes(&mut self, handle: &str, attributes: Value) -> bool {
        let Some(node) = self.nodes.get_mut(handle) else {
            return false;
        };
        apply_attribute_fields(node, &attributes);
        node.attributes = Some(attributes);
        true
    }

    // ─── アクションパケット（sc。#2757） ─────────────────────────────

    /// `sc` のアクションパケットの一束を配列の順に適用し、`new_sn` があれば通し番号を進める
    /// （SDK `procsc` → `sc_newnodes` / `sc_updatenode` / `sc_deltree`）。
    ///
    /// - `t`（`t.f` と版の `t.f2`）: 未知のハンドルは加える。既知のハンドルは**親の付け替えだけ**で、
    ///   属性は上書きしない（鍵が無いノードに限り作り直す）。自分の操作もエコーとして届くので、
    ///   作成の直後に改名したノードの `t` が名前を巻き戻さないようにするため。
    /// - `u`: 属性 `at` を復号して名前・更新時刻を、`ts` を作成時刻へ反映する。手元に無いノードは無視。
    /// - `d`: 削除の**予定**に入れるだけで、実際に外すのは一束の終わり。移動は `d`（`m: 1`）の直後に
    ///   移動した部分木全体の `t` が来る形で届く（実測）ので、その `t` で予定から外れれば消えない。
    /// - それ以外（`ua` / `fa` / `ph` / `s` / `s2` / `k` …）はツリーの形に関わらないので読み飛ばす。
    ///
    /// 同じ束を二度適用しても結果は変わらない（取り直しと差分が重なっても壊れない）。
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

    /// `t` のノード 1 つ。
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
            // 鍵が無かったノードだけは作り直す（SDK: NO_KEY のときだけ `a` / `k` を更新する）。
            self.insert(node);
            summary.updated += 1;
            return;
        }
        if !raw.p.is_empty() && existing.parent.as_deref() != Some(raw.p.as_str()) {
            self.apply_move(&raw.h, &raw.p);
            summary.moved += 1;
        }
    }

    /// `u` 1 つ。反映したら `true`。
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

/// [`MegaTree::apply_actions`] の結果（ログと計測用）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ApplySummary {
    /// 新しく加えたノード。
    pub added: usize,
    /// 親を付け替えたノード。
    pub moved: usize,
    /// 属性（または鍵）を更新したノード。
    pub updated: usize,
    /// 取り除いたノード（配下を含む）。
    pub removed: usize,
    /// ツリーに関わらないので読み飛ばしたパケット。
    pub ignored: usize,
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
