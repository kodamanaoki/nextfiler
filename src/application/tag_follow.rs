//! ファイル操作へのタグ追従（#1319）。
//!
//! タグの付与先は正規 URL（#1317）なので、実体を動かすとキーが変わる。追従させないと
//! 「整理したらタグが全部外れた」になり、タグを付ける動機そのものが失われる。
//!
//! # 実績で確定する
//!
//! 追従は**投入時に組み、完了時に実績と突き合わせて適用する**（[`TagFollowPlan`]）。投入時に
//! 確定させられないのは、宛先の名前がワーカー側で決まるから——一意名の解決（`a (2).txt`）も
//! 部分失敗もそこで起きる。投入した一覧をそのまま信じると、作られなかった宛先へタグが移る
//! （#1079 / #935 / #1427 と同じ「実績で確定する」型）。
//!
//! # 逆向きは導出し直さない
//!
//! Undo / Redo の投入経路（`UndoController::submit_reverse` / `submit_forward`）は前向きの
//! 合流点（`submit_transfer` など）を**通らない**。そこで逆向きの導出をもう一度書くと、
//! 経路の数だけ取りこぼしが再発する。代わりに、前向きで実際に動かした対を
//! [`TagKeyChange`] として履歴の 1 段（`HistoryEntry`）へ載せ、Undo は
//! [`TagKeyChange::revert`] を適用するだけにしてある——逆適用に FS の形の知識が要らない。
//!
//! # フォルダーは配下ごと動く
//!
//! フォルダーを 1 つ動かすだけで配下の付与すべてが対象になる。実体を列挙する必要は無く、
//! 付与表（`tags.toml` の中身＝小さい）を走査して接頭辞で拾えばよい。
//!
//! # 展開する転送は配置から出所キーを組み直す
//!
//! 降下集約（`Descend::Flatten`、#1984）と引き上げ（`Descend::Lift`、#1439）は
//! `group_transfer_items` の前で選択項目を配下の子へ展開するので、実績（`outcome`）の `src`
//! は投入時の一覧（[`TagFollowPlan::Transfer`] の `sources`）に無い。取りこぼすと、引き上げた
//! 子や畳んだファイルに付いていたタグが旧ロケーションに残ったまま、移動後は見えなくなる
//! （PR#2070 レビュー）。展開時の配置（[`DescendedPlacement::origin`] と
//! [`DescendedPlacement::top_src`]）から子の出所キーを組み、投入時の表と結び付ける
//! （[`descended_source_key`]）。`origin` が `None`（一覧が所在を載せていた場合など、
//! #2033 の「導けない」）の項目はここでも対象外のまま。

use crate::application::navigator::{
    is_key_at_or_under, rebase_identity_key, renamed_identity_key, transferred_identity_key,
};
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::DescendedPlacement;
use crate::domain::tag::TagId;
use crate::domain::virtual_path::VirtualPath;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 1 つの操作がタグの付与へ加えた変更 1 件（#1319）。
///
/// 履歴の 1 段が**実績として**持つ。Undo は [`revert`](Self::revert) したものを適用する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagKeyChange {
    /// 付け替え（移動 / リネーム）。出所の付与は消える。
    Moved {
        from: String,
        to: String,
        tags: Vec<TagId>,
    },
    /// 複写（コピー / 複製）。出所の付与はそのまま残る。
    Copied { to: String, tags: Vec<TagId> },
    /// 消去（恒久削除 / 残骸の掃除）。
    Forgotten { key: String, tags: Vec<TagId> },
}

impl TagKeyChange {
    /// この変更を打ち消す変更。
    ///
    /// **全域関数**にしてあるのが要点で、Undo 側は種別ごとの分岐を持たない。動かした対を
    /// そのまま覚えているので、逆向きのキーを導出し直す必要も無い。
    pub fn revert(&self) -> Self {
        match self {
            Self::Moved { from, to, tags } => Self::Moved {
                from: to.clone(),
                to: from.clone(),
                tags: tags.clone(),
            },
            Self::Copied { to, tags } => Self::Forgotten {
                key: to.clone(),
                tags: tags.clone(),
            },
            Self::Forgotten { key, tags } => Self::Copied {
                to: key.clone(),
                tags: tags.clone(),
            },
        }
    }

    /// ストアへ適用する。1 つでも付与が変われば `true`（呼び出し側の保存・再描画の判断に使う）。
    ///
    /// 定義から消えたタグは [`TagManager::assign_all`] が黙って飛ばす。操作と Undo の間に
    /// タグそのものを消した場合で、消えたタグが蘇らないのが正しい。
    pub fn apply(&self, store: &TagManager) -> bool {
        match self {
            Self::Moved { from, to, tags } => {
                let removed = store.unassign_all(from, tags);
                // 付け替えは「外して付ける」。付ける側だけが効くこともある（出所の付与が
                // 別経路で先に消えていた場合）ので、変化の有無は両方の OR で見る。
                store.assign_all(to, tags) || removed
            }
            Self::Copied { to, tags } => store.assign_all(to, tags),
            Self::Forgotten { key, tags } => store.unassign_all(key, tags),
        }
    }
}

/// 変更列をまとめて適用する。1 件でも変化があれば `true`。
pub fn apply_all(store: &TagManager, changes: &[TagKeyChange]) -> bool {
    changes.iter().fold(false, |acc, c| c.apply(store) | acc)
}

/// 変更列を打ち消す（Undo）。適用順の逆で戻す。
pub fn revert_all(store: &TagManager, changes: &[TagKeyChange]) -> bool {
    changes
        .iter()
        .rev()
        .fold(false, |acc, c| c.revert().apply(store) | acc)
}

/// 出所の FS 境界パス → その項目の同一性キー（#2069）。境界形へ落とす**前**の値から組む。
pub type TagSourceKeys = HashMap<PathBuf, String>;

/// 投入時に組み、完了時に実績と突き合わせて適用する追従計画（#1319）。
///
/// 出所側のキーは**投入時に、境界形へ落とす前の値から**しか導けない（一覧のカレントを見ないと
/// `sftp://host/...` のような正規 URL を組めず、完了通知が返す FS 境界パスからは復元できない）。
/// 宛先側は逆に**完了時にしか確定しない**。両端の材料が別の時点にあるので、計画という形で
/// 橋渡しする。
#[derive(Debug, Clone)]
pub enum TagFollowPlan {
    /// コピー / 移動。実績の `(出所, 宛先)` 対から宛先キーを組む。
    Transfer {
        is_move: bool,
        /// 宛先ロケーション。FS 境界パスではなく**正規 URL を組める側**を持つ。
        dest_dir: VirtualPath,
        /// 出所の FS 境界パス → その項目の同一性キー。実績は出所の境界パスで返るので、
        /// 突き合わせのキーはこちら。
        sources: HashMap<PathBuf, String>,
        /// 階層再現（#1645）の配置。出所の境界パス → 宛先の下へ切ったセグメント列。
        /// 通さないと**追従だけが黙って平坦化する**。
        rel_dirs: HashMap<PathBuf, Vec<String>>,
    },
    /// 単一リネーム。実績を持たない操作なので、成功をもってこの 1 件が確定する。
    Rename { key: String, new_name: String },
    /// 一括リネーム（#935）。実績の `(旧パス, 新パス)` 対のうち、投入した項目に現れたものだけ
    /// を適用する（途中キャンセル・部分失敗で残りへ触らない）。
    BatchRename {
        /// 出所の FS 境界パス → その項目の同一性キー。
        sources: HashMap<PathBuf, String>,
    },
    /// 恒久削除。**実際に消えた項目**の付与を落とす（#1764）。ごみ箱送りはここへ来ない
    /// ——あちらは「退避」で、復元（Undo でも Explorer からでも）したときにタグが残って
    /// いるべきだから。
    ///
    /// 成功だけを条件にすると、部分失敗で**消えた側のタグが残る**。逆に部分失敗でも全件
    /// 落とすと、**実体は在るのにタグだけ黙って消える**。成功は「投入した全件を消した」と
    /// いう契約なのでそのまま全件、失敗のときだけ実績で絞る。突き合わせのキーは実績と同じ
    /// FS 境界パス（`BatchRename` と同型）。
    Forget {
        /// 消えた項目の FS 境界パス → その項目の同一性キー。
        sources: HashMap<PathBuf, String>,
    },
}

impl TagFollowPlan {
    /// 転送の計画を、**ジョブへ渡すのと同じ項目列**から組む（#1319）。
    ///
    /// 出所キーも配置（`rel_dir`）もここでしか導かない。呼び出し側に組み立てさせると、
    /// 同じ材料から 2 度導く形になって片方だけ更新し忘れる（#1645 で実際に踏んだ）。
    ///
    /// `tag_keys` は境界形へ落とす前に確定した表（`TagController::transfer_tag_keys`）。
    /// 境界パスから導き直してはいけない（#2069）。
    pub fn from_transfer_sources(
        is_move: bool,
        sources: &[crate::domain::file_system::TransferSource],
        dest_dir: VirtualPath,
        tag_keys: TagSourceKeys,
    ) -> Self {
        Self::Transfer {
            is_move,
            dest_dir,
            sources: tag_keys,
            rel_dirs: sources
                .iter()
                .filter(|s| !s.rel_dir.is_empty())
                .map(|s| (s.path.clone(), s.rel_dir.clone()))
                .collect(),
        }
    }

    /// 計画が 1 件も対象を持たないか。空なら登録しない（完了時の突き合わせが無駄になる）。
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Transfer { sources, .. }
            | Self::BatchRename { sources }
            | Self::Forget { sources } => sources.is_empty(),
            Self::Rename { key, .. } => key.is_empty(),
        }
    }

    /// 実績（`TransferUndoInfo`）を持たない操作か。
    ///
    /// 持つ操作は**実績のぶんだけ**追う（成否に関わらず。部分失敗でも実際に動いたものは
    /// 動いている）。持たない操作は確定材料が成否しかないので、**成功したときだけ**適用する。
    /// 実績を持たない操作か。持たないものだけ、成功をもって適用を決める。
    ///
    /// `Forget` はここに含めない（#1764）——恒久削除は実績（どれが消えたか）を返すように
    /// なったので、部分失敗でも消えた分だけを落とせる。
    fn needs_success(&self) -> bool {
        matches!(self, Self::Rename { .. })
    }

    /// 完了した操作の実績と突き合わせ、実際に適用すべき変更列を組む。
    ///
    /// `outcome` はジョブが報告した `(出所, 宛先)` の対（`TransferUndoInfo::items`）、`deleted`
    /// は**実際に消えたトップレベル項目**（`TransferUndoInfo::deleted_paths`、#1764）。実績を
    /// 持つ操作でそこに現れなかった項目には触らない——投入した一覧で代用すると、作られな
    /// かった宛先へタグが移り、実在するほうからは消える。削除も同じで、消えていない項目の
    /// 付与を落とすと**実体は在るのにタグだけ黙って消える**。
    pub fn resolve(
        &self,
        store: &TagManager,
        success: bool,
        outcome: &[(PathBuf, PathBuf)],
        deleted: &[PathBuf],
        descended: &HashMap<PathBuf, DescendedPlacement>,
    ) -> Vec<TagKeyChange> {
        if self.needs_success() && !success {
            return Vec::new();
        }
        // 付与表の走査は 1 操作につき 1 回。項目ごとに引き直すと項目数 × 付与数になる。
        let keys = store.assigned_keys();
        match self {
            Self::Transfer {
                is_move,
                dest_dir,
                sources,
                rel_dirs,
            } => {
                let mut changes = Vec::new();
                for (src, dest) in outcome {
                    let from = match sources.get(src) {
                        Some(from) => from.clone(),
                        // 展開（#1984 / #1439）で子へ分かれた項目。配置から出所キーを組み直す。
                        None => match descended_source_key(sources, descended, src) {
                            Some(key) => key,
                            None => continue, // 導けない（一覧が所在を載せていた等）は対象外。
                        },
                    };
                    let rel = rel_dirs.get(src).map(Vec::as_slice).unwrap_or(&[]);
                    let Some(to) = transferred_identity_key(dest_dir, rel, dest) else {
                        continue; // 宛先の同一性キーを導けない（フラット ID のクラウド）。
                    };
                    changes.extend(subtree_changes(store, &keys, &from, &to, *is_move));
                }
                changes
            }
            Self::Rename { key, new_name } => {
                let Some(to) = renamed_identity_key(key, new_name) else {
                    return Vec::new();
                };
                subtree_changes(store, &keys, key, &to, true)
            }
            Self::BatchRename { sources } => {
                let mut changes = Vec::new();
                for (old, new) in outcome {
                    let Some(from) = sources.get(old) else {
                        continue;
                    };
                    let Some(new_name) = new.file_name().map(|n| n.to_string_lossy().to_string())
                    else {
                        continue;
                    };
                    let Some(to) = renamed_identity_key(from, &new_name) else {
                        continue;
                    };
                    changes.extend(subtree_changes(store, &keys, from, &to, true));
                }
                changes
            }
            Self::Forget { sources } => {
                // **`Ok` は「投入した全件を消した」という契約**（`DeleteOutcome::from_progress`
                // と同じ規則）。成功したときに実績を数え直すと、実績を載せない経路で
                // 消えた項目のタグが残る。失敗したときだけ、消えたと言えるものへ絞る。
                let targets: Vec<&String> = if success {
                    sources.values().collect()
                } else {
                    deleted
                        .iter()
                        .filter_map(|path| sources.get(path))
                        .collect()
                };
                targets
                    .into_iter()
                    .flat_map(|target| forget_subtree(store, &keys, target))
                    .collect()
            }
        }
    }
}

/// 展開（`Descend::Flatten` / `Descend::Lift`）で子へ分かれた項目の出所キーを、投入時の表
/// （`sources`）と展開時の配置（`descended`）から組む（PR#2070 レビュー）。導けなければ `None`。
///
/// `src` は実績（`outcome`）の出所——投入した項目そのものではなく、展開後の子の FS 境界パス。
/// `descended` からその配置を引き、[`DescendedPlacement::top_src`] で投入時のキーへ結び付ける。
fn descended_source_key(
    sources: &HashMap<PathBuf, String>,
    descended: &HashMap<PathBuf, DescendedPlacement>,
    src: &Path,
) -> Option<String> {
    let placement = descended.get(src)?;
    let top_key = sources.get(&placement.top_src)?;
    if matches!(
        VirtualPath::from_string(top_key),
        VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. }
    ) {
        // フラット ID のクラウドは、子自身の境界パス（`gdrive://{id}` 形）が既にその項目
        // 自身を指す。祖先を連ねる必要が無い（[`identity_key_of`] と同じ規則）。
        // **`origin` は見ない**——Google Drive は名前に `/` を置けるので `origin_of` が
        // `None` を返す子があるが、キーは名前と無関係に確定する（PR#2070 再レビュー）。
        //
        // [`identity_key_of`]: crate::application::navigator::identity_key_of
        return Some(VirtualPath::from_string(&src.to_string_lossy()).to_canonical_url());
    }
    let origin = placement.origin.as_ref()?;
    // `origin.rel_dir` の先頭はトップレベル項目自身の実名——`top_key` が既にその項目を
    // 指しているので飛ばし、2 番目以降のセグメントと `origin.name` を継ぐ。
    let mut target = VirtualPath::from_string(top_key);
    for seg in origin.rel_dir.iter().skip(1) {
        target = target.join(seg)?;
    }
    Some(target.join(&origin.name)?.to_canonical_url())
}

/// `from` とその配下の付与を `to` の下へ動かす（`is_move`）／複写する変更を組む。
///
/// `keys` は付与表の全キー（1 操作につき 1 回だけ取る）。`from` にも配下にも付与が無ければ空。
fn subtree_changes(
    store: &TagManager,
    keys: &[String],
    from: &str,
    to: &str,
    is_move: bool,
) -> Vec<TagKeyChange> {
    if from == to {
        return Vec::new(); // 同じ場所への転送（名前も変わらない）。動かすものが無い。
    }
    keys.iter()
        .filter(|key| is_key_at_or_under(key, from))
        .filter_map(|key| {
            let dest = rebase_identity_key(key, from, to)?;
            let tags = store.assigned_ids(key);
            if tags.is_empty() {
                return None;
            }
            Some(if is_move {
                TagKeyChange::Moved {
                    from: key.clone(),
                    to: dest,
                    tags,
                }
            } else {
                TagKeyChange::Copied { to: dest, tags }
            })
        })
        .collect()
}

/// `target` とその配下の付与を落とす変更を組む。
fn forget_subtree(store: &TagManager, keys: &[String], target: &str) -> Vec<TagKeyChange> {
    keys.iter()
        .filter(|key| is_key_at_or_under(key, target))
        .filter_map(|key| {
            let tags = store.assigned_ids(key);
            (!tags.is_empty()).then(|| TagKeyChange::Forgotten {
                key: key.clone(),
                tags,
            })
        })
        .collect()
}

/// 出所の項目列から「FS 境界パス → 同一性キー」の表を組む（#1319）。
///
/// 使えるのは**行の値が境界形へ落ちていない一覧**（書庫からの取り出し・複製・単一/一括
/// リネーム）と、`None`＝外部ローカルパス（外部ドロップ・`CF_HDROP`・完了一覧からの再試行）
/// だけ。**境界形へ落とす経路**（`selection_transfer_sources` を通る転送 / 削除、ツリー由来の
/// クリップボード・登録フォルダー転送）はここを使わず `TagController::transfer_tag_keys` を
/// 使う——落とした値からは戻せない（#2069）。
///
/// `entries` は `(FS 境界パス, 表示名)`。**ジョブへ渡すのと同じ項目列**から組むこと——
/// 一覧の `FileItem` を別途引き直すと、同じ材料から 2 度導く形になり片方だけ古くなる（#1645）。
/// キーを導けない項目（セクション見出しの配下など）は落ちる。
///
/// `current` が `None` なのは、アプリの一覧を経由しない出所（外部ドロップ・クリップボードの
/// `CF_HDROP`）。項目パス自身をロケーションとして解釈する——これらはローカル物理パスなので、
/// 一覧を通した場合と同じキーになる。
pub fn source_keys<'a>(
    current: Option<&VirtualPath>,
    entries: impl IntoIterator<Item = (&'a Path, &'a str)>,
) -> HashMap<PathBuf, String> {
    entries
        .into_iter()
        .filter_map(|(path, name)| {
            let key = match current {
                Some(listing) => {
                    crate::application::navigator::identity_key_of(listing, name, path)?
                }
                None => VirtualPath::from_string(&path.to_string_lossy()).to_canonical_url(),
            };
            Some((path.to_path_buf(), key))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::tag::TagColor;

    fn physical(p: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(p))
    }

    fn url(p: &str) -> String {
        physical(p).to_canonical_url()
    }

    /// 2 タグを定義し、`assignments` の各キーへ最初のタグを付けたストア。
    fn store_with(assigned: &[&str]) -> (TagManager, TagId, TagId) {
        let store = TagManager::new();
        let red = store.create("作業中", TagColor::Red).id;
        let blue = store.create("あとで読む", TagColor::Blue).id;
        for key in assigned {
            store.assign_all(key, std::slice::from_ref(&red));
        }
        (store, red, blue)
    }

    fn transfer(is_move: bool, dest: &str, srcs: &[(&str, &str)]) -> TagFollowPlan {
        TagFollowPlan::Transfer {
            is_move,
            dest_dir: physical(dest),
            sources: srcs
                .iter()
                .map(|(path, key)| (PathBuf::from(path), (*key).to_string()))
                .collect(),
            rel_dirs: HashMap::new(),
        }
    }

    fn outcome(pairs: &[(&str, &str)]) -> Vec<(PathBuf, PathBuf)> {
        pairs
            .iter()
            .map(|(a, b)| (PathBuf::from(a), PathBuf::from(b)))
            .collect()
    }

    #[test]
    fn a_move_carries_the_tag_to_the_new_key() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = transfer(
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"D:\dst\a.txt")]),
            &[],
            &HashMap::new(),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![red]);
    }

    /// コピーは出所のタグを**残したまま**複製先にも付ける（Finder / DOpus と同じ挙動）。
    #[test]
    fn a_copy_tags_the_new_item_without_losing_the_source() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = transfer(
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"D:\dst\a.txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert_eq!(
            store.assigned_ids(&url(r"C:\work\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![red]);
    }

    /// 宛先の名前は**実績**から取る。一意名の解決（`a (2).txt`）はワーカー側で起きるので、
    /// 投入した名前で組むと存在しないキーへタグが移る。
    #[test]
    fn the_destination_name_comes_from_the_outcome_not_from_the_source() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = transfer(
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"D:\dst\a (2).txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\a (2).txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());
    }

    /// 実績に現れなかった項目（失敗・スキップ）へは触らない。投入した一覧をそのまま信じると、
    /// 作られなかった宛先へタグが移り、実在するほうからは消える。
    #[test]
    fn items_missing_from_the_outcome_keep_their_tags() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt"), &url(r"C:\work\b.txt")]);
        let plan = transfer(
            true,
            r"D:\dst",
            &[
                (r"C:\work\a.txt", &url(r"C:\work\a.txt")),
                (r"C:\work\b.txt", &url(r"C:\work\b.txt")),
            ],
        );

        // b.txt は失敗して実績に現れない。
        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"D:\dst\a.txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&url(r"C:\work\b.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\b.txt")).is_empty());
    }

    /// フォルダーを動かすと配下の付与ごと動く。1 件ずつの移動より起きやすい経路で、
    /// 「整理したらタグが全部外れた」の主犯。
    #[test]
    fn moving_a_folder_carries_the_tags_of_everything_under_it() {
        let (store, red, _) = store_with(&[
            &url(r"C:\work"),
            &url(r"C:\work\docs\a.txt"),
            &url(r"C:\work2\other.txt"),
        ]);
        let plan = transfer(true, r"D:\dst", &[(r"C:\work", &url(r"C:\work"))]);

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work", r"D:\dst\work")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\work")), vec![red.clone()]);
        assert_eq!(
            store.assigned_ids(&url(r"D:\dst\work\docs\a.txt")),
            vec![red.clone()]
        );
        // 名前が伸びただけの隣のフォルダーは巻き込まない。
        assert_eq!(store.assigned_ids(&url(r"C:\work2\other.txt")), vec![red]);
    }

    /// 階層再現（#1645）の配置を通す。通さないと追従だけが平坦化し、別フォルダーの同名
    /// ファイル 2 件が 1 つのキーへ集まって片方のタグが消える。
    #[test]
    fn the_recreated_hierarchy_is_carried_into_the_new_key() {
        let (store, red, _) = store_with(&[&url(r"C:\src\2024\a.txt")]);
        let plan = TagFollowPlan::Transfer {
            is_move: true,
            dest_dir: physical(r"D:\dst"),
            sources: [(
                PathBuf::from(r"C:\src\2024\a.txt"),
                url(r"C:\src\2024\a.txt"),
            )]
            .into(),
            rel_dirs: [(
                PathBuf::from(r"C:\src\2024\a.txt"),
                vec!["2024".to_string()],
            )]
            .into(),
        };

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\src\2024\a.txt", r"D:\dst\2024\a.txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\2024\a.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());
    }

    /// 集中複写 / 集中移動（#1479）で畳んだ名前にも追従する。**計画に欄を足す必要は無い**。
    ///
    /// 宛先キーの名前は [`transferred_identity_key`] が**実績の宛先パスから**採るので、
    /// 畳んだ名前はそこにもう入っている。`rel_dirs` を別に持っているのは、宛先ディレクトリを
    /// FS 境界パスでなく正規 URL の側から組み直すために**セグメント列だけ**が要るからで、
    /// 名前はそれとは別の経路で届く。
    ///
    /// 記録しておかないと、追従の欄を増やす向きで直そうとして同じ材料を 2 度導く形になる。
    ///
    /// [`transferred_identity_key`]: crate::application::navigator::transferred_identity_key
    #[test]
    fn a_folded_name_is_followed_without_a_field_of_its_own() {
        let (store, red, _) = store_with(&[&url(r"C:\src\2024\a.txt")]);
        let plan = TagFollowPlan::Transfer {
            is_move: true,
            dest_dir: physical(r"D:\dst"),
            sources: [(
                PathBuf::from(r"C:\src\2024\a.txt"),
                url(r"C:\src\2024\a.txt"),
            )]
            .into(),
            // 集中複写はサブフォルダーを切らない＝空のまま。
            rel_dirs: HashMap::new(),
        };

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\src\2024\a.txt", r"D:\dst\2024_a.txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\2024_a.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());
    }

    #[test]
    fn a_rename_moves_the_key_to_the_new_name() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = TagFollowPlan::Rename {
            key: url(r"C:\work\a.txt"),
            new_name: "b.txt".to_string(),
        };

        let changes = plan.resolve(&store, true, &[], &[], &HashMap::new());
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"C:\work\b.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
    }

    /// 一括リネーム（#935）は**実際に改名できた分だけ**。途中キャンセルで残った項目へ触ると、
    /// 画面上は旧名のままなのにタグだけ新名へ移る。
    #[test]
    fn a_batch_rename_follows_only_what_actually_got_renamed() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt"), &url(r"C:\work\b.txt")]);
        let plan = TagFollowPlan::BatchRename {
            sources: [
                (PathBuf::from(r"C:\work\a.txt"), url(r"C:\work\a.txt")),
                (PathBuf::from(r"C:\work\b.txt"), url(r"C:\work\b.txt")),
            ]
            .into(),
        };

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"C:\work\001.txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert_eq!(
            store.assigned_ids(&url(r"C:\work\001.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"C:\work\b.txt")), vec![red]);
    }

    /// 恒久削除の計画を組む。`entries` は `(FS 境界パス, 同一性キー)`。
    fn forget(entries: &[(&str, &str)]) -> TagFollowPlan {
        TagFollowPlan::Forget {
            sources: entries
                .iter()
                .map(|(path, key)| (PathBuf::from(path), (*key).to_string()))
                .collect(),
        }
    }

    /// 恒久削除は配下ごと落とす。
    #[test]
    fn a_permanent_delete_forgets_the_subtree() {
        let (store, _, _) = store_with(&[&url(r"C:\work"), &url(r"C:\work\docs\a.txt")]);
        let plan = forget(&[(r"C:\work", &url(r"C:\work"))]);

        let changes = plan.resolve(
            &store,
            true,
            &[],
            &[PathBuf::from(r"C:\work")],
            &HashMap::new(),
        );
        apply_all(&store, &changes);
        assert!(store.snapshot().assignments.is_empty());
    }

    /// **部分的にしか消えなかった恒久削除は、消えた分のタグだけを落とす**（#1764）。
    ///
    /// 以前はジョブ全体の成功を条件にしていたので、2 件のうち 1 件だけ消えた削除では
    /// **消えた側のタグが残った**（`changed_any` は「何かは消えた」までしか言わないので
    /// 判定材料にできなかった）。逆に成功へ賭けて全件落とすと、実体は在るのにタグだけ
    /// 黙って消える——だから実績（どれが消えたか）で絞る。
    #[test]
    fn a_partially_failed_permanent_delete_forgets_only_what_it_destroyed() {
        let (store, red, _) = store_with(&[&url(r"C:\work\gone.txt"), &url(r"C:\work\left.txt")]);
        let plan = forget(&[
            (r"C:\work\gone.txt", &url(r"C:\work\gone.txt")),
            (r"C:\work\left.txt", &url(r"C:\work\left.txt")),
        ]);

        // 1 件目は消えて 2 件目が失敗＝ジョブは Err。
        let changes = plan.resolve(
            &store,
            false,
            &[],
            &[PathBuf::from(r"C:\work\gone.txt")],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert!(
            store.assigned_ids(&url(r"C:\work\gone.txt")).is_empty(),
            "消えた側の付与は落とす"
        );
        assert_eq!(
            store.assigned_ids(&url(r"C:\work\left.txt")),
            vec![red],
            "残った側の付与は触らない"
        );
    }

    /// 1 件も消えていなければ何も落とさない（成功していても実績が無ければ触らない）。
    #[test]
    fn a_permanent_delete_that_destroyed_nothing_forgets_nothing() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = forget(&[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))]);

        let changes = plan.resolve(&store, false, &[], &[], &HashMap::new());
        apply_all(&store, &changes);
        assert_eq!(store.assigned_ids(&url(r"C:\work\a.txt")), vec![red]);
    }

    /// Undo は前向きの実績を打ち消すだけ。逆向きのキーを導出し直さないので、Undo/Redo の
    /// 投入経路が前向きの合流点を通らなくても取りこぼさない。
    #[test]
    fn reverting_a_move_puts_the_tag_back() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = transfer(
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"D:\dst\a.txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert!(revert_all(&store, &changes));
        assert_eq!(store.assigned_ids(&url(r"C:\work\a.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());

        // Redo（もう一度適用）で元へ戻る。
        apply_all(&store, &changes);
        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
    }

    /// コピーの Undo は複製先の付与だけを落とす。出所には触らない。
    #[test]
    fn reverting_a_copy_only_drops_the_new_items_tags() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = transfer(
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"D:\dst\a.txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        revert_all(&store, &changes);
        assert_eq!(store.assigned_ids(&url(r"C:\work\a.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());
    }

    /// 宛先に元から付いていたタグは、追従で消えない（上書きコピーで踏む）。
    #[test]
    fn the_destinations_own_tags_survive_the_follow() {
        let (store, red, blue) = store_with(&[&url(r"C:\work\a.txt")]);
        store.assign_all(&url(r"D:\dst\a.txt"), std::slice::from_ref(&blue));
        let plan = transfer(
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"D:\dst\a.txt")]),
            &[],
            &HashMap::new(),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![blue, red]);
    }

    /// 付与の無い項目の転送では、追従の対象が 1 件も出ない（保存も再描画も起こさない）。
    #[test]
    fn a_transfer_of_untagged_items_changes_nothing() {
        let (store, _, _) = store_with(&[]);
        let plan = transfer(
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\work\a.txt", r"D:\dst\a.txt")]),
            &[],
            &HashMap::new(),
        );
        assert!(changes.is_empty());
        assert!(!apply_all(&store, &changes));
    }

    /// 出所の項目列からキーを組む。合成一覧（`tag://{id}`）の行は項目パス自身がロケーション。
    #[test]
    fn source_keys_follow_the_listings_own_rules() {
        let local = physical(r"C:\work");
        let keys = source_keys(Some(&local), [(Path::new(r"C:\work\a.txt"), "a.txt")]);
        assert_eq!(
            keys.get(Path::new(r"C:\work\a.txt")).map(String::as_str),
            Some(url(r"C:\work\a.txt").as_str())
        );

        let aggregate = VirtualPath::from_string("tag://t1");
        let cross = source_keys(
            Some(&aggregate),
            [(Path::new("sftp://host/home/alice/a.txt"), "a.txt")],
        );
        // 接続型 FS の通常一覧: 項目パスは**境界形**なので、一覧のロケーションが無いと
        // キーを導けない。クリップボードがコピー時の一覧を覚えている理由がこれ
        // （`VirtualClipboardSource::listing`, PR #1775 レビュー P2）。
        let sftp = VirtualPath::from_string("sftp://host/remote");
        let with_listing = source_keys(Some(&sftp), [(Path::new("/remote/a.txt"), "a.txt")]);
        assert_eq!(
            with_listing
                .get(Path::new("/remote/a.txt"))
                .map(String::as_str),
            Some(
                sftp.join("a.txt")
                    .expect("配下を持つ場所")
                    .to_canonical_url()
                    .as_str()
            )
        );
        let without_listing = source_keys(None, [(Path::new("/remote/a.txt"), "a.txt")]);
        assert!(
            without_listing[Path::new("/remote/a.txt")].starts_with("file://"),
            "一覧が分からないと `file://` に化ける: {:?}",
            without_listing
        );

        // 合成一覧の行が持つのは正規 URL そのもの。往復で正規形（既定ポートの補完など）へ揃う。
        let canonical = VirtualPath::from_string("sftp://host/home/alice/a.txt").to_canonical_url();
        assert_eq!(
            cross
                .get(Path::new("sftp://host/home/alice/a.txt"))
                .map(String::as_str),
            Some(canonical.as_str())
        );
        assert!(canonical.starts_with("sftp://"), "{canonical}");
    }

    // ─── 展開する転送（#1984 / #1439）の出所キー（PR#2070 レビュー） ────────────

    /// 展開時の配置 1 件。`origin` は「戻し先から見た元の親の実名列」と「元の実名」、
    /// `top_src` は投入したトップレベル項目の FS 境界パス。
    fn descended_placement(
        top_src: &str,
        origin_rel: &[&str],
        origin_name: &str,
    ) -> DescendedPlacement {
        DescendedPlacement {
            dest_name: None,
            dest_rel_dir: Vec::new(),
            origin: Some(crate::domain::file_system::DescendOrigin {
                rel_dir: origin_rel.iter().map(|s| s.to_string()).collect(),
                name: origin_name.to_string(),
            }),
            top_src: PathBuf::from(top_src),
        }
    }

    /// 引き上げ（#1439）で親へ運ばれた子は、投入時の表に無くても配置から出所キーを組んで
    /// 追従する。
    ///
    /// 落ちる条件: 子を対象外にする（従来の `sources.get(src)` が無ければ `continue` する
    /// だけの実装）——引き上げた子に付いていたタグが旧ロケーションに残る。
    #[test]
    fn a_lifted_child_carries_its_tag_to_the_new_key() {
        let (store, red, _) = store_with(&[&url(r"C:\p\sub\a.txt")]);
        let plan = transfer(true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\p\sub\a.txt"),
            descended_placement(r"C:\p\sub", &["sub"], "a.txt"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\p\sub\a.txt", r"C:\p\a.txt")]),
            &[],
            &descended,
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\p\sub\a.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"C:\p\a.txt")), vec![red]);
    }

    /// 引き上げた子がフォルダーなら、その配下ごと追従する（`subtree_changes` が既に持つ
    /// 「配下ごと動く」規則が、展開由来のキーでも効くことの確認）。
    #[test]
    fn a_lifted_subfolder_carries_its_subtree() {
        let (store, red, _) = store_with(&[&url(r"C:\p\sub\inner\c.txt")]);
        let plan = transfer(true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\p\sub\inner"),
            descended_placement(r"C:\p\sub", &["sub"], "inner"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\p\sub\inner", r"C:\p\inner")]),
            &[],
            &descended,
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\p\sub\inner\c.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"C:\p\inner\c.txt")), vec![red]);
    }

    /// 降下集約（#1984）で畳んだ名前へ落ちたファイルも、配置から出所キーを組んで追従する。
    #[test]
    fn a_flattened_descendant_carries_its_tag_with_the_folded_name() {
        let (store, red, _) = store_with(&[&url(r"C:\proj\img\a\x.png")]);
        let plan = transfer(true, r"D:\out", &[(r"C:\proj\img", &url(r"C:\proj\img"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\proj\img\a\x.png"),
            descended_placement(r"C:\proj\img", &["img", "a"], "x.png"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\proj\img\a\x.png", r"D:\out\img_a_x.png")]),
            &[],
            &descended,
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\proj\img\a\x.png")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\img_a_x.png")), vec![red]);
    }

    /// `origin` が `None`（一覧が所在を載せていた等、#2033 の「導けない」）の展開項目は、
    /// 従来どおり対象外のまま——導けないものを既定の場所へ化けさせない（#1947）。
    #[test]
    fn a_descendant_without_an_origin_is_left_alone() {
        let (store, _, _) = store_with(&[&url(r"C:\p\sub\x.txt")]);
        let plan = transfer(true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\p\sub\x.txt"),
            DescendedPlacement {
                dest_name: None,
                dest_rel_dir: Vec::new(),
                origin: None,
                top_src: PathBuf::from(r"C:\p\sub"),
            },
        )]);

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[(r"C:\p\sub\x.txt", r"C:\p\x.txt")]),
            &[],
            &descended,
        );
        assert!(changes.is_empty());
    }

    /// フラット ID のクラウド（Google Drive）から降りて運んだ子は、`origin` が無くても追従する
    /// （PR#2070 再レビュー）。Google Drive は名前に `/` を置けるので `origin_of` が `None` を
    /// 返す子があるが、キーは子自身の id（`gdrive://{id}`）で名前と無関係に確定する。
    ///
    /// 落ちる条件: `origin` の有無をフラット ID の判定より先に見る（`/` を含む名前の子だけ
    /// 追従から漏れる）。
    #[test]
    fn a_flat_id_descendant_follows_even_without_an_origin() {
        let child_key = VirtualPath::from_string("gdrive://child1").to_canonical_url();
        let (store, red, _) = store_with(&[&child_key]);
        let top_key = VirtualPath::from_string("gdrive://top1").to_canonical_url();
        let plan = transfer(true, r"D:\out", &[("gdrive://top1", &top_key)]);
        let descended = HashMap::from([(
            PathBuf::from("gdrive://child1"),
            DescendedPlacement {
                dest_name: Some("img_a_b.png".to_string()),
                dest_rel_dir: Vec::new(),
                // 名前 `a/b.png` は 1 段の子として解釈できないので `origin_of` は `None`。
                origin: None,
                top_src: PathBuf::from("gdrive://top1"),
            },
        )]);

        let changes = plan.resolve(
            &store,
            true,
            &outcome(&[("gdrive://child1", r"D:\out\img_a_b.png")]),
            &[],
            &descended,
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&child_key).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\img_a_b.png")), vec![red]);
    }
}
