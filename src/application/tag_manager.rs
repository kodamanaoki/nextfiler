//! ファイルタグ（#641 / #1317）のメモリ上の保持と問い合わせ。
//!
//! [`TagStore`] の実装。タグ定義（表示順＝作成順）と「アイテム（正規 URL）→ タグ ID 集合」の
//! 付与表を持つ。永続化は infrastructure 側（`tags.toml` =
//! [`TagRepository`](crate::infrastructure::tag_repository::TagRepository)）が担当し、ここは
//! [`load_state`](TagManager::load_state) / [`snapshot`](TagManager::snapshot) で受け渡す
//! （[`PinnedFolderManager`](super::pinned_folder_manager) と同じ分担）。
//!
//! # ID の採番
//!
//! 新しいタグの ID は `t{カウンター}`。削除した番号は**再利用しない**。再利用すると、付与表に
//! 残った古い ID が新しいタグの付与として蘇る（削除時に付与も消しているので通常は起きないが、
//! `tags.toml` を手編集した場合や、削除の反映が途中で落ちた場合に踏む）。
//!
//! そのためカウンター（[`TagSnapshot::next_id`]）は**状態として持ち、永続化する**。「現存する
//! タグの最大 + 1」で都度求める形にすると、最大 ID のタグを消した瞬間にその番号が空いて次の
//! 作成で再利用される。読み込み時は保存値と「現存する最大 + 1」の大きいほうを採り、
//! カウンターの無い古いファイルや手編集で大きい ID を足された場合にも衝突しないようにする。
//!
//! # 鍵は正規 URL
//!
//! 付与表のキーは `VirtualPath::to_canonical_url()` の文字列。手編集された `tags.toml` には
//! 生パス（`C:\Users\foo\a.txt`）も入りうるので、[`load_state`](TagManager::load_state) で
//! `from_string` → `to_canonical_url` を通して揃える（ピン留めの `load_state` と同型）。
//! 揃えておかないと、同じファイルが「付いているのに引けない」状態になる。

use crate::application::tag_rule::{TagRule, TagRuleSet};
use crate::domain::file_system::FileItem;
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::tag::{Tag, TagColor, TagId, TagStore};
use crate::domain::virtual_path::VirtualPath;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// 保持内容の総体。読み書きは [`TagManager`] の `Mutex` 越し。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagSnapshot {
    /// タグ定義（表示順＝作成順）。
    pub tags: Vec<Tag>,
    /// アイテムの正規 URL → 付与タグ ID（付与順）。空になったキーは持たない。
    pub assignments: HashMap<String, Vec<TagId>>,
    /// 次に採番する ID の番号。削除した番号を再利用しないために状態として持つ（モジュール
    /// ドキュメントの「ID の採番」参照）。`0` は「未設定」で、読み込み時に現存する最大 + 1 へ繰り上がる。
    pub next_id: u32,
    /// 自動付与ルール（#1455）。定義した順に評価する。
    ///
    /// ルールが配るタグは[派生値](crate::application::tag_rule)で、
    /// [`assignments`](Self::assignments) には一切現れない。
    pub rules: Vec<TagRule>,
}

/// `t12` 形式の ID から番号を取り出す。この形でない ID（手編集で付けられた任意の文字列）は
/// `None` で、採番の基準には数えない。
fn id_number(tag: &Tag) -> Option<u32> {
    tag.id.as_str().strip_prefix('t')?.parse::<u32>().ok()
}

/// タグ定義と付与表を保持する。UI スレッドが `Arc` 越しに 1 つ共有する。
#[derive(Default)]
pub struct TagManager {
    state: Mutex<TagSnapshot>,
    /// 前処理済みのルール（#1455）。[`state`](Self::state) の `rules` から導く従属値で、
    /// 変えたときは必ず [`rebuild_rules`](Self::rebuild_rules) で組み直す。
    ///
    /// 正規表現のコンパイルを行の描画ごとに繰り返さないために分けて持つ。読み手は `Arc` を
    /// 複製してロックを離してから評価できるので、装飾のあいだ付け外しが待たされない。
    compiled: Mutex<Arc<TagRuleSet>>,
    /// 一時タグ（#1769）の自動採番名に使うセッション内カウンター。1 始まり・永続化しない
    /// （`TagSnapshot`/`load_state` を通らない）。再起動すれば 1 から数え直す。
    temporary_name_counter: Mutex<u32>,
}

impl std::fmt::Debug for TagManager {
    /// [`compiled`](TagManager::compiled) は [`state`](TagManager::state) から導く従属値なので
    /// 出さない（`TagRuleSet` は正規表現を持ち、印字しても読めるものにならない）。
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

    /// 前処理済みのルールを組み直す。ルールを変えたすべての経路がここを通ること。
    ///
    /// **`state` のロックを外してから呼ぶ。** 中で `state` を引き直すので、握ったまま呼ぶと
    /// 自分自身で詰まる。
    fn rebuild_rules(&self) {
        let compiled = Arc::new(TagRuleSet::compile(&self.lock().rules));
        *self.compiled.lock().unwrap_or_else(|e| e.into_inner()) = compiled;
    }

    /// 前処理済みのルールを取り出す。
    fn rule_set(&self) -> Arc<TagRuleSet> {
        self.compiled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 永続化された内容で置き換える。キーの正規化と、定義に無いタグ ID の除去を同時に行う。
    ///
    /// 定義に無い ID を残さないのは、`tags.toml` を手編集して定義だけ消した場合に付与表が
    /// 際限なく育つのを防ぐため。読み込んだ時点で落としておけば、次の保存で消える。
    pub fn load_state(&self, snapshot: TagSnapshot) {
        {
            let mut guard = self.lock();
            Self::replace(&mut guard, snapshot);
        }
        self.rebuild_rules();
    }

    /// [`load_state`](Self::load_state) の本体。ロックを持っていない側から呼ぶ形にすると
    /// 前処理の組み直しを忘れうるので、私有のままにしてある。
    fn replace(guard: &mut TagSnapshot, snapshot: TagSnapshot) {
        guard.tags = Vec::new();
        for tag in snapshot.tags {
            // 同じ ID の定義が 2 つあると、どちらが効くかが引き方に依存する。先勝ちで畳む。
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
        // 正規化で空になった（＝定義に無い ID しか無かった）キーは持たない。
        guard.assignments.retain(|_, ids| !ids.is_empty());

        // 保存されたカウンターと「現存する最大 + 1」の大きいほうを採る。カウンターの無い
        // 古いファイルは前者が 0 なので後者が効き、手編集で大きい ID を足された場合も衝突しない。
        let highest = guard.tags.iter().filter_map(id_number).max().unwrap_or(0);
        guard.next_id = snapshot.next_id.max(highest + 1);

        // 定義に無いタグを指すルールは落とす（付与表と同じ扱い）。残すと、削除したタグの
        // ルールが `tags.toml` に溜まり続け、同じ番号が再利用されない以上けっして効かない。
        guard.rules = snapshot
            .rules
            .into_iter()
            .filter(|r| known.contains(&r.tag))
            .collect();
    }

    /// 自動付与ルール（#1455）の現在値。
    pub fn rules(&self) -> Vec<TagRule> {
        self.lock().rules.clone()
    }

    /// 自動付与ルールを置き換える。定義に無いタグを指すルールは落とす。
    ///
    /// 差分ではなく全体で受けるのは、編集 UI が一覧を丸ごと持って開き、閉じるときに確定
    /// させる形だから（タグの管理ダイアログと同じ）。並び順そのものが評価順なので、
    /// 順序を保ったまま渡せる形が要る。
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

    /// この項目へ**自動付与ルールだけ**が配るタグ ID を返す（#1455）。手動付与は含まない。
    ///
    /// [`TagStore::tags_for_item`] が返す実効の付与と、[`assigned_ids`](Self::assigned_ids) が
    /// 返す手動付与だけでは、「手動で付いていて、かつルールも配っている」対象を見分けられない
    /// （どちらの口でも真になる）。その区別が要るのはメニューの可否
    /// （`TagController::menu_state`）で、**手動付与を外しても表示が変わらない対象**を
    /// 押せなくするために引く。
    ///
    /// 表示順に整えず ID のまま返すのは、問いが「付いているか」の可否だけだから。
    ///
    /// 受け取るのは同一性キーではなく場所の限定を判定する**祖先の証人**（`scope_witness`）。
    /// 理由は [`TagRuleSet::tags_for`](crate::application::tag_rule::TagRuleSet::tags_for) の doc。
    pub fn rule_ids_for_item(
        &self,
        scope: Option<&str>,
        item: &FileItem,
        metadata: &dyn Fn() -> Option<MetadataSortValues>,
    ) -> Vec<TagId> {
        self.rule_set().tags_for(scope, item, metadata)
    }

    /// メタデータ条件（#2578）を読む自動付与ルールを持っているか。真なら一覧は全件走査の
    /// 需要を持つ（[`TagRuleSet::reads_metadata`]）。
    pub fn has_metadata_rules(&self) -> bool {
        self.rule_set().reads_metadata()
    }

    /// メタデータを読むルールのうち、`item`（`scope` は `scope_witness`）へ効きうるものがあるか。
    /// 走査を値でタグが変わりうるファイルだけに絞るための問い
    /// （[`TagRuleSet::metadata_rules_apply_to`]）。
    pub fn metadata_rules_apply_to(&self, scope: Option<&str>, item: &FileItem) -> bool {
        self.rule_set().metadata_rules_apply_to(scope, item)
    }

    /// 評価すべき自動付与ルールを持っているか。
    ///
    /// 無効なルールと条件の無いルールは数えない（[`TagRuleSet::compile`] が落とす）ので、
    /// 真なら「実際に行へ影響しうるルールがある」を意味する。
    pub fn has_rules(&self) -> bool {
        !self.rule_set().is_empty()
    }

    /// 永続化のために現在値を複製して返す。
    ///
    /// **一時タグ（#1769）は乗せない。** 定義そのものを落とし、付与表からもそのタグの ID を
    /// 抜き（結果としてキーが空になった項目はキーごと落とす）、そのタグを指すルールも除く。
    /// プロセスの寿命だけで使い捨てる作業セットを `tags.toml` に残さないためで、これが
    /// 一時タグの「保存されない」を実現する唯一の関門になる——保存はここを通る 1 呼び出し
    /// （`tag_controller.rs` の `repo.save(&store.snapshot())`）だけなので、ここで除けば
    /// 呼び出し側は一時かどうかを意識しなくてよい。
    ///
    /// `next_id` は一時タグ分もそのまま残す。除いてしまうと、一時タグが使った番号を
    /// 次回起動後の通常タグが再利用し、タブや履歴に残った `tag://t7` のような古い参照が
    /// 別の（無関係な）タグを指してしまう事故になる。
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

    /// タグを新規作成し、その定義を返す。名前は前後の空白を落とす。
    ///
    /// 同名のタグを禁止しない。名前は表示のためだけの属性で、ID が別なら別のタグとして
    /// 一貫して動く——同名を弾くと、改名の途中経過（入れ替え）が通らなくなるほうが困る。
    pub fn create(&self, name: &str, color: TagColor) -> Tag {
        self.create_with(name, color, false)
    }

    /// [`create`](Self::create) の本体。`temporary` を明示できる版（#1769）。
    pub fn create_with(&self, name: &str, color: TagColor, temporary: bool) -> Tag {
        let mut guard = self.lock();
        // 空の状態（`load_state` を通っていない）でも 1 から始まるように繰り上げる。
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

    /// 一時タグ（#1769）を作り、`keys` のすべてへ付与して返す。`keys` が空なら何も作らず
    /// `None`（採番カウンターも進めない——使われない作業セットのために番号を消費しない）。
    ///
    /// 自動採番名は `tag-temporary-default-name`（セッション内カウンター、1 始まり・
    /// 永続化しない）。色は常に Gray。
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

    /// タグの一時／通常を切り替える。該当 ID が無ければ `false`。
    ///
    /// 現在値と同じ値を渡しても `true`（「切り替わったか」ではなく「反映できたか」を返す）。
    /// `false` へ渡す（＝一時タグを通常へ昇格する）と、次回の保存で定義・付与・自動付与
    /// ルールが `tags.toml` に載るようになる。
    pub fn set_temporary(&self, id: &TagId, temporary: bool) -> bool {
        let mut guard = self.lock();
        let Some(tag) = guard.tags.iter_mut().find(|t| &t.id == id) else {
            return false;
        };
        tag.temporary = temporary;
        true
    }

    /// 表示名と色を差し替える。該当 ID が無ければ `false`。
    ///
    /// ID は変えないので、付与表には一切触らない（改名で付与が迷子にならない）。
    pub fn update(&self, id: &TagId, name: &str, color: TagColor) -> bool {
        let mut guard = self.lock();
        let Some(tag) = guard.tags.iter_mut().find(|t| &t.id == id) else {
            return false;
        };
        tag.name = name.trim().to_string();
        tag.color = color;
        true
    }

    /// タグを削除する。**そのタグの付与も自動付与ルールもすべて落とす**。該当 ID が無ければ
    /// `false`。
    ///
    /// 付与を残すと、`tags.toml` に参照先の無い ID が溜まり続ける。表示側は定義の無い ID を
    /// 読み飛ばすので画面上は消えたように見え、残骸に気づく機会が無い。ルールを残さないのも
    /// 同じ理由——番号は再利用しないので、残したところで二度と効かない。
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

    /// 付与も自動付与ルールも 1 件も無いか。
    ///
    /// 行の装飾（`TagDecorator`）は可視行ごと・再描画ごとに走る。どちらも無いあいだは
    /// 正規 URL を組む前にここで落として、タグを使っていない利用者に一切のコストを掛けない
    /// ための入口。**ルールも数えるのは、付与が 0 件でもルールだけでタグが出るため**（#1455）。
    pub fn is_empty(&self) -> bool {
        let no_assignments = self.lock().assignments.is_empty();
        no_assignments && !self.has_rules()
    }

    /// 付与されているアイテムの正規 URL を返す（順序は不定）。
    ///
    /// 横断集約ビュー（#1318）の供給元。P1 では削除の後始末の検査にだけ使う。
    pub fn items_with(&self, id: &TagId) -> Vec<String> {
        let guard = self.lock();
        guard
            .assignments
            .iter()
            .filter(|(_, ids)| ids.contains(id))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// 付与表が持つすべてのキー（順序は不定）。
    ///
    /// 残骸の掃除（#1319）が走査元に使う。実体が消えたキーを探すのはここから始まる。
    pub fn assigned_keys(&self) -> Vec<String> {
        self.lock().assignments.keys().cloned().collect()
    }

    /// `key` に付いているタグ ID を**付与順**で返す。付いていなければ空。
    ///
    /// [`TagStore::tags_for`] とは別物。あちらは表示のために定義順の [`Tag`] を返し、定義から
    /// 消えた ID を落とす。追従（#1319）が要るのは「この操作で何を動かしたか」の控えで、
    /// 落とすと Undo で戻す対象が欠ける。
    pub fn assigned_ids(&self, key: &str) -> Vec<TagId> {
        self.lock()
            .assignments
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    /// `ids` をまとめて付与する。既に付いている ID と定義の無い ID は飛ばし、1 つでも付いたら
    /// `true`。付与済みの並びは保ち、新しい ID を末尾へ足す。
    ///
    /// 追従（#1319）は宛先の既存の付与を**消さない**。上書きコピーで宛先に既にタグが付いて
    /// いたとき、出所のタグで置き換えると利用者が宛先へ付けたタグが黙って消える。
    pub fn assign_all(&self, key: &str, ids: &[TagId]) -> bool {
        let mut guard = self.lock();
        let known: Vec<TagId> = guard.tags.iter().map(|t| t.id.clone()).collect();
        // 付けられる ID が 1 つも無いなら、空のキーを作らずに抜ける（`entry` は挿してしまう）。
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

    /// `ids` をまとめて解除する。空になったキーは持たない。1 つでも外れたら `true`。
    pub fn unassign_all(&self, key: &str, ids: &[TagId]) -> bool {
        let mut guard = self.lock();
        let Some(entry) = guard.assignments.get_mut(key) else {
            return false;
        };
        let before = entry.len();
        entry.retain(|i| !ids.contains(i));
        let changed = entry.len() != before;
        // 空のキーは残さない（保存のたびに空エントリが増えるのを防ぐ）。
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
        // 並びは**定義順**にする。付与した順にすると、同じタグの組でもアイテムごとに
        // バッジの並びが変わって、一覧を眺めたときに同じ状態だと読み取れない。
        guard
            .tags
            .iter()
            .filter(|t| ids.contains(&t.id))
            .cloned()
            .collect()
    }

    /// 手動付与と自動付与ルール（#1455）を合わせて返す。
    ///
    /// ルールの評価は**ロックを離してから**行う。行の装飾は可視行ごと・再描画ごとに走るので、
    /// ここで握ったままだと、スクロール中は付け外しも保存も待たされる。
    fn tags_for_item(
        &self,
        key: &str,
        scope: Option<&str>,
        item: &FileItem,
        metadata: &dyn Fn() -> Option<MetadataSortValues>,
    ) -> Vec<Tag> {
        let rules = self.rule_set();
        if rules.is_empty() {
            return self.tags_for(key); // ルールが無いなら付与表だけ（既定実装と同じ道）。
        }
        let from_rules = rules.tags_for(scope, item, metadata);
        let guard = self.lock();
        let assigned = guard.assignments.get(key);
        // 並びは**定義順**。手動とルールで別の並びにすると、同じタグの組でも「どちらで
        // 付いたか」によってバッジと「タグ」列の順序が変わり、一覧として読めなくなる。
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
            return false; // 定義の無いタグは付けない。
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
        // 空のキーは残さない（保存のたびに空エントリが増えるのを防ぐ）。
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

    /// `KEY` が指す `a.txt` の行。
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

        // 改名しても付与は残る（付与表が持つのは ID で、名前ではない）。
        let tags = mgr.tags_for(KEY);
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "完了");
        assert_eq!(tags[0].color, TagColor::Green);
    }

    /// 削除した番号を再利用すると、`tags.toml` に残った古い ID が新しいタグとして蘇る。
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

    /// 再起動を跨いでも番号は戻らない。カウンターを保存せず「現存する最大 + 1」で都度求める
    /// 実装だと、最大 ID のタグを消して保存・読み込みした時点で番号が空き、再利用される。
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
        assert!(!mgr.assign(KEY, &red), "2 度目の付与は変化なし");
        assert!(mgr.unassign(KEY, &red));
        assert!(!mgr.unassign(KEY, &red), "付いていない解除は変化なし");
    }

    /// 空になった付与キーを残すと、付けて外すたびに `tags.toml` が育つ。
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

    /// タグを消したら、そのタグの付与も残らない。残すと参照先の無い ID が溜まり続け、
    /// 表示側は読み飛ばすので気づけない。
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

    /// バッジの並びは**定義順**。付与順にすると、同じタグの組でもアイテムごとに並びが変わる。
    #[test]
    fn tags_for_returns_definition_order_not_assignment_order() {
        let (mgr, red, blue) = manager_with_two_tags();
        // 後から定義した blue を先に付ける。
        mgr.assign(KEY, &blue);
        mgr.assign(KEY, &red);

        let ids: Vec<_> = mgr.tags_for(KEY).into_iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![red, blue]);
    }

    /// 追従（#1319）の控えは**付与順**で取る。定義順の [`TagStore::tags_for`] と違い、
    /// 定義から消えた ID も落とさない——落とすと Undo で戻す対象が欠ける。
    #[test]
    fn assigned_ids_keeps_the_assignment_order() {
        let (mgr, red, blue) = manager_with_two_tags();
        // 後から定義した blue を先に付ける。
        mgr.assign(KEY, &blue);
        mgr.assign(KEY, &red);
        assert_eq!(mgr.assigned_ids(KEY), vec![blue.clone(), red.clone()]);
        // 表示側は定義順（並びが違うことをここで固定する）。
        let shown: Vec<_> = mgr.tags_for(KEY).into_iter().map(|t| t.id).collect();
        assert_eq!(shown, vec![red, blue]);
    }

    /// 追従は宛先の既存の付与を**消さない**。置き換える形にすると、上書きコピーで宛先へ
    /// 付けていたタグが黙って消える。
    #[test]
    fn assign_all_merges_into_the_destinations_existing_tags() {
        let (mgr, red, blue) = manager_with_two_tags();
        mgr.assign(KEY, &blue);
        assert!(mgr.assign_all(KEY, std::slice::from_ref(&red)));
        assert_eq!(mgr.assigned_ids(KEY), vec![blue, red.clone()]);
        // 既に付いている ID だけなら変化なし。
        assert!(!mgr.assign_all(KEY, &[red]));
    }

    /// 定義の無い ID しか渡されなかったときに、空のキーを作らない。作ると
    /// `unassign_all` を通らないまま `tags.toml` に空エントリが残る。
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
        // 付いていない ID の解除は変化なし。
        assert!(!mgr.unassign_all(KEY, &[red]));
    }

    /// 手編集された `tags.toml` の生パスも、読み込み時に正規 URL へ揃える。揃えないと
    /// 「付いているのに引けない」状態になる。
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
        // 保存へ書き戻る側も正規化済み。
        assert!(mgr.snapshot().assignments.contains_key(&canonical));
    }

    /// 定義に無い ID は読み込み時に落とす。残すと、定義だけ手で消したときに付与表が育ち続ける。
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

    /// 定義に無い ID **しか**無かったキーは、空のまま残さない。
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

    /// 同じ ID の定義が 2 つある `tags.toml` は先勝ちで畳む。畳まないと、どちらが効くかが
    /// 引き方（`tags()` の順 / `tags_for` の filter）に依存して食い違う。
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

    /// 読み込み後に作るタグの ID が、読み込んだ ID と衝突しない。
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

    // ---- 自動付与ルール（#1455）----

    /// ルール由来のタグは実効の一覧に出るが、**付与表には入らない**。入れてしまうと、
    /// ルールを直しても古い付与が残り、移動の追従や掃除まで巻き込む。
    #[test]
    fn a_rule_grants_a_tag_without_touching_the_assignment_table() {
        let (mgr, red, _blue) = manager_with_two_tags();
        mgr.set_rules(vec![rule(&red, "*.txt")]);

        assert_eq!(
            names(&mgr.tags_for_item(KEY, Some(KEY), &item(), &|| None)),
            vec!["作業中"]
        );
        assert!(mgr.tags_for(KEY).is_empty(), "付与表は空のまま");
        assert!(mgr.assigned_keys().is_empty());
        assert!(mgr.items_with(&red).is_empty(), "集約ビューには出ない");
    }

    /// 手動付与とルールは合流し、並びは**定義順**。付与の由来で並びが変わると、同じタグの
    /// 組でも行ごとにバッジの順序が違って見える。
    #[test]
    fn manual_and_rule_tags_merge_in_definition_order() {
        let (mgr, red, blue) = manager_with_two_tags();
        mgr.assign(KEY, &blue); // 定義順では 2 番目のタグを先に手で付ける
        mgr.set_rules(vec![rule(&red, "*.txt")]);

        assert_eq!(
            names(&mgr.tags_for_item(KEY, Some(KEY), &item(), &|| None)),
            vec!["作業中", "あとで読む"]
        );
    }

    /// 手動でもルールでも同じタグが付いたときは 1 つに畳む。畳まないとバッジが二重に描かれる。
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

    /// 定義に無いタグを指すルールは受け付けない。受け付けると `tags.toml` にけっして効かない
    /// ルールが溜まる（番号は再利用しないので、後から復活することもない）。
    #[test]
    fn a_rule_pointing_at_an_unknown_tag_is_dropped() {
        let (mgr, _red, _blue) = manager_with_two_tags();
        mgr.set_rules(vec![rule(&TagId::new("t99"), "*.txt")]);
        assert!(mgr.rules().is_empty());
    }

    /// タグを消したら、そのタグを配るルールも消える。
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
            "消したタグはもう配られない"
        );
    }

    /// 読み込みでも定義に無いタグのルールは落とす（手編集された `tags.toml` の受け口）。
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

    /// 読み込みでも前処理が組み直される。組み直さないと、起動直後だけルールが効かない。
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

    /// 装飾器の早期打ち切り（`is_empty`）はルールも数える。付与が 0 件でもルールだけで
    /// タグが出るので、付与だけを見て抜けるとルールがまったく効かない。
    #[test]
    fn is_empty_accounts_for_rules() {
        let (mgr, red, _blue) = manager_with_two_tags();
        assert!(mgr.is_empty(), "付与もルールも無い");

        mgr.set_rules(vec![rule(&red, "*.txt")]);
        assert!(!mgr.is_empty());
        assert!(mgr.has_rules());
    }

    /// 無効なルールと条件の無いルールは「評価すべきルール」に数えない。数えると、効かない
    /// ルールを 1 つ置いただけで早期打ち切りが外れる。
    #[test]
    fn rules_that_cannot_match_are_not_counted() {
        let (mgr, red, _blue) = manager_with_two_tags();
        mgr.set_rules(vec![
            TagRule::new(red.clone(), "*.txt", "", false),
            TagRule::new(red, "", "", true),
        ]);
        assert_eq!(mgr.rules().len(), 2, "保存はされる");
        assert!(!mgr.has_rules(), "評価はされない");
        assert!(mgr.is_empty());
    }

    /// スナップショットはルールも運ぶ（`tags.toml` への往復口）。
    #[test]
    fn the_snapshot_carries_the_rules() {
        let (mgr, red, _blue) = manager_with_two_tags();
        mgr.set_rules(vec![rule(&red, "*.txt")]);
        assert_eq!(mgr.snapshot().rules.len(), 1);
    }

    // ---- 一時タグ（#1769）----

    /// 一時タグの定義・その付与・そのタグを指すルールは、保存用の `snapshot` から漏れない。
    /// 同じキーに通常タグと一時タグの両方が付いていれば、通常タグだけが残る。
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
            "一時タグの定義は保存へ乗らない"
        );
        let assigned = snap.assignments.get(KEY).cloned().unwrap_or_default();
        assert_eq!(assigned, vec![red], "通常タグの付与だけ残る");
        assert!(
            snap.rules.iter().all(|r| r.tag != temp.id),
            "一時タグを指すルールは保存へ乗らない"
        );
    }

    /// 一時タグが使った番号は、保存 → 再読み込みの後も再利用されない。再利用すると、
    /// タブや履歴に残った `tag://t7` のような古い参照が別のタグを指してしまう。
    #[test]
    fn temporary_tag_number_is_not_reused_after_reload() {
        let mgr = TagManager::new();
        let temp = mgr.create_temporary(&[KEY.to_string()]).unwrap();

        let reloaded = TagManager::new();
        reloaded.load_state(mgr.snapshot());
        let created = reloaded.create("通常", TagColor::Blue).id;
        assert_ne!(created, temp.id);
    }

    /// キーが空なら何も作らない（カウンターも進めない）。
    #[test]
    fn create_temporary_with_no_keys_creates_nothing() {
        let mgr = TagManager::new();
        assert!(mgr.create_temporary(&[]).is_none());
        assert!(mgr.tags().is_empty());
    }

    /// 作るたびに別の一時タグになる（自動採番名の番号そのものは `fl!` 越しなので下記の理由で見ない）。
    ///
    /// `fl!` は `LOADER` 未初期化のテスト環境ではキー名（引数展開前）を返すので、名前の
    /// 完全一致では固定できない。ID が別で、どちらも一時タグであることを確認する。
    #[test]
    fn each_temporary_set_is_a_distinct_tag() {
        let mgr = TagManager::new();
        let first = mgr.create_temporary(&[KEY.to_string()]).unwrap();
        let second = mgr
            .create_temporary(&["file:///C:/work/b.txt".to_string()])
            .unwrap();
        assert_ne!(first.id, second.id, "別のタグとして作られる");
        assert!(first.temporary);
        assert!(second.temporary);
    }

    /// `set_temporary(false)` で通常タグへ昇格すると、以後の `snapshot` に定義と付与が出る。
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
