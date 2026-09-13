//! 集中複写 / 集中移動でマークしたフォルダーの配下全階層を集める（#1984）。
//!
//! #1479 で入ったのは**配置だけ**——一覧が載せた所在を名前の頭へ畳む形で、畳むのは
//! トップレベル項目の名前だけだった。マークしたフォルダーは `src_a_img` と改名されるが、
//! 配下は元の階層のまま運ばれる。あふw の「集中複写・集中移動」の主な使い方（普通の
//! フォルダー一覧でフォルダーをマークして中身を集める）はそれではできない。
//!
//! # なぜグループ分けの前で展開するのか
//!
//! 「降りる」を [`copy_one_item`](crate::application::job_manager) の中に書くと、
//! **ローカル同士のネイティブ転送を通らない**。同一インスタンスの転送は
//! `copy_items_partial`（`IFileOperation`）へトップレベル項目のまま渡るので、器を作らずに
//! 配下を撒く判断がシェルの内側に届かない。降ろせるのは
//! [`group_transfer_items`](super::jobs::group_transfer_items) より**前**、ジョブの入口だけ。
//!
//! ここで展開すると、以降の項目は**すべてファイル**になり、畳んだ名前は既存の
//! [`TransferSource::dest_name`] にそのまま乗る（トップレベル項目の改名は #1479 が
//! 両経路で通してある）。つまりネイティブ / ストリーミングのどちらも 1 行も変えなくてよい。
//!
//! # 決めたこと
//!
//! - **起点はマークしたフォルダーの親**（＝一覧の起点）。フォルダー自身の名前が畳んだ名前の
//!   頭に残るので、`img/a/x.png` と `doc/a/x.png` を同時にマークしても衝突しない。
//! - **サブフォルダー自身は項目にしない。** 集めるのはファイルなので、空のフォルダーは
//!   宛先に現れない。
//! - **空になった出所フォルダーは、移動では消す（#2029）。** 原語は
//!   [`WritableFileSystem::remove_empty_dir`]（空でなければ失敗する。持たない FS は既定で
//!   何もしない）。開いたフォルダーを [`OpenedSource`] として持ち帰り、`MoveJob` が運び終えた
//!   あとに深い順で試す。空でない（列挙が返さなかった子・スキップした子・運べなかった子が
//!   残っている）フォルダーは原語が失敗するので残る。列挙に失敗したフォルダーと reparse point
//!   の起点は対象にしない。copy では出所が残るのが正しいので呼ばない。Undo は
//!   `ensure_dest_subdir` が中間フォルダーを作り直すので影響を受けない。
//! - **降下した move も可逆**（#2030 / #2033）。判断は投入側から記録側へ移った——投入側は降下の
//!   有無に関わらず `selection_src_parent` をそのまま渡し、記録側（`build_transfer_record` /
//!   `build_partial_transfer_record`）が `PendingTransfer::descended` を見て、`TransferUndoInfo`
//!   の [`DescendedPlacement`] から `OperationRecord::Move::undo_placements`（宛先パス →
//!   戻し先の相対階層と元の名前）を導く。配置はここ（`expand_descended`）が展開時に FS から
//!   返された**実名**で組む——実績パスの綴りを割って導く形と違い、パーセントエンコード済みの
//!   URL（SharePoint / OneDrive / Dropbox）でもフラット id（Google Drive / Box）でも同じ経路で
//!   扱える。**導けなければ今までどおり `Opaque`**（`origin_of` が `None` を返す場合。理由は
//!   同関数の doc を参照）。copy は生成物をごみ箱送りするだけなので、この変更に関わらず
//!   展開後も可逆のまま。
//! - **一覧（#1904）からの再試行も降下のまま**。展開でトップレベルが入れ替わるので、
//!   ジョブが実際に扱った項目列を `TransferReport::sources` で持ち帰り、降りなかった行には
//!   畳み済み接頭辞（[`folded_prefix`]）を添える。どちらも欠けると再試行が壊れる
//!   ——前者が無いと展開後のファイルの行が owner を引き当てられずに黙って落ち、後者が
//!   無いと再試行した枝が接頭辞を失う（PR#2027 の再レビュー）。
//!
//! # 引き上げも同じ入口で展開する（#1439）
//!
//! 「サブフォルダー内容の引き上げ」（選択したフォルダーの直下の子をそのまま 1 段上へ move し、
//! 空になった器を消す）は [`Descend::Flatten`] と同じ入口（`group_transfer_items` の前）で
//! 展開するが、違いは 3 つ——**1 段だけ降りる**（配下全階層は降りない）、**名前を畳まない**
//! （`dest_name` は付けない）、**サブフォルダーは階層ごと 1 項目**（`Flatten` はファイルへ展開
//! するがサブフォルダー自身は項目にしない）。器は深さ 0 の [`OpenedSource`] としてだけ持ち帰る
//! ——直下の子は展開しないので、これより深い `OpenedSource` は積まない。
//!
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem

use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, Descend, DescendOrigin, DescendedPlacement, EmptyDirRemoval, FailureDetail,
    FileType, ProgressInfo, TransferSource, UnfinishedItem, UnfinishedKind, VecSink,
    descended_flatten_name,
};
use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// [`expand_descended`] の結果（#2033 / #2029）。
pub(super) struct DescendExpansion {
    /// 展開後の項目列（従来の戻り値そのもの）。
    pub items: Vec<TransferSource>,
    /// 項目ごとの配置。**キーは出所パス**（[`TransferSource::path`] ＝ 実績
    /// `TransferUndoInfo::items` の `src` と同じ値）。降下の指示が 1 つも無ければ空。
    pub placements: HashMap<PathBuf, DescendedPlacement>,
    /// 降下で開いた出所フォルダー（#2029）。移動が運び終えたあとに深い順で消しに行く材料。
    /// 降下の指示が無ければ空。
    pub opened: Vec<OpenedSource>,
}

/// 降下で開いた出所フォルダー（#2029）。
///
/// `depth` は起点＝0、サブフォルダーは `sub_dirs.len()`（そのフォルダーへ辿り着くまでに
/// 通過したサブフォルダーの数）。深さを持つのは
/// [`remove_emptied_sources`] が深い順に消すため——`path.components().count()` で比べられるのは
/// パス型 FS だけで、フラット id の FS（Google Drive / Box）では 1 セグメントしか無い。
pub(super) struct OpenedSource {
    pub fs: Arc<dyn crate::domain::FileSystem>,
    pub path: PathBuf,
    pub depth: usize,
}

/// 出所での居場所を組む（#2033）。**導けないときは `None`** で、記録側はそれを見て転送ごと
/// 非可逆へ倒す。
///
/// 導けないのは 2 つの場合:
///
/// - **一覧が所在を載せている**（`folded` が真）… 集中複写 / 集中移動は所在を名前の頭へ畳むので、
///   `dest_name` が埋まっているのは「この項目が一覧の起点の直下に居なかった」ことを意味する。
///   戻し先（`PendingTransfer::src_dir`）は**選択項目が並んでいた場所**なので、そこからの相対を
///   ここで組む材料が無い。**「導けなかった」を既定の場所へ化けさせない**（#1947 の教訓）。
///   なお、いま所在を載せる一覧（検索 / タグ集約）は合成一覧なので `src_dir` 自体が `None` になり
///   記録は非可逆へ倒れるが、それは別の場所が持つ性質なので**ここで暗黙の前提にしない**。
/// - **1 段の子として解釈できない綴り**が混ざっている… `TransferSource::with_rel_segments` /
///   `with_dest_name` は「検証済みの値をそのまま写す」契約なので、検査はここでしか行われない。
///   Google Drive は名前に `/` を置けるので、そのままセグメントにすると宛先で 2 段になる。
///
/// 検査は [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name) で行う。
/// [`is_generatable_name`](crate::domain::file_name::is_generatable_name)（Windows の生成規則）は
/// **課さない**——ここで決めるのは「これから作る名前」ではなく**その FS に現にあった名前**で、
/// 戻し先は出所そのものだから。厳しい側へ倒すと `a*b.txt`（Google Drive / WebDAV では実在する）が
/// 1 件混ざるだけでバッチ全体の Undo が無言で消える（#2030 のセルフレビュー medium）。
fn origin_of(rel_dir: &[String], name: &str, folded: bool) -> Option<DescendOrigin> {
    if folded {
        return None;
    }
    if !crate::domain::fs_boundary_path::is_plain_child_name(name) {
        return None;
    }
    if rel_dir
        .iter()
        .any(|s| !crate::domain::fs_boundary_path::is_plain_child_name(s))
    {
        return None;
    }
    Some(DescendOrigin {
        rel_dir: rel_dir.to_vec(),
        name: name.to_string(),
    })
}

/// 列挙中に進捗を出す間隔（見つけたファイル数）。
///
/// 進捗ダイアログは `processed_items > 0` になるまで `reveal` しない（#904 の表示規則）ので、
/// ここで出す通知は**分母を先に届けるだけ**でバーは見えない。件数ごとに間引くのは、
/// 巨大な木で 1 ファイルごとにウィンドウメッセージを撃たないため。
const PROGRESS_EVERY: usize = 64;

/// 降下集約（#1984）の指示が付いた項目を、配下のファイル 1 件 1 項目へ展開する。
///
/// [`TransferSource::descend`] が `None` の項目はそのまま通す。[`Descend::Flatten`] でも
/// **実体がディレクトリでなければそのまま通す**——一覧のスナップショットは古くなりうるので、
/// 降りる前に出所 FS へ引き直す。**引けなかった項目は運ばず** `unfinished` へ載せる
/// （理由は本体のコメント）。
///
/// # 進捗と中断
///
/// 列挙は投入時ではなくジョブスレッドで走るので UI は塞がない。クラウドでは列挙自体が遅い
/// （#445）ため、[`PROGRESS_EVERY`] 件ごとに「見つけた件数」を分母として通知する。中断は
/// **項目ごとの確認と、FS へ渡したトークンの両方**で見る（[`list_children`]）——呼び出し側の
/// 確認だけでは 1 ディレクトリの列挙が終わるまで効かない。展開し終えた時点で分母は
/// **真のファイル数**になるので、転送の進捗（`cross_fs_copy_items` の `total_items`）は
/// 今より正確になる（#904 / #1234）。
///
/// # 降りないもの
///
/// - `..`（[`FileType::ParentDir`]）… 列挙が返す親エントリ。**一覧には載せない**——実体では
///   ないので、利用者から見て「運ばれなかった項目」ではない。
/// - reparse point（ジャンクション / シンボリックリンク）… #1516 と同じ規約。自分の祖先を
///   指すジャンクションで際限なく深くなる。**起点そのもの**（マークしたフォルダー）は
///   利用者が明示的に選んだので 1 回だけ降りる——`copy_one_item` の `top_src` と同じ扱い。
/// - 列挙に失敗したフォルダー … そのフォルダーの配下だけを諦めて先へ進む。1 つの失敗で
///   選択全体を落とすと、運べるはずだった残りまで運べなくなる。
///
/// **降りなかったものは `unfinished` へ載せる**（#1904）。`log::warn!` だけで済ませると、
/// 「配下全階層を集める」と言った機能が黙って一部を取りこぼしたことに利用者が気付けない
/// ——ログに書いても誰も読まない。`copy_one_item` が降りなかった reparse point に対して
/// `note_skipped` するのと同じ扱いで、あちらと違って**ここで載せないと誰も載せない**
/// （展開後の項目はファイルばかりなので、転送側は降りなかったリンクの存在を知らない）。
///
/// 置き場所（[`UnfinishedItem::rel_dir`]）には**その枝の畳み済み接頭辞**を入れる
/// （[`folded_prefix`]）。集中複写は宛先の下にサブフォルダーを切らないので、一覧から再試行
/// した項目の着地点は宛先の直下だが、**名前の頭に付く接頭辞は残さないと失われる**
/// ——`img/a/broken` を再試行して `broken_x.png` になると、別フォルダーの同名ファイルとの
/// 衝突をこの機能が防げない。読み替えは `transfer_report_controller::retry_sources` が
/// `owner.descend` を見て行う。
pub(super) fn expand_descended(
    items: &[TransferSource],
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    unfinished: &mut Vec<UnfinishedItem>,
) -> Result<DescendExpansion, AppError> {
    // 降下の指示が 1 つも無ければ、従来の転送と 1 バイトも違わない道を通す
    // （`get_item` の往復も 1 回払わない）。
    if items.iter().all(|item| item.descend.is_none()) {
        return Ok(DescendExpansion {
            items: items.to_vec(),
            placements: HashMap::new(),
            opened: Vec::new(),
        });
    }

    let mut expanded: Vec<TransferSource> = Vec::with_capacity(items.len());
    let mut placements: HashMap<PathBuf, DescendedPlacement> = HashMap::new();
    let mut opened: Vec<OpenedSource> = Vec::new();
    let mut found = 0usize;

    for item in items {
        let descend = match item.descend {
            None => {
                placements.insert(
                    item.path.clone(),
                    DescendedPlacement {
                        dest_name: item.dest_name.clone(),
                        dest_rel_dir: item.rel_dir.clone(),
                        origin: origin_of(&[], &item.name, item.dest_name.is_some()),
                        top_src: item.path.clone(),
                    },
                );
                expanded.push(item.clone());
                continue;
            }
            Some(d) => d,
        };
        // 一覧が「フォルダー」と言っていても、投入までの間に消えている / 別物になっている
        // ことはある。降りる前に出所 FS へ引き直す。
        //
        // **引けなかったら運ばない**（PR#2027 レビュー P2）。ここでそのまま通すと、`get_item`
        // が一時的に失敗しただけの場合に**フォルダー全体が階層付きで運ばれる**——利用者が
        // 頼んだのは平坦化なのに、後段の `copy_items_partial` / `move_items_partial` は別の
        // 呼び出しなので成功しうる。move ではさらに悪く、**残すはずの器まで動く**。
        //
        // 落としても黙って減りはしない——列挙に失敗した枝と同じく `unfinished` へ載せるので、
        // 完了時の一覧に理由付きで並び、そこから再試行できる。
        let entry = match item.fs.get_item(&item.path) {
            Ok(entry) => entry,
            Err(e) => {
                log::warn!("降下集約の対象 {:?} を引けないため運ばない: {e}", item.path);
                unfinished.push(UnfinishedItem {
                    src: item.path.clone(),
                    name: item.name.clone(),
                    top_src: item.path.clone(),
                    rel_dir: Vec::new(),
                    kind: UnfinishedKind::Failed {
                        detail: FailureDetail::of(&e),
                    },
                });
                continue;
            }
        };

        let separator = match descend {
            Descend::Lift => {
                expand_lifted(
                    item,
                    entry,
                    progress,
                    cancellation_token,
                    unfinished,
                    &mut placements,
                    &mut opened,
                    &mut expanded,
                    &mut found,
                )?;
                continue;
            }
            Descend::Flatten { separator } => separator,
        };

        if !entry.is_dir() {
            placements.insert(
                item.path.clone(),
                DescendedPlacement {
                    dest_name: item.dest_name.clone(),
                    dest_rel_dir: item.rel_dir.clone(),
                    origin: origin_of(&[], &entry.name, item.dest_name.is_some()),
                    top_src: item.path.clone(),
                },
            );
            expanded.push(item.clone());
            continue;
        }

        // 起点が reparse point なら、配下のファイルは降りて運ぶが（`copy_one_item` の
        // `top_src` と同じ規約）、後始末（#2029）の対象にはしない——`remove_dir` はジャンクションを
        // リンク先が空でなくても消してしまう。
        let origin_is_reparse = entry.is_reparse_point();

        // 畳んだ名前の頭。一覧が所在を載せていれば #1479 が畳んだ名前（`src_img`）、
        // 載せていなければ**FS が返した実名**——`TransferSource::name` は進捗ダイアログ用の
        // 表示名で、フラット id の FS では実名と一致する保証が無い（#467）。
        let top_name = entry.name.clone();
        let base = item.dest_name.clone().unwrap_or(entry.name);

        // 幅優先（`pop_front`）。列挙が返した順のまま、浅い側から並ぶ。3 つめは**そのフォルダー
        // 自身の名前**——列挙に失敗したときの一覧の名前欄に使う。`dir` から導かないのは、
        // フラット id 系では `file_name()` が id を返すから（`UnfinishedItem::name` の規約）。
        let mut queue: VecDeque<(PathBuf, Vec<String>, String)> = VecDeque::new();
        queue.push_back((item.path.clone(), Vec::new(), top_name.clone()));

        while let Some((dir, sub_dirs, dir_name)) = queue.pop_front() {
            if cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let children = match list_children(item.fs.as_ref(), &dir, cancellation_token) {
                Ok(children) => children,
                // 中断は「運べなかった項目」ではない。利用者が止めたのだから、一覧へ載せずに
                // ジョブごと畳む（`copy_one_item` が競合ダイアログのキャンセルを一覧へ載せない
                // のと同じ規約）。
                Err(e) if matches!(e, AppError::OperationCancelled) => return Err(e),
                Err(e) => {
                    log::warn!("降下集約の列挙に失敗したため配下を諦める {dir:?}: {e}");
                    // 置き場所は**この枝の畳み済み接頭辞**（下のコメント）。自分の名前は
                    // `sub_dirs` の末尾なので、そこを落とした列が接頭辞になる。
                    unfinished.push(UnfinishedItem {
                        src: dir,
                        name: dir_name,
                        top_src: item.path.clone(),
                        rel_dir: folded_prefix(
                            &base,
                            &sub_dirs[..sub_dirs.len().saturating_sub(1)],
                        ),
                        kind: UnfinishedKind::Failed {
                            detail: FailureDetail::of(&e),
                        },
                    });
                    continue;
                }
            };
            // 開いたフォルダー（#2029）。起点（`sub_dirs` が空）が reparse point のときだけ除く
            // ——列挙に失敗したフォルダーはこの match で既に `continue` しているので、ここに
            // 来る時点で「列挙に成功したフォルダー」に絞れている。
            if !(sub_dirs.is_empty() && origin_is_reparse) {
                opened.push(OpenedSource {
                    fs: item.fs.clone(),
                    path: dir,
                    depth: sub_dirs.len(),
                });
            }
            for child in children {
                if cancellation_token.load(Ordering::Relaxed) {
                    return Err(AppError::OperationCancelled);
                }
                if child.file_type == FileType::ParentDir {
                    continue;
                }
                if child.is_reparse_point() {
                    log::warn!(
                        "降下集約は起点より下の reparse point へ降りない（#1516）: {:?}",
                        child.path
                    );
                    unfinished.push(UnfinishedItem {
                        src: child.path,
                        name: child.name,
                        top_src: item.path.clone(),
                        rel_dir: folded_prefix(&base, &sub_dirs),
                        kind: UnfinishedKind::Skipped,
                    });
                    continue;
                }
                if child.is_dir() {
                    let mut deeper = sub_dirs.clone();
                    deeper.push(child.name.clone());
                    queue.push_back((child.path, deeper, child.name));
                    continue;
                }
                let dest_name = descended_flatten_name(&base, &sub_dirs, &child.name, separator);
                // 出所での居場所。`top_name` を先頭に置いて `sub_dirs` を続けた列——`base`
                // （畳んだ名前。一覧が所在を載せていると `src_img` のような合成名になる）
                // ではなく、FS が返した実名の列。
                let mut origin_rel = Vec::with_capacity(sub_dirs.len() + 1);
                origin_rel.push(top_name.clone());
                origin_rel.extend(sub_dirs.iter().cloned());
                placements.insert(
                    child.path.clone(),
                    DescendedPlacement {
                        dest_name: dest_name.clone(),
                        dest_rel_dir: item.rel_dir.clone(),
                        origin: origin_of(&origin_rel, &child.name, item.dest_name.is_some()),
                        top_src: item.path.clone(),
                    },
                );
                expanded.push(TransferSource {
                    dest_name,
                    path: child.path,
                    name: child.name,
                    fs: item.fs.clone(),
                    // 集中複写はサブフォルダーを切らない（#1479）ので実際には空だが、
                    // 器の値をそのまま引き継ぐ——ここで `Vec::new()` と書くと、器に
                    // 相対階層が載る日に黙って落ちる。
                    rel_dir: item.rel_dir.clone(),
                    // 展開し終えた項目はファイル。二度目の降下は起きない。
                    descend: None,
                });
                found += 1;
                if found.is_multiple_of(PROGRESS_EVERY) {
                    progress(collecting(found, &top_name));
                }
            }
        }
    }

    // 分母を確定させた 1 通（進捗ダイアログはここで作られ、転送が始まるまで現れない）。
    progress(collecting(expanded.len(), ""));
    Ok(DescendExpansion {
        items: expanded,
        placements,
        opened,
    })
}

/// [`Descend::Lift`] の展開（#1439）。直下の子（ファイルもフォルダーも）をそのまま 1 件 1 項目に
/// して親（`item.rel_dir`）へ運び、名前は畳まない。列挙は 1 段だけ（非再帰）。
///
/// `entry` は呼び出し元が `get_item` で引き直した実体。**実体がフォルダーでなければ運ばない**
/// ——引き上げは「自分の親へ運ぶ」操作なので、[`Descend::Flatten`] のようにそのまま通すと
/// 自己転送（親であり自分自身でもある器へ、自分自身を move しようとする）になる。
#[allow(clippy::too_many_arguments)]
fn expand_lifted(
    item: &TransferSource,
    entry: crate::domain::file_system::FileItem,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    unfinished: &mut Vec<UnfinishedItem>,
    placements: &mut HashMap<PathBuf, DescendedPlacement>,
    opened: &mut Vec<OpenedSource>,
    expanded: &mut Vec<TransferSource>,
    found: &mut usize,
) -> Result<(), AppError> {
    if !entry.is_dir() {
        unfinished.push(UnfinishedItem {
            src: item.path.clone(),
            name: entry.name,
            top_src: item.path.clone(),
            rel_dir: Vec::new(),
            kind: UnfinishedKind::Skipped,
        });
        return Ok(());
    }

    let children = match list_children(item.fs.as_ref(), &item.path, cancellation_token) {
        Ok(children) => children,
        Err(e) if matches!(e, AppError::OperationCancelled) => return Err(e),
        Err(e) => {
            log::warn!(
                "引き上げの対象 {:?} の列挙に失敗したため運ばない: {e}",
                item.path
            );
            unfinished.push(UnfinishedItem {
                src: item.path.clone(),
                name: entry.name,
                top_src: item.path.clone(),
                rel_dir: Vec::new(),
                kind: UnfinishedKind::Failed {
                    detail: FailureDetail::of(&e),
                },
            });
            return Ok(());
        }
    };

    // 起点が reparse point なら、開いたフォルダーとしては後始末（#2029）の対象にしない
    // ——`remove_dir` はジャンクションをリンク先が空でなくても消してしまう。
    if !entry.is_reparse_point() {
        opened.push(OpenedSource {
            fs: item.fs.clone(),
            path: item.path.clone(),
            depth: 0,
        });
    }

    let name_key = item.fs.name_equivalence().name_key(&entry.name);

    for child in children {
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        if child.file_type == FileType::ParentDir {
            continue;
        }
        // 器と同名の子は、引き上げた先（親）で器自身と衝突するので運ばない。
        if item.fs.name_equivalence().name_key(&child.name) == name_key {
            unfinished.push(UnfinishedItem {
                src: child.path,
                name: child.name,
                top_src: item.path.clone(),
                rel_dir: Vec::new(),
                kind: UnfinishedKind::Skipped,
            });
            continue;
        }
        placements.insert(
            child.path.clone(),
            DescendedPlacement {
                dest_name: None,
                dest_rel_dir: item.rel_dir.clone(),
                origin: origin_of(std::slice::from_ref(&entry.name), &child.name, false),
                top_src: item.path.clone(),
            },
        );
        expanded.push(TransferSource {
            path: child.path,
            name: child.name,
            fs: item.fs.clone(),
            rel_dir: item.rel_dir.clone(),
            dest_name: None,
            descend: None,
        });
        *found += 1;
        if found.is_multiple_of(PROGRESS_EVERY) {
            progress(collecting(*found, &entry.name));
        }
    }

    Ok(())
}

/// 開いた出所フォルダーの後始末（#2029）。
///
/// `remove_dir_all` 相当は使わない——1 件ずつ [`WritableFileSystem::remove_empty_dir`]（空でなければ
/// 失敗する）を呼ぶ。**深い順に試す**のは、親を先に試すとまだ子フォルダーが残っていて必ず
/// 失敗するため。ローカルのシェル経路にある前例
/// `local_filesystem::transfer::remove_emptied_sources` と同じ規約——空でないフォルダーは削除
/// そのものが失敗する原語に乗る。
///
/// **`Err` で止めない**。空でないための失敗は正しい振る舞いで、警告にはしない（`log::debug!`）。
pub(super) fn remove_emptied_sources(
    mut opened: Vec<OpenedSource>,
    cancellation_token: &AtomicBool,
) {
    opened.sort_by_key(|o| Reverse(o.depth));
    for o in opened {
        if cancellation_token.load(Ordering::Relaxed) {
            return;
        }
        let Some(w) = o.fs.as_writable() else {
            log::debug!(
                "出所 FS は書き込み能力を持たないため空フォルダーの後始末をしない: {:?}",
                o.path
            );
            continue;
        };
        match w.remove_empty_dir(&o.path) {
            Ok(EmptyDirRemoval::Removed) => {
                log::info!("空になった出所フォルダーを削除: {:?}", o.path);
            }
            Ok(EmptyDirRemoval::Unsupported) => {
                log::debug!("この FS は空フォルダー削除の原語を持たない: {:?}", o.path);
            }
            Err(e) => {
                log::debug!("出所フォルダーは空でないため残す: {:?} ({e})", o.path);
            }
        }
    }
}

/// 降りなかった項目の [`UnfinishedItem::rel_dir`] に入れる**畳み済み接頭辞の列**（#1984）。
///
/// 枠の意味は「トップレベル項目の名前から始まる、その項目を包んでいたものの列」で、通常の
/// 転送では**宛先の下に切るサブフォルダー**として読まれる。集中複写はサブフォルダーを切らない
/// ので、`retry_sources` は同じ列を**名前の頭へ畳む材料**として読む（読み替えの分岐は
/// `owner.descend` が持つ）。
///
/// ここを空にすると、再試行した項目が接頭辞を失って宛先の直下へ素の名前で落ちる
/// ——`img/broken` を再試行すると `img_broken_x.png` ではなく `broken_x.png` になり、
/// 別フォルダーの同名ファイルとの衝突をこの機能が防げなくなる（PR#2027 の再レビュー）。
fn folded_prefix(base: &str, sub_dirs: &[String]) -> Vec<String> {
    let mut prefix = Vec::with_capacity(sub_dirs.len() + 1);
    prefix.push(base.to_string());
    prefix.extend(sub_dirs.iter().cloned());
    prefix
}

/// 1 ディレクトリを列挙する。**中断トークンを FS まで渡す**（PR#2027 レビュー P2）。
///
/// [`collect_directory`](crate::domain::file_system::collect_directory) を使わないのはそのため
/// ——あちらは `list_directory(.., None)` を呼ぶので、**トークンは 1 ディレクトリの列挙が
/// 終わってからしか見られない**。呼び出し側のループで確認しても、巨大な単一ディレクトリや
/// クラウドの列挙の**最中**には効かず、Issue が問題にしている列挙コストへの中断にならない。
/// 実装側は列挙ループの中で見ている（`local_filesystem::query` / Graph の `check_cancellation`）
/// ので、渡せば実際に効く。
fn list_children(
    fs: &dyn crate::domain::FileSystem,
    dir: &std::path::Path,
    cancellation_token: &AtomicBool,
) -> Result<Vec<crate::domain::file_system::FileItem>, AppError> {
    let mut sink = VecSink::default();
    fs.list_directory(dir, &mut sink, Some(cancellation_token))?;
    Ok(sink.items)
}

/// 列挙中の進捗通知。`processed_items` は 0 のままなので、ダイアログは作られても現れない。
fn collecting(found: usize, current: &str) -> ProgressInfo {
    ProgressInfo {
        total_items: found,
        processed_items: 0,
        total_bytes: 0,
        processed_bytes: 0,
        current_item_name: current.to_string(),
        byte_scope: ByteProgressScope::Item,
    }
}
