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
//!
//! # #2229 マスクによる範囲指定
//!
//! 保持フィルター（#1347）の照合語を、フォルダーを選んだコピー / 移動の「配下の列挙」にも
//! 効かせる（[`TransferSource::subtree`]）。ここで（`copy_one_item` の中や FS 実装の中でなく）
//! 展開する理由は [`Descend`] と同じ——**ネイティブ転送（`IFileOperation`）もこの絞り込みを
//! 通る**必要があるので、`group_transfer_items` より前で個々のファイル項目へ分解しておくしか
//! ない。
//!
//! マスクは `descend` と独立に付く（フォルダーをマークしただけで平坦化も引き上げも指示しない
//! 通常のコピー / 移動でも効く）。決めたこと:
//!
//! - **フォルダーは必ず辿り、ファイルは一致したものだけを項目化する。** 空の展開（1 件も
//!   一致しない）はエラーにしない——利用者は「その照合語に合う配下だけ」を期待しているので、
//!   0 件は正しい答えでありうる。
//! - **一致ゼロで終わったフォルダーには宛先で空の器を作らない。** 器を作ってから空チェックで
//!   消す形は、途中で消えたはずの器が中断や失敗で残る競争を生む。展開の時点で「運ぶファイルが
//!   1 件もない」と分かっているなら、そもそも項目化しない。
//! - **move の後始末（#2029 `opened`）は「運び出した」フォルダーだけに絞る。** マスクなしの
//!   降下集約は配下を空にする前提（全部運ぶ）なので、開いたフォルダーは無条件に後始末の対象
//!   にしてよかった。マスク付きでは「元から空だった」「一致ゼロで空のまま残った」フォルダーが
//!   混ざるので、それらまで `remove_emptied_sources` に渡すと、**利用者が意図的に残したはずの
//!   ファイルが無い枝を、たまたま空だったからと消してしまう**——運ばなかった枝は元のまま
//!   残るのが正しい。
//! - **コピーの Undo は宛先に作ったフォルダーを残す（既知の限界）。** Undo が扱うのは展開後の
//!   ファイル（生成物をごみ箱へ送る）だけで、`ensure_dest_subdir` が宛先に作ったサブフォルダーは
//!   記録に載らない——階層再現（#1645）と同じ。
//! - **メタデータ条件（`width:` / `taken:` / `artist:` 等, #2577）はジョブが 1 件ずつ読んで評価する。**
//!   [`ItemCondition::parse`](crate::application::item_condition::ItemCondition::parse) はこれらを
//!   落とす（読み取りに I/O が要る）ので、照合は [`SubtreeMask`] に委ねる——安い条件（名前・サイズ・
//!   日付）を先に当て、通ったファイルだけ `RoleKind::Metadata` で値を読む。フォルダー・相対パス・
//!   異常名は読まず不一致（ローカル実体の無い起点ではメタデータ条件は 0 件）。直接選んだファイルに
//!   マスクが付いた場合も、メタデータ条件があるときだけ評価する（[`expand_descended`]）。
//! - [`Descend::Lift`] はマスクを無視する。引き上げは「器の直下の子を 1 段上へ」運ぶ操作で、
//!   配下を列挙する操作ではない。
//!
//! # #1406 除外パターン
//!
//! 包含マスクの裏返し（[`SubtreeFilter::Exclude`]）。同じ入口で展開する理由も同じだが、
//! 形は違う——包含マスクは「一致したファイルだけ」を運ぶのでファイルへ分解するしかないのに
//! 対し、除外は「除外に当たらない残り全部」を運ぶので、**除外物を 1 つも含まない枝は
//! フォルダーのまま運べる**。分解は除外物を含む枝（汚れた枝）にだけ限る（詳細は
//! [`expand_excluded`]）。空のフォルダーも「中身が全部除外されたフォルダー」も宛先に現れる
//! （後者は [`DescendExpansion::ensure_dirs`] で器だけ作る）。[`Descend::Flatten`] /
//! [`Descend::Lift`] とは併用しない（除外付きの転送は通常の配置でしか投入されない）ので、
//! 両者の腕では除外を見ない。

use crate::application::job_manager::UnfinishedRows;
use crate::application::roles_updater::RoleResolver;
use crate::application::subtree_mask::SubtreeMask;
use crate::domain::error::AppError;
use crate::domain::exclude_patterns::ExcludePatterns;
use crate::domain::file_system::{
    ByteProgressScope, Descend, DescendOrigin, DescendedPlacement, EmptyDirRemoval, FailureDetail,
    FileItem, FileSystem, FileType, ProgressInfo, SubtreeFilter, TransferSource, UnfinishedItem,
    UnfinishedKind, VecSink, descended_flatten_name,
};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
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
    /// 宛先に**空で**作るサブフォルダーの相対階層（#1406）。除外の展開で「中身が全部除外された」
    /// フォルダーは運ぶ項目を 1 件も持たないので、グループの `ensure_dest_subdir` が作らない
    /// ——ジョブはグループの転送より前にこれらを作る。除外の指示が無ければ空。
    pub ensure_dirs: Vec<Vec<String>>,
}

/// 降下で開いた出所フォルダー（#2029）。
///
/// `top_src` はそのフォルダーを開いた投入時トップレベル項目の境界パス（`item.path`）、
/// `sub_dirs` は起点から辿ったサブフォルダーの実名列（起点自身は空）。深さは `sub_dirs.len()`
/// （起点＝0）で、[`remove_emptied_sources`] が深い順に消すために使う——
/// `path.components().count()` で比べられるのはパス型 FS だけで、フラット id の FS
/// （Google Drive / Box）では 1 セグメントしか無い。`top_src` と `sub_dirs` は消した結果を
/// タグ追従（#2784）へ返すときにも使う。
pub(super) struct OpenedSource {
    pub fs: Arc<dyn crate::domain::FileSystem>,
    pub path: PathBuf,
    pub top_src: PathBuf,
    /// 起点フォルダーの FS が返した実名（#2784）。Undo の戻し先 `src_parent` からの階層は
    /// `[top_name] + sub_dirs`。
    pub top_name: String,
    pub sub_dirs: Vec<String>,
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
/// （[`folded_prefix`]。起点自身が列挙できなかった行だけは空——[`failed_listing_prefix`]）。
/// 集中複写は宛先の下にサブフォルダーを切らないので、一覧から再試行
/// した項目の着地点は宛先の直下だが、**名前の頭に付く接頭辞は残さないと失われる**
/// ——`img/a/broken` を再試行して `broken_x.png` になると、別フォルダーの同名ファイルとの
/// 衝突をこの機能が防げない。読み替えは `transfer_report_controller::retry_sources` が
/// `owner.descend` を見て行う。
///
/// マスクのメタデータ条件（#2577）の値は `metadata` で読む。本番のジョブ（`jobs.rs`）は
/// `infrastructure::item_metadata::MetadataResolver` を渡し、テストは偽のリゾルバを渡す
/// （この層を Infrastructure へ依存させない。`docs/dev/architecture.md` の原則 2）。
pub(super) fn expand_descended(
    items: &[TransferSource],
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    rows_out: &mut UnfinishedRows,
    metadata: &dyn RoleResolver,
) -> Result<DescendExpansion, AppError> {
    // 降下の指示もマスクも 1 つも無ければ、従来の転送と 1 バイトも違わない道を通す
    // （`get_item` の往復も 1 回払わない）。
    if items
        .iter()
        .all(|item| item.descend.is_none() && item.subtree.is_none())
    {
        return Ok(DescendExpansion {
            items: items.to_vec(),
            placements: HashMap::new(),
            opened: Vec::new(),
            ensure_dirs: Vec::new(),
        });
    }

    let mut expanded: Vec<TransferSource> = Vec::with_capacity(items.len());
    let mut placements: HashMap<PathBuf, DescendedPlacement> = HashMap::new();
    let mut opened: Vec<OpenedSource> = Vec::new();
    let mut ensure_dirs: Vec<Vec<String>> = Vec::new();
    let mut found = 0usize;
    // 直接選んだファイルに付いたマスク（#2577）の解釈。投入側は全項目に同じマスクを配るので、
    // 文字列が変わったときだけ組み直す（ファイルごとに解析・正規表現の組み立てを繰り返さない）。
    let mut top_mask: Option<(String, SubtreeMask)> = None;
    // 展開が長引いたときだけ「収集中」を知らせる（#2577）。
    let mut ticker = CollectTicker::new();
    // 項目ごとの取りこぼし行（#2648）。内部ヘルパーは `Vec` に積むので、**その項目由来の行**を
    // 次の項目の頭（と最後）で `item.fs` と対にして `rows_out` へ移す。`continue` の経路も
    // 同じ場所で拾える。`?` で抜けるときは `expand_descended` ごと `Err` で、一覧は書かれない。
    let mut unfinished: Vec<UnfinishedItem> = Vec::new();
    let mut unfinished_fs: Option<&Arc<dyn FileSystem>> = None;

    for item in items {
        if let Some(fs) = unfinished_fs.take() {
            rows_out.extend(fs, std::mem::take(&mut unfinished));
        }
        unfinished_fs = Some(&item.fs);
        // 直接選んだファイルもメタデータを 1 件ずつ読みうる（#2577）ので、項目ごとに中断を見る。
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        ticker.tick(expanded.len(), &item.name, progress);
        let descend = match item.descend {
            None => {
                // `descend` の指示は無いが配下の絞り込みだけ付いている——通常のコピー / 移動で
                // フォルダーを選んだが、配下は照合語（保持フィルター #2229 / 条件付き転送
                // #1451）で絞りたい、または除外パターン（#1406）で間引きたい場合。
                let Some(filter) = item.subtree.as_ref() else {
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
                };
                // 絞り込みありは `Descend::Flatten` と同じ理由でここで一度実体を引き直す
                // （投入までの間に消えている / 別物になっていることがあるため）。
                let entry = match item.fs.get_item(&item.path) {
                    Ok(entry) => entry,
                    Err(e) => {
                        log::warn!("配下を絞る対象 {:?} を引けないため運ばない: {e}", item.path);
                        unfinished.push(UnfinishedItem {
                            src: item.path.clone(),
                            name: item.name.clone(),
                            top_src: item.path.clone(),
                            rel_dir: Vec::new(),
                            kind: UnfinishedKind::Failed {
                                detail: FailureDetail::of(&e),
                            },
                            landed_name: None,
                        });
                        continue;
                    }
                };
                if !entry.is_dir() {
                    // ファイルそのものに付いた絞り込みは、原則効かせない（利用者が明示的に選んだ）。
                    // 除外パターンに当たる直接選択のファイルは投入側（`selection_sources_inner`）
                    // が落としている。保持スコープ（#2229）もファイルにマスクを付けないので
                    // 「直接選んだファイルは常に対象」の規約は変わらない。
                    //
                    // 例外（#2577）: 包含マスクがメタデータ条件を読むときだけ評価する。直接選んだ
                    // ファイルにマスクが付くのは、条件付き操作（#1451 / #2240）がメタデータ条件を
                    // UI スレッドで読めないため投入側がジョブへ委ねたときだけ。不一致なら黙って
                    // 運ばない（`placements` / `expanded` / `unfinished` のどれにも載せない）。
                    if let SubtreeFilter::Include(mask) = filter {
                        if top_mask.as_ref().is_none_or(|(text, _)| text != mask) {
                            top_mask = Some((mask.clone(), SubtreeMask::parse(mask)));
                        }
                        if let Some((_, parsed)) = &top_mask
                            && parsed.reads_metadata()
                            && !parsed.matcher(metadata).matches(&entry)
                        {
                            continue;
                        }
                    }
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
                match filter {
                    SubtreeFilter::Include(mask) => expand_masked(
                        item,
                        entry,
                        mask,
                        progress,
                        cancellation_token,
                        &mut unfinished,
                        &mut placements,
                        &mut opened,
                        &mut expanded,
                        &mut found,
                        metadata,
                        &mut ticker,
                    )?,
                    // 除外は「運び出して空にした」フォルダーを作らない——降りたフォルダーには
                    // 必ず除外物が残るので、移動の後始末（`opened`）は積まない。
                    SubtreeFilter::Exclude(patterns) => expand_excluded(
                        item,
                        entry,
                        patterns,
                        progress,
                        cancellation_token,
                        &mut ExcludeOut {
                            unfinished: &mut unfinished,
                            placements: &mut placements,
                            expanded: &mut expanded,
                            ensure_dirs: &mut ensure_dirs,
                            found: &mut found,
                        },
                    )?,
                }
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
                    landed_name: None,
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
                    &mut unfinished,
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

        // 保持フィルター（#2229）。マスクが付いていれば、集中複写でもファイルは一致した
        // ものだけへ絞る。1 回だけ組んで while ループ全体で使い回す。
        // メタデータ条件（#2577）はここで 1 件ずつ読んで評価する。
        let mask_condition = item.include_mask().map(SubtreeMask::parse);
        let mask_matcher = mask_condition.as_ref().map(|m| m.matcher(metadata));
        let mask_matches_all = mask_condition
            .as_ref()
            .map(SubtreeMask::is_empty)
            .unwrap_or(true);
        // opened の絞り込み（マスクがある場合だけ。無ければ従来どおり無条件で積む）。
        let mut masked_opened_candidates: Vec<(Vec<String>, PathBuf)> = Vec::new();
        let mut masked_carried: HashSet<Vec<String>> = HashSet::new();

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
                    unfinished.push(UnfinishedItem {
                        src: dir,
                        name: dir_name,
                        top_src: item.path.clone(),
                        rel_dir: failed_listing_prefix(&base, &sub_dirs),
                        kind: UnfinishedKind::Failed {
                            detail: FailureDetail::of(&e),
                        },
                        landed_name: None,
                    });
                    continue;
                }
            };
            // 開いたフォルダー（#2029）。起点（`sub_dirs` が空）が reparse point のときだけ除く
            // ——列挙に失敗したフォルダーはこの match で既に `continue` しているので、ここに
            // 来る時点で「列挙に成功したフォルダー」に絞れている。
            if !(sub_dirs.is_empty() && origin_is_reparse) {
                if item.include_mask().is_some() {
                    // マスクありは「運び出した」フォルダーだけに絞るので、いったん候補として
                    // 控えるだけにする（下の for ループ末で確定させる）。
                    masked_opened_candidates.push((sub_dirs.clone(), dir));
                } else {
                    opened.push(OpenedSource {
                        fs: item.fs.clone(),
                        path: dir,
                        top_src: item.path.clone(),
                        top_name: top_name.clone(),
                        sub_dirs: sub_dirs.clone(),
                    });
                }
            }
            for child in children {
                if cancellation_token.load(Ordering::Relaxed) {
                    return Err(AppError::OperationCancelled);
                }
                if child.file_type == FileType::ParentDir {
                    continue;
                }
                // 中身を透過的に読める tag（重複除去など）は実体なので運ぶ（#2402）。
                if child.is_opaque_reparse_point() {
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
                        landed_name: None,
                    });
                    continue;
                }
                if child.is_dir() {
                    let mut deeper = sub_dirs.clone();
                    deeper.push(child.name.clone());
                    queue.push_back((child.path, deeper, child.name));
                    continue;
                }
                ticker.tick(expanded.len(), &child.name, progress);
                if let Some(matcher) = &mask_matcher
                    && !mask_matches_all
                    && !matcher.matches(&child)
                {
                    // 一致しないファイルは黙って飛ばす（unfinished に載せない）。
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
                    subtree: None,
                });
                found += 1;
                if found.is_multiple_of(PROGRESS_EVERY) {
                    progress(collecting(found, &top_name, ticker.scope()));
                }
                if item.include_mask().is_some() {
                    for i in 0..=sub_dirs.len() {
                        masked_carried.insert(sub_dirs[..i].to_vec());
                    }
                }
            }
        }

        for (sub_dirs, path) in masked_opened_candidates {
            if masked_carried.contains(&sub_dirs) {
                opened.push(OpenedSource {
                    fs: item.fs.clone(),
                    path,
                    top_src: item.path.clone(),
                    top_name: top_name.clone(),
                    sub_dirs,
                });
            }
        }
    }

    if let Some(fs) = unfinished_fs {
        rows_out.extend(fs, unfinished);
    }

    // 分母を確定させた 1 通（進捗ダイアログはここで作られ、転送が始まるまで現れない）。
    progress(collecting(expanded.len(), "", ticker.scope()));
    Ok(DescendExpansion {
        items: expanded,
        placements,
        opened,
        ensure_dirs,
    })
}

/// 条件付き削除（#2240）の走査用。[`expand_descended`] を呼び、展開後の項目列だけを返す薄い
/// 包み——削除は転送と違って配置（`placements`）も開いたフォルダーの後始末（`opened`）も要らない
/// （Undo は #541 の通常の削除履歴が担い、この走査は結果を数えるためだけの読み取り）。
///
/// マスク付きフォルダーは一致するファイルへ展開され、フォルダー自身は項目にならない。
/// マスクの無い直接選択のファイルはそのまま通る。**呼び出し側はフォルダーに必ずマスクを付ける
/// こと**——マスクの無いフォルダーを渡すと [`expand_descended`] はそれをそのまま通すため、
/// 結果にフォルダーが残ってしまう（削除ではあってはならない）。
///
/// # 起点の reparse point へは降りない
///
/// 転送の展開（[`expand_masked`]）は、利用者が明示的に選んだ起点なら reparse point でも
/// 1 回だけ降りる（`copy_one_item` の `top_src` と同じ規約）。削除でそれをすると、
/// ジャンクション / シンボリックリンクを選んだだけで**リンク先の実ファイル**がごみ箱へ行く
/// ——通常の削除はリンク自体だけを消し、リンク先には触れない。ここではマスク付きの起点を
/// 引き直し、reparse point なら展開せず `unfinished` へ [`UnfinishedKind::Skipped`] で載せる。
pub(super) fn collect_masked_files(
    items: &[TransferSource],
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    unfinished: &mut Vec<UnfinishedItem>,
    metadata: &dyn RoleResolver,
) -> Result<Vec<TransferSource>, AppError> {
    let mut descendable: Vec<TransferSource> = Vec::with_capacity(items.len());
    for item in items {
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        // 引けなかった起点は展開側が `unfinished` へ載せるので、ここでは判定だけに使う。
        if item.include_mask().is_some()
            && let Ok(entry) = item.fs.get_item(&item.path)
            && entry.is_dir()
            && entry.is_reparse_point()
        {
            unfinished.push(UnfinishedItem {
                src: item.path.clone(),
                name: entry.name,
                top_src: item.path.clone(),
                rel_dir: Vec::new(),
                kind: UnfinishedKind::Skipped,
                landed_name: None,
            });
            continue;
        }
        descendable.push(item.clone());
    }
    // 件数しか使わないので、出所 FS つきの集約へ受けてから行だけを渡す。
    let mut rows = UnfinishedRows::new();
    let expansion = expand_descended(
        &descendable,
        progress,
        cancellation_token,
        &mut rows,
        metadata,
    )?;
    unfinished.extend(rows.into_parts().0);
    Ok(expansion.items)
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
            landed_name: None,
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
                landed_name: None,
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
            top_src: item.path.clone(),
            top_name: entry.name.clone(),
            sub_dirs: Vec::new(),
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
                landed_name: None,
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
            // 引き上げはマスクを無視する（#2229）。
            subtree: None,
        });
        *found += 1;
        if found.is_multiple_of(PROGRESS_EVERY) {
            progress(collecting(*found, &entry.name, ByteProgressScope::Item));
        }
    }

    Ok(())
}

/// 保持フィルター（#2229）の展開。フォルダーの配下を幅優先で辿り、フォルダーは必ず項目化せず
/// 通過し、ファイルは `mask`（検索トークン文法の照合語）に一致したものだけを 1 件 1 項目へ
/// 展開する。名前は畳まない（[`Descend::Flatten`] と違い `dest_name` は付けない）ので、
/// 宛先の階層は出所と同じ形になる——[`TransferSource::rel_dir`] に `item.rel_dir` を土台として
/// `[base] + sub_dirs` を積む。
///
/// `entry` は呼び出し元が `get_item` で引き直した実体（フォルダーであることは確認済み）。
///
/// # opened は「運び出した」フォルダーだけ（#2229）
///
/// [`OpenedSource`] は move の後始末（#2029）が空フォルダーを消す材料。マスクなしの展開と違い、
/// **一致ゼロで終わった枝のフォルダーを積んではいけない**——元から空だった、または一致する
/// ファイルが 1 件も無かった枝は、利用者がマスクで意図的に除いた場所であって、運び終えて
/// 空になったわけではない。開いた候補は `(sub_dirs, path)` で控えておき、一致ファイルを
/// 1 件項目化するたびにその祖先（`sub_dirs` の全接頭辞、空列＝起点を含む）を「運び出した」
/// 集合へ入れ、最後にその集合に含まれる候補だけ [`OpenedSource`] として積む。
#[allow(clippy::too_many_arguments)]
fn expand_masked(
    item: &TransferSource,
    entry: FileItem,
    mask: &str,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    unfinished: &mut Vec<UnfinishedItem>,
    placements: &mut HashMap<PathBuf, DescendedPlacement>,
    opened: &mut Vec<OpenedSource>,
    expanded: &mut Vec<TransferSource>,
    found: &mut usize,
    metadata: &dyn RoleResolver,
    ticker: &mut CollectTicker,
) -> Result<(), AppError> {
    // 評価に I/O が要るトークン（`content:` / `empty:` / `tag:`）は `ItemCondition::parse` が
    // 落とす（一覧の表示と同じ読み方）。メタデータ条件（#2577）だけはここで 1 件ずつ読んで評価する。
    // 条件が 1 つも残らなければ絞らない（全ファイル一致）。
    let parsed = SubtreeMask::parse(mask);
    let matcher = parsed.matcher(metadata);
    let match_all = parsed.is_empty();

    // 起点が reparse point なら、配下のファイルは降りて運ぶが（`copy_one_item` の `top_src`
    // と同じ規約）、後始末（#2029）の対象にはしない。
    let origin_is_reparse = entry.is_reparse_point();
    let top_name = entry.name.clone();
    let base = item.dest_name.clone().unwrap_or(entry.name);

    // 幅優先（`pop_front`）。3 つめは列挙に失敗したときの一覧の名前欄用。
    let mut queue: VecDeque<(PathBuf, Vec<String>, String)> = VecDeque::new();
    queue.push_back((item.path.clone(), Vec::new(), top_name.clone()));

    // 開いた候補と、実際にファイルを運び出した接頭辞の集合（空列 ＝ 起点自身を含む）。
    let mut opened_candidates: Vec<(Vec<String>, PathBuf)> = Vec::new();
    let mut carried: HashSet<Vec<String>> = HashSet::new();

    while let Some((dir, sub_dirs, dir_name)) = queue.pop_front() {
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let children = match list_children(item.fs.as_ref(), &dir, cancellation_token) {
            Ok(children) => children,
            // 中断は「運べなかった項目」ではない。
            Err(e) if matches!(e, AppError::OperationCancelled) => return Err(e),
            Err(e) => {
                log::warn!("保持フィルターの展開で列挙に失敗したため配下を諦める {dir:?}: {e}");
                unfinished.push(UnfinishedItem {
                    src: dir,
                    name: dir_name,
                    top_src: item.path.clone(),
                    rel_dir: failed_listing_prefix(&base, &sub_dirs),
                    kind: UnfinishedKind::Failed {
                        detail: FailureDetail::of(&e),
                    },
                    landed_name: None,
                });
                continue;
            }
        };
        if !(sub_dirs.is_empty() && origin_is_reparse) {
            opened_candidates.push((sub_dirs.clone(), dir));
        }
        for child in children {
            if cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            if child.file_type == FileType::ParentDir {
                continue;
            }
            // 中身を透過的に読める tag（重複除去など）は実体なので運ぶ（#2402）。
            if child.is_opaque_reparse_point() {
                log::warn!(
                    "保持フィルターの展開は起点より下の reparse point へ降りない（#1516）: {:?}",
                    child.path
                );
                unfinished.push(UnfinishedItem {
                    src: child.path,
                    name: child.name,
                    top_src: item.path.clone(),
                    rel_dir: folded_prefix(&base, &sub_dirs),
                    kind: UnfinishedKind::Skipped,
                    landed_name: None,
                });
                continue;
            }
            if child.is_dir() {
                let mut deeper = sub_dirs.clone();
                deeper.push(child.name.clone());
                queue.push_back((child.path, deeper, child.name));
                continue;
            }
            ticker.tick(expanded.len(), &child.name, progress);
            if !match_all && !matcher.matches(&child) {
                // 一致しないファイルは黙って飛ばす（unfinished に載せない）。
                continue;
            }

            let mut rel_dir = item.rel_dir.clone();
            rel_dir.push(base.clone());
            rel_dir.extend(sub_dirs.iter().cloned());

            // 出所での居場所。`top_name`（FS が返した実名）を先頭に置いて `sub_dirs` を
            // 続けた列——`base` はトップ項目の宛先名（別名コピーで変わりうる）で、居場所には
            // 使わない。folded は `false`——ここで組む origin の `rel_dir` / `name` は常に
            // 実名から導けており（`base` の畳み方や別名コピーの有無に関わらない）、戻し先
            // `src_parent` は投入時に捕捉した実ディレクトリなので、別名コピーであっても
            // `src_parent / origin.rel_dir / origin.name` は元の実位置を指す
            // （[`origin_of`] の folded は「一覧が所在を載せた合成一覧」を締め出すためのもので、
            // ここではその状況が起きない）。
            let mut origin_rel = Vec::with_capacity(sub_dirs.len() + 1);
            origin_rel.push(top_name.clone());
            origin_rel.extend(sub_dirs.iter().cloned());
            placements.insert(
                child.path.clone(),
                DescendedPlacement {
                    dest_name: None,
                    dest_rel_dir: rel_dir.clone(),
                    origin: origin_of(&origin_rel, &child.name, false),
                    top_src: item.path.clone(),
                },
            );
            expanded.push(TransferSource {
                path: child.path,
                name: child.name,
                fs: item.fs.clone(),
                rel_dir,
                dest_name: None,
                descend: None,
                subtree: None,
            });
            *found += 1;
            if found.is_multiple_of(PROGRESS_EVERY) {
                progress(collecting(*found, &top_name, ticker.scope()));
            }
            for i in 0..=sub_dirs.len() {
                carried.insert(sub_dirs[..i].to_vec());
            }
        }
    }

    for (sub_dirs, path) in opened_candidates {
        if carried.contains(&sub_dirs) {
            opened.push(OpenedSource {
                fs: item.fs.clone(),
                path,
                top_src: item.path.clone(),
                top_name: top_name.clone(),
                sub_dirs,
            });
        }
    }

    Ok(())
}

/// [`expand_excluded`] の出力先（引数の数を抑えるための束）。
struct ExcludeOut<'a> {
    unfinished: &'a mut Vec<UnfinishedItem>,
    placements: &'a mut HashMap<PathBuf, DescendedPlacement>,
    expanded: &'a mut Vec<TransferSource>,
    ensure_dirs: &'a mut Vec<Vec<String>>,
    found: &'a mut usize,
}

/// [`expand_excluded`] の走査で見たフォルダー 1 つ。
struct ExcludeNode {
    path: PathBuf,
    /// 起点からこのフォルダーまでに通ったサブフォルダーの名前（起点自身は空）。
    sub_dirs: Vec<String>,
    /// 親ノードの添字（起点は `None`）。幅優先で積むので親は必ず自分より前にいる。
    parent: Option<usize>,
    /// 除外に当たらず運ぶファイル（reparse point のファイルを含む）。
    files: Vec<FileItem>,
    /// 除外に当たらず、降りたサブフォルダー（ノードの添字と実体）。
    dirs: Vec<(usize, FileItem)>,
    /// 降りない reparse point のフォルダー（#1516）。汚れたノードでだけ「運ばなかった」と報告する。
    reparse_dirs: Vec<FileItem>,
    /// 自分か配下に「フォルダーのままでは運べない」理由がある——除外に当たる子、列挙の失敗。
    tainted: bool,
    /// 列挙に失敗した（`unfinished` へ載せ済み）。宛先に器を作らない。
    failed: bool,
}

impl ExcludeNode {
    fn new(path: PathBuf, sub_dirs: Vec<String>, parent: Option<usize>) -> Self {
        Self {
            path,
            sub_dirs,
            parent,
            files: Vec::new(),
            dirs: Vec::new(),
            reparse_dirs: Vec::new(),
            tainted: false,
            failed: false,
        }
    }
}

/// 除外パターン（#1406）付きのフォルダー 1 件を展開する。
///
/// **2 パス**で動く。まず配下を全部辿って（除外に当たるフォルダーへは降りない）、フォルダーごとに
/// 「除外に当たる子を自分か配下に持つか」（汚れ）を決め、次に起点から項目を積む:
///
/// - **汚れていないフォルダーはフォルダーのまま 1 項目**にする。ネイティブ転送の速さ・空の
///   サブフォルダー・フォルダー単位の移動（名前の付け替え）がそのまま生きる。起点が汚れて
///   いなければ、起点自身が絞り込みなしの 1 項目になる（除外が 1 件も当たらなかった転送は
///   従来と同じ形）。
/// - **汚れたフォルダーは中へ降りる**——除外に当たらないファイルを 1 件 1 項目、サブフォルダーは
///   再び同じ判定。宛先の器は [`DescendExpansion::ensure_dirs`] に積んでおく（中身が全部除外
///   されたフォルダーも「除外分だけ欠けた複製」として空で現れる）。
/// - **列挙に失敗したフォルダーは汚れとして扱い**、自分は `unfinished` へ載せて運ばない。
///   中を読めない以上「除外物を含まない」とは言えず、フォルダーのまま運ぶと除外を素通りしうる。
/// - 汚れたフォルダーの直下の reparse point のフォルダーは降りずに Skipped で報告する（#1516。
///   [`expand_masked`] と同じ）。汚れていないフォルダーの中のものは、フォルダーごとの転送が
///   普段どおり扱う。**reparse point のファイルは運ぶ**——クラウド同期のプレースホルダー
///   （OneDrive 等）はこの属性を持つ普通のファイルで、落とすと同期フォルダーを運べなくなる。
///
/// 移動の後始末（#2029 `opened`）は積まない。降りたフォルダーは除外物か失敗を抱えているので
/// 空にならない。
///
/// 配置（[`DescendedPlacement`]）は項目ごとに実名で組む（[`expand_masked`] と同じ形。Undo 用）。
fn expand_excluded(
    item: &TransferSource,
    entry: FileItem,
    patterns: &ExcludePatterns,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    out: &mut ExcludeOut<'_>,
) -> Result<(), AppError> {
    let top_name = entry.name.clone();
    let base = item.dest_name.clone().unwrap_or_else(|| entry.name.clone());

    // ---- 1 パス目: 走査して汚れを決める（幅優先。`nodes` 自体を待ち行列に使う） ----
    let mut nodes: Vec<ExcludeNode> = vec![ExcludeNode::new(item.path.clone(), Vec::new(), None)];
    let mut scanned = 0usize;
    let mut next = 0usize;
    while next < nodes.len() {
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let index = next;
        next += 1;
        let dir = nodes[index].path.clone();
        let children = match list_children(item.fs.as_ref(), &dir, cancellation_token) {
            Ok(children) => children,
            // 中断は「運べなかった項目」ではない。
            Err(e) if matches!(e, AppError::OperationCancelled) => return Err(e),
            Err(e) => {
                log::warn!("除外パターンの展開で列挙に失敗したため配下を諦める {dir:?}: {e}");
                let sub_dirs = &nodes[index].sub_dirs;
                let name = sub_dirs.last().cloned().unwrap_or_else(|| top_name.clone());
                out.unfinished.push(UnfinishedItem {
                    src: dir,
                    name,
                    top_src: item.path.clone(),
                    rel_dir: failed_listing_prefix(&base, sub_dirs),
                    kind: UnfinishedKind::Failed {
                        detail: FailureDetail::of(&e),
                    },
                    landed_name: None,
                });
                nodes[index].failed = true;
                nodes[index].tainted = true;
                continue;
            }
        };
        for child in children {
            if cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            if child.file_type == FileType::ParentDir {
                continue;
            }
            scanned += 1;
            if scanned.is_multiple_of(PROGRESS_EVERY) {
                progress(collecting(scanned, &top_name, ByteProgressScope::Item));
            }
            if patterns.excludes(&child.name, child.is_dir()) {
                // 除外に当たる子は黙って飛ばす（利用者が頼んだ結果で、運べなかった項目ではない）。
                nodes[index].tainted = true;
                continue;
            }
            if child.is_dir() {
                if child.is_reparse_point() {
                    nodes[index].reparse_dirs.push(child);
                    continue;
                }
                let mut sub_dirs = nodes[index].sub_dirs.clone();
                sub_dirs.push(child.name.clone());
                let child_index = nodes.len();
                nodes.push(ExcludeNode::new(child.path.clone(), sub_dirs, Some(index)));
                nodes[index].dirs.push((child_index, child));
            } else {
                nodes[index].files.push(child);
            }
        }
    }
    // 子は親より後ろに積まれているので、後ろから親へ汚れを伝えれば 1 周で決まる。
    for index in (1..nodes.len()).rev() {
        if nodes[index].tainted
            && let Some(parent) = nodes[index].parent
        {
            nodes[parent].tainted = true;
        }
    }

    // ---- 2 パス目: 項目を積む ----
    if !nodes[0].tainted {
        // 1 件も当たらなかった。起点を絞り込みなしのフォルダー 1 項目として運ぶ。
        out.placements.insert(
            item.path.clone(),
            DescendedPlacement {
                dest_name: item.dest_name.clone(),
                dest_rel_dir: item.rel_dir.clone(),
                origin: origin_of(&[], &entry.name, item.dest_name.is_some()),
                top_src: item.path.clone(),
            },
        );
        let mut whole = item.clone();
        whole.subtree = None;
        out.expanded.push(whole);
        *out.found += 1;
        return Ok(());
    }

    let mut stack = vec![0usize];
    while let Some(index) = stack.pop() {
        let node = &nodes[index];
        if node.failed {
            continue;
        }
        let mut rel_dir = item.rel_dir.clone();
        rel_dir.push(base.clone());
        rel_dir.extend(node.sub_dirs.iter().cloned());
        out.ensure_dirs.push(rel_dir.clone());

        // 出所での居場所（`top_name` ＝ FS が返した実名から。理由は `expand_masked` と同じ）。
        let mut origin_rel = Vec::with_capacity(node.sub_dirs.len() + 1);
        origin_rel.push(top_name.clone());
        origin_rel.extend(node.sub_dirs.iter().cloned());

        let whole_dirs = node
            .dirs
            .iter()
            .filter(|(child_index, _)| !nodes[*child_index].tainted)
            .map(|(_, child)| child);
        for child in node.files.iter().chain(whole_dirs) {
            out.placements.insert(
                child.path.clone(),
                DescendedPlacement {
                    dest_name: None,
                    dest_rel_dir: rel_dir.clone(),
                    origin: origin_of(&origin_rel, &child.name, false),
                    top_src: item.path.clone(),
                },
            );
            out.expanded.push(TransferSource {
                path: child.path.clone(),
                name: child.name.clone(),
                fs: item.fs.clone(),
                rel_dir: rel_dir.clone(),
                dest_name: None,
                descend: None,
                subtree: None,
            });
            *out.found += 1;
        }
        for child in &node.reparse_dirs {
            log::warn!(
                "除外パターンの展開は起点より下の reparse point へ降りない（#1516）: {:?}",
                child.path
            );
            out.unfinished.push(UnfinishedItem {
                src: child.path.clone(),
                name: child.name.clone(),
                top_src: item.path.clone(),
                rel_dir: folded_prefix(&base, &node.sub_dirs),
                kind: UnfinishedKind::Skipped,
                landed_name: None,
            });
        }
        for (child_index, _) in node.dirs.iter().rev() {
            if nodes[*child_index].tainted {
                stack.push(*child_index);
            }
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
///
/// 戻り値は**実際に消えたフォルダーだけ**（`Unsupported`・`Err`・書き込み能力なし・中断で
/// 試さなかった残りは載せない）。読み手はタグ追従（#2784）。
pub(super) fn remove_emptied_sources(
    mut opened: Vec<OpenedSource>,
    cancellation_token: &AtomicBool,
) -> Vec<super::RemovedSource> {
    opened.sort_by_key(|o| Reverse(o.sub_dirs.len()));
    let mut removed = Vec::new();
    for o in opened {
        if cancellation_token.load(Ordering::Relaxed) {
            return removed;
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
                removed.push(super::RemovedSource {
                    fs: super::SourceFs(o.fs.clone()),
                    path: o.path,
                    top_src: o.top_src,
                    top_name: o.top_name,
                    sub_dirs: o.sub_dirs,
                });
            }
            Ok(EmptyDirRemoval::Unsupported) => {
                log::debug!("この FS は空フォルダー削除の原語を持たない: {:?}", o.path);
            }
            Err(e) => {
                log::debug!("出所フォルダーは空でないため残す: {:?} ({e})", o.path);
            }
        }
    }
    removed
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

/// 列挙に失敗したフォルダーの行が持つ [`UnfinishedItem::rel_dir`]（集中複写 #1984 と保持
/// フィルター #2229 の展開で共通）。
///
/// サブフォルダーなら**自分の名前（`sub_dirs` の末尾）を落とした** [`folded_prefix`]。
/// **起点自身（`sub_dirs` が空）なら空にする**（#2233）——`get_item` が失敗した起点の行と
/// 同じ形。再試行はこの行を再び展開させ、展開が改めて `base` を頭に積むので、ここで
/// `[base]` を持たせると二重になる。集中複写では `descended_retry` が `[img]` と自分の名前
/// `img` を畳んで `img_img_x.png` を作り、保持フィルターでは宛先に `img/img/` を切る。
fn failed_listing_prefix(base: &str, sub_dirs: &[String]) -> Vec<String> {
    match sub_dirs.split_last() {
        Some((_own_name, parents)) => folded_prefix(base, parents),
        None => Vec::new(),
    }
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

/// 展開がこの時間を超えて続いたら「収集中」を知らせ始める（#2577）。一瞬で終わる展開で
/// 進捗ダイアログを出さない（上書き確認が先に出る転送で、その手前にダイアログが割り込まない）。
const SLOW_COLLECT: std::time::Duration = std::time::Duration::from_millis(500);
/// 「収集中」を送る最短の間隔。メッセージキューを埋めない。
const COLLECT_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// 長引いた展開でだけ [`ByteProgressScope::Collecting`] の進捗を送る（#2577）。
///
/// 展開中の進捗（[`collecting`]）は処理件数が 0 のままなので、UI は進捗ダイアログを出さない
/// ——メタデータを 1 件ずつ読む展開（`width:>4000` で数千枚を調べる等）では、何も見えず
/// キャンセルの手段も無いまま長く待たせる。調べた項目ごとに [`Self::tick`] を呼べば、
/// 開始から [`SLOW_COLLECT`] を過ぎたあと [`COLLECT_TICK`] おきに知らせる（一致件数ではなく
/// 時間で間引くので、一致が 0 件の展開でも届く）。
pub(super) struct CollectTicker {
    started: std::time::Instant,
    last: Option<std::time::Instant>,
}

impl CollectTicker {
    pub(super) fn new() -> Self {
        Self::started_at(std::time::Instant::now())
    }

    /// 開始時刻を指定して作る（テストが壁時計に頼らず「長引いた」状態を作るため）。
    pub(super) fn started_at(started: std::time::Instant) -> Self {
        Self {
            started,
            last: None,
        }
    }

    /// 既存の収集中の通知（[`collecting`]）に載せる種別。知らせ始めた後は
    /// [`ByteProgressScope::Collecting`]、それまでは [`ByteProgressScope::Item`]（ダイアログを出さない）。
    pub(super) fn scope(&self) -> ByteProgressScope {
        if self.last.is_some() {
            ByteProgressScope::Collecting
        } else {
            ByteProgressScope::Item
        }
    }

    /// 項目を 1 つ調べるたびに呼ぶ。`found` はそれまでに運ぶと決まった件数、`current` は
    /// 調べている項目の名前。
    pub(super) fn tick(
        &mut self,
        found: usize,
        current: &str,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    ) {
        let now = std::time::Instant::now();
        if now.duration_since(self.started) < SLOW_COLLECT
            || self
                .last
                .is_some_and(|last| now.duration_since(last) < COLLECT_TICK)
        {
            return;
        }
        self.last = Some(now);
        progress(ProgressInfo {
            total_items: found,
            processed_items: 0,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: current.to_string(),
            byte_scope: ByteProgressScope::Collecting,
        });
    }
}

/// 列挙中の進捗通知。`processed_items` は 0 のままなので、ダイアログは作られても現れない
/// （長引いたときは [`CollectTicker`] が別に知らせる）。
///
/// `scope` は通常 [`ByteProgressScope::Item`]。[`CollectTicker`] が知らせ始めた後は
/// [`CollectTicker::scope`] で [`ByteProgressScope::Collecting`] を渡す——Item のままだと、表示中の
/// ダイアログで速度の行が「対象を集めています」と空欄の間でちらつく。
fn collecting(found: usize, current: &str, scope: ByteProgressScope) -> ProgressInfo {
    ProgressInfo {
        total_items: found,
        processed_items: 0,
        total_bytes: 0,
        processed_bytes: 0,
        current_item_name: current.to_string(),
        byte_scope: scope,
    }
}
