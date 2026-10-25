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
//! **フラット ID のクラウド（Google Drive / Box）だけは接頭辞で拾えない**（#2531）。キーは項目
//! 自身の ID（`gdrive://{id}`）で、子のキーは親のキーの配下にならない。跨 FS 転送のジョブが
//! 降りながら控えた配下の着地（`TransferUndoInfo::descendant_items`）から、子ごとにキーを組む。
//! 戻し転送で子が作り直されて ID が変わったときも、同じ材料で新しい ID へ付け替える
//! （[`descendant_flat_landings`]）。
//!
//! **出所が残った項目は、頂点も配下も移さず写す**（#2543）。移動でも、変換して書き出した項目
//! （Google ドキュメント → `.docx`）と出所の削除で消えなかった項目は出所にまだ実体が在る
//! （`TransferUndoInfo::retained_sources`。鍵は出所 FS と境界パスの対）。ジョブの「移動」をそのまま `Moved` にすると、残って
//! いる実体からタグが剥がれて宛先の写しにだけ付く。判定は項目ごと——同じ移動で実際に消えた項目は
//! 移す（ジョブ全体の `move_source_retained` で倒すと、消えた項目の付与が旧キーの残骸になる）。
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
//!
//! 出所が MEGA なら実名は連ねない（#2780）。キーの区間はハンドルで、子の境界パスが既に
//! ハンドルの連鎖なので、頂点からの相対区間を頂点のキーへ連ねる（フラット ID と同じく
//! `origin` を見ない）。
//!
//! # 出所キーの鍵は `(出所 FS, 境界パス)`（#2073）
//!
//! 境界パスだけを鍵にすると、横断集約一覧（`tag://{id}` / `pinned://`）で**別の接続先の同じ
//! パス**（`sftp://host-a/home/a.txt` と `sftp://host-b/home/a.txt` はどちらも `/home/a.txt`）を
//! 同時に扱ったときに項目を区別できない。[`TagSourceKeys`] は FS ごとに表を分けて持ち、
//! 完了実績（`TransferUndoInfo::item_src_fs` / `deleted_src_fs`）が運ぶ出所 FS で引き当てる。
//! FS の同一性はジョブのグループ分けと同じ [`is_same_filesystem`]（`Arc` の番地。委譲ラッパーは
//! 剥がす）。

use crate::application::navigator::{
    is_key_at_or_under, names_by_identity, natively_moved_identity_key, rebase_identity_key,
    relanded_flat_id_key, relanded_handle_key, renamed_identity_key, transferred_identity_key,
};
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::{DescendedPlacement, FileSystem, is_same_filesystem};
use crate::domain::tag::TagId;
use crate::domain::virtual_path::{VirtualPath, location_match_key, same_location};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// 改名した項目 1 件の、計画上の着地と実際の着地（#2353）。名前だけを持つ（親は変わらない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingRename {
    /// 出発側の名前（Redo なら改名前の名前、Undo なら改名後の名前）。
    pub depart_name: String,
    /// 計画上の着地の名前。
    pub planned: String,
    /// 実際の着地の名前（ローカルは衝突回避で `b (2).txt` になりうる）。
    pub actual: String,
}

/// 履歴の 1 段が記録した付け替えを、**着地が計画と違った項目だけ**実名へ直す（#2353）。
///
/// リネームの Undo / Redo は記録済みの変更列を当て直すだけで、完了の実績を見ない。戻し・やり直しが
/// 衝突回避で `a (2).txt` に着地したのに記録どおり `a.txt` へ当てると、**その間に利用者が作った
/// `a.txt` にタグが付き**、自分のファイルからは外れる。
///
/// `landing_is_to` は、変更の `to` 側が着地か。Redo は記録をそのまま当てるので `true`、Undo は
/// 打ち消し（`from` へ戻す）なので `false`。
///
/// 項目の頂点は**変更の出発キーの祖先（自身を含む）から導く**。頂点自身の変更があるとは限らない
/// ——付け替えはタグの付いたキーにしか作られないので、フォルダー自身は未タグで配下だけにタグが
/// ある通常のケースでは、記録に残るのは配下の変更（`…/a/x -> …/b/x`）だけ（PR#2355 レビュー P2）。
/// 出発キーの祖先 `Dp` のうち「名前が `depart_name`」で、`Dp` を計画上の名前へ改名したキー `Lp` の
/// 下へ出発キーを付け替えると着地キーに一致するものが頂点。頂点が見つからない（ID ベースで名前から
/// キーを組めない FS 等）項目は直さない。
pub fn retarget_landings(
    changes: &[TagKeyChange],
    renames: &[LandingRename],
    landing_is_to: bool,
) -> Vec<TagKeyChange> {
    let ends = |c: &TagKeyChange| match c {
        TagKeyChange::Moved { from, to, .. } if landing_is_to => Some((from.clone(), to.clone())),
        TagKeyChange::Moved { from, to, .. } => Some((to.clone(), from.clone())),
        _ => None,
    };
    // (計画上の着地の頂点キー, 実際の着地の頂点キー)
    let tops: Vec<(String, String)> = renames
        .iter()
        .filter(|r| r.planned != r.actual)
        .filter_map(|r| {
            changes.iter().filter_map(ends).find_map(|(depart, land)| {
                let top = key_and_ancestors(&depart).find_map(|dp| {
                    if renamed_identity_key(dp, &r.depart_name).as_deref() != Some(dp) {
                        return None;
                    }
                    let lp = renamed_identity_key(dp, &r.planned)?;
                    (rebase_identity_key(&depart, dp, &lp).as_deref() == Some(&*land)).then_some(lp)
                })?;
                let actual = renamed_identity_key(&top, &r.actual)?;
                Some((top, actual))
            })
        })
        .collect();
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    rebase_landing_side(changes, &tops, side)
}

/// 移動した項目 1 件の、計画上の着地と実際の着地（#2499）。どちらも FS 境界パス。コピーの
/// やり直しの着地（[`retarget_copy_landings`]。#2514）にも使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveLanding {
    /// 計画上の着地（記録の着く側のパス）。
    pub planned: PathBuf,
    /// 実際の着地（OS の衝突確認で［両方残す］を選ぶと `a (2).txt` になりうる）。
    pub actual: PathBuf,
}

/// 移動の Undo / Redo が記録した付け替えを、**着地が計画と違った項目だけ**実際の着地へ直す
/// （#2499）。[`retarget_landings`] の移動版。
///
/// 移動は親が変わるので、出発側の名前から頂点を導く [`retarget_landings`] は使えない。頂点は
/// **着地側のキーの祖先（自身を含む）のうち、FS 境界パスが計画上の着地と一致するもの**（物理パスは
/// 大小文字を畳む）で特定する
/// ——名前だけで探すと、同じ名前の入れ子（`a\a\f.txt`）や同じ名前の祖先で取り違える。頂点自身に
/// 変更が無くても（未タグのフォルダーの配下だけにタグがある）、配下のキーの祖先として見つかる。
///
/// 直すのは計画と実際の親が同じ（衝突回避の改名）ときだけ。頂点が見つからない項目は直さない
/// （記録どおり）。
///
/// フラット ID のクラウド（Google Drive / Box）へ戻した項目は別扱い（#2508）。戻し転送は実体を
/// 作り直すので ID が変わり、キー（＝ID）も変わる。旧 ID のキーへ戻すと、新しい実体には付かず
/// 旧キーは残骸になる。着地側のキーが計画上の着地の ID と一致したら、実績の ID のキーへ付け替える
/// （[`relanded_flat_id_key`]）。直せるのは記録の項目自身のキーだけ——フラット ID では配下のキーは
/// 頂点の配下に無い。展開（降下集約・引き上げ）した移動では子がそれぞれ記録の項目で、自分の着地を
/// 持つので、子ごとに付け替わる。展開していないフォルダーの配下は、ジョブが控えた配下の着地を
/// [`descendant_flat_landings`] で `landings` へ足すと子ごとに付け替わる（#2531）。
///
/// MEGA へ作り直した項目も同じ（#2764）。キーはハンドルの連鎖なので、実績の新しいハンドルの
/// キーへ付け替える（[`relanded_handle_key`]）。頂点が未タグでも配下のキーの祖先から見つける。
/// 配下は頂点のキーの配下にあるが、接頭辞の差し替えでは実在しないキーになるので、配下自身の着地
/// （[`descendant_flat_landings`]）を足す。付け替えは計画上の頂点キーが最も長い着地を選ぶので、
/// 配下の着地が頂点の接頭辞差し替えに負けない。
pub fn retarget_move_landings(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
    landing_is_to: bool,
) -> Vec<TagKeyChange> {
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    rebase_landing_side(changes, &landing_tops(changes, landings, side), side)
}

/// 移動の後始末（#2029）で消えたフォルダーを落とした変更（`Forgotten`）の戻し先を、Undo の戻し転送が
/// 作り直したフォルダーへ付け替える（#2784）。`landings` は消えたフォルダーごとの
/// `(消える前の境界パス, 作り直した境界パス)`。
///
/// フラット ID（Box など）・MEGA では作り直すと ID・ハンドルが変わるので、記録どおりの旧キーへ
/// 打ち消し（`Copied`）を当てると、作り直したフォルダーは未タグのまま、旧キーが残骸として蘇る
/// （PR#2793 レビュー P2）。パス型では作り直しても同じパスなので、どの着地にも当たらず変わらない。
/// `Forgotten` 以外には触らない。
pub fn retarget_removed_folders(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
) -> Vec<TagKeyChange> {
    changes
        .iter()
        .map(|change| {
            let TagKeyChange::Forgotten { key, tags } = change else {
                return change.clone();
            };
            let relanded = landings.iter().find_map(|l| {
                relanded_flat_id_key(key, &l.planned, &l.actual)
                    .or_else(|| relanded_handle_key(key, &l.planned, &l.actual))
            });
            match relanded {
                Some(key) => TagKeyChange::Forgotten {
                    key,
                    tags: tags.clone(),
                },
                None => change.clone(),
            }
        })
        .collect()
}

/// フラット ID のクラウドへ戻した**配下の項目**の着地（#2531）。[`retarget_move_landings`] へ
/// 記録の項目の着地と一緒に渡す。
///
/// 戻し転送は配下も作り直すので、子の ID も変わる。記録の項目（頂点）の着地は実績の `items` に
/// 載るが、子はフラット ID では頂点のキーの配下に無く、頂点の付け替えでは動かない。ジョブが降り
/// ながら控えた配下の着地（`TransferUndoInfo::descendant_items`）から、出発側のキーの境界が子の
/// 出所と一致し、着地側のキーがフラット ID の `Moved` を探して、`(旧 ID, 新 ID)` の着地にする。
/// あとは [`landing_tops`] のフラット ID の分岐が新しい ID のキーへ付け替える。
///
/// MEGA（#2764）も同じ: 戻し・やり直しで作り直すとハンドルが変わり、配下のキーは頂点のキーの
/// 配下にあっても頂点の接頭辞差し替えでは実在しないキーになる。着地側が MEGA のキーの変更も
/// 拾い、子ごとの着地にして [`landing_tops`] の MEGA の分岐が新しいハンドルのキーへ付け替える。
pub fn descendant_flat_landings<'a>(
    changes: &[TagKeyChange],
    descendants: impl IntoIterator<Item = &'a crate::application::job_manager::DescendantLanding>,
    landing_is_to: bool,
) -> Vec<MoveLanding> {
    let (depart, land) = if landing_is_to {
        (LandingSide::MovedFrom, LandingSide::MovedTo)
    } else {
        (LandingSide::MovedTo, LandingSide::MovedFrom)
    };
    // 着地側がフラット ID の変更を、出発側のキーで 1 回だけ引けるようにしておく。子ごとに
    // 変更列を走査して解析し直すと、配下の件数 × 変更数になる。
    //
    // 索引は 2 本。`landing_tops` が「`fs_boundary_path() == planned || same_location(...)`」の
    // 2 段で照合しているのと同じ見方——境界パスの完全一致を先に、無ければ照合キー（物理パスの
    // 大小文字の違いを吸収）で引く。接続型 FS の境界パス（`/home/Top/a.txt`）は `boundary_url` で
    // 接続先を復元できず、照合キーだけでは履歴の `sftp://host/home/Top/a.txt` と一致しない。
    let mut by_boundary: HashMap<PathBuf, &String> = HashMap::new();
    let mut by_match_key: HashMap<String, &String> = HashMap::new();
    for c in changes {
        if let (Some(from), Some(to)) = (depart.key(c), land.key(c))
            && (is_flat_id_key(to) || names_by_identity(&VirtualPath::from_string(to)))
        {
            by_boundary
                .entry(VirtualPath::from_string(from).fs_boundary_path())
                .or_insert(to);
            by_match_key.entry(location_match_key(from)).or_insert(to);
        }
    }
    if by_boundary.is_empty() {
        return Vec::new();
    }
    descendants
        .into_iter()
        .filter_map(|child| {
            let landed = by_boundary.get(&child.src).copied().or_else(|| {
                by_match_key
                    .get(&location_match_key(&boundary_url(&child.src)))
                    .copied()
            })?;
            Some(MoveLanding {
                planned: VirtualPath::from_string(landed).fs_boundary_path(),
                actual: child.dest.clone(),
            })
        })
        .collect()
}

/// MEGA へ作り直したコピーの**配下の項目**の着地を、前回の着地と今回の着地の対で返す（#2781）。
/// [`retarget_copy_landings`] へ記録の項目の着地と一緒に渡す。
///
/// 移動の [`descendant_flat_landings`] は `Moved { from, to }` の `from`（出発側のキー）で子を
/// 引くが、コピーの `Copied` は出発側のキーを持たず、付け替え元の旧ハンドルを特定できない。
/// そこで記録が控えた前回の着地（`previous`）と、今回のやり直しでジョブが控えた着地（`current`）を、
/// 同じトップレベル項目のキーの下で子の出所（`DescendantLanding::src`）で突き合わせる。
/// 着地（`dest`）が違う子だけ `(前回の dest, 今回の dest)` の対にする——あとは [`landing_tops`] の
/// MEGA の分岐が、前回のキーを今回のハンドルのキーへ付け替える。どちらかにしか無い子と、同じ着地の
/// 子は含めない（直す材料が無い・直す必要が無い）。
pub fn relanded_copy_descendants(
    previous: &HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    current: &HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
) -> Vec<MoveLanding> {
    let mut out = Vec::new();
    // 頂点のキー順に並べる。`rebase_landing_side` は同じ長さの計画キーなら先に並んだ着地を選ぶので、
    // `HashMap` の走査順のままだと結果が実行ごとに変わりうる。
    let mut tops: Vec<(&PathBuf, &Vec<_>)> = current.iter().collect();
    tops.sort_by(|a, b| a.0.cmp(b.0));
    for (top, now) in tops {
        let Some(before) = previous.get(top) else {
            continue;
        };
        // 子の出所で 1 回だけ引けるようにする（件数の 2 乗の比較にしない）。
        let by_src: HashMap<&Path, &PathBuf> =
            before.iter().map(|c| (c.src.as_path(), &c.dest)).collect();
        for child in now {
            if let Some(old) = by_src.get(child.src.as_path())
                && **old != child.dest
            {
                out.push(MoveLanding {
                    planned: (*old).clone(),
                    actual: child.dest.clone(),
                });
            }
        }
    }
    out
}

/// コピーのやり直しが写したタグを、**着地が計画と違った項目だけ**実際の着地へ直す（#2514）。
/// [`retarget_move_landings`] のコピー版で、頂点の特定も直す条件も同じ。
///
/// 着地側のキーは写しの宛先（`Copied::to`）と、その打ち消し（`Forgotten::key`）。記録どおりの
/// キーへ当てると、衝突回避で別名（`a (2).txt`）に着地したとき、計画上の宛先に居る**利用者の
/// 同名ファイル**にタグが付く。
pub fn retarget_copy_landings(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
) -> Vec<TagKeyChange> {
    let side = LandingSide::Copied;
    rebase_landing_side(changes, &landing_tops(changes, landings, side), side)
}

/// コピーの写し（`Copied::to` / `Forgotten::key`）を、着地側のキーが `tops`（FS 境界パス）の
/// どれの配下（自身を含む）にあるかで振り分ける（#2521）。戻り値は `tops` と同順・同数。
///
/// コピーのやり直しが宛先の同名フォルダーへ降りて子を運んだとき、記録の項目（フォルダー）の写しを
/// 運んだ子ごとに分けるためのもの。**どの `tops` の配下でもない変更は捨てる**——降りたフォルダー
/// 自身と、運ばなかった（スキップした）子の写しの宛先は利用者の既存物で、当てると利用者の物に
/// タグが付く。頂点の照合は [`landing_tops`] と同じ見方（物理パスは大小文字を畳む）。`tops` は
/// 互いに入れ子にならないこと（降りた先の子は兄弟か、別のフォルダーの配下）。
pub fn partition_copies_under(
    changes: &[TagKeyChange],
    tops: &[PathBuf],
) -> Vec<Vec<TagKeyChange>> {
    partition_under(changes, tops, LandingSide::Copied)
}

/// 移動の付け替え（`Moved`）を、着地側のキーが `tops` のどれの配下（自身を含む）にあるかで
/// 振り分ける（#2527）。[`partition_copies_under`] の移動版で、捨てる変更も同じ——降りた
/// フォルダー自身と運ばなかった子の付け替えを当てると、利用者の既存フォルダーにタグが付く。
/// 着地側はやり直しなら `to`（`landing_is_to`）、戻しなら `from`。
pub fn partition_moves_under(
    changes: &[TagKeyChange],
    tops: &[PathBuf],
    landing_is_to: bool,
) -> Vec<Vec<TagKeyChange>> {
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    partition_under(changes, tops, side)
}

/// [`partition_copies_under`] / [`partition_moves_under`] の本体。
fn partition_under(
    changes: &[TagKeyChange],
    tops: &[PathBuf],
    side: LandingSide,
) -> Vec<Vec<TagKeyChange>> {
    let urls: Vec<String> = tops.iter().map(|t| boundary_url(t)).collect();
    let mut out = vec![Vec::new(); tops.len()];
    for change in changes {
        let Some(key) = side.key(change) else {
            continue;
        };
        let hit = key_and_ancestors(key).find_map(|a| {
            let at = VirtualPath::from_string(a).fs_boundary_path();
            tops.iter()
                .zip(&urls)
                .position(|(top, url)| at == *top || same_location(a, url))
        });
        if let Some(i) = hit {
            out[i].push(change.clone());
        }
    }
    out
}

/// 変更のどのキーが着地側か（[`retarget_landings`] / [`retarget_move_landings`] /
/// [`retarget_copy_landings`]）。
#[derive(Clone, Copy)]
enum LandingSide {
    /// 移動の着地側は `to`（やり直し）。
    MovedTo,
    /// 移動の着地側は `from`（戻し）。
    MovedFrom,
    /// コピーの写し（`Copied::to` / `Forgotten::key`）。
    Copied,
}

impl LandingSide {
    /// `change` の着地側のキー。この向きで着地を語らない変更は `None`。
    fn key(self, change: &TagKeyChange) -> Option<&String> {
        match (self, change) {
            (Self::MovedTo, TagKeyChange::Moved { to, .. }) => Some(to),
            (Self::MovedFrom, TagKeyChange::Moved { from, .. }) => Some(from),
            (Self::Copied, TagKeyChange::Copied { to, .. }) => Some(to),
            (Self::Copied, TagKeyChange::Forgotten { key, .. }) => Some(key),
            _ => None,
        }
    }

    /// `change` の着地側のキーを `retarget` で付け替えた変更。
    fn rebase(self, change: &TagKeyChange, retarget: impl Fn(&String) -> String) -> TagKeyChange {
        match (self, change) {
            (Self::MovedTo, TagKeyChange::Moved { from, to, tags }) => TagKeyChange::Moved {
                from: from.clone(),
                to: retarget(to),
                tags: tags.clone(),
            },
            (Self::MovedFrom, TagKeyChange::Moved { from, to, tags }) => TagKeyChange::Moved {
                from: retarget(from),
                to: to.clone(),
                tags: tags.clone(),
            },
            (Self::Copied, TagKeyChange::Copied { to, tags }) => TagKeyChange::Copied {
                to: retarget(to),
                tags: tags.clone(),
            },
            (Self::Copied, TagKeyChange::Forgotten { key, tags }) => TagKeyChange::Forgotten {
                key: retarget(key),
                tags: tags.clone(),
            },
            (_, other) => other.clone(),
        }
    }
}

/// 着地が計画と違った項目の `(計画上の着地の頂点キー, 実際の着地の頂点キー)`（#2499 / #2514）。
fn landing_tops(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
    side: LandingSide,
) -> Vec<(String, String)> {
    landings
        .iter()
        .filter(|l| l.planned != l.actual)
        .filter_map(|l| {
            // フラット ID のクラウドへ作り直した着地（#2508）。キーは項目自身の ID なので、
            // 旧 ID のキーそのものが頂点で、実績の新しい ID のキーへ付け替える。親の比較も
            // 名前からの組み立ても効かない（境界形は ID 単体）。
            let flat = changes.iter().filter_map(|c| side.key(c)).find_map(|key| {
                let actual = relanded_flat_id_key(key, &l.planned, &l.actual)?;
                Some((key.clone(), actual))
            });
            if flat.is_some() {
                return flat;
            }
            // MEGA へ作り直した着地（#2764）。キーはハンドルの連鎖で、頂点が未タグでも配下の
            // キーの祖先から旧ハンドルのキーを見つけて、実績の新しいハンドルのキーへ付け替える。
            // 配下は自分の着地（`descendant_flat_landings`）が最長一致で勝つ。自分の着地の無い
            // 配下は頂点の接頭辞差し替えになり、子も作り直されているので実在しないキーのまま
            // （旧キーに残しても同じく残骸で、直す材料が無い）。
            // 名前の改名分岐へは進めない（MEGA の改名ではキーが変わらない）。
            let mega = changes.iter().filter_map(|c| side.key(c)).find_map(|key| {
                key_and_ancestors(key).find_map(|a| {
                    let actual = relanded_handle_key(a, &l.planned, &l.actual)?;
                    Some((a.to_string(), actual))
                })
            });
            if mega.is_some() {
                return mega;
            }
            if !same_parent(&l.planned, &l.actual) {
                return None;
            }
            let name = l.actual.file_name()?.to_string_lossy().into_owned();
            // 別名に着地した記録は作り直し（`rebuild_move_landings`）で実体の綴りになるが、キーは
            // 前回の付け替えで利用者の綴りのまま残る。物理パスは大小文字を畳んで照合する。
            let planned_url = boundary_url(&l.planned);
            let top = changes.iter().filter_map(|c| side.key(c)).find_map(|key| {
                key_and_ancestors(key)
                    .find(|a| {
                        VirtualPath::from_string(a).fs_boundary_path() == l.planned
                            || same_location(a, &planned_url)
                    })
                    .map(str::to_string)
            })?;
            let actual = renamed_identity_key(&top, &name)?;
            Some((top, actual))
        })
        .collect()
}

/// 2 つの境界パスの親が同じ場所か。物理パスは大小文字を畳んで比べる（[`same_location`]）——
/// 実際の着地はシェルが実体の綴り（`C:\Work\a (2).txt`）で返し、記録は利用者が開いた綴り
/// （`c:\work\a.txt`）のことがある。
fn same_parent(a: &Path, b: &Path) -> bool {
    match (a.parent(), b.parent()) {
        (Some(x), Some(y)) => x == y || same_location(&boundary_url(x), &boundary_url(y)),
        (x, y) => x == y,
    }
}

/// 境界パスを正規 URL へ（[`same_location`] で比べるため）。
fn boundary_url(p: &Path) -> String {
    VirtualPath::from_string(&p.to_string_lossy()).to_canonical_url()
}

/// 変更列の着地側（[`LandingSide`]）のキーを、`tops`（計画上の
/// 頂点キー, 実際の頂点キー）の配下なら実際の頂点の下へ付け替える。各変更は 1 度だけ付け替える
/// ——ある項目の実際の着地が別の項目の計画上の着地と同じでも、付け替えが連鎖しない。
fn rebase_landing_side(
    changes: &[TagKeyChange],
    tops: &[(String, String)],
    side: LandingSide,
) -> Vec<TagKeyChange> {
    if tops.is_empty() {
        return changes.to_vec();
    }
    // 当たったもののうち計画上の頂点キーが最も長いものを選ぶ（同じ長さなら先に並んだもの）。
    // MEGA（#2764）は配下のキーが頂点のキーの配下にあるので、配下自身の着地（`…/<新頂点>/<旧子>` で
    // なく自分の新ハンドル）が頂点の接頭辞差し替えに負けてはいけない。
    let retarget = |key: &String| {
        let mut best: Option<(usize, String)> = None;
        for (planned, actual) in tops {
            if let Some(new_key) = rebase_identity_key(key, planned, actual)
                && best.as_ref().is_none_or(|(len, _)| planned.len() > *len)
            {
                best = Some((planned.len(), new_key));
            }
        }
        best.map(|(_, k)| k).unwrap_or_else(|| key.clone())
    };
    changes.iter().map(|c| side.rebase(c, retarget)).collect()
}

/// `key` 自身と、`/` の区切りで切った祖先のキー（長い順）。正規 URL はセグメントを `/` で連ねた
/// 形なので、区切りで切った接頭辞が祖先になる（スキーム部分の `file:` などは余分に出るが、
/// 呼び出し側の照合で落ちる）。
fn key_and_ancestors(key: &str) -> impl Iterator<Item = &str> {
    std::iter::once(key).chain(key.rmatch_indices('/').map(move |(i, _)| &key[..i]))
}

/// 出所の項目 → その項目の同一性キーの表（#2069 / #2073）。鍵は **(出所 FS, FS 境界パス)** の対。
///
/// 境界パスだけを鍵にすると、横断集約一覧で別の接続先の同じパス（`sftp://host-a/home/a.txt` と
/// `sftp://host-b/home/a.txt` はどちらも `/home/a.txt`）を区別できない。FS の同一性はジョブの
/// グループ分けと同じ [`is_same_filesystem`]（`Arc` の番地）。完了実績は
/// `TransferUndoInfo::item_src_fs` / `deleted_src_fs` で同じ FS を運んでくる。
#[derive(Clone, Default)]
pub struct TagSourceKeys {
    /// FS ごとの表。FS の数は選択に現れた接続先の数（通常 1〜数個）なので線形に探す。
    by_fs: Vec<(Arc<dyn FileSystem>, HashMap<PathBuf, String>)>,
}

impl TagSourceKeys {
    /// `fs` の表へ `path → key` を記録する。既存の FS（`is_same_filesystem`）が見つかればそこへ、
    /// 無ければ新しい FS の表を追加する。
    pub fn insert(&mut self, fs: &Arc<dyn FileSystem>, path: PathBuf, key: String) {
        match self
            .by_fs
            .iter_mut()
            .find(|(f, _)| is_same_filesystem(f.as_ref(), fs.as_ref()))
        {
            Some((_, map)) => {
                map.insert(path, key);
            }
            None => {
                self.by_fs.push((fs.clone(), HashMap::from([(path, key)])));
            }
        }
    }

    /// `fs` の表から `path` のキーを引く。
    pub fn get(&self, fs: &dyn FileSystem, path: &Path) -> Option<&String> {
        self.by_fs
            .iter()
            .find(|(f, _)| is_same_filesystem(f.as_ref(), fs))
            .and_then(|(_, map)| map.get(path))
    }

    /// 単一 FS の表（クリップボードの `CF_HDROP` / 実体化貼り付け / 複製など、出所が 1 つの FS
    /// と分かっている経路）。
    pub fn single_fs(fs: Arc<dyn FileSystem>, keys: HashMap<PathBuf, String>) -> Self {
        Self {
            by_fs: vec![(fs, keys)],
        }
    }

    /// 全 FS の表を合わせて 1 件も無いか。
    pub fn is_empty(&self) -> bool {
        self.by_fs.iter().all(|(_, map)| map.is_empty())
    }

    /// 全 FS の表の合計件数。
    pub fn len(&self) -> usize {
        self.by_fs.iter().map(|(_, map)| map.len()).sum()
    }

    /// 全 FS の表の値（同一性キー）を FS を問わず並べる。
    pub fn values(&self) -> impl Iterator<Item = &String> {
        self.by_fs.iter().flat_map(|(_, map)| map.values())
    }
}

/// `Arc<dyn FileSystem>` は `Debug` を持たないので、`SourceFs`（#2073）と同じくポインタで表す。
impl std::fmt::Debug for TagSourceKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map()
            .entries(
                self.by_fs
                    .iter()
                    .map(|(fs, map)| (Arc::as_ptr(fs).cast::<()>(), map)),
            )
            .finish()
    }
}

/// 同じ数の FS があり、各 FS が相手側のどれかと [`is_same_filesystem`] で一致し、その表が
/// `==` であること。
impl PartialEq for TagSourceKeys {
    fn eq(&self, other: &Self) -> bool {
        self.by_fs.len() == other.by_fs.len()
            && self.by_fs.iter().all(|(fs, map)| {
                other.by_fs.iter().any(|(other_fs, other_map)| {
                    is_same_filesystem(fs.as_ref(), other_fs.as_ref()) && map == other_map
                })
            })
    }
}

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
        /// 出所の `(FS, 境界パス)` → その項目の同一性キー。実績は出所の出所 FS と境界パスで
        /// 返るので、突き合わせのキーはこちら（#2073）。
        sources: TagSourceKeys,
        /// 階層再現（#1645）の配置。出所の境界パス → 宛先の下へ切ったセグメント列。
        /// 通さないと**追従だけが黙って平坦化する**。
        ///
        /// **FS を持たない**——階層再現（#1645）は基底 FS 1 つの一覧（`search://` の委譲）から
        /// しか起きず、横断集約一覧は必ず `Flat` へ倒す（`selection_sources_inner`）ので、境界
        /// パスが FS を跨いで重なることが無い。
        rel_dirs: HashMap<PathBuf, Vec<String>>,
        /// 宛先の FS。ネイティブ着地（出所 FS と同一インスタンス、#2755）とストリーミング着地
        /// （別インスタンス、#2763）の判別用。`None` はどちらも判別できないので MEGA へは追わない
        /// ——本番の入口（[`TagFollowPlan::from_transfer_sources`]）は必ず `Some` を入れる（引数を
        /// `Option` にしないのは、そこで `None` を渡すと MEGA への追従だけが黙って止まり、テストでは
        /// 見えないため）。`None` はテストが直に組む計画だけ。
        /// `Arc<dyn FileSystem>` は `Debug` を持たないので、FS を番地で表示する既存の `SourceFs` で持つ。
        dest_fs: Option<crate::application::job_manager::SourceFs>,
    },
    /// 単一リネーム。成功が条件で、実績があればその実名を使う（#2353）。ローカルは衝突回避で
    /// シェルが付けた実際の宛先（`b (2).txt`）を実績として返すので、投入時の `new_name` より
    /// そちらを優先する。実績を返さない FS は `new_name`（計画どおり）で確定する。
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
    /// `(出所 FS, FS 境界パス)`（#2073）。
    Forget {
        /// 消えた項目の `(FS, FS 境界パス)` → その項目の同一性キー。
        sources: TagSourceKeys,
    },
    /// 複製（#1319 / #2261）。コピーと同じく実績の `(出所, 生成物)` 対から宛先キーを組むが、
    /// **宛先が項目ごとに違いうる**点が [`Transfer`](Self::Transfer) と異なる——検索結果からの
    /// 複製は項目ごとに親フォルダーが違うため。階層再現（`rel_dir`）は複製に無い。
    Duplicate {
        /// 出所の `(FS, 境界パス)` → その項目の同一性キー。
        sources: TagSourceKeys,
        /// 出所の境界パス（`DuplicateItem::source`）→ その項目の複製先ロケーション。
        dest_dirs: HashMap<PathBuf, VirtualPath>,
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
        dest_fs: Arc<dyn FileSystem>,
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
            dest_fs: Some(crate::application::job_manager::SourceFs(dest_fs)),
        }
    }

    /// 計画が 1 件も対象を持たないか。空なら登録しない（完了時の突き合わせが無駄になる）。
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Transfer { sources, .. }
            | Self::Forget { sources }
            | Self::Duplicate { sources, .. } => sources.is_empty(),
            Self::BatchRename { sources } => sources.is_empty(),
            Self::Rename { key, .. } => key.is_empty(),
        }
    }

    /// 成功を適用の条件にする操作か。
    ///
    /// 実績（`TransferUndoInfo`）を持つ操作は**実績のぶんだけ**追う（成否に関わらず。部分失敗
    /// でも実際に動いたものは動いている）。単一リネームは 1 件の成否が確定材料なので、
    /// **成功したときだけ**適用する。ローカルは実宛先を実績として返す（#2353）が、条件は
    /// 成功のままで、実績は付け替え先の名前にだけ使う。
    ///
    /// `Forget` はここに含めない（#1764）——恒久削除は実績（どれが消えたか）を返すように
    /// なったので、部分失敗でも消えた分だけを落とせる。
    fn needs_success(&self) -> bool {
        matches!(self, Self::Rename { .. })
    }

    /// 完了した操作の実績と突き合わせ、実際に適用すべき変更列を組む。
    ///
    /// `info` は完了通知が運ぶ実績（`TransferUndoInfo`）。実績を持つ操作でそこに現れなかった
    /// 項目には触らない——投入した一覧で代用すると、作られなかった宛先へタグが移り、実在する
    /// ほうからは消える。削除も同じで、消えていない項目の付与を落とすと**実体は在るのに
    /// タグだけ黙って消える**。
    ///
    /// `Transfer` / `Forget` の失敗時の突き合わせは `info.item_src_fs` / `deleted_src_fs` が
    /// `items` / `deleted_paths` と**同数**であることを前提にする（#2073）。ジョブが埋め損なって
    /// 長さが合わない実績は、黙って `zip` で切り詰めず**丸ごと対象外**にする——既定へ倒すと
    /// そこから下だけ壊れる（#1947 と同じ型）。
    ///
    /// **テスト専用**（#2358）。本番は [`Self::resolve_with_spans`] を通す——こちらは一括
    /// リネームの項目ごとの件数を捨てるので、本番で使うと履歴に区切りが残らない。
    #[cfg(test)]
    pub fn resolve(
        &self,
        store: &TagManager,
        success: bool,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> Vec<TagKeyChange> {
        self.resolve_with_spans(store, success, info).0
    }

    /// [`resolve`](Self::resolve) と同じ変更列に加え、`BatchRename`（#2358）と `Transfer`
    /// （#2496）だけ**項目ごとの変更件数**を返す。
    ///
    /// 第 2 要素は実績 `info.items` の各 `(旧パス, 新パス)` について、その項目が生んだ変更の
    /// 件数を `(旧パス, 件数)` で**実績順**に積む。変更列は項目順に連結して作るので、各件数は
    /// 変更列の連続区間になり、合計は変更列の長さに一致する。`sources` に無い項目・名前や
    /// キーを組めない項目は**件数 0 で積む**（実績と 1 対 1 に保つ）。`Transfer` は旧パスの代わりに
    /// 出所（`items` の左）で積む。それ以外は `None`。キー名の照合では配下だけタグ付きの項目（頂点の変更が無い）や検索結果の同名を
    /// 区別できないので、前向きに記録する時点で区切りを残す。
    pub fn resolve_with_spans(
        &self,
        store: &TagManager,
        success: bool,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> (Vec<TagKeyChange>, Option<Vec<(PathBuf, usize)>>) {
        match self {
            Self::BatchRename { sources } => {
                let outcome = info.map(|i| i.items.as_slice()).unwrap_or(&[]);
                let keys = store.assigned_keys();
                let (changes, spans) = batch_rename_changes(store, &keys, sources, outcome);
                (changes, Some(spans))
            }
            // 移動の Undo / Redo の部分失敗も項目ごとにタグを分ける（#2496）。
            Self::Transfer { .. } => {
                let (changes, spans) = self.resolve_transfer(store, info);
                (changes, Some(spans))
            }
            _ => (self.resolve_changes(store, success, info), None),
        }
    }

    /// 当てるが**記録には積まない**変更（#2784）。移動の後始末で消えたフォルダーのうち、配下を
    /// 通る項目が無い（Undo で作り直されない）もの。記録に積むと、Undo の打ち消しが実体の無い
    /// キーへタグを戻す。`Transfer` の移動以外は空。
    ///
    /// [`resolve_with_spans`](Self::resolve_with_spans) と同じ（適用前の）ストアで組むこと。
    pub fn unrecorded_changes(
        &self,
        store: &TagManager,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> Vec<TagKeyChange> {
        let (
            Self::Transfer {
                is_move: true,
                sources,
                ..
            },
            Some(info),
        ) = (self, info)
        else {
            return Vec::new();
        };
        removed_source_forgets(store, info, sources).unanchored
    }

    /// [`Transfer`](Self::Transfer) の変更列と項目ごとの件数。実績が無ければ両方空。
    fn resolve_transfer(
        &self,
        store: &TagManager,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> (Vec<TagKeyChange>, Vec<(PathBuf, usize)>) {
        let (
            Self::Transfer {
                is_move,
                dest_dir,
                sources,
                rel_dirs,
                dest_fs,
            },
            Some(info),
        ) = (self, info)
        else {
            return (Vec::new(), Vec::new());
        };
        // 付与表の走査は 1 操作につき 1 回。項目ごとに引き直すと項目数 × 付与数になる。
        let keys = store.assigned_keys();
        resolve_transfer_like(
            store,
            &keys,
            info,
            sources,
            *is_move,
            |fs| {
                dest_fs
                    .as_ref()
                    .map(|d| is_same_filesystem(fs, d.0.as_ref()))
            },
            |src| {
                let rel = rel_dirs.get(src).map(Vec::as_slice).unwrap_or(&[]);
                Some((dest_dir, rel))
            },
        )
    }

    fn resolve_changes(
        &self,
        store: &TagManager,
        success: bool,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> Vec<TagKeyChange> {
        if self.needs_success() && !success {
            return Vec::new();
        }
        // 付与表の走査は 1 操作につき 1 回。項目ごとに引き直すと項目数 × 付与数になる。
        let keys = store.assigned_keys();
        match self {
            Self::Transfer { .. } => self.resolve_transfer(store, info).0,
            Self::Duplicate { sources, dest_dirs } => {
                let Some(info) = info else {
                    return Vec::new();
                };
                // 複製はコピー（`is_move: false`）で、階層再現（`rel_dir`）を持たない。宛先は
                // 項目ごと（`dest_dirs`）——検索結果からの複製は項目ごとに親が違いうる（#2261）。
                resolve_transfer_like(
                    store,
                    &keys,
                    info,
                    sources,
                    false,
                    |_| None,
                    |src| dest_dirs.get(src).map(|dest_dir| (dest_dir, &[][..])),
                )
                .0
            }
            Self::Rename { key, new_name } => {
                // 衝突回避で付いた実名があればそれを使う（#2353）。無ければ投入時の名前。
                let actual = info
                    .and_then(|i| i.items.first())
                    .and_then(|(_, new)| new.file_name())
                    .map(|n| n.to_string_lossy().into_owned());
                let new_name = actual.as_deref().unwrap_or(new_name);
                let Some(to) = renamed_identity_key(key, new_name) else {
                    return Vec::new();
                };
                subtree_changes(store, &keys, key, &to, true)
            }
            Self::BatchRename { sources } => {
                let outcome = info.map(|i| i.items.as_slice()).unwrap_or(&[]);
                batch_rename_changes(store, &keys, sources, outcome).0
            }
            Self::Forget { sources } => {
                // **`Ok` は「投入した全件を消した」という契約**（`DeleteOutcome::from_progress`
                // と同じ規則）。成功したときに実績を数え直すと、実績を載せない経路で
                // 消えた項目のタグが残る。失敗したときだけ、消えたと言えるものへ絞る。
                let targets: Vec<&String> = if success {
                    sources.values().collect()
                } else {
                    let Some(info) = info else {
                        return Vec::new();
                    };
                    if info.deleted_src_fs.len() != info.deleted_paths.len() {
                        log::error!(
                            "タグ追従: 実績の削除出所 FS の列（{}）が削除項目数（{}）と合わないため追従しない",
                            info.deleted_src_fs.len(),
                            info.deleted_paths.len()
                        );
                        return Vec::new();
                    }
                    info.deleted_paths
                        .iter()
                        .zip(&info.deleted_src_fs)
                        .filter_map(|(path, fs)| sources.get(fs.0.as_ref(), path))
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

/// 一括リネームの実績 `(旧パス, 新パス)` から、項目ごとの変更列と件数を組む（#2358）。
/// 件数は実績と同順・同数で、`sources` に無い項目などは 0。
fn batch_rename_changes(
    store: &TagManager,
    keys: &[String],
    sources: &HashMap<PathBuf, String>,
    outcome: &[(PathBuf, PathBuf)],
) -> (Vec<TagKeyChange>, Vec<(PathBuf, usize)>) {
    let mut changes = Vec::new();
    let mut spans = Vec::with_capacity(outcome.len());
    for (old, new) in outcome {
        let before = changes.len();
        if let Some(from) = sources.get(old)
            && let Some(new_name) = new.file_name().map(|n| n.to_string_lossy().to_string())
            && let Some(to) = renamed_identity_key(from, &new_name)
        {
            changes.extend(subtree_changes(store, keys, from, &to, true));
        }
        spans.push((old.clone(), changes.len() - before));
    }
    (changes, spans)
}

/// [`TagFollowPlan::Transfer`] / [`TagFollowPlan::Duplicate`] が共有する、実績の
/// `(出所, 生成物)` 対から宛先キーを組んで移動 / 複写する変更列を作るループ（#2261）。
///
/// 両者の違いは**宛先の引き方だけ**——`Transfer` は全項目が同じ `dest_dir` を使い、
/// `Duplicate` は項目（出所の境界パス）ごとに違う宛先を持ちうる。ここへ切り出す前は同じ
/// ループが 2 か所に複製されていて、`item_src_fs` の長さ検査・展開の出所キー復元
/// （[`descended_source_key`]）・`transferred_identity_key` の呼び出しが 1 つ増えるたびに
/// 2 度直す必要があった。
///
/// `dest_dir_for` は出所の境界パスから `(宛先ロケーション, rel_dir セグメント列)` を返す。
/// `None` を返した項目は宛先を導けないので対象外（複製で `dest_dirs` に無い項目など）。
///
/// `landed_natively` は出所 FS から見て、その項目の実績の宛先がネイティブ転送の着地か
/// （`Some(true)`）、ストリーミング転送の着地か（`Some(false)`）を返す。判別できない（宛先 FS を
/// 持たない計画・複製）なら `None`。判定しているのは**出所 FS と宛先 FS が同一インスタンスか**だけで、
/// ジョブの経路選択（`use_native_transfer`）にある `supports_native_transfer` は見ない。両者が一致
/// するのは、宛先が MEGA（常に `supports_native_transfer = true`）のときに限ってこの述語が効くから
/// ——MEGA 以外の宛先は従来の規則で組むので、述語の値で結果が変わらない。
///
/// - ネイティブかつ移動（#2755）: 宛先キーを [`natively_moved_identity_key`] で組み、配下は接頭辞で
///   移す（`m` はハンドルを変えない）。
/// - ストリーミング（#2763）: ジョブは実績を書いたノードのハンドルで記録する（`landed_identity`）。
///   頂点も配下も新しいハンドルなので、接頭辞では組めない——[`streamed_into_handles_changes`]。
///
/// 第 2 要素は項目ごとの変更件数 `(出所, 件数)`（#2496）。規約は [`batch_rename_changes`] と
/// 同じ——実績と同順・同数で、対象外の項目は 0。実績の列が壊れていて追従しないときは空。
fn resolve_transfer_like<'a>(
    store: &TagManager,
    keys: &[String],
    info: &crate::application::job_manager::TransferUndoInfo,
    sources: &TagSourceKeys,
    is_move: bool,
    landed_natively: impl Fn(&dyn FileSystem) -> Option<bool>,
    dest_dir_for: impl Fn(&Path) -> Option<(&'a VirtualPath, &'a [String])>,
) -> (Vec<TagKeyChange>, Vec<(PathBuf, usize)>) {
    if info.item_src_fs.len() != info.items.len() {
        log::error!(
            "タグ追従: 実績の出所 FS の列（{}）が項目数（{}）と合わないため追従しない",
            info.item_src_fs.len(),
            info.items.len()
        );
        return (Vec::new(), Vec::new());
    }
    let item_changes = |src: &PathBuf, dest: &Path, fs: &dyn FileSystem| {
        let from = match sources.get(fs, src) {
            Some(from) => from.clone(),
            // 展開（#1984 / #1439）で子へ分かれた項目。配置から出所キーを組み直す。
            // 導けない（一覧が所在を載せていた等）は対象外。
            None => descended_source_key(sources, fs, &info.descended_placements, src)?,
        };
        // 宛先を導けない項目（複製で `dest_dirs` に無い等）は対象外。
        let (dest_dir, rel) = dest_dir_for(src)?;
        // 出所が残る移動（このトップレベル項目が `retained_sources` に在る：変換した項目・出所の
        // 削除で消えなかった）では、頂点も配下も移さず写す（#2543）。実体はまだ出所に在るので、
        // 移すと残っている実体からタグが剥がれる。ジョブ全体のフラグでは決めない——同じ移動で
        // 実際に消えた項目まで写しになり、消えた項目の付与が旧キーの残骸になる。
        // 照合は `(出所 FS, 境界パス)` の対——横断集約一覧で別の接続先の同じパスを同時に移すと、
        // パスだけでは消えた側まで残存になる（PR#2547 レビュー）。
        let item_is_move = is_move && !info.is_source_retained(fs, src);
        let native = landed_natively(fs);
        if names_by_identity(dest_dir) && native == Some(false) {
            return Some(streamed_into_handles_changes(
                store,
                &from,
                src,
                dest,
                dest_dir,
                info.descendant_items.get(src).map(Vec::as_slice),
                item_is_move,
            ));
        }
        // 宛先の同一性キーを導けない（フラット ID のクラウド）。同一 FS 内のネイティブ移動は
        // 実宛先がハンドルで返る（#2755）ので専用の規則で組む。
        let to = if item_is_move && native == Some(true) {
            natively_moved_identity_key(dest_dir, rel, dest)?
        } else {
            transferred_identity_key(dest_dir, rel, dest)?
        };
        // MEGA の出所（#2764）では子のキーの区間がハンドルで、宛先の名前の区間へ接頭辞では
        // 差し替えられない（`…/Top/<ハンドル>` という実在しないキーになる）。頂点のキーだけを
        // 動かし、子は下の控えた着地から組む。宛先が MEGA の経路は上（ストリーミング）と
        // ネイティブ移動（ハンドル不変なので接頭辞で正しい）が受け持つ。
        let from_by_identity =
            names_by_identity(&VirtualPath::from_string(&from)) && !names_by_identity(dest_dir);
        let mut changes = if from_by_identity {
            subtree_changes(store, std::slice::from_ref(&from), &from, &to, item_is_move)
        } else {
            subtree_changes(store, keys, &from, &to, item_is_move)
        };
        // フラット ID の出所では子のキーが `from` の配下に無く、上の接頭辞では拾えない（#2531）。
        // ジョブが降りながら控えた配下の着地から、子ごとにキーを組む。パス型の出所の子は既に
        // 上で拾われているので、ここで足すと二重になる。
        //
        // フラット ID のキーは配下を持たないので、子は自分のキーの付与だけを見る。付与表の全キーを
        // 子ごとに走査すると、配下の件数 × 付与数になる。
        if is_flat_id_key(&from) || from_by_identity {
            let items = info.descendant_items.get(src);
            for child in items.into_iter().flatten() {
                let child_from = if from_by_identity {
                    match descendant_source_key(&from, src, &child.src) {
                        Some(key) => key,
                        None => continue,
                    }
                } else {
                    VirtualPath::from_string(&child.src.to_string_lossy()).to_canonical_url()
                };
                let tags = store.assigned_ids(&child_from);
                if tags.is_empty() {
                    continue;
                }
                let child_rel: Vec<String> = rel.iter().chain(&child.rel_dir).cloned().collect();
                let Some(child_to) = transferred_identity_key(dest_dir, &child_rel, &child.dest)
                else {
                    continue;
                };
                changes.push(if item_is_move {
                    TagKeyChange::Moved {
                        from: child_from,
                        to: child_to,
                        tags,
                    }
                } else {
                    TagKeyChange::Copied { to: child_to, tags }
                });
            }
        }
        Some(changes)
    };
    let mut removed = removed_source_forgets(store, info, sources).anchored;
    let mut changes = Vec::new();
    let mut spans = Vec::with_capacity(info.items.len());
    for (i, ((src, dest), fs)) in info.items.iter().zip(&info.item_src_fs).enumerate() {
        let before = changes.len();
        if let Some(c) = item_changes(src, dest, fs.0.as_ref()) {
            changes.extend(c);
        }
        if let Some(forgets) = removed.remove(&i) {
            changes.extend(forgets);
        }
        spans.push((src.clone(), changes.len() - before));
    }
    (changes, spans)
}

/// [`removed_source_forgets`] の結果。
struct RemovedSourceForgets {
    /// 実績の項目の番号 → その項目の区間へ足す変更。
    anchored: HashMap<usize, Vec<TagKeyChange>>,
    /// 配下を通る項目が 1 件も無いフォルダーの変更。記録には積まない。
    unanchored: Vec<TagKeyChange>,
}

/// 移動の後始末（#2029）で消えた出所フォルダーの付与を落とす変更を、**どの項目の区間へ足すか**
/// ごとに組む（#2784）。
///
/// フォルダーは記録の項目ではない（降下集約・引き上げが運ぶのは配下）ので、ここで落とさないと
/// 実体の無いキーが残骸として残る。落とすのは**そのフォルダーのキーちょうど**だけ——配下は項目
/// として既に動いている（`Moved`）か、残っていれば後始末が失敗してここへ来ない。
///
/// 区間（`tag_spans`、#2496）は実績の項目と 1 対 1 で、合計が変更列の長さに一致しなければ記録が
/// 区切りを失う。そこで、**そのフォルダーの配下にあった項目すべて**の区間へ同じ変更を 1 件ずつ
/// 足す——部分的な Undo で配下の**どれか 1 つ**が戻れば、戻し転送がフォルダーを作り直す
/// （`ensure_dest_subdir`）ので、その項目の区間の打ち消しがタグを戻す（1 つの項目にだけ足すと、
/// その項目を［スキップ］して別の子だけ戻したときに作り直した親へタグが戻らない。PR#2793
/// レビュー P2）。重ねて当てても結果は同じ（落とす・戻すはどちらも冪等）。配下を通る項目が
/// 無いフォルダー（元から空だった・一覧が所在を載せていて居場所を導けない）は Undo で作り直され
/// ないので、記録に積むと打ち消し（`Copied`）が実体の無いキーへタグを戻して残骸を再生する。
/// それらは `unanchored` へ分け、前向きでだけ当てる（[`TagFollowPlan::unrecorded_changes`]）。
fn removed_source_forgets(
    store: &TagManager,
    info: &crate::application::job_manager::TransferUndoInfo,
    sources: &TagSourceKeys,
) -> RemovedSourceForgets {
    let mut out = RemovedSourceForgets {
        anchored: HashMap::new(),
        unanchored: Vec::new(),
    };
    if info.item_src_fs.len() != info.items.len() {
        return out; // 実績の列が壊れている（`resolve_transfer_like` が追従しない）。
    }
    for removed in &info.removed_sources {
        let Some(key) = removed_source_key(sources, removed) else {
            continue;
        };
        let tags = store.assigned_ids(&key);
        if tags.is_empty() {
            continue;
        }
        let change = TagKeyChange::Forgotten { key, tags };
        let under: Vec<usize> = info
            .items
            .iter()
            .zip(&info.item_src_fs)
            .enumerate()
            .filter(|(_, ((src, _), fs))| {
                is_same_filesystem(fs.0.as_ref(), removed.fs.0.as_ref())
                    && info
                        .descended_placements
                        .get(src)
                        .is_some_and(|p| placed_under(p, removed))
            })
            .map(|(i, _)| i)
            .collect();
        if under.is_empty() {
            out.unanchored.push(change);
            continue;
        }
        for i in under {
            out.anchored.entry(i).or_default().push(change.clone());
        }
    }
    out
}

/// 展開した項目の配置 `p` が、消えたフォルダー `removed` の配下にあったか（#2784）。
///
/// 起点（`sub_dirs` が空）なら同じトップレベル項目から展開しただけで配下。サブフォルダーなら
/// 出所での居場所（`origin.rel_dir` の 2 番目以降。先頭は起点自身の実名）が `sub_dirs` で始まる
/// こと——`origin` を導けない項目（一覧が所在を載せていた等）は配下と言えない。
fn placed_under(
    p: &DescendedPlacement,
    removed: &crate::application::job_manager::RemovedSource,
) -> bool {
    if p.top_src != removed.top_src {
        return false;
    }
    if removed.sub_dirs.is_empty() {
        return true;
    }
    p.origin
        .as_ref()
        .and_then(|o| o.rel_dir.get(1..))
        .is_some_and(|rel| rel.starts_with(&removed.sub_dirs))
}

/// 消えた出所フォルダーの同一性キー（#2784）。導けなければ `None`。
///
/// 頂点（`top_src`）のキーは投入時の表から引く。子の組み方は [`descended_source_key`] と同じ
/// 分け方——フラット ID はそのフォルダー自身の境界パス、MEGA は頂点からの相対区間（ハンドル）、
/// パス型は頂点のキーへ実名（`sub_dirs`）を連ねる。
fn removed_source_key(
    sources: &TagSourceKeys,
    removed: &crate::application::job_manager::RemovedSource,
) -> Option<String> {
    let top_key = sources.get(removed.fs.0.as_ref(), &removed.top_src)?;
    if removed.sub_dirs.is_empty() {
        return Some(top_key.clone());
    }
    if is_flat_id_key(top_key) {
        return Some(VirtualPath::from_string(&removed.path.to_string_lossy()).to_canonical_url());
    }
    if names_by_identity(&VirtualPath::from_string(top_key)) {
        return descendant_source_key(top_key, &removed.top_src, &removed.path);
    }
    let mut target = VirtualPath::from_string(top_key);
    for seg in &removed.sub_dirs {
        target = target.join(seg)?;
    }
    Some(target.to_canonical_url())
}

/// 境界パスの区間が同一性の宛先（MEGA）へ、別の FS からストリーミングで運んだ 1 項目の変更列
/// （#2763）。
///
/// ジョブは頂点と配下の着地を書いたノードの境界パス（`/<連鎖>/<新ハンドル>`）で記録する
/// （`landed_identity`）。頂点も配下も新しいハンドルなので、[`subtree_changes`] の接頭辞の差し替え
/// （`…/<頂点のハンドル>/x.txt`）は実在しないキーになる。頂点は実績の着地から、配下は控えた着地
/// （`descendants`）から 1 件ずつ組む。
///
/// 配下の出所キーは、フラット ID の出所なら子の境界パスそのもの（#2531）、それ以外は頂点のキーに
/// 子の境界パスの相対区間を連ねる（[`descendant_source_key`]）。着地の末尾がハンドルの形でない
/// （引き直せなかった）項目は追わない。
fn streamed_into_handles_changes(
    store: &TagManager,
    from: &str,
    src: &Path,
    dest: &Path,
    dest_dir: &VirtualPath,
    descendants: Option<&[crate::application::job_manager::DescendantLanding]>,
    is_move: bool,
) -> Vec<TagKeyChange> {
    let mut changes = Vec::new();
    let mut push = |from_key: String, landed: &Path| {
        let Some(to) = natively_moved_identity_key(dest_dir, &[], landed) else {
            return;
        };
        let tags = store.assigned_ids(&from_key);
        if tags.is_empty() {
            return;
        }
        changes.push(if is_move {
            TagKeyChange::Moved {
                from: from_key,
                to,
                tags,
            }
        } else {
            TagKeyChange::Copied { to, tags }
        });
    };
    push(from.to_string(), dest);
    let flat = is_flat_id_key(from);
    for child in descendants.into_iter().flatten() {
        let child_from = if flat {
            VirtualPath::from_string(&child.src.to_string_lossy()).to_canonical_url()
        } else {
            match descendant_source_key(from, src, &child.src) {
                Some(key) => key,
                None => continue,
            }
        };
        push(child_from, &child.dest);
    }
    changes
}

/// 頂点のキー `top_key` に、子の境界パス `child` の `top` からの相対区間を連ねた子のキー（#2763）。
/// `child` が `top` の配下でなければ `None`。
///
/// パス型の FS と MEGA の出所は、境界パスの区間がそのままキーの区間になる（名前・ハンドル）。
/// 符号化はキーの組み立て（[`VirtualPath::join`]）に任せる。
fn descendant_source_key(top_key: &str, top: &Path, child: &Path) -> Option<String> {
    let segments = |p: &Path| -> Vec<String> {
        p.to_string_lossy()
            .split(['/', '\\'])
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    let top = segments(top);
    let child = segments(child);
    let rest = child.strip_prefix(top.as_slice())?;
    if rest.is_empty() {
        return None;
    }
    let mut key = VirtualPath::from_string(top_key);
    for seg in rest {
        key = key.join(seg)?;
    }
    Some(key.to_canonical_url())
}

/// 展開（`Descend::Flatten` / `Descend::Lift`）で子へ分かれた項目の出所キーを、投入時の表
/// （`sources`）と展開時の配置（`descended`）から組む（PR#2070 レビュー）。導けなければ `None`。
///
/// `src` は実績（`outcome`）の出所——投入した項目そのものではなく、展開後の子の FS 境界パス。
/// `descended` からその配置を引き、[`DescendedPlacement::top_src`] で投入時のキーへ結び付ける。
/// パス型の出所は頂点のキーに `origin` の実名を連ねる。フラット ID の出所は子の境界パスそのもの、
/// MEGA の出所は頂点のキーに子の境界パスの相対区間（ハンドル）を連ねる（#2780）——この 2 つは
/// `origin` を見ない。
///
/// `descended` の鍵は子の境界パスで、別の接続先の同じパスの子は 1 件に上書きされる。それでも
/// 導く鍵は正しい——`DescendedPlacement` の内容（`origin` の実名列・`dest_name` / `dest_rel_dir`・
/// `top_src`）は境界パスの構造と展開前の器（横断集約は必ず `Flat`）だけから決まるので、同じ
/// パスなら同じ内容になり、出所 FS で `top_src` を表から引き分ければホストごとの子キーになる
/// （#2073）。
fn descended_source_key(
    sources: &TagSourceKeys,
    fs: &dyn FileSystem,
    descended: &HashMap<PathBuf, DescendedPlacement>,
    src: &Path,
) -> Option<String> {
    let placement = descended.get(src)?;
    let top_key = sources.get(fs, &placement.top_src)?;
    if is_flat_id_key(top_key) {
        // フラット ID のクラウドは、子自身の境界パス（`gdrive://{id}` 形）が既にその項目
        // 自身を指す。祖先を連ねる必要が無い（[`identity_key_of`] と同じ規則）。
        // **`origin` は見ない**——Google Drive は名前に `/` を置けるので `origin_of` が
        // `None` を返す子があるが、キーは名前と無関係に確定する（PR#2070 再レビュー）。
        //
        // [`identity_key_of`]: crate::application::navigator::identity_key_of
        return Some(VirtualPath::from_string(&src.to_string_lossy()).to_canonical_url());
    }
    if names_by_identity(&VirtualPath::from_string(top_key)) {
        // MEGA（#2780）はキーの区間がハンドルで、`origin` の実名を連ねると実在しないキー
        // （`…/<頂点>/S/b.txt`）になる。子の境界パスが既にハンドルの連鎖なので、頂点からの
        // 相対区間を頂点のキーへ連ねる。名前と無関係に確定するので `origin` は見ない。
        return descendant_source_key(top_key, &placement.top_src, src);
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

/// `key` がフラット ID のクラウド（Google Drive / Box / pCloud）のキーか。キーは項目自身の ID で、
/// 子のキーは親のキーの配下にならない。
fn is_flat_id_key(key: &str) -> bool {
    matches!(
        VirtualPath::from_string(key),
        VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. } | VirtualPath::PCloud { .. }
    )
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
        .filter_map(|(path, name)| Some((path.to_path_buf(), source_key(current, name, path)?)))
        .collect()
}

/// 出所の項目列から `(出所 FS, 境界パス) → 同一性キー` の表を組む（#2073）。[`source_keys`] と
/// 同じ導出で、FS を鍵に添える版。
///
/// 使いどころは [`source_keys`] と同じく、行の値が境界形へ落ちていない一覧（外部ドロップ・
/// 書庫からの取り出し等）。境界形へ落とす経路は `TagController::transfer_tag_keys` を使う。
pub fn source_keys_of<'a>(
    current: Option<&VirtualPath>,
    entries: impl IntoIterator<Item = (&'a Arc<dyn FileSystem>, &'a Path, &'a str)>,
) -> TagSourceKeys {
    let mut table = TagSourceKeys::default();
    for (fs, path, name) in entries {
        if let Some(key) = source_key(current, name, path) {
            table.insert(fs, path.to_path_buf(), key);
        }
    }
    table
}

/// 出所の項目 1 件の同一性キー。[`source_keys`] / [`source_keys_of`] が共有する導出（#2073）。
///
/// `current` が `None` なのは、アプリの一覧を経由しない出所（外部ドロップ・クリップボードの
/// `CF_HDROP`）。項目パス自身をロケーションとして解釈する——これらはローカル物理パスなので、
/// 一覧を通した場合と同じキーになる。
fn source_key(current: Option<&VirtualPath>, name: &str, path: &Path) -> Option<String> {
    match current {
        Some(listing) => crate::application::navigator::identity_key_of(listing, name, path),
        None => Some(VirtualPath::from_string(&path.to_string_lossy()).to_canonical_url()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::{SourceFs, TransferUndoInfo};
    use crate::domain::tag::TagColor;

    fn physical(p: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(p))
    }

    fn url(p: &str) -> String {
        physical(p).to_canonical_url()
    }

    /// 出所 1 つぶんのモック FS。`Arc` の番地で識別されるので、テストごと・FS ごとに
    /// 新しく作る（同じ変数を使い回した箇所だけが「同じ FS」になる）。
    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]))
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

    /// 単一 FS の転送計画（テストの大半はこれで足りる。別 FS を跨ぐケースは直接組む）。
    fn transfer(
        fs: &Arc<dyn FileSystem>,
        is_move: bool,
        dest: &str,
        srcs: &[(&str, &str)],
    ) -> TagFollowPlan {
        TagFollowPlan::Transfer {
            dest_fs: None,
            is_move,
            dest_dir: physical(dest),
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                srcs.iter()
                    .map(|(path, key)| (PathBuf::from(*path), (*key).to_string()))
                    .collect(),
            ),
            rel_dirs: HashMap::new(),
        }
    }

    /// 恒久削除の計画を組む。`entries` は `(FS 境界パス, 同一性キー)`、単一 FS。
    fn forget(fs: &Arc<dyn FileSystem>, entries: &[(&str, &str)]) -> TagFollowPlan {
        TagFollowPlan::Forget {
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                entries
                    .iter()
                    .map(|(path, key)| (PathBuf::from(*path), (*key).to_string()))
                    .collect(),
            ),
        }
    }

    /// `TransferUndoInfo` の骨組み。テストが気にする欄（`items` / `item_src_fs` /
    /// `deleted_paths` / `deleted_src_fs` / `descended_placements`）だけを渡し、他は既定値
    /// （`clean: true`・成否に関わらないその他は `false` / 空）にする。
    fn info(
        items: Vec<(PathBuf, PathBuf)>,
        item_src_fs: Vec<SourceFs>,
        deleted: Vec<PathBuf>,
        deleted_src_fs: Vec<SourceFs>,
        descended: HashMap<PathBuf, DescendedPlacement>,
    ) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items,
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            acl_snapshots: Vec::new(),
            descended_placements: descended,
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs,
            deleted_src_fs,
            deleted_paths: deleted,
        }
    }

    /// 単一 FS・単一項目の転送実績。多くのテストがこの形。
    fn transfer_info(fs: &Arc<dyn FileSystem>, src: &str, dest: &str) -> TransferUndoInfo {
        info(
            vec![(PathBuf::from(src), PathBuf::from(dest))],
            vec![SourceFs(fs.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::new(),
        )
    }

    /// MEGA 宛ての転送計画。`dest_fs` を渡すとネイティブ着地を追う（#2755）。
    fn mega_transfer(
        src_fs: &Arc<dyn FileSystem>,
        dest_fs: Option<&Arc<dyn FileSystem>>,
        is_move: bool,
        src_key: &str,
    ) -> TagFollowPlan {
        TagFollowPlan::Transfer {
            is_move,
            dest_dir: VirtualPath::from_string("mega://me@example.com/DIRB0002"),
            sources: TagSourceKeys::single_fs(
                src_fs.clone(),
                [(PathBuf::from("/DIRA0001/SUBC0003"), src_key.to_string())].into(),
            ),
            rel_dirs: HashMap::new(),
            dest_fs: dest_fs.map(|d| SourceFs(d.clone())),
        }
    }

    const MEGA_SUB: &str = "mega://me@example.com/DIRA0001/SUBC0003";

    /// 同一 FS 内の MEGA 移動は、ハンドルが変わらない実宛先へ頂点と配下のタグを移す（#2755）。
    #[test]
    fn a_native_mega_move_moves_the_tag_and_its_descendants() {
        let child = format!("{MEGA_SUB}/FILE0002");
        let (store, red, _) = store_with(&[MEGA_SUB, &child]);
        let fs = mock_fs();
        let plan = mega_transfer(&fs, Some(&fs), true, MEGA_SUB);
        let info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRB0002/SUBC0003");

        let changes = plan.resolve(&store, true, Some(&info));

        let new_sub = "mega://me@example.com/DIRB0002/SUBC0003";
        assert_eq!(changes.len(), 2, "{changes:?}");
        assert!(changes.contains(&TagKeyChange::Moved {
            from: MEGA_SUB.to_string(),
            to: new_sub.to_string(),
            tags: vec![red.clone()],
        }));
        assert!(changes.contains(&TagKeyChange::Moved {
            from: child,
            to: format!("{new_sub}/FILE0002"),
            tags: vec![red],
        }));
    }

    /// ストリーミング着地の実績は書いたノードのハンドル（#2763）。引き直せず末尾が名前の形のまま
    /// 残った実績は追わない——`/<連鎖>/report.txt` は実在しないキーになる。
    #[test]
    fn a_streamed_landing_left_as_a_name_is_not_followed() {
        let (store, _, _) = store_with(&[MEGA_SUB]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = mega_transfer(&src_fs, Some(&dest_fs), true, MEGA_SUB);
        let info = transfer_info(&src_fs, "/DIRA0001/SUBC0003", "/DIRB0002/report.txt");

        assert!(plan.resolve(&store, true, Some(&info)).is_empty());
    }

    const MEGA_DEST: &str = "mega://me@example.com/DIRB0002";

    /// 任意の出所（`src_path` → `src_key`）から MEGA の `DIRB0002` への転送計画（#2763）。
    fn into_mega(
        src_fs: &Arc<dyn FileSystem>,
        dest_fs: &Arc<dyn FileSystem>,
        is_move: bool,
        src_path: &str,
        src_key: &str,
    ) -> TagFollowPlan {
        TagFollowPlan::Transfer {
            is_move,
            dest_dir: VirtualPath::from_string(MEGA_DEST),
            sources: TagSourceKeys::single_fs(
                src_fs.clone(),
                [(PathBuf::from(src_path), src_key.to_string())].into(),
            ),
            rel_dirs: HashMap::new(),
            dest_fs: Some(SourceFs(dest_fs.clone())),
        }
    }

    /// 別の FS インスタンスの MEGA から運んだ項目は、ジョブが記録した着地（新しいハンドル）へ頂点も
    /// 配下も移る（#2763）。配下は接頭辞の差し替えでなく、控えた着地から組む。
    /// 落ちる条件: 頂点を追わない／配下を `<新頂点>/<旧ハンドル>` の実在しないキーへ移す。
    #[test]
    fn a_mega_move_from_another_fs_instance_follows_the_landed_handles() {
        let child = format!("{MEGA_SUB}/FILE0002");
        let (store, red, _) = store_with(&[MEGA_SUB, &child]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = mega_transfer(&src_fs, Some(&dest_fs), true, MEGA_SUB);
        let mut info = transfer_info(&src_fs, "/DIRA0001/SUBC0003", "/DIRB0002/NEWTOP01");
        info.descendant_items = HashMap::from([(
            PathBuf::from("/DIRA0001/SUBC0003"),
            vec![descendant(
                "/DIRA0001/SUBC0003/FILE0002",
                "/DIRB0002/NEWTOP01/NEWFIL01",
                &["sub"],
            )],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));

        assert_eq!(
            changes,
            vec![
                TagKeyChange::Moved {
                    from: MEGA_SUB.to_string(),
                    to: format!("{MEGA_DEST}/NEWTOP01"),
                    tags: vec![red.clone()],
                },
                TagKeyChange::Moved {
                    from: child,
                    to: format!("{MEGA_DEST}/NEWTOP01/NEWFIL01"),
                    tags: vec![red],
                },
            ]
        );
    }

    /// ローカルのフォルダーを MEGA へ移すと、頂点と配下のタグが新しいハンドルのキーへ移る（#2763）。
    /// 配下の出所キーは頂点のキーに子の相対区間を連ねて組む。
    /// 落ちる条件: 配下のタグが出所に残る（残骸）／`<新頂点>/a.txt` のような名前のキーへ移す。
    #[test]
    fn a_local_folder_moved_into_mega_carries_tags_to_the_new_handles() {
        let top = url(r"C:\work\dir");
        let child = url(r"C:\work\dir\sub\a.txt");
        let (store, red, _) = store_with(&[&top, &child]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = into_mega(&src_fs, &dest_fs, true, r"C:\work\dir", &top);
        let mut info = transfer_info(&src_fs, r"C:\work\dir", "/DIRB0002/NEWDIR01");
        info.descendant_items = HashMap::from([(
            PathBuf::from(r"C:\work\dir"),
            vec![
                descendant(r"C:\work\dir\sub", "/DIRB0002/NEWDIR01/NEWSUB01", &["dir"]),
                descendant(
                    r"C:\work\dir\sub\a.txt",
                    "/DIRB0002/NEWDIR01/NEWSUB01/NEWFIL01",
                    &["dir", "sub"],
                ),
            ],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&top).is_empty());
        assert!(store.assigned_ids(&child).is_empty());
        assert_eq!(
            store.assigned_ids(&format!("{MEGA_DEST}/NEWDIR01")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&format!("{MEGA_DEST}/NEWDIR01/NEWSUB01/NEWFIL01")),
            vec![red]
        );
        assert_eq!(changes.len(), 2, "{changes:?}");
    }

    /// ローカルのファイルを MEGA へコピーすると、出所のタグを残したまま新しいハンドルのキーにも付く
    /// （#2763）。落ちる条件: 追わない／出所から剥がす。
    #[test]
    fn a_local_file_copied_into_mega_tags_the_new_handle() {
        let src = url(r"C:\work\a.txt");
        let (store, red, _) = store_with(&[&src]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = into_mega(&src_fs, &dest_fs, false, r"C:\work\a.txt", &src);
        let info = transfer_info(&src_fs, r"C:\work\a.txt", "/DIRB0002/NEWFIL01");

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&src), vec![red.clone()]);
        assert_eq!(
            store.assigned_ids(&format!("{MEGA_DEST}/NEWFIL01")),
            vec![red]
        );
    }

    /// フラット ID（Google Drive）のフォルダーを MEGA へ移すと、配下は子の境界パス（ID）のキーから
    /// 新しいハンドルのキーへ移る（#2763）。落ちる条件: フラット ID の配下を追わない。
    #[test]
    fn a_flat_id_folder_moved_into_mega_carries_descendant_tags() {
        let top = VirtualPath::from_string("gdrive://top").to_canonical_url();
        let child = VirtualPath::from_string("gdrive://a").to_canonical_url();
        let (store, red, _) = store_with(&[&child]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = into_mega(&src_fs, &dest_fs, true, "gdrive://top", &top);
        let mut info = transfer_info(&src_fs, "gdrive://top", "/DIRB0002/NEWDIR01");
        info.descendant_items = HashMap::from([(
            PathBuf::from("gdrive://top"),
            vec![descendant(
                "gdrive://a",
                "/DIRB0002/NEWDIR01/NEWFIL01",
                &["Top"],
            )],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));

        assert_eq!(
            changes,
            vec![TagKeyChange::Moved {
                from: child,
                to: format!("{MEGA_DEST}/NEWDIR01/NEWFIL01"),
                tags: vec![red],
            }]
        );
    }

    /// 宛先 FS を持たない複製・計画は着地の種類を判別できないので、MEGA へは従来どおり追わない
    /// （#2763）。落ちる条件: 判別できないのにストリーミングとして追う。
    #[test]
    fn a_duplicate_into_mega_is_not_followed() {
        let (store, _, _) = store_with(&[MEGA_SUB]);
        let fs = mock_fs();
        let plan = TagFollowPlan::Duplicate {
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                [(PathBuf::from("/DIRA0001/SUBC0003"), MEGA_SUB.to_string())].into(),
            ),
            dest_dirs: [(
                PathBuf::from("/DIRA0001/SUBC0003"),
                VirtualPath::from_string("mega://me@example.com/DIRA0001"),
            )]
            .into(),
        };
        let info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRA0001/NEWDUP01");

        assert!(plan.resolve(&store, true, Some(&info)).is_empty());
    }

    /// コピーは配下が新ハンドルになるので追わない（#2755）。
    #[test]
    fn a_native_mega_copy_is_not_followed() {
        let (store, _, _) = store_with(&[MEGA_SUB]);
        let fs = mock_fs();
        let plan = mega_transfer(&fs, Some(&fs), false, MEGA_SUB);
        let info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRB0002/SUBC0003");

        assert!(plan.resolve(&store, true, Some(&info)).is_empty());
    }

    /// `dest_fs` が無い計画はネイティブ着地を判定できないので追わない（#2755）。
    #[test]
    fn a_plan_without_dest_fs_does_not_follow_into_mega() {
        let (store, _, _) = store_with(&[MEGA_SUB]);
        let fs = mock_fs();
        let plan = mega_transfer(&fs, None, true, MEGA_SUB);
        let info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRB0002/SUBC0003");

        assert!(plan.resolve(&store, true, Some(&info)).is_empty());
    }

    #[test]
    fn a_move_carries_the_tag_to_the_new_key() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![red]);
    }

    /// コピーは出所のタグを**残したまま**複製先にも付ける（Finder / DOpus と同じ挙動）。
    #[test]
    fn a_copy_tags_the_new_item_without_losing_the_source() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        apply_all(&store, &changes);

        assert_eq!(
            store.assigned_ids(&url(r"C:\work\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![red]);
    }

    /// #2261: 複製は出所ごとに違う宛先を追従できること。検索結果からの複製は項目ごとに親
    /// フォルダーが違うため、1 つの `dest_dir` を全項目へ使い回す `Transfer` の形では表せない。
    #[test]
    fn duplicate_plan_uses_each_sources_own_destination() {
        let (store, red, _) = store_with(&[&url(r"C:\dir1\a.txt"), &url(r"C:\dir2\b.txt")]);
        let fs = mock_fs();
        let plan = TagFollowPlan::Duplicate {
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                [
                    (PathBuf::from(r"C:\dir1\a.txt"), url(r"C:\dir1\a.txt")),
                    (PathBuf::from(r"C:\dir2\b.txt"), url(r"C:\dir2\b.txt")),
                ]
                .into_iter()
                .collect(),
            ),
            dest_dirs: [
                (PathBuf::from(r"C:\dir1\a.txt"), physical(r"C:\dir1")),
                (PathBuf::from(r"C:\dir2\b.txt"), physical(r"C:\dir2")),
            ]
            .into_iter()
            .collect(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![
                    (
                        PathBuf::from(r"C:\dir1\a.txt"),
                        PathBuf::from(r"C:\dir1\a~1.txt"),
                    ),
                    (
                        PathBuf::from(r"C:\dir2\b.txt"),
                        PathBuf::from(r"C:\dir2\b~1.txt"),
                    ),
                ],
                vec![SourceFs(fs.clone()), SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        assert!(apply_all(&store, &changes));

        // 出所のタグは残ったまま（複製はコピー）、それぞれ**自分の**宛先にも付くこと。
        // 全項目を 1 つの宛先へまとめる変異では、b~1.txt が dir1 の下（誤ったキー）へ付いて
        // ここが赤になる。
        assert_eq!(
            store.assigned_ids(&url(r"C:\dir1\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&url(r"C:\dir1\a~1.txt")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&url(r"C:\dir2\b.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"C:\dir2\b~1.txt")), vec![red]);
    }

    /// 宛先の名前は**実績**から取る。一意名の解決（`a (2).txt`）はワーカー側で起きるので、
    /// 投入した名前で組むと存在しないキーへタグが移る。
    #[test]
    fn the_destination_name_comes_from_the_outcome_not_from_the_source() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a (2).txt")),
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
        let fs = mock_fs();
        let plan = transfer(
            &fs,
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
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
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
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\dst", &[(r"C:\work", &url(r"C:\work"))]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work", r"D:\dst\work")),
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
        let fs = mock_fs();
        let plan = TagFollowPlan::Transfer {
            dest_fs: None,
            is_move: true,
            dest_dir: physical(r"D:\dst"),
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                [(
                    PathBuf::from(r"C:\src\2024\a.txt"),
                    url(r"C:\src\2024\a.txt"),
                )]
                .into(),
            ),
            rel_dirs: [(
                PathBuf::from(r"C:\src\2024\a.txt"),
                vec!["2024".to_string()],
            )]
            .into(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(
                &fs,
                r"C:\src\2024\a.txt",
                r"D:\dst\2024\a.txt",
            )),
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
        let fs = mock_fs();
        // 集中複写はサブフォルダーを切らない＝ `rel_dirs` は空のまま（`transfer` 既定と同じ）。
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\src\2024\a.txt", &url(r"C:\src\2024\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(
                &fs,
                r"C:\src\2024\a.txt",
                r"D:\dst\2024_a.txt",
            )),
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

        let changes = plan.resolve(&store, true, None);
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"C:\work\b.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
    }

    fn moved(from: &str, to: &str) -> TagKeyChange {
        TagKeyChange::Moved {
            from: url(from),
            to: url(to),
            tags: Vec::new(),
        }
    }

    fn landing(depart: &str, planned: &str, actual: &str) -> LandingRename {
        LandingRename {
            depart_name: depart.to_string(),
            planned: planned.to_string(),
            actual: actual.to_string(),
        }
    }

    /// #2527: 移動のやり直しが宛先の同名フォルダー `D\a` へ降りて子を運んだら、付け替えは着地側
    /// （`to`）が運んだ子の配下にあるものだけを子ごとに分ける。降りたフォルダー自身（`D\a`）と
    /// 運ばなかった子（`D\a\skip.txt`）の付け替えは捨てる——当てると利用者のフォルダーにタグが付く。
    #[test]
    fn partition_moves_under_splits_by_the_landing_to() {
        let changes = vec![
            moved(r"C:\S\a", r"C:\D\a"),
            moved(r"C:\S\a\x.txt", r"C:\D\a\x.txt"),
            moved(r"C:\S\a\sub\y.txt", r"C:\D\a\sub\y.txt"),
            moved(r"C:\S\a\skip.txt", r"C:\D\a\skip.txt"),
        ];
        let tops = vec![PathBuf::from(r"C:\D\a\x.txt"), PathBuf::from(r"C:\D\a\sub")];
        let got = partition_moves_under(&changes, &tops, true);
        assert_eq!(
            got,
            vec![
                vec![moved(r"C:\S\a\x.txt", r"C:\D\a\x.txt")],
                vec![moved(r"C:\S\a\sub\y.txt", r"C:\D\a\sub\y.txt")],
            ]
        );
    }

    /// #2527: 戻し（Undo）の着地側は `from`。同じ変更でも、`from` 側の頂点で振り分ける——`to` 側で
    /// 見ると 1 件も当たらない。
    #[test]
    fn partition_moves_under_splits_by_the_landing_from_on_undo() {
        let changes = vec![
            moved(r"C:\S\a", r"C:\D\a"),
            moved(r"C:\S\a\x.txt", r"C:\D\a\x.txt"),
        ];
        let tops = vec![PathBuf::from(r"C:\S\a\x.txt")];
        assert_eq!(
            partition_moves_under(&changes, &tops, false),
            vec![vec![moved(r"C:\S\a\x.txt", r"C:\D\a\x.txt")]]
        );
        assert_eq!(
            partition_moves_under(&changes, &tops, true),
            vec![Vec::<TagKeyChange>::new()]
        );
    }

    /// #2353: フォルダー `a -> b` の改名の記録（配下 `x.txt` の付け替えを含む）。Undo の戻しが
    /// `a (2)` に着地したら、打ち消しの着地（`from` 側）を頂点も配下も `a (2)` へ直す。`to` 側
    /// （出発）と、別の項目の変更には触らない。
    #[test]
    fn retarget_landings_moves_the_undo_landing_to_the_actual_name() {
        let changes = vec![
            moved(r"C:\w\a", r"C:\w\b"),
            moved(r"C:\w\a\x.txt", r"C:\w\b\x.txt"),
            moved(r"C:\w\c.txt", r"C:\w\e.txt"),
        ];
        let got = retarget_landings(&changes, &[landing("b", "a", "a (2)")], false);
        assert_eq!(
            got,
            vec![
                moved(r"C:\w\a (2)", r"C:\w\b"),
                moved(r"C:\w\a (2)\x.txt", r"C:\w\b\x.txt"),
                moved(r"C:\w\c.txt", r"C:\w\e.txt"),
            ]
        );
    }

    /// #2353（PR#2355 レビュー P2）: フォルダー自身は未タグで配下だけにタグがある——記録に頂点の
    /// 変更が無い——場合も、配下の着地を実際の頂点の下へ直す。頂点の変更を手がかりにすると
    /// 何も直らず、タグは衝突相手の同名の子（`a\x.txt`）へ戻される。
    #[test]
    fn retarget_landings_fixes_descendants_without_a_change_for_the_top() {
        let changes = vec![
            moved(r"C:\w\a\x.txt", r"C:\w\b\x.txt"),
            moved(r"C:\w\a\s\y.txt", r"C:\w\b\s\y.txt"),
        ];
        // Undo（`b -> a` の戻しが `a (2)` に着地）。
        assert_eq!(
            retarget_landings(&changes, &[landing("b", "a", "a (2)")], false),
            vec![
                moved(r"C:\w\a (2)\x.txt", r"C:\w\b\x.txt"),
                moved(r"C:\w\a (2)\s\y.txt", r"C:\w\b\s\y.txt"),
            ]
        );
        // Redo（`a -> b` のやり直しが `b (2)` に着地）。
        assert_eq!(
            retarget_landings(&changes, &[landing("a", "b", "b (2)")], true),
            vec![
                moved(r"C:\w\a\x.txt", r"C:\w\b (2)\x.txt"),
                moved(r"C:\w\a\s\y.txt", r"C:\w\b (2)\s\y.txt"),
            ]
        );
    }

    /// #2353: Redo（記録をそのまま当てる）は `to` 側が着地。`b.txt` が埋まっていて `b (2).txt` に
    /// 着地したら `to` を直す。計画どおりの着地・頂点の見つからない改名では変えない。
    #[test]
    fn retarget_landings_moves_the_redo_landing_and_keeps_the_rest() {
        let changes = vec![moved(r"C:\w\a.txt", r"C:\w\b.txt")];
        assert_eq!(
            retarget_landings(&changes, &[landing("a.txt", "b.txt", "b (2).txt")], true),
            vec![moved(r"C:\w\a.txt", r"C:\w\b (2).txt")]
        );
        assert_eq!(
            retarget_landings(&changes, &[landing("a.txt", "b.txt", "b.txt")], true),
            changes,
            "計画どおりなら変えない"
        );
        assert_eq!(
            retarget_landings(&changes, &[landing("zzz.txt", "b.txt", "b (2).txt")], true),
            changes,
            "出発の名前が合わない（別の項目）なら変えない"
        );
    }

    fn move_landing(planned: &str, actual: &str) -> MoveLanding {
        MoveLanding {
            planned: PathBuf::from(planned),
            actual: PathBuf::from(actual),
        }
    }

    /// #2499: 移動 `C:\src\a.txt -> C:\dst\a.txt` の戻しが `a (2).txt` に着地したら、打ち消しの
    /// 着地（`from` 側）を直す。出発側（`to`）と、別の項目の変更には触らない。
    #[test]
    fn retarget_move_landings_moves_the_undo_landing_to_the_actual_name() {
        let changes = vec![
            moved(r"C:\src\a.txt", r"C:\dst\a.txt"),
            moved(r"C:\src\b.txt", r"C:\dst\b.txt"),
        ];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"C:\src\a.txt", r"C:\src\a (2).txt")],
                false
            ),
            vec![
                moved(r"C:\src\a (2).txt", r"C:\dst\a.txt"),
                moved(r"C:\src\b.txt", r"C:\dst\b.txt"),
            ]
        );
    }

    /// #2499: やり直し（`to` 側が着地）が `C:\dst\a (2).txt` に着地したら `to` を直す。計画
    /// どおりの着地の項目はそのまま。
    #[test]
    fn retarget_move_landings_moves_the_redo_landing_and_keeps_the_rest() {
        let changes = vec![
            moved(r"C:\src\a.txt", r"C:\dst\a.txt"),
            moved(r"C:\src\b.txt", r"C:\dst\b.txt"),
        ];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[
                    move_landing(r"C:\dst\a.txt", r"C:\dst\a (2).txt"),
                    move_landing(r"C:\dst\b.txt", r"C:\dst\b.txt"),
                ],
                true
            ),
            vec![
                moved(r"C:\src\a.txt", r"C:\dst\a (2).txt"),
                moved(r"C:\src\b.txt", r"C:\dst\b.txt"),
            ]
        );
    }

    /// #2499: 頂点は名前でなくパスで特定する。フォルダー `C:\s\a`（未タグ）の配下 `a\f.txt` に
    /// だけタグがある。名前 `a` で探すと内側の `a` を頂点と取り違え、`C:\s\a\a (2)\f.txt` へ
    /// 付く（衝突相手の配下）。正しくは `C:\s\a (2)\a\f.txt`。
    #[test]
    fn retarget_move_landings_finds_the_top_by_path_not_by_name() {
        let changes = vec![moved(r"C:\s\a\a\f.txt", r"C:\d\a\a\f.txt")];
        assert_eq!(
            retarget_move_landings(&changes, &[move_landing(r"C:\s\a", r"C:\s\a (2)")], false),
            vec![moved(r"C:\s\a (2)\a\f.txt", r"C:\d\a\a\f.txt")]
        );
    }

    /// 入れ子の頂点が両方当たるときは、着地の並び順によらず計画上の頂点が長い方で付け替える
    /// （#2764 で先着から最長一致へ変えた）。落ちる条件: 先に並んだ頂点が勝つ。
    #[test]
    fn retarget_move_landings_prefers_the_longest_top_regardless_of_order() {
        let changes = vec![moved(r"C:\s\a\b\f.txt", r"C:\d\a\b\f.txt")];
        let outer = move_landing(r"C:\s\a", r"C:\s\a (2)");
        let inner = move_landing(r"C:\s\a\b", r"C:\s\a\b (2)");
        let expected = vec![moved(r"C:\s\a\b (2)\f.txt", r"C:\d\a\b\f.txt")];
        assert_eq!(
            retarget_move_landings(&changes, &[outer.clone(), inner.clone()], false),
            expected
        );
        assert_eq!(
            retarget_move_landings(&changes, &[inner, outer], false),
            expected
        );
    }

    /// #2499: 親が変わった着地・記録に頂点の見つからない着地は直さない（記録どおり）。フラット ID の
    /// クラウドの着地は実績の ID で直る（下のテスト。#2508）。
    #[test]
    fn retarget_move_landings_leaves_reparented_or_unrecorded_landings() {
        let changes = vec![moved(r"C:\src\a.txt", r"C:\dst\a.txt")];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"C:\src\a.txt", r"C:\other\a (2).txt")],
                false
            ),
            changes,
            "親が違うなら変えない"
        );
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"C:\zzz\a.txt", r"C:\zzz\a (2).txt")],
                false
            ),
            changes,
            "頂点が記録に無いなら変えない"
        );
    }

    /// #2508: Google Drive / Box からローカルへ移した項目の戻しはクラウドへ作り直すので ID が
    /// 変わる。打ち消しの着地（`from` 側＝旧 ID のキー）を実績の新しい ID のキーへ直す——旧 ID へ
    /// 戻すと新しい実体にタグが付かず、旧キーは残骸になる。記録上の着地は初回が `gdrive://{id}`、
    /// 作り直した記録（2 回目以降の戻し）では裸の ID。ID の違う別の項目には触らない。
    #[test]
    fn retarget_move_landings_rekeys_a_flat_id_undo_landing_by_the_actual_id() {
        let key = |s: &str| VirtualPath::from_string(s).to_canonical_url();
        let changes = vec![
            TagKeyChange::Moved {
                from: key("gdrive://old_a"),
                to: url(r"C:\dst\a.txt"),
                tags: Vec::new(),
            },
            TagKeyChange::Moved {
                from: key("gdrive://old_b"),
                to: url(r"C:\dst\b.txt"),
                tags: Vec::new(),
            },
        ];
        for planned in ["gdrive://old_a", "old_a"] {
            assert_eq!(
                retarget_move_landings(&changes, &[move_landing(planned, "new_a")], false),
                vec![
                    TagKeyChange::Moved {
                        from: key("gdrive://new_a"),
                        to: url(r"C:\dst\a.txt"),
                        tags: Vec::new(),
                    },
                    changes[1].clone(),
                ],
                "{planned}"
            );
        }
        let boxed = vec![TagKeyChange::Moved {
            from: key("box://11"),
            to: url(r"C:\dst\a.txt"),
            tags: Vec::new(),
        }];
        assert_eq!(
            retarget_move_landings(&boxed, &[move_landing("box://11", "22")], false),
            vec![TagKeyChange::Moved {
                from: key("box://22"),
                to: url(r"C:\dst\a.txt"),
                tags: Vec::new(),
            }]
        );
    }

    /// #2499（セルフレビュー medium）: 実際の着地はシェルが実体の綴りで返し、記録は利用者が
    /// 開いた綴りのことがある。親の大小文字が違うだけなら同じ親として直す——別の親と見なすと
    /// タグは利用者が作った同名の `a.txt` に付く。
    #[test]
    fn retarget_move_landings_treats_a_case_only_parent_difference_as_the_same_parent() {
        let changes = vec![moved(r"c:\work\a.txt", r"C:\dst\a.txt")];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"c:\work\a.txt", r"C:\Work\a (2).txt")],
                false
            ),
            vec![moved(r"c:\work\a (2).txt", r"C:\dst\a.txt")]
        );
    }

    /// #2499（PR#2505 レビュー P2）: 記録は着地の作り直しで実体の綴り（`C:\Work\a (2).txt`）に
    /// なるが、タグのキーは前回の付け替えで利用者の綴り（`c:/work/…`）のまま。次の衝突でも頂点を
    /// 見つけて直す——厳密比較だと素通りし、利用者の同名の `a (2).txt` にタグが付く。
    #[test]
    fn retarget_move_landings_finds_a_top_whose_key_is_spelled_differently() {
        let changes = vec![moved(r"c:\work\a (2).txt", r"C:\dst\a.txt")];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"C:\Work\a (2).txt", r"C:\Work\a (3).txt")],
                false
            ),
            vec![moved(r"c:\work\a (3).txt", r"C:\dst\a.txt")]
        );
    }

    /// #2499: やり直しでも、頂点のフォルダー自身は未タグで配下だけにタグがある場合に、配下の
    /// 着地を実際の頂点の下へ直す。
    #[test]
    fn retarget_move_landings_fixes_redo_descendants_without_a_change_for_the_top() {
        let changes = vec![moved(r"C:\s\a\x.txt", r"C:\d\a\x.txt")];
        assert_eq!(
            retarget_move_landings(&changes, &[move_landing(r"C:\d\a", r"C:\d\a (2)")], true),
            vec![moved(r"C:\s\a\x.txt", r"C:\d\a (2)\x.txt")]
        );
    }

    fn copied(to: &str) -> TagKeyChange {
        TagKeyChange::Copied {
            to: url(to),
            tags: Vec::new(),
        }
    }

    /// #2514: コピーのやり直しが `C:\dst\a (2).txt` に着地したら、写しの宛先（`Copied::to`）と
    /// その打ち消し（`Forgotten::key`）を着地へ直す。頂点のフォルダーが未タグで配下だけに写しが
    /// ある場合も直す。計画どおりの着地の項目と、着地を語らない付け替えには触らない。
    #[test]
    fn retarget_copy_landings_moves_copies_to_the_actual_landing() {
        let changes = vec![
            copied(r"C:\dst\a.txt"),
            TagKeyChange::Forgotten {
                key: url(r"C:\dst\a.txt"),
                tags: Vec::new(),
            },
            copied(r"C:\dst\d\x.txt"),
            copied(r"C:\dst\b.txt"),
            moved(r"C:\dst\a.txt", r"C:\dst\z.txt"),
        ];
        assert_eq!(
            retarget_copy_landings(
                &changes,
                &[
                    move_landing(r"C:\dst\a.txt", r"C:\dst\a (2).txt"),
                    move_landing(r"C:\dst\d", r"C:\dst\d (2)"),
                    move_landing(r"C:\dst\b.txt", r"C:\dst\b.txt"),
                ]
            ),
            vec![
                copied(r"C:\dst\a (2).txt"),
                TagKeyChange::Forgotten {
                    key: url(r"C:\dst\a (2).txt"),
                    tags: Vec::new(),
                },
                copied(r"C:\dst\d (2)\x.txt"),
                copied(r"C:\dst\b.txt"),
                moved(r"C:\dst\a.txt", r"C:\dst\z.txt"),
            ]
        );
    }

    /// #2514: 親が変わった着地・記録に頂点の見つからない着地は直さない（移動と同じ条件）。
    #[test]
    fn retarget_copy_landings_leaves_reparented_or_unknown_landings() {
        let changes = vec![copied(r"C:\dst\a.txt")];
        assert_eq!(
            retarget_copy_landings(
                &changes,
                &[move_landing(r"C:\dst\a.txt", r"C:\other\a (2).txt")]
            ),
            changes,
            "親が違うなら変えない"
        );
        assert_eq!(
            retarget_copy_landings(
                &changes,
                &[move_landing(r"C:\zzz\a.txt", r"C:\zzz\a (2).txt")]
            ),
            changes,
            "頂点が記録に無いなら変えない"
        );
    }

    /// #2353: 単一リネームは、実績が運ぶ実名（衝突回避で付いた `b (2).txt`）へ付け替える。
    /// 実績が無ければ投入時の名前。
    #[test]
    fn a_rename_follows_the_actual_destination_when_reported() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = TagFollowPlan::Rename {
            key: url(r"C:\work\a.txt"),
            new_name: "b.txt".to_string(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\work\a.txt"),
                    PathBuf::from(r"C:\work\b (2).txt"),
                )],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"C:\work\b (2).txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"C:\work\b.txt")).is_empty());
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
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\work\a.txt"),
                    PathBuf::from(r"C:\work\001.txt"),
                )],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);

        assert_eq!(
            store.assigned_ids(&url(r"C:\work\001.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"C:\work\b.txt")), vec![red]);
    }

    /// 一括リネームは項目ごとの変更件数を実績順に返す（#2358）。配下だけにタグがある項目は
    /// 頂点の変更が無くても件数を持ち、タグの無い項目・`sources` に無い項目は 0。
    #[test]
    fn batch_rename_resolve_with_spans_counts_changes_per_item() {
        // a は配下（x, y）だけタグ付き（頂点 a にタグ無し）。b は頂点と配下 z にタグ付き。
        let (store, _, _) = store_with(&[
            &url(r"C:\work\a\x.txt"),
            &url(r"C:\work\a\y.txt"),
            &url(r"C:\work\b"),
            &url(r"C:\work\b\z.txt"),
        ]);
        let plan = TagFollowPlan::BatchRename {
            sources: [
                (PathBuf::from(r"C:\work\a"), url(r"C:\work\a")),
                (PathBuf::from(r"C:\work\b"), url(r"C:\work\b")),
                (PathBuf::from(r"C:\work\c"), url(r"C:\work\c")),
            ]
            .into(),
        };
        let pair = |o: &str, n: &str| (PathBuf::from(o), PathBuf::from(n));
        let outcome = |items| info(items, Vec::new(), Vec::new(), Vec::new(), HashMap::new());

        let (changes, spans) = plan.resolve_with_spans(
            &store,
            true,
            Some(&outcome(vec![
                pair(r"C:\work\c", r"C:\work\003"),
                pair(r"C:\work\a", r"C:\work\001"),
                pair(r"C:\work\b", r"C:\work\002"),
                pair(r"C:\work\unknown", r"C:\work\004"),
            ])),
        );

        assert_eq!(
            spans,
            Some(vec![
                (PathBuf::from(r"C:\work\c"), 0),
                (PathBuf::from(r"C:\work\a"), 2),
                (PathBuf::from(r"C:\work\b"), 2),
                (PathBuf::from(r"C:\work\unknown"), 0),
            ])
        );
        assert_eq!(changes.len(), 4, "合計は変更列の長さに一致する");

        // `resolve` は同じ変更列を返す。
        let only_a = outcome(vec![pair(r"C:\work\a", r"C:\work\001")]);
        let (from_spans, _) = plan.resolve_with_spans(&store, true, Some(&only_a));
        assert_eq!(from_spans.len(), 2);
        assert_eq!(plan.resolve(&store, true, Some(&only_a)), from_spans);
    }

    /// #2496: 転送も項目ごとの件数を実績順に返す（移動の Undo / Redo の部分失敗でタグを分ける
    /// 区切り）。出所キーを引けない項目も件数 0 で積み、合計は変更列の長さに一致する。
    #[test]
    fn transfer_resolve_with_spans_counts_changes_per_item() {
        let (store, _, _) = store_with(&[
            &url(r"C:\work\a\x.txt"),
            &url(r"C:\work\a\y.txt"),
            &url(r"C:\work\b"),
        ]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[
                (r"C:\work\a", &url(r"C:\work\a")),
                (r"C:\work\b", &url(r"C:\work\b")),
                (r"C:\work\c", &url(r"C:\work\c")),
            ],
        );
        let pair = |s: &str, d: &str| (PathBuf::from(s), PathBuf::from(d));
        let items = vec![
            pair(r"C:\work\c", r"D:\dst\c"),
            pair(r"C:\work\a", r"D:\dst\a"),
            pair(r"C:\work\unknown", r"D:\dst\unknown"),
            pair(r"C:\work\b", r"D:\dst\b"),
        ];
        let src_fs = vec![SourceFs(fs.clone()); items.len()];
        let outcome = info(items, src_fs, Vec::new(), Vec::new(), HashMap::new());

        let (changes, spans) = plan.resolve_with_spans(&store, true, Some(&outcome));

        assert_eq!(
            spans,
            Some(vec![
                (PathBuf::from(r"C:\work\c"), 0),
                (PathBuf::from(r"C:\work\a"), 2),
                (PathBuf::from(r"C:\work\unknown"), 0),
                (PathBuf::from(r"C:\work\b"), 1),
            ])
        );
        assert_eq!(changes.len(), 3, "合計は変更列の長さに一致する");
        assert_eq!(plan.resolve(&store, true, Some(&outcome)), changes);

        // 実績が無ければ両方空（区切りは `Some` のまま）。
        assert_eq!(
            plan.resolve_with_spans(&store, true, None),
            (Vec::new(), Some(Vec::new()))
        );
    }

    /// 恒久削除は配下ごと落とす。
    #[test]
    fn a_permanent_delete_forgets_the_subtree() {
        let (store, _, _) = store_with(&[&url(r"C:\work"), &url(r"C:\work\docs\a.txt")]);
        let fs = mock_fs();
        let plan = forget(&fs, &[(r"C:\work", &url(r"C:\work"))]);

        // 成功時は実績を見ない（投入した全件を消したという契約）。
        let changes = plan.resolve(&store, true, None);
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
        let fs = mock_fs();
        let plan = forget(
            &fs,
            &[
                (r"C:\work\gone.txt", &url(r"C:\work\gone.txt")),
                (r"C:\work\left.txt", &url(r"C:\work\left.txt")),
            ],
        );

        // 1 件目は消えて 2 件目が失敗＝ジョブは Err。
        let changes = plan.resolve(
            &store,
            false,
            Some(&info(
                Vec::new(),
                Vec::new(),
                vec![PathBuf::from(r"C:\work\gone.txt")],
                vec![SourceFs(fs.clone())],
                HashMap::new(),
            )),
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
        let fs = mock_fs();
        let plan = forget(&fs, &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))]);

        let changes = plan.resolve(
            &store,
            false,
            Some(&info(
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);
        assert_eq!(store.assigned_ids(&url(r"C:\work\a.txt")), vec![red]);
    }

    /// Undo は前向きの実績を打ち消すだけ。逆向きのキーを導出し直さないので、Undo/Redo の
    /// 投入経路が前向きの合流点を通らなくても取りこぼさない。
    #[test]
    fn reverting_a_move_puts_the_tag_back() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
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
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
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
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![blue, red]);
    }

    /// 付与の無い項目の転送では、追従の対象が 1 件も出ない（保存も再描画も起こさない）。
    #[test]
    fn a_transfer_of_untagged_items_changes_nothing() {
        let (store, _, _) = store_with(&[]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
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

    /// [`source_keys_of`] は [`source_keys`] と同じ導出に FS を添える（#2073）。
    #[test]
    fn source_keys_of_attaches_the_fs_to_the_same_derivation() {
        let fs = mock_fs();
        let local = physical(r"C:\work");
        let table = source_keys_of(Some(&local), [(&fs, Path::new(r"C:\work\a.txt"), "a.txt")]);
        assert_eq!(
            table.get(fs.as_ref(), Path::new(r"C:\work\a.txt")),
            Some(&url(r"C:\work\a.txt"))
        );
        // 別の FS からは引けない（鍵は `(FS, パス)` の対）。
        assert_eq!(
            table.get(mock_fs().as_ref(), Path::new(r"C:\work\a.txt")),
            None
        );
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
    /// 落ちる条件: 子を対象外にする（従来の `sources.get(fs, src)` が無ければ `continue` する
    /// だけの実装）——引き上げた子に付いていたタグが旧ロケーションに残る。
    #[test]
    fn a_lifted_child_carries_its_tag_to_the_new_key() {
        let (store, red, _) = store_with(&[&url(r"C:\p\sub\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\p\sub\a.txt"),
            descended_placement(r"C:\p\sub", &["sub"], "a.txt"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\p\sub\a.txt"),
                    PathBuf::from(r"C:\p\a.txt"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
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
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\p\sub\inner"),
            descended_placement(r"C:\p\sub", &["sub"], "inner"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\p\sub\inner"),
                    PathBuf::from(r"C:\p\inner"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\p\sub\inner\c.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"C:\p\inner\c.txt")), vec![red]);
    }

    /// 降下集約（#1984）で畳んだ名前へ落ちたファイルも、配置から出所キーを組んで追従する。
    #[test]
    fn a_flattened_descendant_carries_its_tag_with_the_folded_name() {
        let (store, red, _) = store_with(&[&url(r"C:\proj\img\a\x.png")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[(r"C:\proj\img", &url(r"C:\proj\img"))],
        );
        let descended = HashMap::from([(
            PathBuf::from(r"C:\proj\img\a\x.png"),
            descended_placement(r"C:\proj\img", &["img", "a"], "x.png"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\proj\img\a\x.png"),
                    PathBuf::from(r"D:\out\img_a_x.png"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\proj\img\a\x.png")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\img_a_x.png")), vec![red]);
    }

    /// 移動の後始末（#2029）が消した出所フォルダー 1 件。
    fn removed_source(
        fs: &Arc<dyn FileSystem>,
        path: &str,
        top_src: &str,
        sub_dirs: &[&str],
    ) -> crate::application::job_manager::RemovedSource {
        crate::application::job_manager::RemovedSource {
            fs: SourceFs(fs.clone()),
            path: PathBuf::from(path),
            top_src: PathBuf::from(top_src),
            top_name: PathBuf::from(top_src)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            sub_dirs: sub_dirs.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// `C:\p\Sub`（`a.txt`・`S\b.txt`）を畳んで `D:\out` へ移動し、`S` と `Sub` が消えた実績。
    fn flattened_sub_info(fs: &Arc<dyn FileSystem>) -> TransferUndoInfo {
        let mut i = info(
            vec![
                (
                    PathBuf::from(r"C:\p\Sub\a.txt"),
                    PathBuf::from(r"D:\out\Sub_a.txt"),
                ),
                (
                    PathBuf::from(r"C:\p\Sub\S\b.txt"),
                    PathBuf::from(r"D:\out\Sub_S_b.txt"),
                ),
            ],
            vec![SourceFs(fs.clone()), SourceFs(fs.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::from([
                (
                    PathBuf::from(r"C:\p\Sub\a.txt"),
                    descended_placement(r"C:\p\Sub", &["Sub"], "a.txt"),
                ),
                (
                    PathBuf::from(r"C:\p\Sub\S\b.txt"),
                    descended_placement(r"C:\p\Sub", &["Sub", "S"], "b.txt"),
                ),
            ]),
        );
        i.removed_sources = vec![
            removed_source(fs, r"C:\p\Sub\S", r"C:\p\Sub", &["S"]),
            removed_source(fs, r"C:\p\Sub", r"C:\p\Sub", &[]),
        ];
        i
    }

    /// #2784: 階層を畳んで移動で空になって消えた出所フォルダー（起点 `Sub` とサブフォルダー `S`）の
    /// 付与を落とし、Undo（`revert_all`）で戻す。運んだファイルのタグは畳んだ名前の着地へ移る。
    ///
    /// 落ちる条件: 消えたフォルダーのキーが残骸として残る／Undo で戻らない。
    #[test]
    fn a_flattened_move_forgets_the_removed_source_folders() {
        let (store, red, _) = store_with(&[
            &url(r"C:\p\Sub"),
            &url(r"C:\p\Sub\S"),
            &url(r"C:\p\Sub\a.txt"),
            &url(r"C:\p\Sub\S\b.txt"),
        ]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);

        let changes = plan.resolve(&store, true, Some(&flattened_sub_info(&fs)));
        assert!(apply_all(&store, &changes));

        for gone in [
            r"C:\p\Sub",
            r"C:\p\Sub\S",
            r"C:\p\Sub\a.txt",
            r"C:\p\Sub\S\b.txt",
        ] {
            assert!(store.assigned_ids(&url(gone)).is_empty(), "{gone}");
        }
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\Sub_a.txt")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\Sub_S_b.txt")),
            vec![red.clone()]
        );

        assert!(revert_all(&store, &changes));
        for back in [
            r"C:\p\Sub",
            r"C:\p\Sub\S",
            r"C:\p\Sub\a.txt",
            r"C:\p\Sub\S\b.txt",
        ] {
            assert_eq!(store.assigned_ids(&url(back)), vec![red.clone()], "{back}");
        }
    }

    /// #2784: 消えたフォルダーの変更は、その配下にあった項目すべての区間へ数える——区間の合計が
    /// 変更列の長さと一致しないと記録が項目ごとの区切り（#2496）を失い、1 つの項目にだけ数えると
    /// その項目を［スキップ］した部分的な Undo で作り直した親へタグが戻らない（PR#2793 レビュー P2）。
    ///
    /// 落ちる条件: フォルダーの変更をどの区間にも数えない／配下でない項目へ数える／配下の一部にしか数えない。
    #[test]
    fn removed_folder_forgets_are_counted_in_the_spans_of_every_item_under_it() {
        let (store, red, _) = store_with(&[
            &url(r"C:\p\Sub"),
            &url(r"C:\p\Sub\S"),
            &url(r"C:\p\Sub\S\b.txt"),
        ]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);
        let info = flattened_sub_info(&fs);

        let (changes, spans) = plan.resolve_with_spans(&store, true, Some(&info));
        let spans = spans.expect("移動は区切りを返す");
        let forgotten = |p: &str| TagKeyChange::Forgotten {
            key: url(p),
            tags: vec![red.clone()],
        };
        assert_eq!(
            changes,
            vec![
                forgotten(r"C:\p\Sub"),
                TagKeyChange::Moved {
                    from: url(r"C:\p\Sub\S\b.txt"),
                    to: url(r"D:\out\Sub_S_b.txt"),
                    tags: vec![red.clone()],
                },
                forgotten(r"C:\p\Sub\S"),
                forgotten(r"C:\p\Sub"),
            ],
            "起点 Sub は配下の a.txt・b.txt 両方の区間、S は配下の b.txt の区間"
        );
        assert_eq!(
            spans,
            vec![
                (PathBuf::from(r"C:\p\Sub\a.txt"), 1),
                (PathBuf::from(r"C:\p\Sub\S\b.txt"), 3),
            ]
        );
        assert!(plan.unrecorded_changes(&store, Some(&info)).is_empty());
    }

    /// #2784: 配下を通る項目が無いフォルダー（元から空だった `E`）は Undo で作り直されないので、
    /// 記録には積まず、前向きでだけ当てる（`unrecorded_changes`）。
    ///
    /// 落ちる条件: 記録に積む（Undo の打ち消しが実体の無い `E` へタグを戻し、残骸を再生する）／
    /// 当てない（`E` のキーが残骸のまま残る）。
    #[test]
    fn a_removed_folder_without_items_under_it_is_forgotten_unrecorded() {
        let (store, red, _) = store_with(&[&url(r"C:\p\Sub\E")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);
        let mut info = flattened_sub_info(&fs);
        info.removed_sources
            .insert(0, removed_source(&fs, r"C:\p\Sub\E", r"C:\p\Sub", &["E"]));

        let (changes, _) = plan.resolve_with_spans(&store, true, Some(&info));
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(
            plan.unrecorded_changes(&store, Some(&info)),
            vec![TagKeyChange::Forgotten {
                key: url(r"C:\p\Sub\E"),
                tags: vec![red],
            }]
        );
        // コピーには後始末が無い。
        let copy = transfer(&fs, false, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);
        assert!(copy.unrecorded_changes(&store, Some(&info)).is_empty());
    }

    /// #2784: MEGA の出所のサブフォルダーのキーは、頂点のキーへ境界パスの相対区間（ハンドル）を
    /// 連ねたもの。実名を連ねると実在しないキー（`…/SUBC0003/S`）になる。
    ///
    /// 落ちる条件: MEGA でも `sub_dirs` の実名を連ねる。
    #[test]
    fn a_removed_mega_folder_is_forgotten_by_its_handle_chain() {
        let sub = format!("{MEGA_SUB}/DIRS0004");
        let (store, _, _) = store_with(&[&sub]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);
        let mut info = transfer_info(&fs, "/DIRA0001/SUBC0003/DIRS0004/FILE0005", r"D:\out\b.txt");
        info.descended_placements = HashMap::from([(
            PathBuf::from("/DIRA0001/SUBC0003/DIRS0004/FILE0005"),
            descended_placement("/DIRA0001/SUBC0003", &["Sub", "S"], "b.txt"),
        )]);
        info.removed_sources = vec![removed_source(
            &fs,
            "/DIRA0001/SUBC0003/DIRS0004",
            "/DIRA0001/SUBC0003",
            &["S"],
        )];

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));
        assert!(store.assigned_ids(&sub).is_empty(), "{changes:?}");
    }

    /// #2784: 付与の無いフォルダーは変更を作らない（空の `Forgotten` を積まない）。
    #[test]
    fn an_untagged_removed_folder_makes_no_change() {
        let (store, red, _) = store_with(&[&url(r"C:\p\Sub\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);

        let changes = plan.resolve(&store, true, Some(&flattened_sub_info(&fs)));
        assert_eq!(
            changes,
            vec![TagKeyChange::Moved {
                from: url(r"C:\p\Sub\a.txt"),
                to: url(r"D:\out\Sub_a.txt"),
                tags: vec![red],
            }]
        );
    }

    /// #2784: フラット ID のクラウド（Google Drive）のサブフォルダーのキーは、そのフォルダー自身の
    /// 境界パス（`gdrive://{id}`）。頂点のキーへ名前を連ねると実在しないキーになる。
    ///
    /// 落ちる条件: フラット ID でも実名を連ねる。
    #[test]
    fn a_removed_flat_id_folder_is_forgotten_by_its_own_id() {
        let sub_key = VirtualPath::from_string("gdrive://sub1").to_canonical_url();
        let (store, _, _) = store_with(&[&sub_key]);
        let fs = mock_fs();
        let top_key = VirtualPath::from_string("gdrive://top1").to_canonical_url();
        let plan = transfer(&fs, true, r"D:\out", &[("gdrive://top1", &top_key)]);
        let mut i = info(
            vec![(
                PathBuf::from("gdrive://child1"),
                PathBuf::from(r"D:\out\Top_S_b.txt"),
            )],
            vec![SourceFs(fs.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::from([(
                PathBuf::from("gdrive://child1"),
                descended_placement("gdrive://top1", &["Top", "S"], "b.txt"),
            )]),
        );
        i.removed_sources = vec![removed_source(
            &fs,
            "gdrive://sub1",
            "gdrive://top1",
            &["S"],
        )];

        let changes = plan.resolve(&store, true, Some(&i));
        assert!(apply_all(&store, &changes));
        assert!(store.assigned_ids(&sub_key).is_empty());
    }

    /// #2784: 別の出所 FS で消えた同じ境界パスのフォルダーは、その FS の頂点のキーで引く（#2073）。
    /// 投入時の表に無い FS のフォルダーには触らない。
    #[test]
    fn a_removed_folder_of_an_unknown_fs_is_left_alone() {
        let (store, _, _) = store_with(&[&url(r"C:\p\Sub")]);
        let fs = mock_fs();
        let other = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);
        let mut i = flattened_sub_info(&fs);
        i.removed_sources = vec![removed_source(&other, r"C:\p\Sub", r"C:\p\Sub", &[])];

        let changes = plan.resolve(&store, true, Some(&i));
        assert!(
            !changes
                .iter()
                .any(|c| matches!(c, TagKeyChange::Forgotten { .. })),
            "{changes:?}"
        );
    }

    /// `origin` が `None`（一覧が所在を載せていた等、#2033 の「導けない」）の展開項目は、
    /// 従来どおり対象外のまま——導けないものを既定の場所へ化けさせない（#1947）。
    #[test]
    fn a_descendant_without_an_origin_is_left_alone() {
        let (store, _, _) = store_with(&[&url(r"C:\p\sub\x.txt")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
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
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\p\sub\x.txt"),
                    PathBuf::from(r"C:\p\x.txt"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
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
        let fs = mock_fs();
        let top_key = VirtualPath::from_string("gdrive://top1").to_canonical_url();
        let plan = transfer(&fs, true, r"D:\out", &[("gdrive://top1", &top_key)]);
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
            Some(&info(
                vec![(
                    PathBuf::from("gdrive://child1"),
                    PathBuf::from(r"D:\out\img_a_b.png"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&child_key).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\img_a_b.png")), vec![red]);
    }

    // ─── #2073: 出所 FS を分ける横断集約一覧（別の接続先の同じ境界パス） ────────────

    /// 別の接続先の同じ境界パス（`/home/a.txt`）に付いた別々のタグが、それぞれ自分の宛先へ
    /// 追従する。片方だけを残す・両方とも落とす・パスだけで引く実装では落ちる。
    #[test]
    fn two_sources_with_the_same_boundary_path_move_their_own_tags() {
        let fs_a = mock_fs();
        let fs_b = mock_fs();
        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();

        let store = TagManager::new();
        let tag1 = store.create("tag1", TagColor::Red).id;
        let tag2 = store.create("tag2", TagColor::Blue).id;
        store.assign_all(&key_a, std::slice::from_ref(&tag1));
        store.assign_all(&key_b, std::slice::from_ref(&tag2));

        let mut sources = TagSourceKeys::default();
        sources.insert(&fs_a, PathBuf::from("/home/a.txt"), key_a.clone());
        sources.insert(&fs_b, PathBuf::from("/home/a.txt"), key_b.clone());
        let plan = TagFollowPlan::Transfer {
            dest_fs: None,
            is_move: true,
            dest_dir: physical(r"C:\d"),
            sources,
            rel_dirs: HashMap::new(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\d\a.txt")),
                    (
                        PathBuf::from("/home/a.txt"),
                        PathBuf::from(r"C:\d\a (2).txt"),
                    ),
                ],
                vec![SourceFs(fs_a.clone()), SourceFs(fs_b.clone())],
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        assert_eq!(changes.len(), 2, "両方の宛先へ 1 件ずつ: {changes:?}");
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"C:\d\a.txt")), vec![tag1]);
        assert_eq!(store.assigned_ids(&url(r"C:\d\a (2).txt")), vec![tag2]);
        assert!(store.assigned_ids(&key_a).is_empty());
        assert!(store.assigned_ids(&key_b).is_empty());
    }

    /// 別の接続先の同じ境界パスで、片方（host-b）だけ出所の削除に失敗したとき、残存は
    /// host-b の項目だけ——host-a は消えたので移り、host-b は写す（PR#2547 レビュー）。
    /// 落ちる条件: 残存を境界パスだけで引く（消えた host-a まで写しになり、旧キーの付与が
    /// 残骸になる）。
    #[test]
    fn a_retained_source_does_not_shadow_the_same_path_on_another_host() {
        let fs_a = mock_fs();
        let fs_b = mock_fs();
        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();

        let store = TagManager::new();
        let tag1 = store.create("tag1", TagColor::Red).id;
        let tag2 = store.create("tag2", TagColor::Blue).id;
        store.assign_all(&key_a, std::slice::from_ref(&tag1));
        store.assign_all(&key_b, std::slice::from_ref(&tag2));

        let mut sources = TagSourceKeys::default();
        sources.insert(&fs_a, PathBuf::from("/home/a.txt"), key_a.clone());
        sources.insert(&fs_b, PathBuf::from("/home/a.txt"), key_b.clone());
        let plan = TagFollowPlan::Transfer {
            dest_fs: None,
            is_move: true,
            dest_dir: physical(r"C:\d"),
            sources,
            rel_dirs: HashMap::new(),
        };

        let mut info = info(
            vec![
                (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\d\a.txt")),
                (
                    PathBuf::from("/home/a.txt"),
                    PathBuf::from(r"C:\d\a (2).txt"),
                ),
            ],
            vec![SourceFs(fs_a.clone()), SourceFs(fs_b.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::new(),
        );
        // host-b だけ出所の削除に失敗した。
        info.move_source_retained = true;
        info.retained_sources = vec![(SourceFs(fs_b.clone()), PathBuf::from("/home/a.txt"))];

        let changes = plan.resolve(&store, true, Some(&info));
        assert_eq!(changes.len(), 2, "両方の宛先へ 1 件ずつ: {changes:?}");
        apply_all(&store, &changes);

        // host-a は移った（旧キーの付与は無く、宛先に付く）。
        assert!(store.assigned_ids(&key_a).is_empty());
        assert_eq!(store.assigned_ids(&url(r"C:\d\a.txt")), vec![tag1]);
        // host-b は出所が残ったので写し（旧キーの付与も残る）。
        assert_eq!(store.assigned_ids(&key_b), vec![tag2.clone()]);
        assert_eq!(store.assigned_ids(&url(r"C:\d\a (2).txt")), vec![tag2]);
    }

    /// 部分失敗した恒久削除は、消えたと言える出所 FS の分だけ忘れる。境界パスが同じ別の
    /// 接続先の付与を巻き添えにしない。
    #[test]
    fn forget_narrows_by_source_fs_on_partial_failure() {
        let fs_a = mock_fs();
        let fs_b = mock_fs();
        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();

        let store = TagManager::new();
        let tag = store.create("tag", TagColor::Red).id;
        store.assign_all(&key_a, std::slice::from_ref(&tag));
        store.assign_all(&key_b, std::slice::from_ref(&tag));

        let mut sources = TagSourceKeys::default();
        sources.insert(&fs_a, PathBuf::from("/home/a.txt"), key_a.clone());
        sources.insert(&fs_b, PathBuf::from("/home/a.txt"), key_b.clone());
        let plan = TagFollowPlan::Forget { sources };

        // host-b だけ消えた（失敗）。
        let changes = plan.resolve(
            &store,
            false,
            Some(&info(
                Vec::new(),
                Vec::new(),
                vec![PathBuf::from("/home/a.txt")],
                vec![SourceFs(fs_b.clone())],
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);

        assert!(store.assigned_ids(&key_b).is_empty(), "host-b だけ忘れる");
        assert_eq!(store.assigned_ids(&key_a), vec![tag], "host-a は残る");
    }

    /// 実績の出所 FS の列が項目数と合わないときは、`zip` で黙って切り詰めず丸ごと対象外に
    /// する（#1947 と同じ「既定へ倒さない」規則）。
    #[test]
    fn resolve_refuses_an_outcome_whose_fs_column_is_misaligned() {
        let fs = mock_fs();
        let (store, _, _) = store_with(&[&url(r"C:\work\a.txt"), &url(r"C:\work\b.txt")]);
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[
                (r"C:\work\a.txt", &url(r"C:\work\a.txt")),
                (r"C:\work\b.txt", &url(r"C:\work\b.txt")),
            ],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![
                    (
                        PathBuf::from(r"C:\work\a.txt"),
                        PathBuf::from(r"D:\dst\a.txt"),
                    ),
                    (
                        PathBuf::from(r"C:\work\b.txt"),
                        PathBuf::from(r"D:\dst\b.txt"),
                    ),
                ],
                vec![SourceFs(fs.clone())], // 項目は 2 件なのに FS は 1 件しかない。
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        assert!(
            changes.is_empty(),
            "出所 FS の列がずれた実績は転送側も対象外"
        );

        let forget_plan = forget(
            &fs,
            &[
                (r"C:\work\a.txt", &url(r"C:\work\a.txt")),
                (r"C:\work\b.txt", &url(r"C:\work\b.txt")),
            ],
        );
        let changes = forget_plan.resolve(
            &store,
            false,
            Some(&info(
                Vec::new(),
                Vec::new(),
                vec![
                    PathBuf::from(r"C:\work\a.txt"),
                    PathBuf::from(r"C:\work\b.txt"),
                ],
                vec![SourceFs(fs.clone())], // 削除項目は 2 件なのに FS は 1 件しかない。
                HashMap::new(),
            )),
        );
        assert!(
            changes.is_empty(),
            "出所 FS の列がずれた実績は削除側も対象外"
        );
    }

    /// 展開（引き上げ・降下集約）で子へ分かれた項目も、出所 FS ごとに正しい親のキーへ
    /// 結び付く。境界パスが同じ別の接続先の子でも取り違えない。
    #[test]
    fn descended_children_of_two_hosts_follow_their_own_top_key() {
        let fs_a = mock_fs();
        let fs_b = mock_fs();
        let top_a = VirtualPath::from_string("sftp://host-a/A").to_canonical_url();
        let top_b = VirtualPath::from_string("sftp://host-b/A").to_canonical_url();
        let child_a = VirtualPath::from_string("sftp://host-a/A/x").to_canonical_url();
        let child_b = VirtualPath::from_string("sftp://host-b/A/x").to_canonical_url();

        let store = TagManager::new();
        let tag1 = store.create("tag1", TagColor::Red).id;
        let tag2 = store.create("tag2", TagColor::Blue).id;
        store.assign_all(&child_a, std::slice::from_ref(&tag1));
        store.assign_all(&child_b, std::slice::from_ref(&tag2));

        let mut sources = TagSourceKeys::default();
        sources.insert(&fs_a, PathBuf::from("/A"), top_a);
        sources.insert(&fs_b, PathBuf::from("/A"), top_b);
        let plan = TagFollowPlan::Transfer {
            dest_fs: None,
            is_move: true,
            dest_dir: physical(r"D:\d"),
            sources,
            rel_dirs: HashMap::new(),
        };
        // 子の境界パスはどちらのホストでも `/A/x` で重なるが、`DescendedPlacement` の内容は
        // 構造だけから決まるので同じ内容で構わない（出所 FS で `top_src` を引き分ける）。
        let descended = HashMap::from([(
            PathBuf::from("/A/x"),
            descended_placement("/A", &["A"], "x"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![
                    (PathBuf::from("/A/x"), PathBuf::from(r"D:\d\x")),
                    (PathBuf::from("/A/x"), PathBuf::from(r"D:\d\x (2)")),
                ],
                vec![SourceFs(fs_a.clone()), SourceFs(fs_b.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\d\x")), vec![tag1]);
        assert_eq!(store.assigned_ids(&url(r"D:\d\x (2)")), vec![tag2]);
        assert!(store.assigned_ids(&child_a).is_empty());
        assert!(store.assigned_ids(&child_b).is_empty());
    }

    // ─── #2531: フラット ID のフォルダーを他の FS へ運んだときの配下 ────────────

    fn flat_key(s: &str) -> String {
        VirtualPath::from_string(s).to_canonical_url()
    }

    fn descendant(
        src: &str,
        dest: &str,
        rel: &[&str],
    ) -> crate::application::job_manager::DescendantLanding {
        crate::application::job_manager::DescendantLanding {
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            rel_dir: rel.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// `gdrive://top` を `D:\out\Top` へ運んだ実績。配下は `a.txt`・`S`・`S\b.txt`。
    fn flat_folder_info(fs: &Arc<dyn FileSystem>) -> TransferUndoInfo {
        let mut info = transfer_info(fs, "gdrive://top", r"D:\out\Top");
        info.descendant_items = HashMap::from([(
            PathBuf::from("gdrive://top"),
            vec![
                descendant("gdrive://a", r"D:\out\Top\a.txt", &["Top"]),
                descendant("gdrive://s", r"D:\out\Top\S", &["Top"]),
                descendant("gdrive://b", r"D:\out\Top\S\b.txt", &["Top", "S"]),
            ],
        )]);
        info
    }

    /// フラット ID のフォルダーを移すと、配下（子・孫）のタグが宛先の階層のキーへ移る。
    /// 子のキー `gdrive://{id}` は親のキーの配下に無いので、接頭辞では拾えない。
    /// 落ちる条件: 配下の着地（`descendant_items`）を読まない。
    #[test]
    fn moving_a_flat_id_folder_to_a_local_dir_moves_descendant_tags() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://a"), &flat_key("gdrive://b")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );

        let changes = plan.resolve(&store, true, Some(&flat_folder_info(&fs)));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&flat_key("gdrive://a")).is_empty());
        assert!(store.assigned_ids(&flat_key("gdrive://b")).is_empty());
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\Top\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Top\S\b.txt")), vec![red]);
    }

    /// コピーなら配下のタグは写す（出所にも残る）。
    #[test]
    fn copying_a_flat_id_folder_copies_descendant_tags() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://b")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            false,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );

        let changes = plan.resolve(&store, true, Some(&flat_folder_info(&fs)));
        assert!(apply_all(&store, &changes));

        assert_eq!(
            store.assigned_ids(&flat_key("gdrive://b")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Top\S\b.txt")), vec![red]);
    }

    // ─── #2764: MEGA のフォルダーを他の FS へ運んだときの配下 ────────────

    /// MEGA の `SUBC0003`（表示名 `Sub`）を `D:\out\Sub` へ運んだ実績。配下は `FILE0002`
    /// （`a.txt`）・`DIRS0004`（`S`）・`DIRS0004/FILE0005`（`S\b.txt`）。
    fn mega_folder_info(fs: &Arc<dyn FileSystem>) -> TransferUndoInfo {
        let mut info = transfer_info(fs, "/DIRA0001/SUBC0003", r"D:\out\Sub");
        info.descendant_items = HashMap::from([(
            PathBuf::from("/DIRA0001/SUBC0003"),
            vec![
                descendant("/DIRA0001/SUBC0003/FILE0002", r"D:\out\Sub\a.txt", &["Sub"]),
                descendant("/DIRA0001/SUBC0003/DIRS0004", r"D:\out\Sub\S", &["Sub"]),
                descendant(
                    "/DIRA0001/SUBC0003/DIRS0004/FILE0005",
                    r"D:\out\Sub\S\b.txt",
                    &["Sub", "S"],
                ),
            ],
        )]);
        info
    }

    /// MEGA のフォルダーをローカルへ移すと、頂点と配下のタグが宛先の名前のキーへ移る。配下の
    /// キーの区間はハンドルなので、接頭辞の差し替えでは `D:\out\Sub\FILE0002` という実在しない
    /// キーになる。落ちる条件: 配下を接頭辞で移す／控えた配下の着地を読まない。
    #[test]
    fn moving_a_mega_folder_to_a_local_dir_moves_descendant_tags_by_name() {
        let a = format!("{MEGA_SUB}/FILE0002");
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[MEGA_SUB, &a, &b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);

        let changes = plan.resolve(&store, true, Some(&mega_folder_info(&fs)));
        assert!(apply_all(&store, &changes));

        for gone in [MEGA_SUB, &a, &b] {
            assert!(store.assigned_ids(gone).is_empty(), "{gone}");
        }
        assert!(store.assigned_ids(&url(r"D:\out\Sub\FILE0002")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub")), vec![red.clone()]);
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\Sub\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub\S\b.txt")), vec![red]);
    }

    /// コピーなら配下のタグは名前のキーへ写す（出所にも残る）。
    /// 落ちる条件: コピーでも配下を接頭辞で写す。
    #[test]
    fn copying_a_mega_folder_copies_descendant_tags_by_name() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&b]);
        let fs = mock_fs();
        let plan = transfer(&fs, false, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);

        let changes = plan.resolve(&store, true, Some(&mega_folder_info(&fs)));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&b), vec![red.clone()]);
        assert!(
            store
                .assigned_ids(&url(r"D:\out\Sub\DIRS0004\FILE0005"))
                .is_empty()
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub\S\b.txt")), vec![red]);
    }

    // ─── #2780: 出所が MEGA の展開（Flatten / Lift） ────────────

    /// MEGA の孫 `DIRS0004/FILE0005`（`S\b.txt`）の境界パス。
    const MEGA_GRANDCHILD_SRC: &str = "/DIRA0001/SUBC0003/DIRS0004/FILE0005";

    /// 展開した子 1 件を運んだ実績（出所は MEGA の `SUBC0003`）。
    fn descended_mega_info(
        fs: &Arc<dyn FileSystem>,
        src: &str,
        dest: &str,
        placement: DescendedPlacement,
    ) -> TransferUndoInfo {
        info(
            vec![(PathBuf::from(src), PathBuf::from(dest))],
            vec![SourceFs(fs.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::from([(PathBuf::from(src), placement)]),
        )
    }

    /// MEGA のフォルダーをローカルへ降下集約すると、畳んだ孫のタグが宛先の名前のキーへ移る。
    /// 落ちる条件: 子の出所キーを `origin` の実名で組む（`…/SUBC0003/S/b.txt` は実在しない
    /// キーで、付与が見つからず追従しない）。
    #[test]
    fn a_flattened_mega_descendant_carries_its_tag_by_name() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);
        let info = descended_mega_info(
            &fs,
            MEGA_GRANDCHILD_SRC,
            r"D:\out\Sub_S_b.txt",
            descended_placement("/DIRA0001/SUBC0003", &["Sub", "S"], "b.txt"),
        );

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub_S_b.txt")), vec![red]);
    }

    /// MEGA の子フォルダーをローカルへ引き上げると、子と配下（控えた着地）のタグが名前のキーへ
    /// 移る。落ちる条件: 子の出所キーを実名で組む（子の付与も配下の出所キーも見つからない）。
    #[test]
    fn a_lifted_mega_subfolder_carries_its_descendants_by_name() {
        let s = format!("{MEGA_SUB}/DIRS0004");
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&s, &b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);
        let child_src = "/DIRA0001/SUBC0003/DIRS0004";
        let mut info = descended_mega_info(
            &fs,
            child_src,
            r"D:\out\S",
            descended_placement("/DIRA0001/SUBC0003", &["Sub"], "S"),
        );
        info.descendant_items = HashMap::from([(
            PathBuf::from(child_src),
            vec![descendant(MEGA_GRANDCHILD_SRC, r"D:\out\S\b.txt", &["S"])],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&s).is_empty());
        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\S")), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&url(r"D:\out\S\b.txt")), vec![red]);
    }

    /// 同じ MEGA の中での引き上げ（ネイティブ移動、ハンドル不変）では、子の配下のタグが
    /// 親の連鎖の下へ移る。落ちる条件: 子の出所キーを実名で組む（接頭辞が付与に当たらない）。
    #[test]
    fn a_mega_descendant_lifted_natively_keeps_its_handle_chain() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&b]);
        let fs = mock_fs();
        let plan = TagFollowPlan::Transfer {
            is_move: true,
            dest_dir: VirtualPath::from_string("mega://me@example.com/DIRA0001"),
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                [(PathBuf::from("/DIRA0001/SUBC0003"), MEGA_SUB.to_string())].into(),
            ),
            rel_dirs: HashMap::new(),
            dest_fs: Some(SourceFs(fs.clone())),
        };
        let info = descended_mega_info(
            &fs,
            "/DIRA0001/SUBC0003/DIRS0004",
            "/DIRA0001/DIRS0004",
            descended_placement("/DIRA0001/SUBC0003", &["Sub"], "S"),
        );

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(
            store.assigned_ids("mega://me@example.com/DIRA0001/DIRS0004/FILE0005"),
            vec![red]
        );
    }

    /// 展開した MEGA の孫を別の MEGA（別の FS インスタンス）へ運ぶと、ジョブが記録した新しい
    /// ハンドルへタグが移る（ストリーミング、#2763 の経路）。コピーなら出所にも残る。
    /// 落ちる条件: 子の出所キーを実名で組む／ストリーミング経路へ正しい出所キーを渡さない。
    #[test]
    fn a_flattened_mega_descendant_streamed_into_another_mega_follows_the_new_handle() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        for is_move in [true, false] {
            let (store, red, _) = store_with(&[&b]);
            let src_fs = mock_fs();
            let dest_fs = mock_fs();
            let plan = into_mega(&src_fs, &dest_fs, is_move, "/DIRA0001/SUBC0003", MEGA_SUB);
            let info = descended_mega_info(
                &src_fs,
                MEGA_GRANDCHILD_SRC,
                "/DIRB0002/NEWFIL01",
                descended_placement("/DIRA0001/SUBC0003", &["Sub", "S"], "b.txt"),
            );

            let changes = plan.resolve(&store, true, Some(&info));
            assert!(apply_all(&store, &changes), "is_move={is_move}");

            let to = format!("{MEGA_DEST}/NEWFIL01");
            assert_eq!(
                store.assigned_ids(&to),
                vec![red.clone()],
                "is_move={is_move}"
            );
            let left = store.assigned_ids(&b);
            if is_move {
                assert!(left.is_empty(), "移動は出所の付与を外す");
            } else {
                assert_eq!(left, vec![red], "コピーは出所に残す");
            }
        }
    }

    /// MEGA の子は `origin` が無くても追従する——キーはハンドルの連鎖で、名前と無関係に確定する。
    /// 落ちる条件: `origin` の有無を MEGA の判定より先に見る。
    #[test]
    fn a_mega_descendant_follows_even_without_an_origin() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);
        let info = descended_mega_info(
            &fs,
            MEGA_GRANDCHILD_SRC,
            r"D:\out\Sub_S_b.txt",
            DescendedPlacement {
                dest_name: Some("Sub_S_b.txt".to_string()),
                dest_rel_dir: Vec::new(),
                origin: None,
                top_src: PathBuf::from("/DIRA0001/SUBC0003"),
            },
        );

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub_S_b.txt")), vec![red]);
    }

    /// 出所が残る移動（変換した項目を含む・出所の削除に失敗した）では、配下のタグを移さず写す。
    /// 子はまだ Drive に在るので、移すと残っている実体からタグが剥がれる（セルフレビュー high）。
    /// 落ちる条件: 項目の `retained_sources` を見ずに `Moved` を作る。
    #[test]
    fn a_move_that_keeps_its_sources_copies_descendant_tags() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://a")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );
        let mut info = flat_folder_info(&fs);
        info.retained_sources
            .push((SourceFs(fs.clone()), PathBuf::from("gdrive://top")));

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(
            store.assigned_ids(&flat_key("gdrive://a")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Top\a.txt")), vec![red]);
    }

    /// 出所が残る移動では、トップレベル項目自身のタグも移さず写す（#2543）。Google ドキュメント
    /// を含むフォルダーは `Converted` で Drive に残るので、移すと残っている `Top` からタグが剥がれ、
    /// ローカルの写しにだけ付く。
    /// 落ちる条件: 頂点の `subtree_changes` にジョブの `is_move` をそのまま渡す。
    #[test]
    fn a_move_that_keeps_its_top_level_source_copies_its_tag() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://top")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );
        let mut info = flat_folder_info(&fs);
        info.retained_sources
            .push((SourceFs(fs.clone()), PathBuf::from("gdrive://top")));

        let changes = plan.resolve(&store, true, Some(&info));
        assert_eq!(
            changes,
            vec![TagKeyChange::Copied {
                to: url(r"D:\out\Top"),
                tags: vec![red.clone()],
            }]
        );
        assert!(apply_all(&store, &changes));

        assert_eq!(
            store.assigned_ids(&flat_key("gdrive://top")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Top")), vec![red]);
    }

    /// パス型の出所（SFTP）で出所の削除に失敗したときも、頂点と接頭辞で拾う配下を移さず写す
    /// （#2543）。配下は `descendant_items` でなく接頭辞で拾われるので、子だけ直した #2531 の経路
    /// には乗らない。
    /// 落ちる条件: 頂点か接頭辞配下のどちらかを `Moved` にする（出所側のタグが消える）。
    #[test]
    fn a_retained_path_keyed_source_copies_its_subtree_tags() {
        let top = VirtualPath::from_string("sftp://host/home/U").to_canonical_url();
        let child = VirtualPath::from_string("sftp://host/home/U/a.txt").to_canonical_url();
        let (store, red, _) = store_with(&[&top, &child]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/home/U", &top)]);
        let mut info = transfer_info(&fs, "/home/U", r"D:\out\U");
        info.retained_sources
            .push((SourceFs(fs.clone()), PathBuf::from("/home/U")));

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(
            changes
                .iter()
                .all(|c| matches!(c, TagKeyChange::Copied { .. })),
            "出所が残った項目の変更はすべて写し: {changes:?}"
        );
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&top), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&child), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&url(r"D:\out\U")), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&url(r"D:\out\U\a.txt")), vec![red]);
    }

    /// 出所が残ったかは項目ごとに決まる。同じ移動で `Converted`（出所が残る）の B の隣にある、
    /// 実際に削除された A の子は移る（`gdrive://a1` のタグが消え宛先に付く）。B の子は写す。
    /// 落ちる条件: ジョブ全体のフラグ（`move_source_retained`）で子の移動か写しかを決める
    /// （A の子まで写しになり、消えた A の子の付与が残骸になる）。
    #[test]
    fn a_move_keeps_descendants_of_a_deleted_top_moving_beside_a_retained_one() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://a1"), &flat_key("gdrive://b1")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[
                ("gdrive://ta", &flat_key("gdrive://ta")),
                ("gdrive://tb", &flat_key("gdrive://tb")),
            ],
        );
        let mut info = transfer_info(&fs, "gdrive://ta", r"D:\out\TA");
        info.items
            .push((PathBuf::from("gdrive://tb"), PathBuf::from(r"D:\out\TB")));
        info.item_src_fs.push(info.item_src_fs[0].clone());
        info.move_source_retained = true;
        info.retained_sources
            .push((SourceFs(fs.clone()), PathBuf::from("gdrive://tb")));
        info.descendant_items = HashMap::from([
            (
                PathBuf::from("gdrive://ta"),
                vec![descendant("gdrive://a1", r"D:\out\TA\a1.txt", &["TA"])],
            ),
            (
                PathBuf::from("gdrive://tb"),
                vec![descendant("gdrive://b1", r"D:\out\TB\b1.txt", &["TB"])],
            ),
        ]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&flat_key("gdrive://a1")).is_empty());
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\TA\a1.txt")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&flat_key("gdrive://b1")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\TB\b1.txt")), vec![red]);
    }

    /// 配下の変更は頂点の項目の件数に入る（#2496 の部分失敗の分割が項目ごとの区間で切るため）。
    /// 落ちる条件: 配下の変更を項目のループの外で足す。
    #[test]
    fn descendant_changes_count_toward_their_top_item_span() {
        let (store, _, _) = store_with(&[
            &flat_key("gdrive://top"),
            &flat_key("gdrive://a"),
            &flat_key("gdrive://b"),
        ]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );

        let (changes, spans) = plan.resolve_with_spans(&store, true, Some(&flat_folder_info(&fs)));
        assert_eq!(changes.len(), 3);
        assert_eq!(spans, Some(vec![(PathBuf::from("gdrive://top"), 3)]));
    }

    /// パス型の出所の子は接頭辞で拾われるので、配下の着地が実績に載っていても足さない。
    /// 落ちる条件: 出所の形を見ずに配下を足す（同じ付け替えが 2 度積まれる）。
    #[test]
    fn descendants_of_a_path_keyed_source_are_not_followed_twice() {
        let child = url(r"C:\work\Top\a.txt");
        let (store, _, _) = store_with(&[&child]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[(r"C:\work\Top", &url(r"C:\work\Top"))],
        );
        let mut info = transfer_info(&fs, r"C:\work\Top", r"D:\out\Top");
        info.descendant_items = HashMap::from([(
            PathBuf::from(r"C:\work\Top"),
            vec![descendant(
                r"C:\work\Top\a.txt",
                r"D:\out\Top\a.txt",
                &["Top"],
            )],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert_eq!(
            changes,
            vec![TagKeyChange::Moved {
                from: child,
                to: url(r"D:\out\Top\a.txt"),
                tags: store.assigned_ids(&url(r"C:\work\Top\a.txt")),
            }]
        );
    }

    /// 戻し（ローカル → Google Drive）は配下も作り直すので、子の ID も変わる。配下の着地から
    /// 子の打ち消しの着地を新しい ID のキーへ直す。頂点の着地と一緒に渡しても互いを壊さない。
    /// 落ちる条件: 配下の着地を足さない（子が旧 ID のキーへ戻って残骸になる）。
    #[test]
    fn undo_relands_descendant_tags_on_new_flat_ids() {
        let changes = vec![
            TagKeyChange::Moved {
                from: flat_key("gdrive://top"),
                to: url(r"D:\out\Top"),
                tags: Vec::new(),
            },
            TagKeyChange::Moved {
                from: flat_key("gdrive://b"),
                to: url(r"D:\out\Top\S\b.txt"),
                tags: Vec::new(),
            },
        ];
        // 戻しのジョブは `D:\out\Top` を送り、配下を裸の新しい ID へ作り直す。
        let reverse = [
            descendant(r"D:\out\Top\S", "new_s", &["Top"]),
            descendant(r"D:\out\Top\S\b.txt", "new_b", &["Top", "S"]),
        ];
        let mut landings = vec![move_landing("gdrive://top", "new_top")];
        landings.extend(descendant_flat_landings(&changes, &reverse, false));

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![
                TagKeyChange::Moved {
                    from: flat_key("gdrive://new_top"),
                    to: url(r"D:\out\Top"),
                    tags: Vec::new(),
                },
                TagKeyChange::Moved {
                    from: flat_key("gdrive://new_b"),
                    to: url(r"D:\out\Top\S\b.txt"),
                    tags: Vec::new(),
                },
            ]
        );
    }

    /// MEGA から運び出した項目の戻しは実体を作り直すので、頂点のハンドルが変わる。実績の新しい
    /// ハンドルのキーへ付け替える（#2764）。
    /// 落ちる条件: MEGA の着地を付け替えない（旧ハンドルのキーへ戻って残骸になる）。
    #[test]
    fn undo_relands_a_mega_top_on_the_new_handle() {
        let changes = vec![TagKeyChange::Moved {
            from: MEGA_SUB.to_string(),
            to: url(r"D:\out\Sub"),
            tags: Vec::new(),
        }];
        let landings = [move_landing("/DIRA0001/SUBC0003", "/DIRA0001/NEWTOP01")];

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![TagKeyChange::Moved {
                from: flat_key("mega://me@example.com/DIRA0001/NEWTOP01"),
                to: url(r"D:\out\Sub"),
                tags: Vec::new(),
            }]
        );
    }

    /// 配下は自分の着地で 1 件ずつ新しいハンドルのキーへ付け替わり、頂点の接頭辞差し替えに負けない。
    /// 落ちる条件: 配下の着地を拾わない／頂点の接頭辞差し替えが勝って
    /// `…/NEWTOP01/DIRS0004/FILE0005` になる（最長一致を外す）。
    #[test]
    fn undo_relands_mega_descendants_on_new_handles() {
        let child = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let changes = vec![
            TagKeyChange::Moved {
                from: MEGA_SUB.to_string(),
                to: url(r"D:\out\Sub"),
                tags: Vec::new(),
            },
            TagKeyChange::Moved {
                from: child,
                to: url(r"D:\out\Sub\S\b.txt"),
                tags: Vec::new(),
            },
        ];
        let reverse = [
            descendant(r"D:\out\Sub\S", "/DIRA0001/NEWTOP01/NEWDIR01", &["Sub"]),
            descendant(
                r"D:\out\Sub\S\b.txt",
                "/DIRA0001/NEWTOP01/NEWDIR01/NEWFIL01",
                &["Sub", "S"],
            ),
        ];
        let mut landings = vec![move_landing("/DIRA0001/SUBC0003", "/DIRA0001/NEWTOP01")];
        landings.extend(descendant_flat_landings(&changes, &reverse, false));

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![
                TagKeyChange::Moved {
                    from: flat_key("mega://me@example.com/DIRA0001/NEWTOP01"),
                    to: url(r"D:\out\Sub"),
                    tags: Vec::new(),
                },
                TagKeyChange::Moved {
                    from: flat_key("mega://me@example.com/DIRA0001/NEWTOP01/NEWDIR01/NEWFIL01"),
                    to: url(r"D:\out\Sub\S\b.txt"),
                    tags: Vec::new(),
                },
            ]
        );
    }

    /// 頂点が未タグで配下だけにタグがあっても、配下は自分の着地で新しいハンドルのキーへ付け替わる。
    /// 頂点の着地は配下のキーの祖先として見つかるが、最長一致で配下自身の着地が勝つ。
    /// 落ちる条件: 頂点の接頭辞差し替えが勝って `…/NEWTOP01/FILE0002`（実在しないキー）になる。
    #[test]
    fn undo_relands_a_descendant_of_an_untagged_mega_top_on_its_own_handle() {
        let changes = vec![TagKeyChange::Moved {
            from: format!("{MEGA_SUB}/FILE0002"),
            to: url(r"D:\out\Sub\a.txt"),
            tags: Vec::new(),
        }];
        let reverse = [descendant(
            r"D:\out\Sub\a.txt",
            "/DIRA0001/NEWTOP01/NEWFIL01",
            &["Sub"],
        )];
        let mut landings = vec![move_landing("/DIRA0001/SUBC0003", "/DIRA0001/NEWTOP01")];
        landings.extend(descendant_flat_landings(&changes, &reverse, false));

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![TagKeyChange::Moved {
                from: flat_key("mega://me@example.com/DIRA0001/NEWTOP01/NEWFIL01"),
                to: url(r"D:\out\Sub\a.txt"),
                tags: Vec::new(),
            }]
        );
    }

    /// ローカル → MEGA の移動のやり直しは MEGA へ作り直すので、着地側の `to` を実績のハンドルへ直す。
    /// 落ちる条件: やり直しの向き（`landing_is_to`）で MEGA の着地を付け替えない。
    #[test]
    fn redo_into_mega_relands_on_new_handles() {
        let changes = vec![TagKeyChange::Moved {
            from: url(r"C:\work\dir"),
            to: format!("{MEGA_DEST}/OLDTOP01"),
            tags: Vec::new(),
        }];
        let landings = [move_landing("/DIRB0002/OLDTOP01", "/DIRB0002/NEWTOP02")];

        assert_eq!(
            retarget_move_landings(&changes, &landings, true),
            vec![TagKeyChange::Moved {
                from: url(r"C:\work\dir"),
                to: format!("{MEGA_DEST}/NEWTOP02"),
                tags: Vec::new(),
            }]
        );
    }

    /// 接続型 FS（SFTP）へ移した記録の戻しでも、配下の着地を拾う。接続型の境界パスは
    /// `/home/Top/b.txt` で、`boundary_url` では接続先を復元できず照合キーでは一致しない。
    /// 落ちる条件: 子を照合キーだけで引く（境界パスの完全一致を見ない）。
    #[test]
    fn undo_relands_descendant_tags_landed_on_a_connection_fs() {
        let sftp = VirtualPath::from_string("sftp://host/home/Top/b.txt");
        assert_eq!(sftp.fs_boundary_path(), PathBuf::from("/home/Top/b.txt"));
        let changes = vec![TagKeyChange::Moved {
            from: flat_key("gdrive://b"),
            to: sftp.to_canonical_url(),
            tags: Vec::new(),
        }];
        let reverse = [descendant("/home/Top/b.txt", "new_b", &["Top"])];
        let landings = descendant_flat_landings(&changes, &reverse, false);

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![TagKeyChange::Moved {
                from: flat_key("gdrive://new_b"),
                to: sftp.to_canonical_url(),
                tags: Vec::new(),
            }]
        );
    }

    /// #2781: コピーの Redo の配下は、前回の着地と今回の着地を子の出所で突き合わせる。着地が変わった
    /// 子だけが `(前回, 今回)` の対になる。
    /// 落ちる条件: 出所での突き合わせを取り違える／同じ着地の子を除かない／片側にしか無い子を含める。
    #[test]
    fn relanded_copy_descendants_pairs_children_by_source() {
        let top = PathBuf::from("/SRC/Top");
        let previous = HashMap::from([(
            top.clone(),
            vec![
                descendant("/SRC/Top/c1", "/P/OLD1", &["Top"]),
                descendant("/SRC/Top/c2", "/P/SAME", &["Top"]),
            ],
        )]);
        let current = HashMap::from([(
            top,
            vec![
                descendant("/SRC/Top/c1", "/P/NEW1", &["Top"]),
                descendant("/SRC/Top/c2", "/P/SAME", &["Top"]),
                descendant("/SRC/Top/c3", "/P/NEW3", &["Top"]),
            ],
        )]);
        assert_eq!(
            relanded_copy_descendants(&previous, &current),
            vec![move_landing("/P/OLD1", "/P/NEW1")]
        );
    }
}
