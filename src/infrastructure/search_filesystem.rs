//! 検索結果（`search://`）を供給する疑似 FS（#482, #650）。
//!
//! `search://{base}?q={term}...` へのナビゲートで `FileSystemRouter` から解決され、
//! base フォルダー配下を再帰走査して `SearchQuery` の全条件（名前の部分一致・種類・
//! 更新日時）を満たす項目を列挙する。メタデータ条件（`width:` 等, #2572）は
//! [`ItemFilter::matches`] が 1 件ずつ実ファイルを読んで評価する（索引・サーバーへは送らない）。
//! 結果の `FileItem.path` は実体の絶対パスを保持する。
//!
//! **空フォルダー条件（`empty=folders`, #941）** だけは列挙の形が変わる。「実質空」は配下を
//! 見終えるまで決まらないため走査は後順になり、結果は**最外殻の空フォルダーだけ**になる
//! （親が実質空なら、その配下の空フォルダーは列挙しない）。列挙結果をまとめて削除したとき、
//! 親をゴミ箱へ入れた後に子のパスが消えていて失敗する、という事態を避けるための規約。
//!
//! **path 引数のディスパッチ規約**: `FileSystem` の各メソッドは、渡されたパスが
//! `search://` の検索ロケーション自身なら合成応答（検索の実行・合成 Directory 項目）、
//! それ以外（検索結果項目の実体パス）なら `base_fs` へ委譲する。委譲しないと
//! 「任意のパスに検索全体を返す」ことになり、クロス FS コピーやドラッグの
//! 再帰列挙（`collect_directory(fs, item_path)`）が無限再帰する。
//!
//! 書き込み系能力（`as_writable` 等）も `base_fs` へ委譲する。検索結果は実体の
//! ローカルパスを持つため、削除・リネーム・コピー元としての操作は Explorer の
//! 検索結果と同様にそのまま機能する。検索ロケーション自身は実体を持たないため、
//! 検索結果「への」書き込み（貼り付け先にする等）は presentation 層で事前拒否する。
//! `as_compressible` は宛先既定が検索 URL になり不定なため委譲しない。
//!
//! 検索結果は通常のロケーションとしてタブ/履歴/登録フォルダーに乗る（Dolphin の
//! `baloosearch://` / DolphinQuery 相当）。走査は `sink.push_batch` で逐次供給し、
//! `cancel` で中途キャンセルできる（#533 のストリーミング列挙と同じ契約）。
//!
//! **基底 FS はローカルとは限らない（#652）。** 走査は `base_fs: Arc<dyn FileSystem>` に対する
//! `list_directory` の再帰でしかないため、クラウド FS を渡せばクラウドフォルダー配下の検索に
//! そのままなる。どの基底をどの FS で走査するかはバックエンド
//! （[`RecursiveWalkSearchBackend`] / [`CloudSearchBackend`] / [`ConnectionSearchBackend`]）が決める。

use crate::application::navigator::child_location_of;
use crate::domain::connection_provider::is_connection_lost;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::exclude_patterns::ExcludePatterns;
use crate::domain::file_system::{
    CompressibleFileSystem, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    RelativeLocation, ShellActionFileSystem, VecSink, WritableFileSystem,
};
use crate::domain::fs_resolver::LocationFileSystemResolver;
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::search_backend::{SearchBackendProvider, SearchIndex, SearchIndexToggle};
use crate::domain::tag::{TagStore, TagStoreSource};
use crate::domain::virtual_path::{
    MetadataMatcher, RootError, SearchMatcher, SearchQuery, VirtualPath,
    is_recycle_bin_root_parsing_name,
};
use crate::domain::visibility_filter::VisibilityFilter;
use crate::domain::watcher::FsEvent;
use crate::infrastructure::everything_search::{EverythingIndex, EverythingSearchBackend};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// `search://` 検索ロケーション URL の接頭辞。
pub const SEARCH_URL_PREFIX: &str = "search://";

/// 内容検索（`content=`, #800）で 1 ファイルあたり走査する最大バイト数。これを超える
/// ファイルは開かず（既知サイズ）／途中で打ち切って（陳腐化サイズ）スキップし、巨大ファイルで
/// 暴走しないようにする。テキスト/コードの内容検索を想定した実用的な上限。
const MAX_CONTENT_SCAN_BYTES: u64 = 8 * 1024 * 1024;

/// 渡されたパスが検索ロケーション自身（`search://...`）かどうか。
/// false なら検索結果項目の実体パスであり、base_fs へ委譲する。
fn is_search_location(path: &Path) -> bool {
    path.to_string_lossy().starts_with(SEARCH_URL_PREFIX)
}

/// ローカル基底の「場所」列（#653 / #1303）が階層を区切る文字＝Windows のパス区切り。
pub const LOCAL_LOCATION_SEPARATOR: char = '\\';

/// クラウド基底の「場所」列が階層を区切る文字＝URL の区切り。接続型（SFTP / FTP / WebDAV / S3）
/// もアドレスがサーバー上の `/` 区切りのパスなので同じ文字を使う。
pub const CLOUD_LOCATION_SEPARATOR: char = '/';

/// 「場所」列の区切り文字を基底の種別から決める（#1303）。**単一ソース。**
///
/// パンくず・アドレスバーがその場所を見せている書き方に合わせる——ローカルは
/// `C:\Users\me\docs`、クラウドは `https://.../Documents/docs`、接続型は `sftp://.../docs`。
/// 列だけ別の流儀にすると、同じ階層が画面の場所によって違う顔で出る。
///
/// 1 つの検索結果ビューの基底は 1 つなので、**同じ列に 2 種類が混ざることはない**
/// （混在して見えるのは基底の違う別タブを見比べたときだけで、それは違って当然）。
fn location_separator(base: &VirtualPath) -> char {
    if base.is_cloud() || base.is_connection() {
        CLOUD_LOCATION_SEPARATOR
    } else {
        LOCAL_LOCATION_SEPARATOR
    }
}

// 所在へ 1 段下のフォルダー名を足すのは [`RelativeLocation::child`]（#1303 / #1645 / #1947）。
// かつてはここで表示用の文字列を連結していたが、**連結した文字列は区切りで割り戻せない**
// ——名前に区切りを置ける FS（Google Drive）で階層再現の宛先を取り違えるため、所在は
// セグメント列として持ち回り、表示用の値はそこから導く形へ移した。セグメント列でも足りない
// （`id:name` の対が要る）フラット ID のクラウドのために、正規ロケーションも併せて運ぶ。

/// 一致項目を集める手段（#1301）。委譲（書き込み・シェル・外部オープン・読み取り）は
/// どちらでも同じなので、変わるのは検索ロケーション自身を列挙するときだけ。
#[derive(Clone)]
enum SearchStrategy {
    /// 基底 FS の `list_directory` を深さ優先で再帰する（既定）。
    Walk,
    /// 基底 FS の [`SearchableFileSystem`](crate::domain::file_system::SearchableFileSystem)
    /// にサーバーサイド検索を任せ、返った項目をメタデータ条件で再照合する。クラウド
    /// （[`CloudSearchBackend`]）のほか、ごみ箱（[`RecycleBinSearchBackend`]、シェル越しの
    /// 1 段列挙で、サーバーは介さない）もこの戦略で集める。
    Server,
    /// 外部索引に任せ、索引が基点を答えられなければ走査へ落ちる（#651）。
    ///
    /// `toggle` は「索引を使う」設定の共有スイッチ。**列挙のたびに見る**——検索 FS は
    /// タブに生きたまま再列挙（F5・タブの再表示）されるので、生成時にだけ見ると、開いた後に
    /// 設定を切ってもそのタブは索引を使い続ける（PR#2096 のレビュー指摘）。
    Index {
        index: Arc<dyn SearchIndex>,
        toggle: SearchIndexToggle,
    },
}

/// サーバーサイド検索の結果を、メタデータ条件（名前・種類・更新日時）で絞ってから
/// 本来の sink へ渡す中継（#1301）。
///
/// 絞り込みを sink 側に置くのは、バッチが届くたびに——全ページが揃うのを待たずに——
/// 適用するため。ページごとの逐次表示は残しつつ、条件外の項目が一瞬でも一覧に出ることを防ぐ。
///
/// 索引・サーバーの結果は祖先を辿らずに直接得られるので、表示から落ちる祖先（#2338）の配下も
/// ここで落とす（`ancestors`）。
struct FilteringSink<'a, 'm> {
    filter: &'a ItemFilter<'a, 'm>,
    ancestors: VisibleAncestors<'a>,
    sink: &'a mut dyn ListingSink,
}

impl ListingSink for FilteringSink<'_, '_> {
    fn push_batch(&mut self, items: Vec<FileItem>) {
        let kept: Vec<FileItem> = items
            .into_iter()
            .filter(|item| {
                // 安い判定（種別・除外・祖先）を先に、I/O を含みうる `matches`（メタデータ条件は
                // 1 件ごとに実ファイルを読む, #2572）を最後に置く。索引・サーバーの結果は
                // 捨てる予定の項目が多く、先に読むと落とす行のためにプロパティストアを開く。
                item.file_type != FileType::ParentDir
                    && !self.filter.excluded_with_ancestors(item)
                    && !item
                        .relative_dir
                        .as_ref()
                        .is_some_and(|rel| self.ancestors.hides_any(rel.segments()))
                    && self.filter.matches(item)
            })
            .collect();
        if !kept.is_empty() {
            self.sink.push_batch(kept);
        }
    }
}

/// 起点の走査結果に、起点の前置き所在（[`SearchRoot::prefix`]、#1400）を連結する中継。
///
/// 起点が `base` 自身（`prefix` が `None`）なら素通しする——現行（単一起点）の挙動を変えない。
/// [`FilteringSink`] は条件・除外を**起点から見た所在**（前置き前）で判定する必要があるため、
/// 連結はその外側（後）で行う。
struct PrefixSink<'a> {
    prefix: Option<&'a RelativeLocation>,
    sink: &'a mut dyn ListingSink,
}

impl ListingSink for PrefixSink<'_> {
    fn push_batch(&mut self, items: Vec<FileItem>) {
        let Some(prefix) = self.prefix else {
            self.sink.push_batch(items);
            return;
        };
        let items: Vec<FileItem> = items
            .into_iter()
            .map(|item| {
                let rel = match item.relative_dir.as_ref() {
                    Some(rel) => rel.under(prefix),
                    None => prefix.clone(),
                };
                item.with_relative_dir(Some(rel))
            })
            .collect();
        self.sink.push_batch(items);
    }
}

/// `item` の実ファイルからメタデータの値を読む。検索のメタデータ条件（#2572）と、`tag:` が
/// 引くメタデータ条件つきの自動付与ルール（#2578）が共用する——読み方が食い違うと「バッジは
/// 出ているのに `tag:` で絞ると消える」になる。
///
/// 読まずに `None` を返す場合（フォルダーと `..` は値を持たない・絶対パスでない項目は
/// I/O をしない・シェルで指せない異常名・取り消し後）の理由は [`ItemFilter::metadata_matches`]
/// の doc を参照。呼ばれたときだけ読む（先に安い条件で絞るのは呼び出し側）。
fn read_metadata_values(
    item: &FileItem,
    cancel: Option<&AtomicBool>,
) -> Option<MetadataSortValues> {
    if item.is_dir()
        || item.file_type == FileType::ParentDir
        || !item.path.is_absolute()
        || crate::infrastructure::win32_path::has_shell_unaddressable_component(&item.path)
        || cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    {
        return None;
    }
    let _com = crate::infrastructure::com_scope::ComScope::new();
    crate::infrastructure::item_metadata::read_item_metadata(&item.path)
        .map(|meta| MetadataSortValues::from(Arc::new(meta)))
}

/// タグ条件（`tag:`, #1319）の照合。
///
/// `SearchMatcher` に持たせられないのは、項目 → 同一性キーの導出が application 層
/// （`item_location` の単一ソース）にあり、domain から呼べないため。domain は条件を
/// [`SearchMatcher::required_tags`] で渡すところまでを担う（`content` と同じ分担）。
struct TagCondition {
    store: Arc<dyn TagStore>,
    /// この行が並んでいる一覧のロケーション（`search://{base}?…`）。
    ///
    /// キーの導出を**一覧のバッジと同じ関数**（`item_identity_key`）へ通すために持つ。
    /// 行が持つ `path` は基底 FS の境界パスなので、基点を知らないと復元できない（#1774）。
    listing: VirtualPath,
    /// AND の各要素が OR のタグ名（小文字化済み）。
    groups: Vec<Vec<String>>,
}

impl TagCondition {
    /// 条件と付与表が揃っているときだけ作る。**タグ機能が配線されていなければ `None` ではなく
    /// 「常に不一致」側へ倒す**のは呼び出し側（[`ItemFilter::new`]）の役目——条件を黙って
    /// 落とすと、絞ったつもりの一覧に全件が並ぶ。
    fn new(store: Arc<dyn TagStore>, groups: &[Vec<String>], listing: VirtualPath) -> Self {
        Self {
            store,
            listing,
            groups: groups
                .iter()
                .map(|g| g.iter().map(|n| n.to_lowercase()).collect())
                .collect(),
        }
    }

    /// `cancel` は取り消し印（[`ItemFilter::with_cancel`]）。メタデータ条件のルール（#2578）が
    /// 値を要したときの実ファイル読み取りが見る。
    fn matches(&self, item: &FileItem, cancel: Option<&AtomicBool>) -> bool {
        let Some(key) = crate::application::navigator::item_identity_key(&self.listing, item)
        else {
            // 同一性キーを作れない場所では「そのタグが付いている」と確かめられない。
            // 確かめられないものは除外する（[`ItemFilter::unverifiable`] と同じ倒し方）。
            return false;
        };
        // ルールの「場所」の限定は**祖先の証人**で判定する（#1455。同一性キーでは
        // Google Drive / Box の祖先を辿れず、検索結果では所在も祖先を失う）。ここも一覧の
        // バッジと同じ導出を通す。
        let scope = crate::application::navigator::scope_witness(&self.listing, item);
        // 一覧のバッジと**同じ口**（ルール由来を含む, #1455）。別の口を通すと「バッジが
        // 出ているのに `tag:` で絞ると消える」という食い違いが起きる。
        //
        // メタデータ条件を持つルール（#2578）の値は、一覧のように走査済みキーを持たないので
        // その場でファイルから読む。提供口は安い条件を通った後にだけ、1 項目で高々 1 度呼ばれる。
        let names: Vec<String> = self
            .store
            .tags_for_item(&key, scope.as_deref(), item, &|| {
                read_metadata_values(item, cancel)
            })
            .into_iter()
            .map(|t| t.name.to_lowercase())
            .collect();
        self.groups
            .iter()
            .all(|group| group.iter().any(|want| names.contains(want)))
    }
}

/// 1 項目が結果に載るかの判定を**1 本化する**（#1319）。
///
/// メタデータ条件（[`SearchMatcher::matches`]）とタグ条件は別の層が持つが、呼ぶ場所を
/// 分けると片方だけ通る経路ができる。`SearchFileSystem` の中では `matcher.matches` を
/// 直接呼ばず、必ずこれを通す。
///
/// メタデータ条件（#2572）もここで 1 件ずつ実ファイルを読んで評価する。Everything や
/// サーバー検索へは送らず後段で絞る（`tag:` と同じ）。
struct ItemFilter<'a, 'm> {
    matcher: &'a SearchMatcher<'m>,
    tags: Option<TagCondition>,
    /// タグ条件があるのに付与表が無い（タグ機能が配線されていない）。**全件不一致**にする。
    /// 条件を黙って落とすと、絞ったつもりの一覧に全件が並ぶ——「確かめられないものは
    /// 除外する」という更新日時の扱い（`matches`）と同じ倒し方。
    unverifiable: bool,
    /// 除外パターン（`exclude:`、#1400）。無指定なら `None`。
    exclude: Option<ExcludePatterns>,
    /// 一覧の表示の規則（隠し属性・常時非表示パターン、#2338）。列挙の受け取り先
    /// （[`ListingSink::visibility`]）や差分の呼び出し側から渡る。`None` は規則が無い
    /// ＝降下を絞らない（規則を持たない受け取り先へ列挙するときの従来の挙動）。
    visibility: Option<VisibilityFilter>,
    /// 取り消し印（[`Self::with_cancel`]）。メタデータ条件の I/O の前に見る。
    cancel: Option<&'a AtomicBool>,
}

impl<'a, 'm> ItemFilter<'a, 'm> {
    fn new(
        matcher: &'a SearchMatcher<'m>,
        store: Option<&Arc<dyn TagStore>>,
        listing: &VirtualPath,
        exclude: Option<ExcludePatterns>,
        visibility: Option<VisibilityFilter>,
    ) -> Self {
        let groups = matcher.required_tags();
        let (tags, unverifiable) = match (groups.is_empty(), store) {
            (true, _) => (None, false),
            (false, Some(store)) => (
                Some(TagCondition::new(store.clone(), groups, listing.clone())),
                false,
            ),
            (false, None) => (None, true),
        };
        Self {
            matcher,
            tags,
            unverifiable,
            exclude,
            visibility,
            cancel: None,
        }
    }

    /// 取り消し印を持たせる。立った後の [`Self::metadata_matches`] は**読まずに不一致**を返す。
    /// 走査（walk）はディレクトリ単位でしか取り消しを見ないので、1 ディレクトリに画像が
    /// 何千とある間は止まらない——ここで読まなくなれば残りが速く流れて止まる（#2572）。
    fn with_cancel(mut self, cancel: Option<&'a AtomicBool>) -> Self {
        self.cancel = cancel;
        self
    }

    /// `item` が表示の規則で一覧から落ちるか（#2338）。落ちるフォルダーの配下へは降りない
    /// ——行を落とすのは受け取り先の仕事だが、降下を止めるのは走査する側にしかできない。
    fn hidden_from_view(&self, item: &FileItem) -> bool {
        self.visibility.as_ref().is_some_and(|v| !v.admits(item))
    }

    /// 祖先の段を表示の規則で確かめる判定器（#2338）。`stat` / `cancel` の意味は
    /// [`VisibleAncestors`]。
    fn ancestors<'s>(
        &'s self,
        stat: Option<(&'s dyn FileSystem, &'s Path)>,
        cancel: Option<&'s AtomicBool>,
    ) -> VisibleAncestors<'s> {
        VisibleAncestors {
            visibility: self.visibility.as_ref(),
            stat,
            cancel,
            memo: HashMap::new(),
        }
    }

    fn matches(&self, item: &FileItem) -> bool {
        !self.unverifiable
            && self.matcher.matches(item)
            && self
                .tags
                .as_ref()
                .is_none_or(|t| t.matches(item, self.cancel))
            && self
                .matcher
                .metadata()
                .is_none_or(|m| self.metadata_matches(item, m))
    }

    /// メタデータ条件（`width:` / `taken:` / `artist:` 等, #2572）を `item` の実ファイルを
    /// 読んで評価する。安い条件（名前・タグ）を通った項目にだけ呼ばれる——1 件ごとに
    /// プロパティストアを開くので、先に絞る。
    ///
    /// - フォルダーと `..` は値を持たないので不一致。
    /// - `item.path` が絶対パスでない（クラウドのフラット ID・URL 形の FS 境界パス）項目は
    ///   I/O をせず不一致にする。`attr:` と同じく「その起点ではメタデータ条件は 0 件」。
    ///   相対パスをそのまま Win32 に渡すとカレントディレクトリ基準で別物を読んでしまう。
    ///
    /// **ここで [`ComScope`] を張る理由**: 追従（[`SearchFileSystem::rematch`]）は
    /// `nf-search-rematch`（素の `std::thread`、COM 未初期化）で走る。未初期化だとプロパティ
    /// ストアが開けず、監視差分のたびに一致すべき行が結果から消える。`ComScope` は既に初期化
    /// 済みのスレッド（ジョブのワーカー）では `S_FALSE` で釣り合うので無害。
    ///
    /// シェルで指せない異常名（末尾ピリオド・スペース, #1706）も I/O せず不一致にする。
    /// [`read_item_metadata`](crate::infrastructure::item_metadata::read_item_metadata) は
    /// 呼び出し側で除外済みの前提で、`a.jpg.` を渡すと Win32 の正規化で別物の `a.jpg` を読む。
    /// 取り消しが立っていれば（[`Self::with_cancel`]）これも読まずに不一致。
    fn metadata_matches(&self, item: &FileItem, m: &MetadataMatcher) -> bool {
        read_metadata_values(item, self.cancel).is_some_and(|values| m.matches(&values))
    }

    fn empty_folders_only(&self) -> bool {
        self.matcher.empty_folders_only()
    }

    fn content_needle(&self) -> Option<&str> {
        self.matcher.content_needle()
    }

    /// `item` の名前だけで除外パターンに一致するか（#1400）。[`Self::walk`] が名前で
    /// 再帰を止めるために使う——項目自身が除外対象なら、その配下も出さない。
    fn excluded_by_name(&self, item: &FileItem) -> bool {
        self.exclude
            .as_ref()
            .is_some_and(|e| e.excludes(&item.name, item.is_dir()))
    }

    /// 監視イベントの相対パス（[`SearchFileSystem::rematch`]）を段ごとに検証するときの、
    /// **親の段**の除外判定（#2250）。フォルダーだと分かっている名前 1 段が除外パターンに
    /// 掛かるか——親は常にフォルダーなので `is_dir = true` 固定で判定する。
    fn excluded_ancestor_segment(&self, name: &str) -> bool {
        self.exclude
            .as_ref()
            .is_some_and(|e| e.excludes(name, true))
    }

    /// `item` の名前、またはその祖先（[`FileItem::relative_dir`] の各セグメント）が除外
    /// パターンに一致するか（#1400）。サーバーサイド検索・索引の結果は祖先を辿らずに
    /// 直接得られるため、名前だけの判定（[`Self::excluded_by_name`]）では、除外した
    /// フォルダーの配下がそのまま漏れ出る——ここで祖先まで確かめて塞ぐ。
    fn excluded_with_ancestors(&self, item: &FileItem) -> bool {
        let Some(exclude) = self.exclude.as_ref() else {
            return false;
        };
        if exclude.excludes(&item.name, item.is_dir()) {
            return true;
        }
        item.relative_dir
            .as_ref()
            .is_some_and(|rel| rel.segments().iter().any(|seg| exclude.excludes(seg, true)))
    }
}

/// 項目の祖先の段に、表示の規則で一覧から落ちるフォルダーがあるか（#2338）。
///
/// 走査（[`SearchFileSystem::walk`]）は落ちるフォルダーへ降りないので祖先を問わずに済むが、
/// 索引・サーバーサイド検索の結果と監視イベントは祖先を辿らずに届く。常時非表示パターンは
/// 段の名前で判定できるので、名前で落ちる段は引かずに決める。隠し属性は名前に表れないので、
/// `stat` があれば残りの段を `get_item` で確かめる——索引は同じフォルダーの項目をまとめて
/// 返すので、段のパスで答えを覚えておく。隠し項目を表示する設定のときは属性を問わないので
/// 引かない。
///
/// **費用**: 既定（隠しを出さない）の索引検索では、一致した行の祖先フォルダーの数だけ stat が
/// 列挙ワーカーで直列に走る（ローカルの属性取得で 1 件あたり数十µs。起点を `C:\` にした広い
/// 検索で祖先が数万あれば秒の単位になる）。それでも走査（全フォルダーの列挙）より少ない。
/// 取り消し（`cancel`）が立ったら引くのをやめる——結果はどのみち捨てられる。
///
/// `stat` が `None` は名前だけで判定する。渡すのはサーバーサイド検索の経路で、所在の段を
/// 持つ行を返すのはクラウド（隠し属性を立てない）だけ——ごみ箱検索もこの経路だが、行は
/// 平坦で所在の段を持たないので判定する祖先が無い。祖先を読めなかったときは落とさない
/// ——確かめられないことを理由に消すと、走査なら見える項目が索引の時だけ消える。
struct VisibleAncestors<'a> {
    visibility: Option<&'a VisibilityFilter>,
    /// 祖先を引く基底と、段を連結する起点（`relative_dir` の起点＝検索の起点）。
    stat: Option<(&'a dyn FileSystem, &'a Path)>,
    /// 立っていたら祖先を引かない（落とさない側へ倒す）。
    cancel: Option<&'a AtomicBool>,
    /// 段のパス → その段が一覧に出るか。
    memo: HashMap<PathBuf, bool>,
}

impl VisibleAncestors<'_> {
    /// 起点から `segments` の順に降りる途中に、一覧から落ちるフォルダーがあるか。
    fn hides_any(&mut self, segments: &[Arc<str>]) -> bool {
        if self.visibility.is_none() {
            return false;
        }
        let mut path = self
            .stat
            .map(|(_, root)| root.to_path_buf())
            .unwrap_or_default();
        for seg in segments {
            path.push(seg.as_ref());
            if !self.admits_dir(&path, seg) {
                return true;
            }
        }
        false
    }

    /// 名前 `name` のフォルダー `path` が一覧に出るか。
    fn admits_dir(&mut self, path: &Path, name: &str) -> bool {
        let Some(visibility) = self.visibility else {
            return true;
        };
        if let Some(&admitted) = self.memo.get(path) {
            return admitted;
        }
        // まず名前だけで（属性なしの項目として）判定する。常時非表示パターンで落ちる段は
        // 属性を問わず落ちるので引かない。
        let by_name = FileItem::new(
            name.to_string(),
            path.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        );
        let cancelled = self.cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        let admitted = visibility.admits(&by_name)
            && match self.stat {
                Some((fs, _)) if !visibility.show_hidden && !cancelled => fs
                    .get_item(path)
                    .map_or(true, |item| visibility.admits(&item)),
                _ => true,
            };
        self.memo.insert(path.to_path_buf(), admitted);
        admitted
    }
}

/// 複数フォルダー基点検索（`in:`、#1400）の 1 起点。
///
/// `path` は `base_fs` がそのまま読める形（ローカルは実体の絶対パス）。`prefix` は、この起点
/// 配下の走査で得た所在（[`RelativeLocation`]）の**前に連結する**所在——`base` から見て
/// この起点がどこにあるかを表す。起点が `base` 自身と同一なら `None`（＝現行と同じ、素通し）。
///
/// 組み立ては [`local_search_roots`] に集約する。
#[derive(Clone)]
pub(crate) struct SearchRoot {
    path: PathBuf,
    prefix: Option<RelativeLocation>,
}

/// `query.roots`（`in:`）をローカル基底 `base` から解決し、[`SearchRoot`] の列へ組む
/// （#1400）。[`RecursiveWalkSearchBackend`] と [`EverythingSearchBackend`] の `create` から
/// 呼ぶ——両者ともローカル基底限定のため、非ローカル起点（クラウド URL）はここで拒否できる。
///
/// 各起点の `prefix` は [`SearchQuery::resolve_local_roots`] が返した絶対パスと `base` の
/// 位置関係から組む:
/// - `base` 自身と同一（大文字小文字無視の成分単位）なら `None`。
/// - `base` の配下なら、`base` から見た残りの成分をそのままセグメントにする。
/// - `base` の外なら、頭の成分を「ドライブ `D:` → `D`」「UNC `\\server\share` → `server`,
///   `share`」に置き換え、以降の通常成分を続ける。
pub(crate) fn local_search_roots(
    base: &VirtualPath,
    query: &SearchQuery,
) -> Result<Vec<SearchRoot>, AppError> {
    let base_path = base.to_fs_path();
    let resolved = query
        .resolve_local_roots(&base_path)
        .map_err(|RootError::NotLocal(raw)| {
            AppError::SearchUnsupported(ErrorDetail::key_with(
                "search-unsupported-in-not-local",
                vec![("root", raw)],
            ))
        })?;
    Ok(resolved
        .into_iter()
        .map(|root| SearchRoot {
            prefix: local_root_prefix(&base_path, &root),
            path: root,
        })
        .collect())
}

/// 起点 `root` が基底 `base` から見てどこにあるかを表す所在。`local_search_roots` の実体。
fn local_root_prefix(base_path: &Path, root: &Path) -> Option<RelativeLocation> {
    if path_components_equal(base_path, root) {
        return None;
    }
    let segments =
        strip_base_components(base_path, root).unwrap_or_else(|| outside_root_segments(root));
    RelativeLocation::new(segments, LOCAL_LOCATION_SEPARATOR)
        .map(|r| r.with_location(Some(VirtualPath::Physical(root.to_path_buf()))))
}

/// `a` と `b` が同じ成分列（大文字小文字無視）か。
fn path_components_equal(a: &Path, b: &Path) -> bool {
    let ac: Vec<_> = a.components().collect();
    let bc: Vec<_> = b.components().collect();
    ac.len() == bc.len()
        && ac
            .iter()
            .zip(bc.iter())
            .all(|(x, y)| component_eq_ignore_case(x, y))
}

/// 成分の比較は起点の重複除去（`search_query::path_contains_or_equal`）と**同じ規則**——Unicode の
/// 小文字化で比べる。ASCII だけで比べると、向こうが同じと見た `C:\Äbc` と `C:\äbc\x` を
/// こちらが「基点の外」と扱い、「場所」列が `C\äbc\x` になる。
fn component_eq_ignore_case(a: &std::path::Component<'_>, b: &std::path::Component<'_>) -> bool {
    a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
}

/// `root` が `base` の配下なら、`base` より下の成分名を返す。配下でなければ `None`。
fn strip_base_components(base: &Path, root: &Path) -> Option<Vec<Arc<str>>> {
    let bc: Vec<_> = base.components().collect();
    let rc: Vec<_> = root.components().collect();
    if rc.len() <= bc.len() {
        return None;
    }
    if !bc
        .iter()
        .zip(rc.iter())
        .all(|(x, y)| component_eq_ignore_case(x, y))
    {
        return None;
    }
    Some(
        rc[bc.len()..]
            .iter()
            .map(|c| Arc::from(c.as_os_str().to_string_lossy().into_owned()))
            .collect(),
    )
}

/// `base` の外にある起点の頭を、表示専用の頭（ドライブ文字・UNC サーバー／共有）を通常の
/// セグメントへ置き換えて表す（#1400）。`:` を含むセグメントを作らない——階層再現コピー
/// （#1645）の宛先フォルダー名になるため。
fn outside_root_segments(root: &Path) -> Vec<Arc<str>> {
    use std::path::{Component, Prefix};
    let mut segments = Vec::new();
    for comp in root.components() {
        match comp {
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    segments.push(Arc::from((letter as char).to_string()));
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    segments.push(Arc::from(server.to_string_lossy().into_owned()));
                    segments.push(Arc::from(share.to_string_lossy().into_owned()));
                }
                _ => {}
            },
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
            Component::Normal(name) => {
                segments.push(Arc::from(name.to_string_lossy().into_owned()));
            }
        }
    }
    segments
}

pub struct SearchFileSystem {
    /// 走査・委譲先の基底 FS（ローカル FS またはクラウド FS）
    base_fs: Arc<dyn FileSystem>,
    /// 検索の基点ロケーション。
    ///
    /// **`base_path` と `separator` はここから導く**——同じ材料から 2 度導く形にすると、
    /// 片方だけ更新し忘れる（#1645）。行 → ロケーションの復元（#1774）もこの値を通すため、
    /// 境界パスだけでは足りない。
    base: VirtualPath,
    /// 検索対象のルートフォルダーを `base_fs` が読める形で表したもの（ローカルは実体の
    /// 絶対パス、クラウドは URL または裸の id）。[`base`](Self::base) の写し。
    base_path: PathBuf,
    /// 複数フォルダー基点（`in:`、#1400）の走査対象。既定は `base_path` 自身の 1 要素
    /// （`prefix: None`）＝現行と同一の挙動。[`with_roots`](Self::with_roots) で差し替える。
    roots: Vec<SearchRoot>,
    /// 検索条件
    query: SearchQuery,
    /// 「場所」列（#1303）が階層を区切る文字。基底の種別で決まる（[`location_separator`]）。
    separator: char,
    /// 一致項目の集め方
    strategy: SearchStrategy,
    /// タグ絞り込み（`tag:`, #1319）の照合先。タグ機能が配線されていなければ `None`。
    tags: Option<Arc<dyn TagStore>>,
}

impl SearchFileSystem {
    /// 基底 FS を再帰走査する検索 FS。
    pub fn new(base_fs: Arc<dyn FileSystem>, base: VirtualPath, query: SearchQuery) -> Self {
        let base_path = base.to_fs_path();
        Self {
            roots: vec![SearchRoot {
                path: base_path.clone(),
                prefix: None,
            }],
            base_path,
            separator: location_separator(&base),
            base_fs,
            base,
            query,
            strategy: SearchStrategy::Walk,
            tags: None,
        }
    }

    /// 基底 FS のサーバーサイド検索 API に任せる検索 FS（#1301）。
    ///
    /// 呼び出し元（[`CloudSearchBackend`]）は `base_fs.as_searchable()` が
    /// `supports_search(base_path, query)` に真を返したときだけこちらを使う。
    ///
    /// 「場所」列（#1303）の値そのものは**各クラウド FS の `search` 実装が載せる**
    /// （所在を決めるのは列挙する側、という
    /// [`FileItem::relative_dir`](crate::domain::file_system::FileItem::relative_dir) の契約）
    /// ため、`separator` はこちらの経路では使われない。
    pub fn with_server_search(
        base_fs: Arc<dyn FileSystem>,
        base: VirtualPath,
        query: SearchQuery,
    ) -> Self {
        let base_path = base.to_fs_path();
        Self {
            roots: vec![SearchRoot {
                path: base_path.clone(),
                prefix: None,
            }],
            base_path,
            separator: location_separator(&base),
            base_fs,
            base,
            query,
            strategy: SearchStrategy::Server,
            tags: None,
        }
    }

    /// 外部索引（Everything, #651）に任せる検索 FS。
    ///
    /// 索引が基点を答えられるかは列挙時（`list_directory`）に [`SearchIndex::covers`] で見る。
    /// 答えられなければ、この FS が自前で持つ再帰走査（[`Self::walk`]）へその場で落ちる
    /// ——索引が無いことは結果を変えず、速さだけを変える。
    ///
    /// `toggle` が切られていれば、索引に聞かずに走査する（設定は再起動なしで既存のタブにも効く）。
    pub fn with_index(
        base_fs: Arc<dyn FileSystem>,
        base: VirtualPath,
        query: SearchQuery,
        index: Arc<dyn SearchIndex>,
        toggle: SearchIndexToggle,
    ) -> Self {
        let base_path = base.to_fs_path();
        Self {
            roots: vec![SearchRoot {
                path: base_path.clone(),
                prefix: None,
            }],
            base_path,
            separator: location_separator(&base),
            base_fs,
            base,
            query,
            strategy: SearchStrategy::Index { index, toggle },
            tags: None,
        }
    }

    /// タグ絞り込み（`tag:`, #1319）の照合先を付ける。
    ///
    /// `None` を渡せば付かない（タグ機能が配線されていない場合）。そのとき `tag:` を含む
    /// 検索は**全件不一致**になる——条件を黙って落とすと、絞ったつもりの一覧に全件が並ぶ。
    pub fn with_tag_store(mut self, tags: Option<Arc<dyn TagStore>>) -> Self {
        self.tags = tags;
        self
    }

    /// 複数フォルダー基点（`in:`、#1400）の走査対象を差し替える。
    ///
    /// 呼び出し元（[`local_search_roots`]）が `query.roots` から解決した起点を渡す。空の
    /// `Vec` は渡してはならない（列挙対象が無くなる）——`in:` 無指定は「`base` 自身の 1 要素」
    /// のままコンストラクタの既定を使う。
    pub(crate) fn with_roots(mut self, roots: Vec<SearchRoot>) -> Self {
        self.roots = roots;
        self
    }

    /// サーバーサイド検索 API に検索を任せ、返った項目を条件で再照合して sink へ流す。
    ///
    /// **サーバーの答えをそのまま信じない。** 各サービスの検索構文は [`SearchQuery`] と
    /// 一致しない（`type:` の拡張子グループを表現できない、`after:` の粒度が違う、語の
    /// 分かち書きが違う）ため、名前・種類・更新日時は [`SearchMatcher`] で必ず再判定する。
    /// これが無いと、サーバーが緩く拾った項目がそのまま「条件に一致した」として出る。
    ///
    /// 内容条件（`content:`）だけは再判定しない。中身の照合はサーバー側の全文索引が答えで、
    /// ここで確かめ直すと結局「全ファイルをダウンロードする」——サーバーサイド検索を使う
    /// 理由そのものが消える。
    fn search_via_server(
        &self,
        filter: &ItemFilter<'_, '_>,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let searchable =
            self.base_fs.as_searchable().ok_or_else(|| {
                AppError::InvalidPath(format!(
                "server-side search requested for a base filesystem without the capability: {}",
                self.base_path.display()
            ).into())
            })?;
        let mut filtered = FilteringSink {
            filter,
            ancestors: filter.ancestors(None, cancel),
            sink,
        };
        searchable.search(&self.base_path, &self.query, &mut filtered, cancel)
    }

    /// `dir` 配下を深さ優先で走査し、条件を満たす項目を sink へ流す。
    /// `is_root` のとき（検索起点 base 自身）の列挙エラーは呼び出し元へ伝播し、
    /// 配下のエラー（アクセス拒否等）は黙ってスキップして走査を続ける。
    ///
    /// `rel` は検索起点から見た `dir` の所在（起点自身は `None`）。このフレームから流す
    /// 項目すべてに [`FileItem::relative_dir`] として載せ、「場所」列（#653 / #1303）の
    /// テキストと、階層再現コピー（#1645）の宛先サブフォルダーになる。
    /// **所在は降りてきた道から組む。** 項目の `path` から復元する形にすると、
    /// フラット id のクラウド FS（`gdrive://{id}`）では親を辿れず列が出せない。
    ///
    /// **名前は連結せずセグメントのまま積む**（#1645）。連結してから区切りで割り直す形は、
    /// 名前に区切りを置ける FS（Google Drive）で境界を失う。
    ///
    /// **所在には正規ロケーションも併せて載せる**（#1947）。名前の列だけでは Google Drive /
    /// Box の正規 URL が要求する `id:name` の対を表せず、行から祖先を復元できない——
    /// 自動付与ルールの場所の限定（#1455）が基点でしか判定できなくなる。ロケーションは
    /// フレームごとに 1 つ組んで `Arc` で共有するので、費用はフォルダー数に比例する。
    ///
    /// 戻り値は「`dir` が**実質空**か」（#941）。実質空 ＝ ファイルを 1 つも含まず、含む
    /// サブフォルダーがすべて実質空。空フォルダー条件が無いときも値は返るが使われない。
    /// 中身を確認できないもの（reparse point・列挙に失敗したサブフォルダー）を含むフォルダーは
    /// **非空**として扱う。「空」と言えないものを削除候補に出さないための安全側の倒し方。
    fn walk(
        &self,
        dir: &Path,
        rel: Option<&RelativeLocation>,
        filter: &ItemFilter<'_, '_>,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
        is_root: bool,
    ) -> Result<bool, AppError> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        let mut dir_sink = VecSink::default();
        match self.base_fs.list_directory(dir, &mut dir_sink, cancel) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 検索起点自身が読めない場合は「0件」と区別するためエラーを返す
            Err(e) if is_root => return Err(e),
            // 接続型の基点で接続そのものが失われたら、配下でも打ち切る（#1388）。飛ばして続けると
            // 残りのフォルダーごとにプールが再接続を試み（1 回あたり最大で接続タイムアウト）、
            // 長く止まった末に**欠けた結果が完了したように**出る。
            Err(e) if self.base.is_connection() && is_connection_lost(&e) => return Err(e),
            // 読めないフォルダーは中身を確認できない＝空と言い切れないため非空を返す。
            Err(_) => return Ok(false),
        }

        let empty_only = filter.empty_folders_only();
        let content_needle = filter.content_needle();
        // このフレームの項目が共有する所在（#1303）。フォルダーごとに 1 本だけ作り、
        // 同じフォルダーで見つかった項目は内部の Arc を複製して指す。起点直下は `None`。
        let rel_arc: Option<RelativeLocation> = rel.cloned();
        let mut matches: Vec<FileItem> = Vec::new();
        let mut subdirs: Vec<FileItem> = Vec::new();
        // 自身が実質空になり得ないと確定させる要因（ファイル・reparse point の存在）。
        let mut has_blocker = false;
        for item in dir_sink.items {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            // 結果にも再帰にも回る前に所在を載せる。`subdirs` 経由で後から出る空フォルダー
            // （#941）も、出す主体はこのフレームなので同じ所在でよい。
            let item = item.with_relative_dir(rel_arc.clone());
            // 除外パターン（`exclude:`、#1400）に名前が一致するなら、結果にも再帰にも出さない
            // ——配下を辿らないので、除外したフォルダーの中身は最初から候補に上がらない。
            // 空フォルダー判定（#941）では「除外した中身がある」フォルダーを空と言わない
            // 安全側の扱いにするため、非空のブロッカーとして数える。
            if filter.excluded_by_name(&item) {
                has_blocker = true;
                continue;
            }
            // reparse point（directory junction / symlink / mount point）は再帰しない。
            // LocalFileSystem は junction も FileType::Directory として返すため、属性で
            // 判定しないと junction cycle（例: C:\Users\...\Application Data）や volume
            // mount point へ入り、同じ実体の重複列挙や終了しない検索になる。
            // 条件に一致すれば項目自体は結果に含める。
            let is_reparse = item.attributes
                & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0
                != 0;
            // 表示の規則で一覧から落ちるフォルダー（隠し属性・常時非表示パターン、#2338）へも
            // 降りない。行は受け取り先が落とすが、配下の隠し属性でない項目は落とせないので、
            // 降りると `AppData` の中身のようなものが一覧へ出る。
            let walkable = item.file_type == FileType::Directory
                && !is_reparse
                && !filter.hidden_from_view(&item);
            if !walkable {
                // ファイル、中身を辿らない reparse point、表示から落ちるフォルダー。どれも
                // 「空でない」根拠になる（中身を確かめていないものを空と言わない）。
                has_blocker = true;
            }
            // 空フォルダー条件があるときは、ここでの項目照合を行わない（`empty_only` で短絡）。
            // 候補はサブフォルダーの走査結果から決まり（後順）、条件の照合はその時点で適用する。
            let hit = !empty_only
                // まずメタデータ条件（名前・種類・更新日時）で絞る。
                && filter.matches(&item)
                // 内容条件（content）があれば、ファイル中身を読んで追加の AND として照合する。
                // 読み取りは重いので、ファイルごとにキャンセルを確認して即応する。
                && match content_needle {
                    Some(needle) => {
                        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            return Err(AppError::OperationCancelled);
                        }
                        // 読み取り中に立ったキャンセルは `Err` で上がってくる（読み取り前の
                        // 上の確認だけでは、最後の候補の読み取り中に立った分が漏れる）。
                        self.content_matches(&item, needle, cancel)?
                    }
                    None => true,
                };
            // 再帰する項目は所有権を `subdirs` へ渡す。結果にも載る（＝条件一致した
            // フォルダー）ときだけ複製する。
            if walkable {
                if hit {
                    matches.push(item.clone());
                }
                subdirs.push(item);
            } else if hit {
                matches.push(item);
            }
        }
        if !matches.is_empty() {
            sink.push_batch(matches);
        }

        let mut all_children_empty = true;
        // 実質空だったサブフォルダー。自身が非空と分かった時点で、これらが「最外殻の空フォルダー」
        // になる。自身も空なら親へ判断を委ね、ここでは列挙しない（親ごと削除されるため）。
        let mut empty_children: Vec<FileItem> = Vec::new();
        // このフレームが表しているフォルダーの正規ロケーション（#1947）。起点のフレーム
        // （`rel` が `None`）は基点そのもの。**`rel` があるのに `location()` が `None` の
        // ときは基点へ落とさない**——落とすと「基点直下」と嘘をつくことになり、深い項目が
        // 限定の内側だと誤って言う（過剰付与）。導出できなかったことは `None` のまま伝える。
        let dir_location: Option<&VirtualPath> = match rel {
            None => Some(&self.base),
            Some(rel) => rel.location(),
        };
        for subdir in subdirs {
            // 降りた先のロケーションを 1 段組む。`child_location_of` が `None` を返す基底では
            // そこから下が所在ロケーションを失ったまま流れる。
            //
            // **いま `walk` に来る基底はすべて導出を持つ**（`RecursiveWalkSearchBackend` は
            // 絶対 `Physical` 限定、`CloudSearchBackend` は `is_cloud` 限定、`ConnectionSearchBackend` は
            // `is_connection` 限定。ごみ箱は
            // `RecycleBinSearchBackend` がサーバーサイド検索だけで引き受け、走査へ落とさない）。
            // それでも `None` を伝えるのは、導出を持たない基底が将来 `walk` へ来たときに
            // **嘘の所在を作らない**ため——`Some(&self.base)` へ倒すと「基点直下」と言うことに
            // なり、深い項目が限定の内側だと誤って言う（過剰付与）。
            let child_location =
                dir_location.and_then(|dir| child_location_of(dir, &subdir.name, &subdir.path));
            let child_rel =
                RelativeLocation::child(rel, &subdir.name, self.separator, child_location);
            if self.walk(
                &subdir.path,
                child_rel.as_ref(),
                filter,
                sink,
                cancel,
                false,
            )? {
                empty_children.push(subdir);
            } else {
                all_children_empty = false;
            }
        }
        let self_empty = !has_blocker && all_children_empty;

        // 検索起点自身は結果に含めない（列挙対象は配下）。起点が実質空でも、その配下の
        // 空フォルダーはここで出し切る必要があるため is_root を非空と同じ扱いにする。
        //
        // 内容条件（content）との併用は 0 件になる。候補はフォルダーだけで、フォルダーは
        // 中身照合の対象外（`content_matches` はディレクトリを常に不一致とする）。条件を
        // 黙って落とさず、AND のまま成立しないことを明示する。
        if empty_only && content_needle.is_none() && (!self_empty || is_root) {
            let batch: Vec<FileItem> = empty_children
                .into_iter()
                .filter(|item| filter.matches(item))
                .collect();
            if !batch.is_empty() {
                sink.push_batch(batch);
            }
        }
        Ok(self_empty)
    }

    /// 内容条件（`content=`, #800）の照合。項目のファイル中身に `needle_lower`
    /// （小文字化済み）が部分一致するか（大文字小文字を区別しない literal）。
    ///
    /// 走査の暴走を防ぐため、以下は不一致（スキップ）として扱う:
    /// - ディレクトリ（中身を持たない）
    /// - サイズが [`MAX_CONTENT_SCAN_BYTES`] を超えるファイル（既知サイズで開かずスキップ／
    ///   陳腐化サイズなら読み取り途中で打ち切ってスキップ）
    /// - NUL バイトを含むバイナリ
    /// - 読み取りに失敗したファイル（アクセス拒否等）
    ///
    /// `cancel` は読み口へ渡す（書庫の NAS 再開待ち・tar のエントリ境界で効く、#2108）。
    /// 読み口が [`AppError::OperationCancelled`] で返したときだけは**不一致に畳まず** `Err` で
    /// 伝える。ここで `false` にすると、`walk` はトークンを読み取りの**前**にしか見ないため、
    /// 最後の候補の読み取り中に立ったキャンセルが `list_directory` の `Ok` に化ける
    /// （逐次処理の境界で見る形は終端に穴が開く、#2109 と同型）。
    fn content_matches(
        &self,
        item: &FileItem,
        needle_lower: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        if item.file_type == FileType::Directory {
            return Ok(false);
        }
        // 既知サイズが上限超なら開かずにスキップ（速い経路）。
        if item.size > MAX_CONTENT_SCAN_BYTES {
            return Ok(false);
        }
        // サイズが未知/陳腐化していても上限で必ず打ち切る（+1 で超過を検出）。打ち切りは
        // 読み側の `take()` ではなく `open_read_bounded()` で効かせる。アーカイブの
        // `open_read()` はエントリ全体を展開してから返すため、読み側では手遅れ（#1091）。
        let mut reader =
            match self
                .base_fs
                .open_read_bounded(&item.path, MAX_CONTENT_SCAN_BYTES + 1, cancel)
            {
                Ok(reader) => reader,
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                // 接続型の基点で接続そのものを失ったら打ち切る（#1388、`walk` の列挙と同じ規則）。
                // 不一致に畳むと、後に列挙が無い限り欠けた結果のまま `Ok` で終わる。
                Err(e) if self.base.is_connection() && is_connection_lost(&e) => return Err(e),
                Err(_) => return Ok(false),
            };
        let mut buf = Vec::new();
        if let Err(e) = reader.read_to_end(&mut buf) {
            // 読み取り途中の切断も同じ（読み口はストリームなので、ここで初めて切断が見える）。
            let e = AppError::Io(e);
            if self.base.is_connection() && is_connection_lost(&e) {
                return Err(e);
            }
            return Ok(false);
        }
        // 実サイズが上限超だった（陳腐化した size でここまで来た）ならスキップ。
        if buf.len() as u64 > MAX_CONTENT_SCAN_BYTES {
            return Ok(false);
        }
        // NUL を含むならバイナリとみなしスキップ。
        if buf.contains(&0) {
            return Ok(false);
        }
        // 大文字小文字を無視した literal 部分一致。非 UTF-8 は lossy 復号で近似する。
        Ok(String::from_utf8_lossy(&buf)
            .to_lowercase()
            .contains(needle_lower))
    }

    /// 監視イベント（`Added` / `Modified` / `Renamed` の new_name）1 件を検索条件で再照合し、
    /// `changes` へ積む（#2250、[`LiveSearchFileSystem::rematch`] の中核）。
    ///
    /// `rel` は起点 `root` からの相対パス（`\` 区切り）。所在（[`RelativeLocation`]）は
    /// [`Self::walk`] と**同じ導出**で組む——起点の `root.prefix` から始め、親の段ごとに
    /// `child_location_of` → `RelativeLocation::child` を積む。
    ///
    /// `descend_into_added_folder` が真（`Added`）のときだけ、一致したフォルダーの配下を
    /// [`Self::walk`] で辿って `Upsert` を追加で積む。`Modified` では降りない。
    // 照合の材料（`filter`）と祖先の答えの覚え（`ancestors`）はバッチ全体で共有する別物で、
    // 束ねる型を作っても呼び出し元は `rematch` の 3 か所だけ。
    #[allow(clippy::too_many_arguments)]
    fn rematch_added_or_modified(
        &self,
        root: &SearchRoot,
        rel: &str,
        filter: &ItemFilter<'_, '_>,
        ancestors: &mut VisibleAncestors<'_>,
        descend_into_added_folder: bool,
        changes: &mut Vec<crate::domain::live_search::LiveSearchChange>,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        use crate::domain::live_search::LiveSearchChange;

        let segments: Vec<&str> = rel
            .split(self.separator)
            .filter(|s| !s.is_empty())
            .collect();
        let Some((&last, parents)) = segments.split_last() else {
            return Ok(());
        };
        let path = root.path.join(rel);

        // 起点の前置き所在から出発し、親の段ごとに 1 段ずつ [`Self::walk`] と同じ手順で
        // 所在を組む。
        let mut cur_rel: Option<RelativeLocation> = root.prefix.clone();
        let mut cur_location: Option<VirtualPath> = match &root.prefix {
            Some(p) => p.location().cloned(),
            None => Some(self.base.clone()),
        };
        let mut cur_path = root.path.clone();
        for seg in parents {
            if filter.excluded_ancestor_segment(seg) {
                changes.push(LiveSearchChange::Remove {
                    path,
                    subtree: true,
                });
                return Ok(());
            }
            cur_path.push(seg);
            // 表示から落ちる祖先（#2338）の配下も、除外した祖先と同じく出さない。
            if !ancestors.admits_dir(&cur_path, seg) {
                changes.push(LiveSearchChange::Remove {
                    path,
                    subtree: true,
                });
                return Ok(());
            }
            let child_location = cur_location
                .as_ref()
                .and_then(|dir| child_location_of(dir, seg, &cur_path));
            cur_rel = RelativeLocation::child(
                cur_rel.as_ref(),
                seg,
                self.separator,
                child_location.clone(),
            );
            cur_location = child_location;
        }

        match self.base_fs.get_item(&path) {
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            Err(_) => {
                // 既に消えている（取得エラー＝アクセス不可も含め安全側で「消えた」扱い）。
                changes.push(LiveSearchChange::Remove {
                    path,
                    subtree: true,
                });
                Ok(())
            }
            Ok(item) => {
                let item = item.with_relative_dir(cur_rel.clone());
                // 表示から落ちる項目は配下ごと除く（#2338）。フォルダーに隠し属性が付いた
                // （`Modified`）ときに、それまで出ていた配下もここで消える。
                if filter.excluded_by_name(&item) || filter.hidden_from_view(&item) {
                    changes.push(LiveSearchChange::Remove {
                        path,
                        subtree: true,
                    });
                    return Ok(());
                }
                let hit = filter.matches(&item)
                    && match filter.content_needle() {
                        Some(needle) => self.content_matches(&item, needle, cancel)?,
                        None => true,
                    };
                if hit {
                    changes.push(LiveSearchChange::Upsert(item.clone()));
                } else {
                    changes.push(LiveSearchChange::Remove {
                        path: path.clone(),
                        subtree: false,
                    });
                }
                if descend_into_added_folder && item.is_dir() && !item.is_reparse_point() {
                    let child_location = cur_location
                        .as_ref()
                        .and_then(|dir| child_location_of(dir, last, &path));
                    let child_rel = RelativeLocation::child(
                        cur_rel.as_ref(),
                        last,
                        self.separator,
                        child_location,
                    );
                    let mut sink = VecSink::default();
                    self.walk(&path, child_rel.as_ref(), filter, &mut sink, cancel, false)?;
                    for found in sink.items {
                        changes.push(LiveSearchChange::Upsert(found));
                    }
                }
                Ok(())
            }
        }
    }

    /// この検索結果ロケーション自身（`search://{base}?…`）＝ペインが表示している一覧の場所。
    ///
    /// 行 → 同一性キーの導出（#1774）は基点を要るので、`base` と条件から組み直す。ペインの
    /// カレントと同じ値になり、タグ絞り込みが**一覧のバッジと同じ関数**を通せる。
    fn listing(&self) -> VirtualPath {
        VirtualPath::Search {
            base: Box::new(self.base.clone()),
            query: Box::new(self.query.clone()),
        }
    }

    /// 検索ロケーション自身の表示名。条件は Omnibar のトークン文法で見せるため、
    /// ユーザーが打った表記がそのままタブ名に現れる。
    fn label(&self) -> String {
        if self.query.is_flatten_only() {
            // flatten だけの条件（#1424）は Omnibar 表記を持たないため、代わりに
            // 対象フォルダー名を出す。
            let name = self
                .base
                .file_name()
                .unwrap_or_else(|| self.base.address_bar_path());
            return crate::fl!("flatten-result-name", name = name.as_str());
        }
        let text = self.query.to_omnibar_text();
        crate::fl!("search-result-name", term = text.as_str())
    }
}

impl FileSystem for SearchFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if !is_search_location(path) {
            // 検索結果項目（実体パス）の列挙は基底 FS へ委譲する
            return self.base_fs.list_directory(path, sink, cancel);
        }
        // 条件が 1 つも無ければ何にも一致しない。base 全体の無駄な走査を避けて即終了する。
        // 「検索語が空」ではなく「全条件が空」で判定する（`type=image` だけの検索も通す）。
        if self.query.is_empty() {
            return Ok(());
        }
        let matcher = self.query.matcher();
        // 表示の規則は列挙のたびに受け取り先から引く（#2338）。タブの隠しファイル表示トグルや
        // 常時非表示パターンの一時解除は、この FS を作り直さずに再列挙するだけなので、生成時に
        // 持たせると切り替えが降下に効かない。
        let filter = ItemFilter::new(
            &matcher,
            self.tags.as_ref(),
            &self.listing(),
            self.query.exclude_patterns(),
            sink.visibility().cloned(),
        )
        .with_cancel(cancel);
        match &self.strategy {
            // 複数起点（`in:`、#1400）はこの経路には来ない——`CloudSearchBackend::create` と
            // `RecycleBinSearchBackend::create` が `!query.roots.is_empty()` を事前に拒否するため、
            // `self.roots` は常に `base` 自身の 1 要素のまま。
            SearchStrategy::Server => {
                debug_assert_eq!(
                    self.roots.len(),
                    1,
                    "server-side search does not support multiple in: roots"
                );
                self.search_via_server(&filter, sink, cancel)
            }
            // 戻り値（起点が実質空か）は起点の判定であり、列挙対象ではないため捨てる。
            // 起点の所在は空＝起点直下の項目は「場所」列が空欄になる（#653）。
            SearchStrategy::Walk => {
                for root in &self.roots {
                    self.walk(
                        &root.path,
                        root.prefix.as_ref(),
                        &filter,
                        sink,
                        cancel,
                        true,
                    )?;
                }
                Ok(())
            }
            SearchStrategy::Index { index, toggle } => {
                if !toggle.is_enabled() {
                    log::info!(
                        "search(everything): base={} disabled by settings → recursive walk",
                        self.base_path.display()
                    );
                    for root in &self.roots {
                        self.walk(
                            &root.path,
                            root.prefix.as_ref(),
                            &filter,
                            sink,
                            cancel,
                            true,
                        )?;
                    }
                    return Ok(());
                }
                for root in &self.roots {
                    if index.covers(&root.path, cancel) {
                        let mut prefixed = PrefixSink {
                            prefix: root.prefix.as_ref(),
                            sink,
                        };
                        let mut filtered = FilteringSink {
                            filter: &filter,
                            ancestors: filter.ancestors(
                                Some((self.base_fs.as_ref(), root.path.as_path())),
                                cancel,
                            ),
                            sink: &mut prefixed,
                        };
                        index.search(&root.path, &self.query, &mut filtered, cancel)?;
                    } else {
                        self.walk(
                            &root.path,
                            root.prefix.as_ref(),
                            &filter,
                            sink,
                            cancel,
                            true,
                        )?;
                    }
                }
                Ok(())
            }
        }
    }

    fn exists(&self, path: &Path) -> bool {
        if is_search_location(path) {
            self.base_fs.exists(&self.base_path)
        } else {
            self.base_fs.exists(path)
        }
    }

    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        if is_search_location(path) {
            self.base_fs.try_exists(&self.base_path)
        } else {
            self.base_fs.try_exists(path)
        }
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前（例: 「検索: report type:image」）。
    fn get_display_name(&self, path: &Path) -> Option<String> {
        if is_search_location(path) {
            Some(self.label())
        } else {
            self.base_fs.get_display_name(path)
        }
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if is_search_location(path) {
            let name = self.label();
            Ok(FileItem::new(
                name,
                path.to_path_buf(),
                FileType::Directory,
                0,
                None,
                0,
            ))
        } else {
            self.base_fs.get_item(path)
        }
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read(path)
    }

    /// 委譲先へそのまま転送する（#1387）。既定実装（`open_read()`）にすると、委譲先が
    /// ローカルのときにキャッシュを迂回する読みが使われない。
    fn open_read_for_verify(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read_for_verify(path)
    }

    /// 委譲先へそのまま転送する（#1091）。既定実装（`open_read()` + `take()`）にしてしまうと、
    /// `base_fs` がアーカイブのときに委譲先の bounded 実装が使われず、全量展開に戻る。
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read_bounded(path, limit, cancel)
    }

    /// 委譲先へそのまま転送する（#2187）。既定実装（`open_read()`）のままだと、`base_fs` が
    /// 書庫（コピー元が `archive://`）のときに鍵を尋ねる経路ごと消える。
    fn open_read_with_password(
        &self,
        path: &Path,
        source: crate::domain::file_system::PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read_with_password(path, source)
    }

    /// 委譲先へそのまま転送する。検索結果の行は基底 FS の実体を指すので、実体の識別子も基底で引く
    /// （既定の `None` のままだと、検索結果を起点にした重複検索で別名の畳み込みが効かない）。
    fn file_identity(&self, path: &Path) -> Option<crate::domain::file_system::FileIdentity> {
        self.base_fs.file_identity(path)
    }

    /// 実パスへの正規化も基底 FS で行う（#2805）。既定の恒等のままだと、検索結果を出所にした
    /// 同一保存先の転送で出所側だけがリンクを解決されず、`/link` 起点で検索した `/link/a.txt` を
    /// `/upload`（`/link` → `/upload`）へ運ぶとき出所自身と分からず上書きに進む。
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        self.base_fs.canonicalize_path(path)
    }

    /// 同一性判定でも基底 FS で答える（#1763）。
    ///
    /// 下の `as_*` を委譲している以上、読み書きも OS シェル操作も実際に行うのは基底 FS で、
    /// この FS は**その入口を検索結果の形で見せているだけ**である。にもかかわらず
    /// `is_same_filesystem` がこのラッパーの番地で答えていたため、基底がまったく同じ
    /// ローカル FS でも常に「別の FS」になり、同一 FS を前提にした判断
    /// ——冗長（no-op）ガード・自己/子孫への move 拒否・D&D の既定 move・ネイティブ転送の
    /// 振り分け——が検索結果を出所にした途端に軒並み効かなくなっていた。
    ///
    /// 名乗るのは基底 1 つだけで、基底そのものは**すり替えない**。ごみ箱基点の検索（#1586）は
    /// `ShellFileSystem`、クラウド基点は各クラウド FS を返すので、宛先がローカルなら従来どおり
    /// 別 FS のままになる（検索結果の**項目パス**から FS を引き直す形にしないのはこのため
    /// ——ごみ箱の行は `C:\$Recycle.Bin\…` というローカルの物理パスに見える。
    /// `application::navigator::is_cross_fs_listing` の注記を参照）。
    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        Some(self.base_fs.as_ref())
    }

    /// 名前をどこまで同一視するかも基底 FS の規則（#970 / #2134）。
    ///
    /// 改名・作成・衝突判定を実際に行うのは基底 FS なので、名前の同一視もそちらに従う。
    /// 既定（`IgnoreCase`）のままだと、大小を区別する基底（`sftp://` / `ftp://` / `s3://` /
    /// `webdav://`）の検索結果から開いた一括リネームが `A.TXT` と `a.txt` を同名扱いし、
    /// 存在しない名前を「既存」と断っていた。
    fn name_equivalence(&self) -> NameEquivalence {
        self.base_fs.name_equivalence()
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.base_fs.as_writable()
    }

    /// 取得コピーのゾーンも基底 FS の答えに従う（#2896）。
    fn fetched_copy_zone(&self, path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        self.base_fs.fetched_copy_zone(path)
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        self.base_fs.as_shell_actionable()
    }

    /// 外部オープン能力も基底 FS へ委譲する（#652）。
    ///
    /// 実行経路（`FileExecuteController::open_file_item`）は **現在地の FS**、つまり検索中は
    /// この FS に対して `as_shell_actionable()` → 無ければ `as_web_openable()` の順で能力を
    /// 尋ねる。基底がローカルなら 1 つ目で決着するのでここまで来ないが、クラウド基底では
    /// 1 つ目が `None` になる。ここを委譲しないと、検索結果のクラウドファイルを開こうとした
    /// だけで「開く先が無い」（[`AppError::ExternalOpenUnavailable`]）になる。
    ///
    /// 渡るパスは検索結果項目の実体パス（クラウドの URL / id）なので、基底 FS がそのまま
    /// 解決できる。検索ロケーション自身が開く対象になることはない。
    fn as_web_openable(&self) -> Option<&dyn crate::domain::file_system::WebOpenableFileSystem> {
        self.base_fs.as_web_openable()
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        // 圧縮は宛先既定パスが検索ロケーション URL になり実体を持たないため非対応
        None
    }

    /// 変換して書き出す能力も基底 FS へ委譲する（#1874）。
    ///
    /// **検索結果の項目パスは実体の完全なロケーション**（Drive なら `gdrive://{id}`）なので、
    /// `open_export` はそのまま基底へ通る。委譲しないと、同じ Google ドキュメントが
    /// **フォルダーから開けば書き出せて、検索結果から開けば #1868 のエラー**という食い違いに
    /// なる——#1763 で「委譲を書き忘れると、その FS を出所にした途端に能力が消える」を
    /// 見たのと同じ形。
    fn as_exportable(&self) -> Option<&dyn crate::domain::file_system::ExportableFileSystem> {
        self.base_fs.as_exportable()
    }

    /// 走査（`Walk` / `Index`）でローカル基底を追いかける検索だけを追従対象にする（#2250）。
    ///
    /// - `Server` 戦略は不可——サーバーサイド検索の再照合は API 呼び出しであり、監視イベント
    ///   単発から安価に答えられない。
    /// - 基底 FS が [`as_watchable`](FileSystem::as_watchable) を持たなければ不可
    ///   （張る監視が無い）。
    /// - 条件が空（`self.query.is_empty()`）なら不可——`list_directory` 自体が即 0 件で
    ///   終える特殊経路であり、追従の意味がない。
    /// - **空フォルダー条件（`empty=folders`）は対象外。** 実質空の判定は祖先を含む配下
    ///   全体を見終えるまで決まらず、「最外殻の空フォルダーだけを出す」後順の規約
    ///   （[`Self::walk`] の doc）が単発イベントの差分では組めない——1 ファイルの増減で
    ///   祖先チェーンのどこが最外殻かが変わり得るため。
    fn as_live_search(&self) -> Option<&dyn crate::domain::live_search::LiveSearchFileSystem> {
        let live = matches!(
            self.strategy,
            SearchStrategy::Walk | SearchStrategy::Index { .. }
        ) && self.base_fs.as_watchable().is_some()
            && !self.query.is_empty()
            && !self.query.matcher().empty_folders_only();
        live.then_some(self as &dyn crate::domain::live_search::LiveSearchFileSystem)
    }
}

impl crate::domain::live_search::LiveSearchFileSystem for SearchFileSystem {
    fn watch_roots(&self) -> Vec<PathBuf> {
        self.roots.iter().map(|r| r.path.clone()).collect()
    }

    fn rematch(
        &self,
        root: &Path,
        events: &[FsEvent],
        visibility: Option<&VisibilityFilter>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<crate::domain::live_search::LiveSearchChange>, AppError> {
        use crate::domain::live_search::LiveSearchChange;

        let Some(search_root) = self
            .roots
            .iter()
            .find(|r| path_components_equal(&r.path, root))
        else {
            return Ok(Vec::new());
        };
        let matcher = self.query.matcher();
        let filter = ItemFilter::new(
            &matcher,
            self.tags.as_ref(),
            &self.listing(),
            self.query.exclude_patterns(),
            visibility.cloned(),
        )
        .with_cancel(cancel);
        // 祖先の答えはこのバッチの中で共有する（同じフォルダーのイベントはまとめて届く）。
        let mut ancestors = filter.ancestors(
            Some((self.base_fs.as_ref(), search_root.path.as_path())),
            cancel,
        );
        let mut changes = Vec::new();
        for event in events {
            // stat は 1 件ごとに I/O なので、イベントの境目でも取り消しを見る（配下走査と
            // 内容の読み取りは `cancel` を自前で見る）。
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(AppError::OperationCancelled);
            }
            match event {
                FsEvent::Overflow => {}
                FsEvent::Removed(rel) => {
                    changes.push(LiveSearchChange::Remove {
                        path: search_root.path.join(rel),
                        subtree: true,
                    });
                }
                FsEvent::Renamed { old_name, new_name } => {
                    changes.push(LiveSearchChange::Remove {
                        path: search_root.path.join(old_name),
                        subtree: true,
                    });
                    self.rematch_added_or_modified(
                        search_root,
                        new_name,
                        &filter,
                        &mut ancestors,
                        true,
                        &mut changes,
                        cancel,
                    )?;
                }
                FsEvent::Added(rel) => {
                    self.rematch_added_or_modified(
                        search_root,
                        rel,
                        &filter,
                        &mut ancestors,
                        true,
                        &mut changes,
                        cancel,
                    )?;
                }
                FsEvent::Modified(rel) => {
                    self.rematch_added_or_modified(
                        search_root,
                        rel,
                        &filter,
                        &mut ancestors,
                        false,
                        &mut changes,
                        cancel,
                    )?;
                }
            }
        }
        Ok(changes)
    }
}

// ─── 検索バックエンドレジストリ（#886）────────────────────────────────────────

/// 既定の検索バックエンド。基底フォルダー配下を深さ優先で再帰走査し、[`SearchQuery`] の
/// 全条件（照合の正典は `ItemFilter`。`in:` の複数起点は `local_search_roots` が起点へ解く）で
/// 照合する現行実装（[`SearchFileSystem`]）を供給する。
///
/// 能力: 基底は**絶対ローカルフォルダー**（`VirtualPath::Physical` かつ `is_absolute()`）のみ。
/// `is_absolute()` は疑似ルート（`onedrive-root://` 等の `://` 入り `Physical`）と相対パス
/// （CWD 依存になる）の両方を弾く。クエリ条件は全種別に対応するため、対応可否は基底だけで決まる。
pub struct RecursiveWalkSearchBackend {
    /// 走査・委譲先の基底 FS（ローカル FS）。
    local_fs: Arc<dyn FileSystem>,
    tags: Arc<dyn TagStoreSource>,
}

impl RecursiveWalkSearchBackend {
    pub fn new(local_fs: Arc<dyn FileSystem>, tags: Arc<dyn TagStoreSource>) -> Self {
        Self { local_fs, tags }
    }
}

impl SearchBackendProvider for RecursiveWalkSearchBackend {
    fn supports(&self, base: &VirtualPath, _query: &SearchQuery) -> bool {
        matches!(base, VirtualPath::Physical(p) if p.is_absolute())
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !self.supports(base, query) {
            return Err(AppError::InvalidPath(
                format!(
                    "recursive-walk search backend supports only absolute local folders: {}",
                    base.to_string_lossy()
                )
                .into(),
            ));
        }
        let roots = local_search_roots(base, query)?;
        Ok(Arc::new(
            SearchFileSystem::new(self.local_fs.clone(), base.clone(), query.clone())
                .with_tag_store(self.tags.tag_store())
                .with_roots(roots),
        ))
    }
}

/// クラウド（Google Drive / OneDrive / SharePoint / Dropbox / Box / pCloud）フォルダーを基底とする
/// 検索バックエンド（#652 / #1301）。
///
/// 集め方は 2 通りあり、**基底 FS 自身の宣言だけで決まる**:
///
/// 1. **サーバーサイド検索**（#1301）。基底 FS が
///    [`SearchableFileSystem`](crate::domain::file_system::SearchableFileSystem) を公開し、
///    その `supports_search(base, query)` が真なら、検索 API へ 1 リクエスト（＋ページング）で
///    投げる。内容検索（`content:`）が成立するのもこの経路だけ。
/// 2. **再帰走査**（#652）。上が偽なら、既定バックエンドと同じ [`SearchFileSystem`] で
///    `list_directory` を再帰する。違うのは**どの FS を走査するか**だけで、各クラウド FS は
///    列挙で返した `FileItem.path` をそのまま `list_directory` へ渡せる形にしている
///    （フラット id 系は `gdrive://{id}` の接頭辞を provider 側が剥がす）ため再帰が繋がる。
///    1 フォルダーにつき 1 往復になるが、結果は逐次表示されキャンセルもフォルダー境界で効く。
///
/// 能力:
/// - **基底**: [`VirtualPath::is_cloud`] が真のもの。疑似ルート（`onedrive-root://` 等）は
///   `Physical` なのでここには来ない（サービスをまたぐ合成ビューであり、走査の起点にならない）。
/// - **クエリ条件**: 全種別を[`supports`](SearchBackendProvider::supports)で引き受ける。
///   内容検索が使えるかどうかは基底 FS に尋ねないと分からず、その解決には認証が要る——
///   `supports` で認証状態を見てはならない以上、ここでは決められない。使えないと分かった
///   時点（`create` の中）で、条件を黙って落とさずに [`AppError::SearchUnsupported`] を返す。
pub struct CloudSearchBackend {
    /// 基底 `VirtualPath` を、認証済みのクラウド FS へ解決する入口。
    resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
}

impl CloudSearchBackend {
    pub fn new(
        resolver: Arc<dyn LocationFileSystemResolver>,
        tags: Arc<dyn TagStoreSource>,
    ) -> Self {
        Self { resolver, tags }
    }
}

impl SearchBackendProvider for CloudSearchBackend {
    fn supports(&self, base: &VirtualPath, _query: &SearchQuery) -> bool {
        base.is_cloud()
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !base.is_cloud() {
            return Err(AppError::InvalidPath(
                format!(
                    "cloud search backend supports only cloud folders: {}",
                    base.to_string_lossy()
                )
                .into(),
            ));
        }
        // 複数起点（`in:`）はクラウド基底では引き受けない（#1400）。クラウド基底には
        // ローカル FS のような単一 `Path` の親子関係が無く、`local_search_roots` の前置き
        // 組み立てが使えない。
        if !query.roots.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-in-location",
            )));
        }
        // 未ログイン・未設定ならここで、そのフォルダーへ直接ナビゲートしたときと同じ
        // エラーが返る（認証誘導の見え方を既存経路に合わせる）。
        let base_fs = self.resolver.resolve_location(base)?;
        // 検索の起点は FS 境界の表記（URL 系は URL、フラット id 系は裸 id）。走査でも
        // サーバーサイド検索でも、基底 FS が読める形はこの 1 つ。ここを正規 URL にすると
        // 実在しない id を引くことになり、型は通るのに結果が静かに 0 件になる。
        let base_path = base.to_fs_path();
        // 除外（`exclude:`、#1400）があるときはサーバーサイド検索を使わない——サーバーが
        // 返す行は祖先フォルダーを持たず、除外した祖先の配下かどうかを確かめられない
        // （`ItemFilter::excluded_with_ancestors` は `relative_dir` を要る）。
        let has_exclude = !query.exclude.is_empty();
        let server_capable = !has_exclude
            && base_fs
                .as_searchable()
                .is_some_and(|s| s.supports_search(&base_path, query));

        if server_capable {
            return Ok(Arc::new(
                SearchFileSystem::with_server_search(base_fs, base.clone(), query.clone())
                    .with_tag_store(self.tags.tag_store()),
            ));
        }
        // 除外と内容検索の併用は走査でも引き受けられない——内容検索は本来サーバーサイド
        // 検索の経路でしか成立せず（下の `content` チェック）、除外がその経路を塞いだ以上
        // 理由を取り違えないよう、こちらを先に判定する。
        if has_exclude && !query.content.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-cloud-exclude-content",
            )));
        }
        // 走査へ落ちるなら内容検索は引き受けられない。再帰走査での内容照合は「名前・種類・
        // 更新日時の条件を通った全ファイルを 1 件ずつダウンロードする」ことを意味し、条件
        // 次第でサブツリー全体の転送になる。黙って条件を落とさず、使えないと伝える。
        if !query.content.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-cloud-content",
            )));
        }
        Ok(Arc::new(
            SearchFileSystem::new(base_fs, base.clone(), query.clone())
                .with_tag_store(self.tags.tag_store()),
        ))
    }
}

/// 接続型（SFTP / FTP・FTPS / WebDAV / S3 / Seafile / MEGA / WPD）フォルダーを基底とする検索バックエンド
/// （#1388）。
///
/// **再帰走査だけ**で集める（[`SearchFileSystem::new`]）。接続型 FS はサーバーサイド検索 API を
/// 持たない（`as_searchable` が無い）ので、選択肢が走査一択になる。起点は基底 FS の境界表記
/// （`to_fs_path()`＝FS へ渡す境界パス。名前のパスとは限らない——MEGA はハンドルの連鎖）で、子は列挙が返した `FileItem.path` をそのまま辿る。
///
/// 能力:
/// - **基底**: [`VirtualPath::is_cloud`] ではなく [`VirtualPath::is_connection`] が真のもの。
///   クエリ条件は見ない（接続の可否は `create` の中の解決で分かる）。
/// - **`content:` を引き受ける。** クラウドと違い代替の全文検索が無く、断ると手段が無い。
///   候補は 1 件ずつ読むことになるが、既知サイズが 8MiB 上限を超えるものは開かず、未知サイズでも
///   `open_read_bounded` で打ち切る（走査バックエンド共通の挙動のまま）。**費用はクラウドで
///   断っている理由と同じ形で残る**——名前・種類で絞らずに `content:` だけを指定すると、上限以下の
///   全ファイルを転送する。従量課金の S3 では GET のリクエストと転送量がそのまま課金になる。
///   それでも引き受けるのは、断っても利用者に別の手段が無く、絞り込みで費用を下げられるため。
/// - **配下で接続を失ったら打ち切る。** [`SearchFileSystem::walk`] の列挙と内容照合の読み取りが、
///   `is_connection_lost` のエラーをエラーとして返す（読めないフォルダー・ファイルを飛ばすのは
///   権限不足などフォルダー／ファイル固有の失敗だけ）。
/// - **`in:`（複数起点）は断る。** ローカルの親子関係を前提にした `local_search_roots` が使えない
///   （クラウド基底と同じ理由）。
/// - **追従（#2250）は自然に外れる。** 接続型 FS は監視を持たないので、`as_live_search` 側で
///   購読できず、ライブ更新は起きない。
pub struct ConnectionSearchBackend {
    /// 基底 `VirtualPath` を、接続型 FS へ解決する入口。
    resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
}

impl ConnectionSearchBackend {
    pub fn new(
        resolver: Arc<dyn LocationFileSystemResolver>,
        tags: Arc<dyn TagStoreSource>,
    ) -> Self {
        Self { resolver, tags }
    }
}

impl SearchBackendProvider for ConnectionSearchBackend {
    fn supports(&self, base: &VirtualPath, _query: &SearchQuery) -> bool {
        base.is_connection()
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !base.is_connection() {
            return Err(AppError::InvalidPath(
                format!(
                    "connection search backend supports only connection folders: {}",
                    base.to_string_lossy()
                )
                .into(),
            ));
        }
        if !query.roots.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-in-location",
            )));
        }
        let base_fs = self.resolver.resolve_location(base)?;
        Ok(Arc::new(
            SearchFileSystem::new(base_fs, base.clone(), query.clone())
                .with_tag_store(self.tags.tag_store()),
        ))
    }
}

/// ごみ箱（シェル名前空間）を基底とする検索バックエンド（#1586）。
///
/// ごみ箱は `VirtualPath::Shell` なので、[`RecursiveWalkSearchBackend`]（絶対ローカル基底）
/// にも [`CloudSearchBackend`]（クラウド基底）にも当たらず、**検索そのものが
/// [`AppError::SearchUnsupported`] で終わっていた**——「検索結果に復元の導線が出ない」の前に
/// 「検索結果が出ない」だったのが #1586 の実態。
///
/// 集め方は基底 FS（`ShellFileSystem`）の
/// [`SearchableFileSystem`](crate::domain::file_system::SearchableFileSystem) に任せる
/// （＝ごみ箱を 1 段だけ列挙する）。再帰走査（[`SearchStrategy::Walk`]）に落とさないのは、
/// 復元できる単位がごみ箱直下の項目だけだから——理由の詳細は
/// `ShellFileSystem` の `SearchableFileSystem` 実装のコメントを参照。
///
/// **能力の宣言は基底 FS だけが持つ。** どの条件を引き受けられるかをここに書き写すと、
/// FS 側の宣言と二重管理になってドリフトする（`SearchableFileSystem` のドキュメント参照）。
/// このバックエンドは `supports_search` の答えにのみ従い、偽なら**再帰走査へは落とさず**
/// 理由を返す——ごみ箱では走査という代替手段が無いため。
pub struct RecycleBinSearchBackend {
    /// 基底 `VirtualPath` を、それを読める FS（`ShellFileSystem`）へ解決する入口。
    resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
}

impl RecycleBinSearchBackend {
    pub fn new(
        resolver: Arc<dyn LocationFileSystemResolver>,
        tags: Arc<dyn TagStoreSource>,
    ) -> Self {
        Self { resolver, tags }
    }
}

/// 基底が**シェル名前空間としてのごみ箱そのもの**か。[`VirtualPath::is_recycle_bin`] とは
/// 2 点で違い、どちらの違いにも理由がある。
///
/// - **`Search` を透過しない。** あちらは「ごみ箱の**文脈**にいるか」を答える述語で、
///   `search://` の基点まで透過する（#1586 の導線判定はそちらを使う）。ここで欲しいのは
///   **パスの形**——[`create`](RecycleBinSearchBackend::create) が `to_fs_path()` を
///   `SHCreateItemFromParsingName` へ渡す解析名として使うため、透過する側を使うと
///   入れ子の `search://search://shell://…`（手打ちでのみ到達）を引き受けてしまい、
///   基底の解決に失敗して「この場所では検索できません」のトーストではなく
///   [`AppError::InvalidPath`] のモーダルが出る。
/// - **配下を受けない。** ごみ箱の中の削除済みフォルダーを基点にすると、列挙されるのはその
///   フォルダーの中身になるが、`undelete` verb を持つのはごみ箱直下のエントリだけなので
///   個別には戻せない＝**再帰を止めて防いだ「押せるのに実らない」を、基点を下げる経路から
///   作ってしまう**（PR#1603 のレビュー指摘）。`::{645FF040-…}\<名前>` という形は現状
///   シェルが解決せず生成もされないので到達しないが（#1604 の実測）、形の側でも閉じておく。
///   判定は基底 FS の `supports_search` と同じ [`is_recycle_bin_root_parsing_name`] に集約する。
fn is_recycle_bin_shell_base(base: &VirtualPath) -> bool {
    matches!(base, VirtualPath::Shell(s) if is_recycle_bin_root_parsing_name(s))
}

impl SearchBackendProvider for RecycleBinSearchBackend {
    /// 基底がごみ箱そのもの（ルート）なら引き受ける。配下は受けない（理由は
    /// `is_recycle_bin_shell_base`）。**クエリ条件はここで見ない**——
    /// 可否は基底 FS の能力宣言が決めるので、条件で外すと同じ判断が 2 箇所に載る。
    fn supports(&self, base: &VirtualPath, _query: &SearchQuery) -> bool {
        is_recycle_bin_shell_base(base)
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !is_recycle_bin_shell_base(base) {
            return Err(AppError::InvalidPath(
                format!(
                    "recycle bin search backend supports only the recycle bin: {}",
                    base.to_string_lossy()
                )
                .into(),
            ));
        }
        // 複数起点（`in:`）はごみ箱では引き受けない（#1400）——ごみ箱はシェル越しの 1 段
        // 列挙で、`local_search_roots` が前提とするローカル FS の親子関係を持たない。
        if !query.roots.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-in-location",
            )));
        }
        let base_fs = self.resolver.resolve_location(base)?;
        // シェルの解析名（`::{645FF040-…}`）。ごみ箱は URL 化せずこの形のまま
        // `SHCreateItemFromParsingName` へ渡る。
        let base_path = base.to_fs_path();
        let capable = base_fs
            .as_searchable()
            .is_some_and(|s| s.supports_search(&base_path, query));
        if !capable {
            // 引き受けられない条件（content / empty:folders）。黙って落とすと、条件を
            // 満たすと確認できない項目が `SearchMatcher` に落とされ**静かに 0 件**になる。
            // （`after:` は #1571 で列挙が更新日時を載せるようになり、引き受ける側へ移った）
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-recycle-condition",
            )));
        }
        Ok(Arc::new(
            SearchFileSystem::with_server_search(base_fs, base.clone(), query.clone())
                .with_tag_store(self.tags.tag_store()),
        ))
    }
}

/// 検索バックエンドの登録済みレジストリを構築する（先頭一致で評価）。
///
/// 新バックエンドの追加はこのベクタへ 1 行足すだけで完結する（Everything はこれで入った,
/// #651）。より特殊なバックエンドを前に、汎用のフォールバック（現状は
/// [`RecursiveWalkSearchBackend`]）を末尾に置く。
/// `tags` はタグ絞り込み（`tag:`, #1319）の照合先を**その都度**引く口。値ではなく引き口を
/// 渡すのは、付与表がアプリの起動途中で差し込まれる（`set_tag_manager`）ため——ここで値を
/// 固めると、レジストリを組んだ時点の `None` が焼き付く。
/// `everything` は外部索引（Everything, #651）を使うかどうかの共有スイッチ。
pub fn build_search_backends(
    local_fs: Arc<dyn FileSystem>,
    base_resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
    everything: SearchIndexToggle,
) -> Vec<Arc<dyn SearchBackendProvider>> {
    vec![
        Arc::new(RecycleBinSearchBackend::new(
            base_resolver.clone(),
            tags.clone(),
        )),
        Arc::new(EverythingSearchBackend::new(
            Arc::new(EverythingIndex),
            local_fs.clone(),
            tags.clone(),
            everything,
        )),
        Arc::new(CloudSearchBackend::new(base_resolver.clone(), tags.clone())),
        Arc::new(ConnectionSearchBackend::new(base_resolver, tags.clone())),
        Arc::new(RecursiveWalkSearchBackend::new(local_fs, tags)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// タグ機能を配線しない検索（既存テストの前提）。`tag:` を含まないクエリでは
    /// 挙動に影響しない。
    struct NoTags;
    impl TagStoreSource for NoTags {
        fn tag_store(&self) -> Option<Arc<dyn TagStore>> {
            None
        }
    }
    fn no_tags() -> Arc<dyn TagStoreSource> {
        Arc::new(NoTags)
    }
    use crate::domain::file_system::{SearchableFileSystem, collect_directory, is_same_filesystem};
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::mocks::file_system_mock::{CallLog, MockFileSystem};
    use std::fs;

    /// 取得コピーのゾーンは基底 FS の答えに従う（#2896）。
    #[test]
    fn fetched_copy_zone_delegates_to_the_base_fs() {
        use crate::domain::zone_identifier::ZoneId;

        let search = |base: MockFileSystem| {
            SearchFileSystem::new(
                Arc::new(base),
                VirtualPath::Physical(PathBuf::from("/base")),
                SearchQuery::new("a"),
            )
        };
        let none = search(MockFileSystem::new(vec![]).with_fetched_copy_zone(None));
        assert_eq!(none.fetched_copy_zone(Path::new("/base/a.txt")), None);
        let trusted =
            search(MockFileSystem::new(vec![]).with_fetched_copy_zone(Some(ZoneId::Trusted)));
        assert_eq!(
            trusted.fetched_copy_zone(Path::new("/base/a.txt")),
            Some(ZoneId::Trusted)
        );
    }

    /// 名前の部分一致だけで検索する FS。
    fn make_search_fs(base: &Path, term: &str) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::new(term),
        )
    }

    /// Omnibar のトークン文法（`report type:image`）で条件を組み立てた FS（#650）。
    fn make_filtered_fs(base: &Path, omnibar_text: &str) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::parse_omnibar_text(omnibar_text),
        )
    }

    /// [`make_filtered_fs`] に加え、`in:` トークンを [`local_search_roots`] で解決して
    /// 走査対象へ反映する（#1400）。バックエンドの `create` を経由しない直接構築
    /// （[`SearchFileSystem::new`]）は既定で `roots` が `base` 自身の 1 要素のままなので、
    /// `in:` の効果を見るテストはこちらを使う。
    fn make_multi_root_fs(base: &Path, omnibar_text: &str) -> SearchFileSystem {
        let base_vp = VirtualPath::Physical(base.to_path_buf());
        let query = SearchQuery::parse_omnibar_text(omnibar_text);
        let roots = local_search_roots(&base_vp, &query).expect("ローカル起点は解決できるはず");
        SearchFileSystem::new(Arc::new(LocalFileSystem::new()), base_vp, query).with_roots(roots)
    }

    /// `base` 配下の項目名を昇順で集める。
    fn found_names(search_fs: &SearchFileSystem) -> Vec<String> {
        let mut names: Vec<String> = collect_directory(search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        names
    }

    /// 検索ロケーション自身を表すパス（list_directory 等に渡す形）
    fn search_url() -> PathBuf {
        PathBuf::from("search://file:///C:/ignored?q=x")
    }

    /// Google Drive のマイドライブを基点に見立てた `VirtualPath`。`to_fs_path()` は裸の id
    /// （`root`）で、[`VirtualPath::is_cloud`] が真＝「場所」列の区切りは `/` になる。
    fn gdrive_root() -> VirtualPath {
        VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        }
    }

    // ===== タグ絞り込み（`tag:`, #1319）=====

    /// `base` 配下に `names` を作り、`tagged` の各 `(ファイル名, タグ名列)` にタグを付けた
    /// 付与表を返す。
    fn tagged_store(base: &Path, tagged: &[(&str, &[&str])]) -> Arc<dyn TagStore> {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};

        let store = TagManager::new();
        let mut ids = std::collections::HashMap::new();
        for (_, tags) in tagged {
            for name in *tags {
                ids.entry(name.to_string())
                    .or_insert_with(|| store.create(name, TagColor::Red).id);
            }
        }
        for (file, tags) in tagged {
            let key = VirtualPath::Physical(base.join(file)).to_canonical_url();
            for name in *tags {
                store.assign(&key, &ids[*name]);
            }
        }
        Arc::new(store)
    }

    fn make_tag_filtered_fs(
        base: &Path,
        omnibar_text: &str,
        store: Option<Arc<dyn TagStore>>,
    ) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::parse_omnibar_text(omnibar_text),
        )
        .with_tag_store(store)
    }

    /// カンマ区切りは OR、トークンの繰り返しは AND。
    #[test]
    fn a_tag_condition_filters_by_and_of_ors() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            fs::write(base.join(name), b"x").unwrap();
        }
        let store = tagged_store(
            base,
            &[
                ("a.txt", &["作業中", "重要"]),
                ("b.txt", &["あとで読む", "重要"]),
                ("c.txt", &["作業中"]),
                ("d.txt", &["重要"]),
            ],
        );

        // 「作業中 か あとで読む」かつ「重要」→ a.txt と b.txt。
        let fs_and =
            make_tag_filtered_fs(base, "tag:作業中,あとで読む tag:重要", Some(store.clone()));
        assert_eq!(found_names(&fs_and), vec!["a.txt", "b.txt"]);

        // 単独の群は OR だけ。
        let fs_or = make_tag_filtered_fs(base, "tag:作業中,あとで読む", Some(store.clone()));
        assert_eq!(found_names(&fs_or), vec!["a.txt", "b.txt", "c.txt"]);

        // 他の条件（名前）とも AND で重なる。
        let fs_mixed = make_tag_filtered_fs(base, "a tag:重要", Some(store));
        assert_eq!(found_names(&fs_mixed), vec!["a.txt"]);
    }

    /// 自動付与ルール（#1455）で付いたタグも `tag:` で絞り込める。
    ///
    /// 一覧のバッジと**同じ口**（`tags_for_item`）を通すことがここの要件で、通さないと
    /// 「バッジは出ているのに `tag:` で絞ると消える」という食い違いになる。
    #[test]
    fn a_tag_condition_matches_a_rule_granted_tag() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        for name in ["a.bak", "b.txt", "c.bak"] {
            fs::write(base.join(name), b"x").unwrap();
        }
        let store = TagManager::new();
        let red = store.create("要整理", TagColor::Red).id;
        // `c.bak` だけは手でも付けておく。手動とルールが同じ口へ合流することを見る。
        let manual = VirtualPath::Physical(base.join("c.bak")).to_canonical_url();
        crate::domain::tag::TagStore::assign(&store, &manual, &red);
        store.set_rules(vec![TagRule::new(red, "*.bak", "", true)]);

        let fs = make_tag_filtered_fs(base, "tag:要整理", Some(Arc::new(store)));
        assert_eq!(found_names(&fs), vec!["a.bak", "c.bak"]);
    }

    /// 無効なルールは `tag:` にも効かない。表示と検索で有効/無効の解釈が割れると、
    /// 一覧に出ていないものが検索でだけ引ける。
    #[test]
    fn a_disabled_rule_does_not_match_a_tag_condition() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("a.bak"), b"x").unwrap();
        let store = TagManager::new();
        let red = store.create("要整理", TagColor::Red).id;
        store.set_rules(vec![TagRule::new(red, "*.bak", "", false)]);

        let fs = make_tag_filtered_fs(base, "tag:要整理", Some(Arc::new(store)));
        assert!(found_names(&fs).is_empty());
    }

    /// **フラット ID のクラウドで、検索基点より深い「場所」の限定が効く**（#1947）。
    ///
    /// ルールの限定が `Google Drive/報告` で、検索の基点はその**上**（マイドライブ）。
    /// 走査が降りた道を運ばない実装では、証人が基点（`gdrive://root:Google%20Drive`）に
    /// なって限定の配下に入らず、`報告` の中にある項目まで 1 件残らず落ちる。
    ///
    /// 経路は **producer（`walk` の所在）→ `TagCondition`** で固定する。手組みの所在を
    /// `TagRuleSet` へ直接渡す形では、列挙が所在を載せ忘れていても通ってしまう
    /// （PR #1945 で実際に取りこぼした）。
    #[test]
    fn a_location_scoped_rule_matches_below_a_shallower_search_base() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let mock = Arc::new(MockFileSystem::new(vec![]));
        // 基点（マイドライブ）の FS 境界表記は裸の id。子は列挙が返す `gdrive://{id}`。
        mock.set_directory_listing(
            PathBuf::from("root"),
            vec![
                cloud_item("報告", "gdrive://fld123", true),
                cloud_item("圏外.txt", "gdrive://f0", false),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://fld123"),
            vec![cloud_item("資料.txt", "gdrive://f1", false)],
        );

        let store = TagManager::new();
        let id = store.create("重要", TagColor::Red).id;
        // 限定は基点より 1 段深い。利用者が「場所」欄へ貼るのと同じ正規 URL の形。
        let under = gdrive_root()
            .google_drive_child("fld123", "報告")
            .expect("Google Drive の子")
            .to_canonical_url();
        store.set_rules(vec![TagRule::new(id, "", &under, true)]);

        let fs = SearchFileSystem::new(
            mock,
            gdrive_root(),
            SearchQuery::parse_omnibar_text("tag:重要"),
        )
        .with_tag_store(Some(Arc::new(store)));

        // 限定は「自身を含む配下」なので `報告` フォルダー自身も一致する。基点直下でも
        // 限定の外にある `圏外.txt` は入らない。
        assert_eq!(found_names(&fs), vec!["報告", "資料.txt"]);
    }

    /// 所在を運べても**限定の外へは広げない**（#1947）。
    ///
    /// 前のテストと対で、基点で代表していた頃の「基点が限定の配下なら全件一致」という
    /// 粗い判定へ戻っていないことを見る。限定と兄弟のフォルダーは一致してはならない。
    #[test]
    fn a_location_scoped_rule_still_excludes_a_sibling_folder() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("root"),
            vec![
                cloud_item("報告", "gdrive://fld123", true),
                cloud_item("下書き", "gdrive://fld999", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://fld123"),
            vec![cloud_item("資料.txt", "gdrive://f1", false)],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://fld999"),
            vec![cloud_item("下書き.txt", "gdrive://f2", false)],
        );

        let store = TagManager::new();
        let id = store.create("重要", TagColor::Red).id;
        let under = gdrive_root()
            .google_drive_child("fld123", "報告")
            .expect("Google Drive の子")
            .to_canonical_url();
        store.set_rules(vec![TagRule::new(id, "", &under, true)]);

        let fs = SearchFileSystem::new(
            mock,
            gdrive_root(),
            SearchQuery::parse_omnibar_text("tag:重要"),
        )
        .with_tag_store(Some(Arc::new(store)));

        // 兄弟（`下書き` とその中身）は 1 件も入らない。
        assert_eq!(found_names(&fs), vec!["報告", "資料.txt"]);
    }

    /// 基点**直下**の項目にも限定が効く（所在が `None` の段, #1947）。
    ///
    /// `relative_dir` が `None` なのは「所在＝起点そのもの」の契約なので、そこでは基点から
    /// 項目の正規 URL を組む。基点で代表していた頃はここも基点の URL に落ちていて、
    /// 限定が基点と同じときにだけ偶然一致していた。
    #[test]
    fn a_location_scoped_rule_matches_an_item_directly_under_the_base() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("root"),
            vec![cloud_item("直下.txt", "gdrive://f0", false)],
        );

        let store = TagManager::new();
        let id = store.create("重要", TagColor::Red).id;
        // 限定は基点そのもの。
        let under = gdrive_root().to_canonical_url();
        store.set_rules(vec![TagRule::new(id, "", &under, true)]);

        let fs = SearchFileSystem::new(
            mock,
            gdrive_root(),
            SearchQuery::parse_omnibar_text("tag:重要"),
        )
        .with_tag_store(Some(Arc::new(store)));

        assert_eq!(found_names(&fs), vec!["直下.txt"]);
    }

    /// 所在ロケーションを導けない基底では、**基点で代表する側へ倒れる**（#1947）。
    ///
    /// **これは到達性ではなく契約のテスト。** いま `walk` に来る基底はすべて導出を持つ
    /// （`RecursiveWalkSearchBackend` は絶対 `Physical` 限定、`CloudSearchBackend` は
    /// `is_cloud` 限定。ごみ箱は `RecycleBinSearchBackend` がサーバーサイド検索だけで
    /// 引き受け、走査へ落とさない）ので、この構成は実行時には組まれない——ここでは
    /// `SearchFileSystem::new` を直に呼んで作っている。
    ///
    /// それでも縛るのは、**導出を持たない基底が将来 `walk` へ来たときに嘘の所在を作らない**
    /// ことが `scope_witness` の 3 分岐の前提だから。`walk` が `Some(&self.base)` へ倒すと
    /// 「基点直下」と言うことになり、深い項目が限定の内側だと誤って言う（過剰付与）。
    #[test]
    fn a_base_without_a_derivable_location_carries_no_canonical_location() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        let base = VirtualPath::from_string(r"shell:::{645FF040-5081-101B-9F08-00AA002F954E}");
        assert!(base.is_shell(), "ごみ箱はシェル名前空間");
        mock.set_directory_listing(
            base.to_fs_path(),
            vec![cloud_item("sub", r"C:\$Recycle.Bin\sub", true)],
        );
        mock.set_directory_listing(
            PathBuf::from(r"C:\$Recycle.Bin\sub"),
            vec![cloud_item("報告.txt", r"C:\$Recycle.Bin\sub\$R1", false)],
        );

        let fs = SearchFileSystem::new(mock, base, SearchQuery::new("報告"));
        let hits = collect_directory(&fs, &search_url()).unwrap();
        assert_eq!(hits.len(), 1);
        let location = hits[0].relative_dir.as_ref().expect("所在は載る");
        assert_eq!(location.display(), "sub", "「場所」列は今までどおり出る");
        assert!(
            location.location().is_none(),
            "導けない場所ではロケーションを作らない"
        );
    }

    /// **`tag:` の照合キーが、通常閲覧で付けたキーと一致する**（#1774）。
    ///
    /// 行が持つ `path` は基底 FS の境界パス（`/home/alice/a.txt`）で、それを `from_string`
    /// するだけだと `file:///%2Fhome%2Falice%2Fa.txt` に化ける。付与表が持つのは閲覧中に
    /// 付けたキー（`sftp://…`）なので、化けると**一致するものが 1 件も無くなる**。
    ///
    /// 一覧のバッジと同じ関数（`item_identity_key`）を通すことが要件なので、期待値も
    /// バッジ側と同じ導出——閲覧中のカレントからの `item_identity_key`——で組む。
    #[test]
    fn a_tag_condition_on_a_connection_fs_base_uses_the_browsing_key() {
        use crate::application::navigator::item_identity_key;
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;

        let base = VirtualPath::from_string("sftp://host/home/alice");
        let hit = FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("/home/alice/a.txt"),
            FileType::File,
            0,
            None,
            0,
        );
        let miss = FileItem::new(
            "another.txt".to_string(),
            PathBuf::from("/home/alice/another.txt"),
            FileType::File,
            0,
            None,
            0,
        );

        let store = TagManager::new();
        let id = store.create("重要", TagColor::Red).id;
        // 閲覧中に付けたのと同じキー。`sftp://` のロケーションとして入る。
        let key = item_identity_key(&base, &hit).expect("閲覧中の項目");
        assert!(key.starts_with("sftp://"), "{key}");
        store.assign(&key, &id);

        let mut listings = std::collections::HashMap::new();
        listings.insert(PathBuf::from("/home/alice"), vec![hit, miss]);
        let fs = SearchFileSystem::new(
            Arc::new(WalkMock { listings }),
            base,
            SearchQuery::parse_omnibar_text("txt tag:重要"),
        )
        .with_tag_store(Some(Arc::new(store)));

        let names: Vec<String> = collect_directory(&fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(names, vec!["a.txt"], "境界パスのまま引くと 0 件になる");
    }

    /// タグ機能が配線されていないと `tag:` は**確かめられない**。条件を黙って落として
    /// 全件を並べるより、0 件で「効いていない」と分かるほうがましである（更新日時が
    /// 取れない項目を除外するのと同じ倒し方）。
    #[test]
    fn a_tag_condition_without_a_store_matches_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("a.txt"), b"x").unwrap();

        let without = make_tag_filtered_fs(base, "tag:作業中", None);
        assert!(found_names(&without).is_empty());
        // タグ条件が無ければ付与表の有無に関わらず従来どおり。
        let plain = make_tag_filtered_fs(base, "a", None);
        assert_eq!(found_names(&plain), vec!["a.txt"]);
    }

    #[test]
    fn test_search_finds_matching_names_recursively() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::write(base.join("other.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("Annual_Report.docx"), b"x").unwrap();
        fs::create_dir(base.join("reports")).unwrap();

        let search_fs = make_search_fs(base, "report");
        let items = collect_directory(&search_fs, &search_url()).unwrap();

        let mut names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["Annual_Report.docx", "report.txt", "reports"]);
        // 結果は実体の絶対パスを持つ
        for item in &items {
            assert!(item.path.is_absolute());
            assert!(item.path.exists());
        }
    }

    #[test]
    fn test_search_case_insensitive() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("README.md"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "readme");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "README.md");
    }

    #[test]
    fn test_search_empty_query_returns_nothing_without_walk() {
        // 条件なしは base が存在しなくても走査せず即 0 件を返す
        let search_fs = make_search_fs(Path::new(r"C:\__nextfiler_no_such_dir__"), "");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        assert!(items.is_empty());
    }

    /// サブフォルダー平坦化（flatten, #1424）。他の条件が無くても全件（フォルダー含む）が
    /// 出て、各項目の `relative_dir` は元の階層を保つ。flatten が偽なら条件なしと同じく
    /// 0 件のまま（[`test_search_empty_query_returns_nothing_without_walk`] と同じ規約）。
    #[test]
    fn flatten_lists_every_descendant_file_and_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("a.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("b.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub").join("deep")).unwrap();
        fs::write(base.join("sub").join("deep").join("c.txt"), b"x").unwrap();

        let flatten_fs = SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        );
        let items = collect_directory(&flatten_fs, &search_url()).unwrap();
        let mut names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["a.txt", "b.txt", "c.txt", "deep", "sub"]);

        let b = items.iter().find(|i| i.name == "b.txt").unwrap();
        assert_eq!(
            b.relative_dir.as_ref().map(|r| r.display().to_string()),
            Some("sub".to_string())
        );
        let c = items.iter().find(|i| i.name == "c.txt").unwrap();
        assert_eq!(
            c.relative_dir.as_ref().map(|r| r.display().to_string()),
            Some(PathBuf::from("sub").join("deep").display().to_string())
        );

        // flatten 偽（条件なし）は従来どおり 0 件。
        let empty_fs = SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::default(),
        );
        assert!(
            collect_directory(&empty_fs, &search_url())
                .unwrap()
                .is_empty()
        );
    }

    /// flatten だけの条件の表示名は Omnibar 表記（空文字列）ではなく対象フォルダー名を
    /// `flatten-result-name` に載せて返す（`op-unknown` を見るテストと同じ流儀、#1424）。
    #[test]
    fn flatten_only_display_name_uses_base_folder_name() {
        crate::tests::i18n::init_i18n();
        let flatten_fs = SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        );
        let expected = || crate::fl!("flatten-result-name", name = "foo");
        let (before, name, after) = (
            expected(),
            flatten_fs.get_display_name(&search_url()).unwrap(),
            expected(),
        );
        assert!(
            name == before || name == after,
            "対象フォルダー名が flatten-result-name へ乗っていない: {name:?}（前 {before:?} / 後 {after:?}）"
        );
    }

    // ===== 詳細フィルター（#650） =====

    #[test]
    fn test_search_filters_by_type_group() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.png"), b"x").unwrap();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("report.JPG"), b"x").unwrap();

        // 種類は再帰走査の全階層に効き、拡張子の大小も区別しない。
        assert_eq!(
            found_names(&make_filtered_fs(base, "report type:image")),
            vec!["report.JPG", "report.png"]
        );
    }

    #[test]
    fn test_search_filters_by_raw_extension() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("a.png"), b"x").unwrap();
        fs::write(base.join("a.jpg"), b"x").unwrap();

        // グループ名でない値は生の拡張子指定として扱う（image グループより狭い）。
        assert_eq!(
            found_names(&make_filtered_fs(base, "type:png")),
            vec!["a.png"]
        );
    }

    #[test]
    fn test_search_filters_by_type_without_a_term() {
        // 検索語なし・種類だけの条件でも走査する（空の term で打ち切らない）。
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("holiday.png"), b"x").unwrap();
        fs::write(base.join("notes.txt"), b"x").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(base, "type:image")),
            vec!["holiday.png"]
        );
    }

    #[test]
    fn test_search_type_folder_finds_directories_only() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("work")).unwrap();
        fs::write(base.join("work.txt"), b"x").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(base, "work type:folder")),
            vec!["work"]
        );
    }

    #[test]
    fn test_search_filters_by_modified_since() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("fresh.txt"), b"x").unwrap();
        fs::write(base.join("stale.txt"), b"x").unwrap();
        // 作成直後のファイルの更新日時は「今」なので、遠い過去/未来を境に振り分けられる。
        set_modified(&base.join("stale.txt"), "2020-01-01");

        assert_eq!(
            found_names(&make_filtered_fs(base, "after:2026-01-01")),
            vec!["fresh.txt"]
        );
        // 境界より後の日付を指定すれば、今日更新のファイルも外れる。
        assert!(found_names(&make_filtered_fs(base, "after:2999-01-01")).is_empty());
    }

    #[test]
    fn test_search_combines_term_type_and_modified_since() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // 3 条件すべてを満たすのは report.png だけ。
        fs::write(base.join("report.png"), b"x").unwrap();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::write(base.join("holiday.png"), b"x").unwrap();
        fs::write(base.join("report_old.png"), b"x").unwrap();
        set_modified(&base.join("report_old.png"), "2020-01-01");

        assert_eq!(
            found_names(&make_filtered_fs(
                base,
                "report type:image after:2026-01-01"
            )),
            vec!["report.png"]
        );
    }

    #[test]
    fn walk_applies_size_and_attr() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("small.txt"), vec![0u8; 100]).unwrap();
        let big_hidden = base.join("big_hidden.txt");
        fs::write(&big_hidden, vec![0u8; 5000]).unwrap();
        set_hidden(&big_hidden);

        assert_eq!(
            found_names(&make_filtered_fs(base, "size:>1KB")),
            vec!["big_hidden.txt"]
        );
        assert_eq!(
            found_names(&make_filtered_fs(base, "attr:hidden")),
            vec!["big_hidden.txt"]
        );
        // 隠しファイルは読み取り専用ではないので、AND で 0 件になる。
        assert!(found_names(&make_filtered_fs(base, "size:>1KB attr:readonly")).is_empty());
    }

    /// メタデータ条件の結果を、ハンドラーの有無で分岐して表明する。ハンドラーが無い環境では
    /// 値が読めず 0 件になることを表明する（どちらの環境でも素通りしない）。
    fn assert_metadata_hits(base: &Path, text: &str, expected: &[&str]) {
        let got = found_names(&make_filtered_fs(base, text));
        if crate::infrastructure::item_metadata::fixtures::handler_registered(".jpg") {
            assert_eq!(got, expected, "{text}");
        } else {
            assert!(
                got.is_empty(),
                "ハンドラー無しでは 0 件のはず: {text} -> {got:?}"
            );
        }
    }

    #[test]
    fn walk_filters_by_image_width() {
        use crate::infrastructure::item_metadata::fixtures::jpeg_bytes_with;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(
            base.join("big.jpg"),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();
        fs::write(
            base.join("small.jpg"),
            jpeg_bytes_with(800, 600, "2024:05:06 07:08:09"),
        )
        .unwrap();
        fs::write(base.join("note.txt"), b"text").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(
            base.join("sub").join("deep.jpg"),
            jpeg_bytes_with(2000, 1000, "2024:05:06 07:08:09"),
        )
        .unwrap();

        assert_metadata_hits(base, "width:>1900", &["big.jpg", "deep.jpg"]);
        assert_metadata_hits(base, "height:600", &["small.jpg"]);
        assert_metadata_hits(base, "*.jpg width:<1000", &["small.jpg"]);
    }

    #[test]
    fn taken_filters_by_exif_year() {
        use crate::infrastructure::item_metadata::fixtures::jpeg_bytes_with;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(
            base.join("new.jpg"),
            jpeg_bytes_with(16, 8, "2024:05:06 12:00:00"),
        )
        .unwrap();
        fs::write(
            base.join("old.jpg"),
            jpeg_bytes_with(16, 8, "2023:01:02 12:00:00"),
        )
        .unwrap();

        assert_metadata_hits(base, "taken:2024", &["new.jpg"]);
    }

    /// メタデータ条件のタグルール（#2578）で付いたタグも `tag:` で絞り込める。値は一覧のように
    /// 走査済みキーを持たないので、その場でファイルから読む（一覧のバッジと同じ値）。
    ///
    /// 落ちる条件: `tags_for_item` へ値の提供口を渡さない（`None` 固定でルールが一致せず 0 件）。
    /// ハンドラーの無い環境では値が読めず 0 件になる（`assert_metadata_hits` と同じ分岐）。
    #[test]
    fn a_tag_condition_matches_a_metadata_rule_granted_tag() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;
        use crate::infrastructure::item_metadata::fixtures::jpeg_bytes_with;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(
            base.join("big.jpg"),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();
        fs::write(
            base.join("small.jpg"),
            jpeg_bytes_with(800, 600, "2024:05:06 07:08:09"),
        )
        .unwrap();
        fs::write(base.join("note.txt"), b"text").unwrap();
        let store = TagManager::new();
        let red = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![TagRule::new(red, "*.jpg width:>1900", "", true)]);

        let fs = make_tag_filtered_fs(base, "tag:大きい", Some(Arc::new(store)));
        let got = found_names(&fs);
        if crate::infrastructure::item_metadata::fixtures::handler_registered(".jpg") {
            assert_eq!(got, vec!["big.jpg"]);
        } else {
            assert!(got.is_empty(), "ハンドラー無しでは 0 件のはず: {got:?}");
        }
    }

    /// 追従の再照合は COM 未初期化の素のスレッドで走る。`metadata_matches` が自前で
    /// `ComScope` を張らないと、プロパティストアが開けず一致すべき行が `Remove` になる。
    #[test]
    fn rematch_reads_metadata_on_a_thread_without_com() {
        use crate::infrastructure::item_metadata::fixtures::{handler_registered, jpeg_bytes_with};
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        fs::write(
            base.join("big.jpg"),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();

        let handle = std::thread::spawn(move || {
            let search_fs = make_filtered_fs(&base, "width:>1900");
            let live = search_fs.as_live_search().expect("追従対象");
            live.rematch(&base, &[FsEvent::Added("big.jpg".to_string())], None, None)
                .unwrap()
        });
        let changes = handle.join().unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        if handler_registered(".jpg") {
            assert!(
                matches!(changes[0], LiveSearchChange::Upsert(_)),
                "{changes:?}"
            );
        } else {
            assert!(
                matches!(changes[0], LiveSearchChange::Remove { .. }),
                "{changes:?}"
            );
        }
    }

    /// 絶対パスでない項目（クラウドのフラット ID・URL 形）は I/O をせず不一致。
    #[test]
    fn non_absolute_paths_skip_metadata_io() {
        let query = SearchQuery::parse_omnibar_text("width:>1");
        let matcher = query.matcher();
        let filter = ItemFilter::new(
            &matcher,
            None,
            &VirtualPath::Physical(std::env::temp_dir()),
            None,
            None,
        );
        let item = FileItem::new(
            "a.jpg".to_string(),
            PathBuf::from("gdrive://x/a.jpg"),
            FileType::File,
            10,
            None,
            0,
        );
        assert!(!filter.matches(&item));
    }

    /// 末尾ピリオドの異常名は、Win32 の正規化で別物（`a.jpg`）を読むので I/O をせず不一致。
    #[test]
    fn metadata_skips_shell_unaddressable_names() {
        use crate::infrastructure::item_metadata::fixtures::jpeg_bytes_with;
        // 実在する `a.jpg` を置き、末尾ピリオドの綴りでそれを指す（正規化で `a.jpg` が読める）。
        // COM を張る: 張らないとガードを外しても「読めずに不一致」で素通りする。
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("a.jpg"),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();
        // 末尾ピリオドの実体も置く（verbatim 形でしか作れない）。属性の照会はこの実体を指す。
        fs::write(
            crate::infrastructure::win32_path::exact_path(&temp.path().join("a.jpg.")),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();
        let query = SearchQuery::parse_omnibar_text("width:>1");
        let matcher = query.matcher();
        let filter = ItemFilter::new(
            &matcher,
            None,
            &VirtualPath::Physical(temp.path().to_path_buf()),
            None,
            None,
        );
        let item = FileItem::new(
            "a.jpg.".to_string(),
            temp.path().join("a.jpg."),
            FileType::File,
            10,
            None,
            0,
        );
        let matched = filter.matches(&item);
        // 末尾ピリオドの実体は verbatim 形でしか消せない（`tempdir` の後始末に任せない）。
        let _ = fs::remove_file(crate::infrastructure::win32_path::exact_path(
            &temp.path().join("a.jpg."),
        ));
        assert!(!matched);
    }

    /// 取り消しが立った後は、読めば一致するはずの実ファイルでも読まずに不一致を返す。
    #[test]
    fn metadata_reading_stops_after_cancel() {
        use crate::infrastructure::item_metadata::fixtures::{handler_registered, jpeg_bytes_with};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("big.jpg");
        fs::write(&path, jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09")).unwrap();
        let item = FileItem::new("big.jpg".to_string(), path, FileType::File, 10, None, 0);
        let query = SearchQuery::parse_omnibar_text("width:>1");
        let matcher = query.matcher();
        let listing = VirtualPath::Physical(temp.path().to_path_buf());
        let cancel = AtomicBool::new(false);

        // 対照: 取り消しが立っていなければ、ハンドラーがある環境では一致する。
        let live = ItemFilter::new(&matcher, None, &listing, None, None).with_cancel(Some(&cancel));
        if handler_registered(".jpg") {
            assert!(live.matches(&item), "前提: 取り消し前は読めて一致する");
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(!live.matches(&item), "取り消し後は読まない");
    }

    /// ファイルの更新日時を指定日（ローカル 12:00）に設定する。
    fn set_modified(path: &Path, date: &str) {
        let naive = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let local = chrono::TimeZone::from_local_datetime(&chrono::Local, &naive)
            .earliest()
            .unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::from(local))
            .unwrap();
    }

    #[test]
    fn test_search_nonexistent_base_returns_error() {
        // 検索起点が存在しない/読めない場合は「0件」でなくエラーになる
        // （基底 FS のエラー種別は環境依存のため is_err のみ検証する）
        let search_fs = make_search_fs(Path::new(r"C:\__nextfiler_no_such_dir__"), "a");
        let result = collect_directory(&search_fs, &search_url());
        assert!(result.is_err());
    }

    #[test]
    fn test_search_cancel_aborts() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "a");
        let cancel = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = search_fs.list_directory(&search_url(), &mut sink, Some(&cancel));
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    #[test]
    fn test_search_does_not_recurse_into_reparse_points() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("real")).unwrap();
        fs::write(base.join("real").join("target.txt"), b"x").unwrap();
        // base\real への directory junction（reparse point）。再帰すると同じ実体を
        // 二重に列挙してしまう。junction は mklink /J で作成する（管理者権限不要）。
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(base.join("junction"))
            .arg(base.join("real"))
            .status()
            .unwrap();
        if !status.success() {
            // junction を作成できない環境ではテストをスキップする
            return;
        }

        let search_fs = make_search_fs(base, "target");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        // junction 配下は走査されず、real\target.txt の1件のみ
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, base.join("real").join("target.txt"));
    }

    // ─── 内容検索（content, #800） ─────────────────────────────────────

    #[test]
    fn test_content_search_finds_files_by_body_recursively() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("hit.txt"), b"the quick VirtualPath fox").unwrap();
        fs::write(base.join("miss.txt"), b"nothing here").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("deep.rs"), b"use VirtualPath;").unwrap();

        // 内容一致は全階層に効き、名前は問わない。
        assert_eq!(
            found_names(&make_filtered_fs(base, "content:VirtualPath")),
            vec!["deep.rs", "hit.txt"]
        );
    }

    #[test]
    fn test_content_search_is_case_insensitive() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"Hello WORLD").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(temp.path(), "content:world")),
            vec!["a.txt"]
        );
    }

    #[test]
    fn test_content_search_skips_binary_files() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // 検索語を含むが NUL バイトを持つ＝バイナリ。スキップされる。
        fs::write(base.join("bin.dat"), b"needle\0\x01\x02").unwrap();
        // 同じ語を持つテキストは一致する。
        fs::write(base.join("text.txt"), b"needle here").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(base, "content:needle")),
            vec!["text.txt"]
        );
    }

    #[test]
    fn test_content_search_skips_oversized_files() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // 上限超のファイルは（先頭に検索語があっても）開かずスキップする。
        let mut big = b"needle".to_vec();
        big.resize((MAX_CONTENT_SCAN_BYTES + 1) as usize, b'a');
        fs::write(base.join("big.txt"), &big).unwrap();
        // 上限以下のファイルは通常どおり一致する。
        fs::write(base.join("small.txt"), b"needle").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(base, "content:needle")),
            vec!["small.txt"]
        );
    }

    /// 上限は `base_fs.open_read_bounded()` に渡す（#1091）。
    ///
    /// `open_read()` してから読み側で `take()` する形では、`base_fs` がアーカイブのときに
    /// エントリ全体が展開済みで返ってくるので手遅れになる。読めたバイト数では区別できない
    /// ため、呼び出しそのものを固定する。
    #[test]
    fn content_search_reads_through_bounded_entry_point() {
        let base = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        base.set_read_data(PathBuf::from("/base/a.txt"), b"needle here".to_vec());

        let item = FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("/base/a.txt"),
            FileType::File,
            11,
            None,
            0,
        );
        let fs = SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );

        assert!(
            fs.content_matches(&item, "needle", None)
                .expect("content_matches failed")
        );
        assert!(
            base.get_calls().iter().any(|c| matches!(
                c,
                CallLog::OpenReadBounded(_, limit) if *limit == MAX_CONTENT_SCAN_BYTES + 1
            )),
            "上限 + 1 を base_fs の入口へ渡すべき: {:?}",
            base.get_calls()
        );
        assert!(
            !base
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenRead(_))),
            "上限なしの open_read() を使ってはならない: {:?}",
            base.get_calls()
        );
    }

    /// `walk` から呼ばれる `content_matches` にも `cancel` が入口まで届く（#2108）。
    /// `list_directory()`（`walk` を通る本番経路）から駆動し、`content_matches` 単体呼び出しの
    /// 場合（`content_search_reads_through_bounded_entry_point`）と別に固定する。
    #[test]
    fn content_search_hands_the_cancel_token_to_the_bounded_read() {
        let base = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        base.set_read_data(PathBuf::from("/base/a.txt"), b"needle here".to_vec());
        base.set_directory_listing(
            PathBuf::from("/base"),
            vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("/base/a.txt"),
                FileType::File,
                11,
                None,
                0,
            )],
        );

        let fs = SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );

        let mut sink = VecSink::default();
        let cancel = AtomicBool::new(false);
        fs.list_directory(&search_url(), &mut sink, Some(&cancel))
            .expect("list_directory failed");

        assert_eq!(
            *base.open_read_bounded_cancel_supplied.lock().unwrap(),
            vec![true],
            "walk() は content_matches() へキャンセルトークンを渡すべき"
        );
    }

    /// **読み取り中**に立ったキャンセルも `list_directory` を `OperationCancelled` で終える
    /// （#2108）。`walk` はトークンを読み取りの前にしか見ないので、最後の候補の読み取り中に
    /// 立った分は読み口の `Err(OperationCancelled)` を伝播する以外に拾えない。
    /// `content_matches` が読み取り失敗を一律「不一致」に畳むと、ここは `Ok` で抜けて
    /// キャンセルが完了通知にならない。
    #[test]
    fn a_cancellation_raised_inside_the_bounded_read_ends_the_listing_as_cancelled() {
        /// 読み口の中でトークンを立て、書庫の合流点（`ArchiveFileSystem::open_read_bounded`）と
        /// 同じく `OperationCancelled` で返す基底 FS。一覧は `MockFileSystem` に委譲する。
        struct CancelInsideReadFs(Arc<MockFileSystem>);

        impl FileSystem for CancelInsideReadFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.0.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.0.get_item(path)
            }
            fn open_read_bounded(
                &self,
                _: &Path,
                _: u64,
                cancel: Option<&AtomicBool>,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                cancel
                    .expect("walk は読み口へトークンを渡すはず")
                    .store(true, Ordering::Relaxed);
                Err(AppError::OperationCancelled)
            }
        }

        let inner = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        inner.set_directory_listing(
            PathBuf::from("/base"),
            vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("/base/a.txt"),
                FileType::File,
                11,
                None,
                0,
            )],
        );
        let fs = SearchFileSystem::new(
            Arc::new(CancelInsideReadFs(inner)),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );

        let mut sink = VecSink::default();
        let cancel = AtomicBool::new(false);
        let result = fs.list_directory(&search_url(), &mut sink, Some(&cancel));
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "読み取り中のキャンセルは OperationCancelled で終わるべき: {result:?}"
        );
    }

    /// 名前の同一視の規則は基底 FS のもの（#2134）。既定の `IgnoreCase` に落ちると、
    /// 大小を区別する基底の検索結果から開いた一括リネームが `A.TXT` / `a.txt` を同名扱いする。
    #[test]
    fn name_equivalence_follows_the_base_fs() {
        /// 大小を区別する基底（`sftp://` 等の代役）。一覧は `MockFileSystem` に委譲する。
        struct ExactNameFs(Arc<MockFileSystem>);

        impl FileSystem for ExactNameFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.0.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.0.get_item(path)
            }
            fn name_equivalence(&self) -> NameEquivalence {
                NameEquivalence::Exact
            }
        }

        let fs = SearchFileSystem::new(
            Arc::new(ExactNameFs(Arc::new(MockFileSystem::new(vec![])))),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::new("a"),
        );
        assert_eq!(
            fs.name_equivalence(),
            NameEquivalence::Exact,
            "検索結果の FS は基底の名前規則をそのまま返すべき"
        );
    }

    /// 実パスへの正規化は基底 FS のもの（#2805）。
    /// 落ちる条件: 既定の恒等に落ちて、検索結果を出所にした転送で出所側だけリンクが解決されない。
    #[test]
    fn canonicalize_path_follows_the_base_fs() {
        /// `/link` を `/upload` へ解決する基底（SFTP の realpath の代役）。
        struct LinkResolvingFs(Arc<MockFileSystem>);

        impl FileSystem for LinkResolvingFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.0.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.0.get_item(path)
            }
            fn canonicalize_path(&self, path: &Path) -> PathBuf {
                match path.strip_prefix("/link") {
                    Ok(rest) => Path::new("/upload").join(rest),
                    Err(_) => path.to_path_buf(),
                }
            }
        }

        let fs = SearchFileSystem::new(
            Arc::new(LinkResolvingFs(Arc::new(MockFileSystem::new(vec![])))),
            VirtualPath::Physical(PathBuf::from("/link")),
            SearchQuery::new("a"),
        );
        assert_eq!(
            fs.canonicalize_path(Path::new("/link/a.txt")),
            PathBuf::from("/upload/a.txt"),
            "検索結果の FS は基底の正規化をそのまま返すべき"
        );
    }

    /// キャンセル以外の読み取り失敗（アクセス拒否等）は従来どおり「不一致」で、走査は続く
    /// （#2108 で `OperationCancelled` だけを伝播に変えた際の過剰変換を防ぐ）。
    #[test]
    fn a_plain_read_failure_is_still_a_mismatch_not_an_error() {
        let base = Arc::new(MockFileSystem::new(vec!["/base/a.txt", "/base/b.txt"]));
        // a.txt は read_data 未設定＝open_read が失敗する。b.txt は一致する。
        base.set_read_data(PathBuf::from("/base/b.txt"), b"needle".to_vec());
        base.set_directory_listing(
            PathBuf::from("/base"),
            vec![
                FileItem::new(
                    "a.txt".to_string(),
                    PathBuf::from("/base/a.txt"),
                    FileType::File,
                    6,
                    None,
                    0,
                ),
                FileItem::new(
                    "b.txt".to_string(),
                    PathBuf::from("/base/b.txt"),
                    FileType::File,
                    6,
                    None,
                    0,
                ),
            ],
        );
        let fs = SearchFileSystem::new(
            base,
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );

        let mut sink = VecSink::default();
        fs.list_directory(&search_url(), &mut sink, Some(&AtomicBool::new(false)))
            .expect("読めないファイルが 1 件あっても走査は失敗しない");
        let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["b.txt"]);
    }

    /// `SearchFileSystem` は `open_read_bounded()` を委譲先へ**転送**する（#1091）。
    ///
    /// 既定実装（`open_read()` + `take()`）にしてしまうと、委譲先（アーカイブ）の bounded
    /// 実装が呼ばれず全量展開に戻る。
    #[test]
    fn bounded_read_is_forwarded_to_base_fs() {
        let base = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        base.set_read_data(PathBuf::from("/base/a.txt"), b"hello".to_vec());
        let fs = SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::new(""),
        );

        let token = AtomicBool::new(false);
        fs.open_read_bounded(Path::new("/base/a.txt"), 3, Some(&token))
            .expect("bounded read failed");

        assert!(
            base.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenReadBounded(_, 3))),
            "委譲先の open_read_bounded() を呼ぶべき: {:?}",
            base.get_calls()
        );
        assert_eq!(
            *base.open_read_bounded_cancel_supplied.lock().unwrap(),
            vec![true],
            "委譲先へキャンセルトークンも転送すべき"
        );
    }

    /// `SearchFileSystem` は `open_read_with_password()` を委譲先へ**転送**する（#2187）。
    ///
    /// 既定実装（`open_read()`）のままだと、`base_fs` が書庫のときに鍵を尋ねる経路ごと消える
    /// ——`MockFileSystem` は `open_read_with_password` を上書きしていない（既定のまま）ので、
    /// 記録には自前の基底 FS を使う。
    #[test]
    fn open_read_with_password_is_forwarded_to_base_fs() {
        /// `open_read_with_password` に渡された `source` が `Some` だったかを記録する基底 FS。
        struct RecordingPasswordFs {
            inner: Arc<MockFileSystem>,
            seen_source: std::sync::Mutex<Option<bool>>,
        }

        impl FileSystem for RecordingPasswordFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.inner.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.inner.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.inner.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.inner.get_item(path)
            }
            fn open_read_with_password(
                &self,
                path: &Path,
                source: crate::domain::file_system::PasswordSource<'_>,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                *self.seen_source.lock().unwrap() = Some(source.is_some());
                self.inner.open_read(path)
            }
        }

        struct NoopSource;
        impl crate::domain::file_system::ArchivePasswordSource for NoopSource {
            fn password(&self, _archive_path: &Path, _retry: bool) -> Option<String> {
                None
            }
            fn accept(&self, _archive_path: &Path, _password: &str) {}
        }

        let inner = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        inner.set_read_data(PathBuf::from("/base/a.txt"), b"hello".to_vec());
        let base = Arc::new(RecordingPasswordFs {
            inner,
            seen_source: std::sync::Mutex::new(None),
        });
        let fs = SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::new(""),
        );

        let source = NoopSource;
        fs.open_read_with_password(Path::new("/base/a.txt"), Some(&source))
            .expect("read failed");

        assert_eq!(
            *base.seen_source.lock().unwrap(),
            Some(true),
            "委譲先へ source が Some のまま届いていない"
        );
    }

    #[test]
    fn test_content_search_combines_with_name_and_type() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // name=report かつ type=rs かつ 内容に TODO を含むのは report.rs だけ。
        fs::write(base.join("report.rs"), b"// TODO: fix").unwrap();
        fs::write(base.join("report.txt"), b"// TODO: fix").unwrap(); // 種類が違う
        fs::write(base.join("other.rs"), b"// TODO: fix").unwrap(); // 名前が違う
        fs::write(base.join("report2.rs"), b"done").unwrap(); // 内容が違う

        assert_eq!(
            found_names(&make_filtered_fs(base, "report type:rs content:TODO")),
            vec!["report.rs"]
        );
    }

    #[test]
    fn test_content_search_excludes_directories() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // 名前にも内容語が現れるフォルダーだが、フォルダーは中身照合の対象外。
        fs::create_dir(base.join("needle_dir")).unwrap();
        fs::write(base.join("needle_dir").join("f.txt"), b"needle inside").unwrap();

        // 一致するのはファイル f.txt のみ（フォルダー自身は含まれない）。
        assert_eq!(
            found_names(&make_filtered_fs(base, "content:needle")),
            vec!["f.txt"]
        );
    }

    #[test]
    fn test_content_search_cancel_aborts() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"needle").unwrap();

        let search_fs = make_filtered_fs(temp.path(), "content:needle");
        let cancel = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = search_fs.list_directory(&search_url(), &mut sink, Some(&cancel));
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    // ─── 空フォルダー検索（empty, #941） ───────────────────────────────

    /// `base` からの相対パス（`\` 区切り）で結果を集める。空フォルダー検索は階層の位置が
    /// 本質なので、名前だけでは検証にならない。
    fn found_relative(search_fs: &SearchFileSystem, base: &Path) -> Vec<String> {
        let mut paths: Vec<String> = collect_directory(search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| {
                i.path
                    .strip_prefix(base)
                    .expect("結果は base 配下の実体パス")
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn test_empty_search_lists_only_the_outermost_empty_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // 空フォルダーだけを含む親も「実質空」。親ごと消せるので子は列挙しない。
        fs::create_dir_all(base.join("outer").join("middle").join("inner")).unwrap();
        // 兄弟の非空フォルダー（配下にファイルがある）は列挙されない。
        fs::create_dir(base.join("kept")).unwrap();
        fs::write(base.join("kept").join("a.txt"), b"x").unwrap();

        assert_eq!(
            found_relative(&make_filtered_fs(base, "empty:folders"), base),
            vec!["outer"]
        );
    }

    #[test]
    fn test_empty_search_lists_empty_children_of_a_non_empty_parent() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // 親はファイルを持つので非空。その直下の空フォルダーが最外殻になる。
        fs::create_dir(base.join("parent")).unwrap();
        fs::write(base.join("parent").join("keep.txt"), b"x").unwrap();
        fs::create_dir(base.join("parent").join("empty_a")).unwrap();
        fs::create_dir_all(base.join("parent").join("empty_b").join("nested")).unwrap();

        assert_eq!(
            found_relative(&make_filtered_fs(base, "empty:folders"), base),
            vec![r"parent\empty_a", r"parent\empty_b"]
        );
    }

    #[test]
    fn test_empty_search_never_returns_files() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("lonely.txt"), b"").unwrap();
        fs::create_dir(base.join("void")).unwrap();

        // 0 バイトのファイルも「空フォルダー」ではない。
        assert_eq!(
            found_relative(&make_filtered_fs(base, "empty:folders"), base),
            vec!["void"]
        );
    }

    #[test]
    fn test_empty_search_treats_hidden_files_as_content() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // 隠しファイルは FS 層では除外されない（除外は presentation 層 #835）。
        // これを取りこぼすと、中身のあるフォルダーを削除候補に出してしまう。
        fs::create_dir(base.join("has_hidden")).unwrap();
        let hidden = base.join("has_hidden").join("desktop.ini");
        fs::write(&hidden, b"x").unwrap();
        set_hidden(&hidden);

        assert!(
            found_relative(&make_filtered_fs(base, "empty:folders"), base).is_empty(),
            "隠しファイルを持つフォルダーは空ではない"
        );
    }

    #[test]
    fn test_empty_search_excludes_the_search_base_itself() {
        // base 自身が空でも結果は 0 件（列挙対象は配下であり、起点は消せない）。
        let temp = tempfile::tempdir().unwrap();
        assert!(
            found_relative(&make_filtered_fs(temp.path(), "empty:folders"), temp.path()).is_empty()
        );
    }

    #[test]
    fn test_empty_search_with_content_filter_yields_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("void")).unwrap();
        fs::write(base.join("needle.txt"), b"needle").unwrap();

        // 内容条件はフォルダーには成立しない（AND なので 0 件）。空フォルダーだけを返して
        // content を黙って落とす退行を検出する。
        assert!(
            found_relative(
                &make_filtered_fs(base, "content:needle empty:folders"),
                base
            )
            .is_empty()
        );
    }

    #[test]
    fn test_empty_search_combines_with_name_filter() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("tmp_old")).unwrap();
        fs::create_dir(base.join("keep_me")).unwrap();

        // 名前条件は最外殻の空フォルダーに対して AND で効く。
        assert_eq!(
            found_relative(&make_filtered_fs(base, "tmp empty:folders"), base),
            vec!["tmp_old"]
        );
    }

    #[test]
    fn test_empty_search_treats_reparse_points_as_content() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("real")).unwrap();
        fs::write(base.join("real").join("target.txt"), b"x").unwrap();
        // `holder` は junction しか持たない。中身は辿らないので「空」と言い切れず、
        // 削除候補に出してはいけない（junction を消してしまう）。
        fs::create_dir(base.join("holder")).unwrap();
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(base.join("holder").join("link"))
            .arg(base.join("real"))
            .status()
            .unwrap();
        if !status.success() {
            // junction を作成できない環境ではテストをスキップする
            return;
        }

        // holder も、その中の junction 自身も列挙されない。
        assert!(found_relative(&make_filtered_fs(base, "empty:folders"), base).is_empty());
    }

    /// ファイルへ `FILE_ATTRIBUTE_HIDDEN` を付ける。
    fn set_hidden(path: &Path) {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SetFileAttributesW(windows::core::PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN)
                .unwrap();
        }
    }

    // ─── path 引数ディスパッチ（実体パスは base_fs へ委譲）───────────────

    #[test]
    fn test_get_item_delegates_real_paths_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("report.txt");
        fs::write(&file, b"hello").unwrap();

        let search_fs = make_search_fs(temp.path(), "report");
        // 検索結果項目の実体パス → 実体のファイル情報（Directory ではない）
        let item = search_fs.get_item(&file).unwrap();
        assert_eq!(item.file_type, FileType::File);
        assert_eq!(item.name, "report.txt");
        // 検索ロケーション自身 → 合成 Directory
        let loc = search_fs.get_item(&search_url()).unwrap();
        assert_eq!(loc.file_type, FileType::Directory);
    }

    #[test]
    fn test_exists_delegates_real_paths_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("a.txt");
        fs::write(&file, b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "a");
        assert!(search_fs.exists(&file));
        // 実在しない実体パスは false（base の存在で答えない）
        assert!(!search_fs.exists(&temp.path().join("no_such_file.txt")));
        // 検索ロケーション自身は base の存在で答える
        assert!(search_fs.exists(&search_url()));
    }

    #[test]
    fn test_list_directory_delegates_real_dir_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let sub = temp.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("child.txt"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "sub");
        // 実体ディレクトリの列挙は base_fs へ委譲され、検索は再実行されない
        let items = collect_directory(&search_fs, &sub).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains(&"child.txt"));
    }

    #[test]
    fn test_writable_capabilities_delegate_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let search_fs = make_search_fs(temp.path(), "a");
        // 実体パスへの削除/リネーム等が動くよう base（ローカル）の能力を委譲する
        assert!(search_fs.as_writable().is_some());
        // 圧縮は宛先が検索 URL になるため非対応のまま
        assert!(search_fs.as_compressible().is_none());
    }

    /// 外部オープン能力（`as_web_openable`）も基底 FS へ委譲する（#652）。
    ///
    /// 実行経路は現在地の FS へ `as_shell_actionable()` → `as_web_openable()` の順で尋ねる。
    /// **ローカル基底では 1 つ目で決着するため、この委譲漏れは露見しない。** クラウド基底では
    /// 1 つ目が `None` になり、ここが `None` だと検索結果のファイルを開こうとしただけで
    /// 「開く先が無い」通知になる（実機で踏んだ）。
    #[test]
    fn web_open_capability_delegates_to_base_fs() {
        // クラウド相当: シェル実行は不可、Web URL は出せる。
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let search_fs =
            SearchFileSystem::new(cloud.clone(), gdrive_root(), SearchQuery::new("report"));
        assert!(
            search_fs.as_shell_actionable().is_none(),
            "クラウド基底ではシェル実行の能力は無い（この前提が崩れると本テストは無意味）"
        );
        assert!(
            search_fs.as_web_openable().is_some(),
            "クラウド基底の検索結果を外部で開けるよう Web URL 能力を委譲すべき"
        );

        // 能力を持たない基底では委譲しても None のまま（勝手に生やさない）。
        let plain = Arc::new(MockFileSystem::new(vec![]));
        let plain_search = SearchFileSystem::new(plain, gdrive_root(), SearchQuery::new("report"));
        assert!(plain_search.as_web_openable().is_none());
    }

    /// 変換して書き出す能力（`as_exportable`）も基底 FS へ委譲する（#1874）。
    ///
    /// **委譲漏れはローカル基底では露見しない**（どの項目も変換しないので `None` が正解）。
    /// クラウド基底で初めて効き、漏れていると**同じ Google ドキュメントが、フォルダーから
    /// コピーすれば `.docx` で書き出せて、検索結果からコピーすると #1868 のエラーになる**
    /// ——`as_web_openable` の漏れ（#652）と同じ形の食い違い。
    #[test]
    fn export_capability_delegates_to_base_fs() {
        let cloud = Arc::new(MockFileSystem::new(vec![]).exportable());
        let search_fs =
            SearchFileSystem::new(cloud.clone(), gdrive_root(), SearchQuery::new("report"));
        assert!(
            search_fs.as_exportable().is_some(),
            "クラウド基底の検索結果でも変換して書き出せるよう能力を委譲すべき"
        );

        // 能力を持たない基底では委譲しても None のまま（勝手に生やさない）。
        let plain = Arc::new(MockFileSystem::new(vec![]));
        let plain_search = SearchFileSystem::new(plain, gdrive_root(), SearchQuery::new("report"));
        assert!(plain_search.as_exportable().is_none());
    }

    /// 同一性判定も基底 FS で答える（#1763）。
    ///
    /// ローカル基点の検索では `base_fs` は**ペインが使うローカル FS そのもの**
    /// （`scheme_provider` が同じ `Arc` を配る）。ここが剥がれないと、基底がまったく同じでも
    /// 「別の FS」になり、冗長（no-op）ガード・自己/子孫への move 拒否・D&D の既定 move・
    /// ネイティブ転送の振り分けが検索結果を出所にした途端に軒並み効かなくなる。
    #[test]
    fn identity_resolves_to_the_base_fs() {
        let base: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let search: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from(r"C:\work")),
            SearchQuery::new("report"),
        ));

        assert!(
            is_same_filesystem(search.as_ref(), base.as_ref()),
            "検索 FS は基底 FS と同一 FS"
        );
        assert!(
            is_same_filesystem(base.as_ref(), search.as_ref()),
            "向きを変えても同じ"
        );
    }

    /// 基底は**すり替えない**（#1763）。
    ///
    /// ごみ箱基点の検索（#1586）は基底が `ShellFileSystem`、クラウド基点は各クラウド FS で、
    /// どれも宛先のローカル FS とは別インスタンスのまま。検索結果の**項目パス**から FS を
    /// 引き直す形にしないのもこのためで、ごみ箱の行は `C:\$Recycle.Bin\…` というローカルの
    /// 物理パスに見える（`application::navigator::is_cross_fs_listing` の注記）。
    #[test]
    fn identity_does_not_leak_across_different_bases() {
        let recycle_like: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let search: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
            recycle_like.clone(),
            VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
            SearchQuery::new("report"),
        ));

        assert!(
            !is_same_filesystem(search.as_ref(), local.as_ref()),
            "基底が違う検索は宛先ローカル FS と別 FS のまま"
        );
        assert!(is_same_filesystem(search.as_ref(), recycle_like.as_ref()));
    }

    /// 2 つの検索タブが同じ基底を走査していれば、互いに同一 FS（#1763）。
    /// ラッパーは検索条件ごとに作り直されるので、ここがインスタンス同一性のままだと
    /// 「同じフォルダーを 2 通りに検索しただけ」で別 FS 扱いになる。
    #[test]
    fn two_searches_over_the_same_base_are_the_same_filesystem() {
        let base: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let one: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from(r"C:\work")),
            SearchQuery::new("report"),
        ));
        let two: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
            base,
            VirtualPath::Physical(PathBuf::from(r"C:\work\sub")),
            SearchQuery::new("draft"),
        ));

        assert!(is_same_filesystem(one.as_ref(), two.as_ref()));
    }

    // ─── 検索バックエンドレジストリ（#886）────────────────────────────────

    /// 絶対ローカルフォルダーを表す `Search` の基底。
    fn abs_local_base() -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(r"C:\work"))
    }

    #[test]
    fn recursive_walk_backend_supports_absolute_local_base() {
        let backend = RecursiveWalkSearchBackend::new(Arc::new(LocalFileSystem::new()), no_tags());
        // 任意のクエリ条件でも、対応可否は絶対ローカル基底かどうかだけで決まる。
        assert!(backend.supports(&abs_local_base(), &SearchQuery::new("x")));
        assert!(backend.supports(&abs_local_base(), &SearchQuery::default()));
    }

    #[test]
    fn recursive_walk_backend_rejects_relative_and_pseudo_root_base() {
        let backend = RecursiveWalkSearchBackend::new(Arc::new(LocalFileSystem::new()), no_tags());
        let q = SearchQuery::new("x");
        // 相対パス（CWD 依存）は非対応。
        assert!(!backend.supports(&VirtualPath::Physical(PathBuf::from(r"work\sub")), &q));
        // 疑似ルート（`://` 入り Physical。is_absolute() が false）は非対応。
        assert!(!backend.supports(
            &VirtualPath::Physical(PathBuf::from("onedrive-root://")),
            &q
        ));
        // 非 Physical バリアント（クラウド等）は引き受けない。クラウドは専用バックエンド
        // （[`CloudSearchBackend`], #652）が受ける。
        assert!(!backend.supports(
            &VirtualPath::Dropbox {
                url: "dropbox://root".to_string(),
            },
            &q
        ));
    }

    #[test]
    fn recursive_walk_backend_create_builds_working_search_fs() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("report.txt"), b"x").unwrap();
        fs::write(temp.path().join("other.txt"), b"x").unwrap();

        let backend = RecursiveWalkSearchBackend::new(Arc::new(LocalFileSystem::new()), no_tags());
        let base = VirtualPath::Physical(temp.path().to_path_buf());
        let search_fs = backend.create(&base, &SearchQuery::new("report")).unwrap();
        // 生成された FS は現行の SearchFileSystem と同じく検索を実行できる。
        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.txt"]);
    }

    #[test]
    fn recursive_walk_backend_create_rejects_non_local_base() {
        let backend = RecursiveWalkSearchBackend::new(Arc::new(LocalFileSystem::new()), no_tags());
        let result = backend.create(
            &VirtualPath::Dropbox {
                url: "dropbox://root".to_string(),
            },
            &SearchQuery::new("x"),
        );
        // Arc<dyn FileSystem> は Debug 未実装のため unwrap_err() は使えない。
        assert!(matches!(result, Err(AppError::InvalidPath(_))));
    }

    #[test]
    fn registry_selects_default_backend_for_local_base() {
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        // 既定レジストリには少なくとも再帰走査バックエンドが 1 つ登録されている。
        assert!(!backends.is_empty());
        let q = SearchQuery::new("x");
        let base = abs_local_base();
        assert!(
            backends.iter().any(|b| b.supports(&base, &q)),
            "絶対ローカル基底に対応するバックエンドが登録されているべき"
        );
    }

    // ─── クラウド基底の検索（#652）─────────────────────────────────────────

    /// テスト用の [`LocationFileSystemResolver`]。`fs` が `None` なら未ログイン相当のエラーを返す。
    /// 要求された base を記録するので、「何を解決しに行ったか」まで固定できる。
    struct StubBaseResolver {
        fs: Option<Arc<dyn FileSystem>>,
        seen: std::sync::Mutex<Vec<String>>,
    }

    impl LocationFileSystemResolver for StubBaseResolver {
        fn resolve_location(&self, base: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
            self.seen.lock().unwrap().push(base.to_string_lossy());
            match &self.fs {
                Some(fs) => Ok(fs.clone()),
                None => Err(AppError::GoogleDriveError(
                    "Google Drive is not configured or not logged in".to_string(),
                )),
            }
        }

        fn resolve_location_unverified(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            self.resolve_location(location)
        }
    }

    fn stub_resolver(fs: Option<Arc<dyn FileSystem>>) -> Arc<StubBaseResolver> {
        Arc::new(StubBaseResolver {
            fs,
            seen: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// クラウド一覧が返す項目。`path` は**その FS がそのまま読める形**（フラット id 系は
    /// `gdrive://{id}`、URL 系は完全 URL）で、これが再帰の繋ぎ目になる。
    fn cloud_item(name: &str, path: &str, dir: bool) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            if dir {
                FileType::Directory
            } else {
                FileType::File
            },
            1,
            None,
            0,
        )
    }

    /// 5 バリアントすべてのクラウド基底を、**条件によらず**引き受ける。
    ///
    /// `content:` の可否は基底 FS の能力宣言に尋ねないと分からず、その解決には認証が要る。
    /// `supports` で認証を見てはならない以上ここでは決められないので、基底ごと引き受けて
    /// `create` の中で判断する（[`cloud_backend_rejects_content_search_without_server_search`]）。
    #[test]
    fn cloud_backend_supports_every_cloud_base_regardless_of_conditions() {
        let backend = CloudSearchBackend::new(stub_resolver(None), no_tags());
        let q = SearchQuery::new("x");
        let cloud_bases = [
            VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            },
            VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            },
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            },
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents".to_string(),
            },
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
            },
        ];
        for base in &cloud_bases {
            assert!(
                backend.supports(base, &q),
                "クラウド基底を引き受けるべき: {}",
                base.to_string_lossy()
            );
            assert!(
                backend.supports(base, &SearchQuery::parse_omnibar_text("content:needle")),
                "content: 付きでも基底ごと引き受けるべき: {}",
                base.to_string_lossy()
            );
        }
        // ローカル基底は既定バックエンドの領分。
        assert!(!backend.supports(&abs_local_base(), &q));
    }

    /// **未ログインは `supports` ではなく `create` で現れる。** ここを `supports` で偽にすると
    /// 「この場所では検索できません」に化け、フォルダーを直接開いたときの案内と食い違う。
    #[test]
    fn cloud_backend_supports_does_not_depend_on_authentication() {
        // resolver がエラーしか返さない（＝未ログイン）状態でも能力宣言は真。
        let backend = CloudSearchBackend::new(stub_resolver(None), no_tags());
        let base = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string(),
        };
        assert!(backend.supports(&base, &SearchQuery::new("x")));

        let result = backend.create(&base, &SearchQuery::new("x"));
        // ナビゲーションと同じエラーがそのまま伝わる。
        assert!(matches!(result, Err(AppError::GoogleDriveError(_))));
    }

    /// フラット id 系（Google Drive / Box）の配下を再帰走査できる。
    ///
    /// 観測点は **子の列挙に `item.path` をそのまま渡していること**。ここで裸 id へ加工したり
    /// 親パスへ join したりすると、実 FS では「1 階層目だけ結果が出て以降は静かに 0 件」になる。
    #[test]
    fn cloud_backend_walks_flat_id_tree_using_item_paths() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        // base（走査起点）は裸 id、子は `gdrive://{id}`。
        mock.set_directory_listing(
            PathBuf::from("workid"),
            vec![
                cloud_item("report.txt", "gdrive://f1", false),
                cloud_item("sub", "gdrive://subid", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://subid"),
            vec![cloud_item("Annual_Report.docx", "gdrive://f2", false)],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("workid".into(), "work".into()),
            ],
        };
        let search_fs = backend.create(&base, &SearchQuery::new("report")).unwrap();

        let mut names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Annual_Report.docx", "report.txt"]);
        assert!(
            mock.get_calls().iter().any(
                |c| matches!(c, CallLog::ListDirectory(p) if p == Path::new("gdrive://subid"))
            ),
            "子フォルダーの列挙は item.path をそのまま渡すべき: {:?}",
            mock.get_calls()
        );
    }

    /// 走査の起点は base の**最終セグメントの id**（`to_fs_path()`）。正規 URL
    /// （`gdrive://root/workid:work`）を渡すと実 FS では存在しない id を引くことになる。
    /// 取り違えても型は通り、結果が静かに 0 件になるだけなので呼び出しを固定する。
    #[test]
    fn cloud_backend_walk_root_is_the_fs_boundary_path() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(PathBuf::from("workid"), vec![]);

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("workid".into(), "work".into()),
            ],
        };
        let search_fs = backend.create(&base, &SearchQuery::new("x")).unwrap();
        collect_directory(search_fs.as_ref(), &search_url()).unwrap();

        assert_eq!(
            mock.get_calls(),
            vec![CallLog::ListDirectory(PathBuf::from("workid"))],
            "走査起点は最終セグメントの id であるべき"
        );
    }

    /// URL 系（OneDrive / SharePoint / Dropbox）の配下も同じ仕組みで走査できる。
    ///
    /// Graph の一覧は先頭に親（`..`）を混ぜてくる。走査側はこれを**結果にも出さない**。
    /// `..` は `FileItem::is_dir()` が偽になる（`ParentDir` は `Directory` ではない）ので、
    /// 除外を外すと `type:file` のようなファイル条件に素通りで一致し、開くことも消すことも
    /// できない `..` が検索結果に並ぶ。ここを `q=` の名前条件で確かめても、`..` という名前は
    /// 実用的な検索語に一致しないため何も検出できない。
    #[test]
    fn cloud_backend_walks_url_tree_and_never_yields_parent_entries() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        let base_url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Work";
        let sub_url = format!("{base_url}/Sub");
        let mut base_listing = vec![FileItem::new(
            "..".to_string(),
            PathBuf::from("https://contoso.sharepoint.com/sites/Team/Shared%20Documents"),
            FileType::ParentDir,
            0,
            None,
            0,
        )];
        base_listing.push(cloud_item(
            "report.txt",
            &format!("{base_url}/report.txt"),
            false,
        ));
        base_listing.push(cloud_item("Sub", &sub_url, true));
        mock.set_directory_listing(PathBuf::from(base_url), base_listing);
        mock.set_directory_listing(
            PathBuf::from(&sub_url),
            vec![cloud_item(
                "report_2024.pdf",
                &format!("{sub_url}/report_2024.pdf"),
                false,
            )],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::SharePoint {
            url: base_url.to_string(),
        };
        // ファイル条件だけで引く。`..` を取りこぼしていればここに並ぶ。
        let search_fs = backend
            .create(&base, &SearchQuery::parse_omnibar_text("type:file"))
            .unwrap();

        let mut names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["report.txt", "report_2024.pdf"]);
        // 上へ登らないこと（親を走査すると際限なく遡る）。
        assert!(
            !mock.get_calls().iter().any(|c| matches!(
                c,
                CallLog::ListDirectory(p)
                    if p == Path::new("https://contoso.sharepoint.com/sites/Team/Shared%20Documents")
            )),
            "親（..）へは走査しないべき: {:?}",
            mock.get_calls()
        );
    }

    /// `type:` / `after:` はクラウド基底でもそのまま効く（照合は FS 非依存の `SearchMatcher`）。
    #[test]
    fn cloud_backend_applies_type_filter() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("0"),
            vec![
                cloud_item("holiday.png", "box://f1", false),
                cloud_item("notes.txt", "box://f2", false),
            ],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let base = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        let search_fs = backend
            .create(&base, &SearchQuery::parse_omnibar_text("type:image"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["holiday.png"]);
    }

    #[test]
    fn cloud_backend_create_rejects_non_cloud_base() {
        let resolver = stub_resolver(Some(Arc::new(MockFileSystem::new(vec![]))));
        let backend = CloudSearchBackend::new(resolver.clone(), no_tags());
        let result = backend.create(&abs_local_base(), &SearchQuery::new("x"));
        assert!(matches!(result, Err(AppError::InvalidPath(_))));
        // 非対応の基底では解決へ行かない（無用な認証要求を出さない）。
        assert!(resolver.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn registry_selects_cloud_backend_for_cloud_base() {
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        let base = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string(),
        };
        assert!(
            backends
                .iter()
                .any(|b| b.supports(&base, &SearchQuery::new("x"))),
            "クラウド基底に対応するバックエンドが登録されているべき"
        );
        // `content:` 付きでもクラウドバックエンドが引き受ける。使えるかどうかは基底 FS の
        // 能力宣言次第で、それは `create` の中でしか分からない。
        assert!(
            backends
                .iter()
                .any(|b| b.supports(&base, &SearchQuery::parse_omnibar_text("content:needle"))),
            "クラウド基底は条件によらず引き受けるべき"
        );
    }

    // ─── 結果項目の所在＝「場所」列（#1303）───────────────────────────────

    /// パスごとの列挙を仕込める基底 FS。ローカルでは作れない名前（区切りを含む等）で
    /// 走査を試すために使う。
    struct WalkMock {
        listings: std::collections::HashMap<PathBuf, Vec<FileItem>>,
    }

    impl FileSystem for WalkMock {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            if let Some(items) = self.listings.get(path) {
                sink.push_batch(items.clone());
            }
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
            Err(AppError::PathNotFound(String::new()))
        }
    }

    /// **区切りを含むフォルダー名でも所在の段が割れない**（#1645 レビュー）。
    ///
    /// Google Drive はフォルダー名に `/` を置ける。所在を「区切りで連結した 1 本の文字列」で
    /// 運んでいた頃は、`2024/Q1` という 1 つのフォルダーが階層再現コピーで `2024` → `Q1` の
    /// 2 段として作られた——しかも割った各片は実名として妥当なので、後段の検査でも気付けない。
    /// 走査はセグメントのまま積むので、ここは 1 段のままでなければならない。
    #[test]
    fn a_folder_name_containing_the_separator_stays_one_segment() {
        // 走査の起点は基点の FS 境界表記＝フラット id では**裸の id**。子は列挙が返した
        // `item.path` をそのまま辿るので `gdrive://{id}` の形になる。
        let root = PathBuf::from("root");
        let sub = PathBuf::from("gdrive://sub");
        let mut listings = std::collections::HashMap::new();
        listings.insert(
            root.clone(),
            vec![FileItem::new(
                "2024/Q1".to_string(),
                sub.clone(),
                FileType::Directory,
                0,
                None,
                0,
            )],
        );
        listings.insert(
            sub,
            vec![FileItem::new(
                "report.txt".to_string(),
                PathBuf::from("gdrive://file"),
                FileType::File,
                0,
                None,
                0,
            )],
        );

        let fs = SearchFileSystem::new(
            Arc::new(WalkMock { listings }),
            gdrive_root(),
            SearchQuery::new("report"),
        );
        let hits = collect_directory(&fs, &search_url()).unwrap();
        assert_eq!(hits.len(), 1, "配下のファイルが 1 件見つかるべき");
        let location = hits[0].relative_dir.as_ref().expect("所在を持つ");
        assert_eq!(
            location.segments().len(),
            1,
            "区切りを含む名前でも 1 段（割れると別の場所へ配置される）"
        );
        assert_eq!(location.segments()[0].as_ref(), "2024/Q1");
        assert_eq!(location.display(), "2024/Q1", "表示は名前そのもの");
    }

    /// 結果を `(名前, 所在)` の組で名前昇順に集める。所在は [`FileItem::relative_dir`]。
    fn found_locations(fs: &dyn FileSystem) -> Vec<(String, Option<String>)> {
        let mut rows: Vec<(String, Option<String>)> = collect_directory(fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i.name.clone(),
                    i.relative_dir.as_ref().map(|r| r.display().to_string()),
                )
            })
            .collect();
        rows.sort();
        rows
    }

    /// 所在は検索起点からの名前チェーン。起点直下は `None`（＝「場所」列は空欄）。
    #[test]
    fn results_carry_their_location_relative_to_the_base() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::create_dir_all(base.join("sub").join("deep")).unwrap();
        fs::write(base.join("sub").join("report2.txt"), b"x").unwrap();
        fs::write(base.join("sub").join("deep").join("report3.txt"), b"x").unwrap();

        assert_eq!(
            found_locations(&make_search_fs(base, "report")),
            vec![
                ("report.txt".to_string(), None),
                ("report2.txt".to_string(), Some("sub".to_string())),
                ("report3.txt".to_string(), Some(r"sub\deep".to_string())),
            ]
        );
    }

    /// **フラット id のクラウドでも所在が出る（#1303 の核心）。** 項目の `path` は
    /// `gdrive://{id}` で親を辿る手段が無く、パスから相対化する実装ではここが空になる。
    /// 所在を走査が組んでいることの対照として、`path` に祖先が無いことも併せて固定する。
    ///
    /// 区切りは **URL の `/`**（ローカル基底の `\` とは違う）。パンくず・アドレスバーが
    /// クラウドの階層を `/` で見せているので、列だけ `\` にすると同じ階層が画面の場所に
    /// よって違う顔で出る。
    #[test]
    fn flat_id_cloud_results_carry_their_location() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("workid"),
            vec![
                cloud_item("report.txt", "gdrive://f1", false),
                cloud_item("sub", "gdrive://subid", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://subid"),
            vec![
                cloud_item("report2.txt", "gdrive://f2", false),
                cloud_item("deep", "gdrive://deepid", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://deepid"),
            vec![cloud_item("report3.txt", "gdrive://f3", false)],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("workid".into(), "work".into()),
            ],
        };
        let search_fs = backend.create(&base, &SearchQuery::new("report")).unwrap();

        assert_eq!(
            found_locations(search_fs.as_ref()),
            vec![
                ("report.txt".to_string(), None),
                ("report2.txt".to_string(), Some("sub".to_string())),
                ("report3.txt".to_string(), Some("sub/deep".to_string())),
            ]
        );
        // 対照: 所在は `path` からは復元できない。`path` は不透明な id ひとつで、祖先の
        // 名前（`sub` / `deep`）をどこにも含まない——パスを相対化する実装ならここが空になる。
        let deep = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .into_iter()
            .find(|i| i.name == "report3.txt")
            .unwrap();
        assert_eq!(deep.path, PathBuf::from("gdrive://f3"));
        let path_text = deep.path.to_string_lossy();
        assert!(
            !path_text.contains("sub") && !path_text.contains("deep"),
            "path に祖先の名前は含まれない: {path_text}"
        );
    }

    /// 空フォルダー検索（#941）の結果は**親フレームから流れる**ので、所在は親の所在。
    /// 自分自身の名前を所在に含めてしまうと、列と名前が同じ語を二重に並べる。
    #[test]
    fn empty_folder_hits_carry_the_location_of_their_parent() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // 親はファイルを持つので非空。その直下の空フォルダーが最外殻になる。
        fs::create_dir(base.join("parent")).unwrap();
        fs::write(base.join("parent").join("keep.txt"), b"x").unwrap();
        fs::create_dir(base.join("parent").join("hollow")).unwrap();

        assert_eq!(
            found_locations(&make_filtered_fs(base, "empty:folders")),
            vec![("hollow".to_string(), Some("parent".to_string()))]
        );
    }

    /// 区切り文字は**基底の種別**で決まる（#1303）。ローカルは Windows の `\`、クラウド 5 系統は
    /// URL の `/`。クラウドを 1 つでも取りこぼすと、そのサービスだけ列が別の流儀になる。
    #[test]
    fn location_separator_follows_the_base_kind() {
        assert_eq!(location_separator(&abs_local_base()), '\\');
        let cloud_bases = [
            VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            },
            VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            },
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            },
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents".to_string(),
            },
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
            },
        ];
        for base in &cloud_bases {
            assert_eq!(
                location_separator(base),
                '/',
                "クラウド基底は URL の区切り: {}",
                base.to_string_lossy()
            );
        }
    }

    /// URL 系クラウド（Dropbox）でも走査が所在を組む。**基底 URL の文字列相対化ではない**——
    /// 区切りが `/` なのは基底の種別で決めているからで、`path` を切った結果ではない。
    #[test]
    fn url_cloud_results_carry_their_location_with_url_separator() {
        let home = "https://www.dropbox.com/home";
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from(home),
            vec![cloud_item("Work", &format!("{home}/Work"), true)],
        );
        mock.set_directory_listing(
            PathBuf::from(format!("{home}/Work")),
            vec![cloud_item("2024", &format!("{home}/Work/2024"), true)],
        );
        mock.set_directory_listing(
            PathBuf::from(format!("{home}/Work/2024")),
            vec![cloud_item(
                "report.txt",
                &format!("{home}/Work/2024/report.txt"),
                false,
            )],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::Dropbox {
            url: home.to_string(),
        };
        let search_fs = backend.create(&base, &SearchQuery::new("report")).unwrap();

        assert_eq!(
            found_locations(search_fs.as_ref()),
            vec![("report.txt".to_string(), Some("Work/2024".to_string()))]
        );
    }

    // ─── 接続型（SFTP / FTP / WebDAV / S3）基底（#1388）─────────────────────

    fn sftp_base(path: &str) -> VirtualPath {
        VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 22,
            user: "alice".to_string(),
            path: path.to_string(),
        }
    }

    /// `/home/alice` 配下に `report.txt`・`sub/Report2.txt`・`sub/deeper/report3.txt` を持つ接続型 FS。
    fn sftp_tree_mock() -> Arc<MockFileSystem> {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("/home/alice"),
            vec![
                cloud_item("report.txt", "/home/alice/report.txt", false),
                cloud_item("other.txt", "/home/alice/other.txt", false),
                cloud_item("sub", "/home/alice/sub", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("/home/alice/sub"),
            vec![
                cloud_item("Report2.txt", "/home/alice/sub/Report2.txt", false),
                cloud_item("deeper", "/home/alice/sub/deeper", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("/home/alice/sub/deeper"),
            vec![cloud_item(
                "report3.txt",
                "/home/alice/sub/deeper/report3.txt",
                false,
            )],
        );
        mock
    }

    /// 5 種の接続型基底だけを、条件によらず引き受ける。クラウド・ローカルは別バックエンドの領分。
    #[test]
    fn connection_backend_supports_only_connection_bases() {
        let backend = ConnectionSearchBackend::new(stub_resolver(None), no_tags());
        let q = SearchQuery::new("x");
        let connection_bases = [
            sftp_base("/home/alice"),
            VirtualPath::Ftp {
                host: "example.com".to_string(),
                port: 21,
                user: "alice".to_string(),
                path: "/pub".to_string(),
                secure: false,
            },
            VirtualPath::WebDav {
                host: "cloud.example.com".to_string(),
                port: 443,
                user: "alice".to_string(),
                path: "/dav".to_string(),
                secure: true,
            },
            VirtualPath::S3 {
                host: "s3.amazonaws.com".to_string(),
                port: 443,
                user: "AKIAEXAMPLE".to_string(),
                path: "/bucket".to_string(),
                secure: true,
            },
            VirtualPath::Seafile {
                host: "seafile.example.com".to_string(),
                port: 443,
                user: "alice@example.com".to_string(),
                path: "/0f3c2b1a-0000-4000-8000-000000000000/docs".to_string(),
                secure: true,
            },
            VirtualPath::Mega {
                user: "alice@example.com".to_string(),
                path: "/AbCd1234/EfGh5678".to_string(),
            },
        ];
        for base in &connection_bases {
            assert!(
                backend.supports(base, &q),
                "接続型基底を引き受けるべき: {}",
                base.to_string_lossy()
            );
            assert!(
                backend.supports(base, &SearchQuery::parse_omnibar_text("content:needle")),
                "content: 付きでも引き受けるべき: {}",
                base.to_string_lossy()
            );
        }
        assert!(!backend.supports(&abs_local_base(), &q));
        assert!(!backend.supports(
            &VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            },
            &q
        ));
        assert!(!backend.supports(&gdrive_root(), &q));
        // 非接続型を create に渡されたら静かに走査せず断る。
        assert!(matches!(
            backend.create(&abs_local_base(), &q),
            Err(AppError::InvalidPath(_))
        ));
    }

    /// 本番のレジストリ（`build_search_backends`）に登録されており、SFTP 基点の検索が
    /// 先頭一致で接続型バックエンドへ届いて走査される。
    #[test]
    fn registry_selects_connection_backend_for_sftp_base() {
        let mock = sftp_tree_mock();
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(Some(mock.clone())),
            no_tags(),
            SearchIndexToggle::default(),
        );
        let base = sftp_base("/home/alice");
        let q = SearchQuery::new("report");
        let backend = backends
            .iter()
            .find(|b| b.supports(&base, &q))
            .expect("接続型基底に対応するバックエンドが登録されているべき");
        let search_fs = backend.create(&base, &q).unwrap();
        let mut names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Report2.txt", "report.txt", "report3.txt"]);
    }

    /// 走査の起点はサーバー上のパス（`to_fs_path()`）。正規 URL（`sftp://…`）を渡すと実 FS では
    /// 存在しないパスを引き、結果が静かに 0 件になる。
    #[test]
    fn connection_backend_walk_root_is_the_server_path() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(PathBuf::from("/home/alice"), vec![]);
        let backend = ConnectionSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&sftp_base("/home/alice"), &SearchQuery::new("x"))
            .unwrap();
        collect_directory(search_fs.as_ref(), &search_url()).unwrap();

        assert_eq!(
            mock.get_calls(),
            vec![CallLog::ListDirectory(PathBuf::from("/home/alice"))],
            "起点はサーバー上のパスで列挙するべき: {:?}",
            mock.get_calls()
        );
    }

    #[test]
    fn connection_backend_walks_nested_folders() {
        let mock = sftp_tree_mock();
        let backend = ConnectionSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&sftp_base("/home/alice"), &SearchQuery::new("report"))
            .unwrap();
        let mut names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Report2.txt", "report.txt", "report3.txt"]);
        assert!(
            !names.iter().any(|n| n == ".."),
            "親への項目は出さない: {names:?}"
        );
        assert!(
            mock.get_calls().iter().any(|c| matches!(
                c,
                CallLog::ListDirectory(p) if p == Path::new("/home/alice/sub/deeper")
            )),
            "子フォルダーの列挙は item.path をそのまま渡すべき: {:?}",
            mock.get_calls()
        );
    }

    /// 「場所」列の区切りは接続型でも `/`（ローカルのバックスラッシュではない）。
    #[test]
    fn connection_results_location_uses_slash() {
        let mock = sftp_tree_mock();
        let backend = ConnectionSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let search_fs = backend
            .create(&sftp_base("/home/alice"), &SearchQuery::new("report3"))
            .unwrap();
        assert_eq!(
            found_locations(search_fs.as_ref()),
            vec![("report3.txt".to_string(), Some("sub/deeper".to_string()))]
        );
        assert_eq!(location_separator(&sftp_base("/home/alice")), '/');
    }

    /// `in:`（複数起点）は断る。黙って無視すると、限定したつもりが全体検索になる。
    #[test]
    fn connection_backend_refuses_in() {
        let backend =
            ConnectionSearchBackend::new(stub_resolver(Some(sftp_tree_mock())), no_tags());
        let result = backend.create(
            &sftp_base("/home/alice"),
            &SearchQuery::parse_omnibar_text("report in:sub"),
        );
        match result {
            Err(AppError::SearchUnsupported(_)) => {}
            Err(e) => panic!("SearchUnsupported になるべき: {e:?}"),
            Ok(_) => panic!("in: は断るべき"),
        }
    }

    /// `content:` は接続型では走査で引き受ける（クラウドと違い代替の全文検索が無い）。
    #[test]
    fn connection_backend_accepts_content_search() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("/home/alice"),
            vec![
                cloud_item("a.txt", "/home/alice/a.txt", false),
                cloud_item("b.txt", "/home/alice/b.txt", false),
            ],
        );
        mock.set_read_data(
            PathBuf::from("/home/alice/a.txt"),
            b"has the needle".to_vec(),
        );
        mock.set_read_data(PathBuf::from("/home/alice/b.txt"), b"nothing".to_vec());
        let backend = ConnectionSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let search_fs = backend
            .create(
                &sftp_base("/home/alice"),
                &SearchQuery::parse_omnibar_text("content:needle"),
            )
            .expect("content: は接続型で引き受ける");
        let names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(names, vec!["a.txt"]);
    }

    /// 1 つのフォルダーの列挙だけを指定のエラーで失敗させる基底 FS。他は `MockFileSystem` に委譲する。
    struct FailingListFs {
        inner: Arc<MockFileSystem>,
        fail_at: PathBuf,
        error: fn() -> AppError,
    }

    impl FileSystem for FailingListFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            if path == self.fail_at {
                return Err((self.error)());
            }
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
    }

    /// `/base` 直下に `sub`（列挙が失敗する）と、その後ろに `sub2/report2.txt` を持つ木。
    /// `base` は `/home/alice` 相当のサーバーパスでもローカルパスでも同じ形で使う。
    fn tree_failing_at_sub(base: &str, error: fn() -> AppError) -> (Arc<FailingListFs>, PathBuf) {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from(base),
            vec![
                cloud_item("report.txt", &format!("{base}/report.txt"), false),
                cloud_item("sub", &format!("{base}/sub"), true),
                cloud_item("sub2", &format!("{base}/sub2"), true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from(format!("{base}/sub2")),
            vec![cloud_item(
                "report2.txt",
                &format!("{base}/sub2/report2.txt"),
                false,
            )],
        );
        let sub2 = PathBuf::from(format!("{base}/sub2"));
        (
            Arc::new(FailingListFs {
                inner: mock,
                fail_at: PathBuf::from(format!("{base}/sub")),
                error,
            }),
            sub2,
        )
    }

    fn connection_reset() -> AppError {
        AppError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "reset",
        ))
    }

    /// 接続型の基点で接続が失われたら、配下のフォルダーでも走査を打ち切ってエラーにする（#1388）。
    /// 飛ばして続けると、残りのフォルダーごとに再接続を待った末、欠けた結果が完了したように出る。
    #[test]
    fn connection_walk_stops_when_the_connection_is_lost() {
        let (fs, sub2) = tree_failing_at_sub("/home/alice", connection_reset);
        let search_fs = SearchFileSystem::new(
            fs.clone(),
            sftp_base("/home/alice"),
            SearchQuery::new("report"),
        );
        let result = collect_directory(&search_fs, &search_url());
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "接続の喪失はエラーで返すべき: {result:?}"
        );
        assert!(
            !fs.inner
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::ListDirectory(p) if *p == sub2)),
            "接続を失った後のフォルダーを列挙しに行ってはならない"
        );
    }

    /// フォルダー固有の失敗（権限不足）は接続型でも従来どおり飛ばして続ける。
    #[test]
    fn connection_walk_skips_a_folder_it_may_not_read() {
        let (fs, _) = tree_failing_at_sub("/home/alice", || {
            AppError::PermissionDenied("denied".to_string())
        });
        let search_fs =
            SearchFileSystem::new(fs, sftp_base("/home/alice"), SearchQuery::new("report"));
        let mut names: Vec<String> = collect_directory(&search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["report.txt", "report2.txt"]);
    }

    /// 内容照合（`content:`）で、指定のファイルの読み取りだけを切断で失敗させる基底 FS。
    /// `at_open` が真なら開く時点で、偽なら読み口が最初の `read` で切断を返す。
    struct FailingReadFs {
        inner: Arc<MockFileSystem>,
        fail_at: PathBuf,
        at_open: bool,
    }

    /// 最初の `read` で接続断を返す読み口（ストリームの途中で切れた形）。
    struct ResetReader;

    impl std::io::Read for ResetReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "reset",
            ))
        }
    }

    impl FileSystem for FailingReadFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.inner.open_read(path)
        }
        fn open_read_bounded(
            &self,
            path: &Path,
            limit: u64,
            cancel: Option<&AtomicBool>,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            if path == self.fail_at {
                if self.at_open {
                    return Err(connection_reset());
                }
                return Ok(Box::new(ResetReader));
            }
            self.inner.open_read_bounded(path, limit, cancel)
        }
    }

    /// `base` 直下にファイル `a.txt`（読むと切断）と `b.txt`（`needle` を含む）だけを持つ木。
    /// サブフォルダーが無いので、列挙の側で接続の喪失に気づく機会は無い。
    fn files_failing_read_at_a(base: &str, at_open: bool) -> Arc<FailingReadFs> {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from(base),
            vec![
                cloud_item("a.txt", &format!("{base}/a.txt"), false),
                cloud_item("b.txt", &format!("{base}/b.txt"), false),
            ],
        );
        mock.set_read_data(PathBuf::from(format!("{base}/b.txt")), b"needle".to_vec());
        Arc::new(FailingReadFs {
            inner: mock,
            fail_at: PathBuf::from(format!("{base}/a.txt")),
            at_open,
        })
    }

    /// 内容照合で開く時点の接続喪失も、接続型の基点ではエラーにする（PR#2431 の指摘）。
    /// 不一致に畳むと、後に列挙が無いので欠けた結果のまま `Ok` で終わる。
    #[test]
    fn connection_content_search_stops_when_open_loses_the_connection() {
        let fs = files_failing_read_at_a("/home/alice", true);
        let search_fs = SearchFileSystem::new(
            fs,
            sftp_base("/home/alice"),
            SearchQuery::parse_omnibar_text("content:needle"),
        );
        let result = collect_directory(&search_fs, &search_url());
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "開く時点の接続喪失はエラーで返すべき: {result:?}"
        );
    }

    /// 読み取り途中の切断（ストリームで初めて見える）も同じくエラーにする。
    #[test]
    fn connection_content_search_stops_when_the_read_loses_the_connection() {
        let fs = files_failing_read_at_a("/home/alice", false);
        let search_fs = SearchFileSystem::new(
            fs,
            sftp_base("/home/alice"),
            SearchQuery::parse_omnibar_text("content:needle"),
        );
        let result = collect_directory(&search_fs, &search_url());
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "読み取り途中の切断はエラーで返すべき: {result:?}"
        );
    }

    /// ローカル基点では内容照合の読み取り失敗は従来どおり不一致で、走査は続く。
    #[test]
    fn local_content_search_still_treats_a_failed_read_as_a_mismatch() {
        let fs = files_failing_read_at_a("C:/base", false);
        let search_fs = SearchFileSystem::new(
            fs,
            VirtualPath::Physical(PathBuf::from("C:/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );
        let names: Vec<String> = collect_directory(&search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(names, vec!["b.txt"]);
    }

    /// ローカル基点は切断系のエラーでも従来どおり飛ばす（NAS の一時的な不調で検索全体を
    /// 止めない）。打ち切りは接続型の基点に限る。
    #[test]
    fn local_walk_still_skips_a_disconnected_folder() {
        let (fs, _) = tree_failing_at_sub("C:/base", connection_reset);
        let search_fs = SearchFileSystem::new(
            fs,
            VirtualPath::Physical(PathBuf::from("C:/base")),
            SearchQuery::new("report"),
        );
        let mut names: Vec<String> = collect_directory(&search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["report.txt", "report2.txt"]);
    }

    // ─── サーバーサイド検索（#1301）───────────────────────────────────────

    /// サーバーサイド検索を持つ基底 FS のスタブ。`supports_search` の答えと、`search` が
    /// 受け取った引数・返す項目を差し替えられる。
    struct SearchableMock {
        /// `supports_search` が返す値。
        capable: bool,
        /// `search` が sink へ流す項目（1 バッチ）。
        results: Vec<FileItem>,
        /// `search` が受け取った (base, query) の記録。呼ばれなければ空のまま。
        searched: std::sync::Mutex<Vec<(PathBuf, SearchQuery)>>,
        /// 走査経路へ落ちたことを検出するための一覧応答。
        listing: Vec<FileItem>,
    }

    impl SearchableMock {
        fn new(capable: bool, results: Vec<FileItem>) -> Arc<Self> {
            Arc::new(Self {
                capable,
                results,
                searched: std::sync::Mutex::new(Vec::new()),
                listing: Vec::new(),
            })
        }

        /// 走査経路で列挙される項目を仕込んだスタブ（サーバーサイド検索は非対応）。
        fn walkable(listing: Vec<FileItem>) -> Arc<Self> {
            Arc::new(Self {
                capable: false,
                results: Vec::new(),
                searched: std::sync::Mutex::new(Vec::new()),
                listing,
            })
        }
    }

    impl FileSystem for SearchableMock {
        fn list_directory(
            &self,
            _path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            if !self.listing.is_empty() {
                sink.push_batch(self.listing.clone());
            }
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
            Err(AppError::PathNotFound(String::new()))
        }
        fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
            Some(self)
        }
    }

    impl SearchableFileSystem for SearchableMock {
        fn supports_search(&self, _base: &Path, _query: &SearchQuery) -> bool {
            self.capable
        }

        fn search(
            &self,
            base: &Path,
            query: &SearchQuery,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.searched
                .lock()
                .unwrap()
                .push((base.to_path_buf(), query.clone()));
            if !self.results.is_empty() {
                sink.push_batch(self.results.clone());
            }
            Ok(())
        }
    }

    fn dropbox_base() -> VirtualPath {
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/Work".to_string(),
        }
    }

    /// 基底 FS がサーバーサイド検索を宣言していれば、走査ではなく検索 API を使う。
    ///
    /// 観測点は **`list_directory` が 1 度も呼ばれないこと**。結果だけを見ると、走査経路でも
    /// 同じ項目が出せてしまい経路の取り違えを検出できない。
    #[test]
    fn cloud_backend_uses_server_search_when_the_base_fs_declares_it() {
        let mock = SearchableMock::new(
            true,
            vec![cloud_item(
                "report.txt",
                "https://www.dropbox.com/home/Work/Sub/report.txt",
                false,
            )],
        );
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&dropbox_base(), &SearchQuery::new("report"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "report.txt");

        let searched = mock.searched.lock().unwrap();
        assert_eq!(searched.len(), 1, "検索 API を 1 度だけ呼ぶべき");
        // 起点は FS 境界の表記（`to_fs_path()`）。正規 URL を渡すと実 FS では別物になる。
        assert_eq!(
            searched[0].0,
            PathBuf::from("https://www.dropbox.com/home/Work")
        );
        assert_eq!(searched[0].1, SearchQuery::new("report"));
    }

    /// 宣言が偽なら従来どおり走査へ落ちる（能力の有無だけで経路が決まる）。
    #[test]
    fn cloud_backend_falls_back_to_walk_when_server_search_is_unavailable() {
        let mock = SearchableMock::walkable(vec![cloud_item(
            "report.txt",
            "https://www.dropbox.com/home/Work/report.txt",
            false,
        )]);
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&dropbox_base(), &SearchQuery::new("report"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        assert!(
            mock.searched.lock().unwrap().is_empty(),
            "非対応を宣言した FS の検索 API を呼んではいけない"
        );
    }

    /// サーバーサイド検索が使えない基底で `content:` を指定したら、黙って条件を落とさず
    /// [`AppError::SearchUnsupported`] にする。走査での内容照合は全ファイルのダウンロードに
    /// なるため引き受けられない。
    #[test]
    fn cloud_backend_rejects_content_search_without_server_search() {
        let mock = SearchableMock::walkable(vec![]);
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let result = backend.create(
            &dropbox_base(),
            &SearchQuery::parse_omnibar_text("content:needle"),
        );
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
    }

    /// サーバーサイド検索が使えるなら `content:` はそのまま通る（#800 のクラウド分）。
    #[test]
    fn cloud_backend_accepts_content_search_with_server_search() {
        let mock = SearchableMock::new(true, vec![]);
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let query = SearchQuery::parse_omnibar_text("content:needle");
        let search_fs = backend.create(&dropbox_base(), &query).unwrap();
        collect_directory(search_fs.as_ref(), &search_url()).unwrap();

        // 内容条件は落とさずそのまま FS へ渡る（サーバーの全文索引が答えになる）。
        assert_eq!(mock.searched.lock().unwrap()[0].1, query);
    }

    /// **サーバーの答えをそのまま信じない。** 検索 API の語義は `SearchQuery` と一致しない
    /// （`type:` の拡張子グループを表現できない、語の分かち書きが違う）ため、名前・種類・
    /// 更新日時は `SearchMatcher` で再判定してから出す。
    ///
    /// 再照合を外すと 3 件すべてが並ぶので、この観測点は落ちる。
    #[test]
    fn server_search_results_are_rechecked_against_metadata_conditions() {
        let mock = SearchableMock::new(
            true,
            vec![
                // 条件どおり。
                cloud_item("holiday_report.png", "box://f1", false),
                // サーバーが名前条件を緩く拾った（term に一致しない）。
                cloud_item("holiday.png", "box://f2", false),
                // サーバーが種類を絞れなかった（`type:image` に一致しない）。
                cloud_item("report.txt", "box://f3", false),
            ],
        );
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let base = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        let search_fs = backend
            .create(&base, &SearchQuery::parse_omnibar_text("report type:image"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["holiday_report.png"]);
    }

    /// 検索 API が親（`..`）を返してきても結果には出さない。`ParentDir` は `Directory` では
    /// ないため `type:file` のようなファイル条件に素通りで一致し、開くことも消すこともできない
    /// 項目が並ぶ（走査経路で同じ罠を踏んだのが #652）。
    #[test]
    fn server_search_never_yields_parent_entries() {
        let mock = SearchableMock::new(
            true,
            vec![
                FileItem::new(
                    "..".to_string(),
                    PathBuf::from("https://www.dropbox.com/home"),
                    FileType::ParentDir,
                    0,
                    None,
                    0,
                ),
                cloud_item(
                    "report.txt",
                    "https://www.dropbox.com/home/Work/report.txt",
                    false,
                ),
            ],
        );
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let search_fs = backend
            .create(
                &dropbox_base(),
                &SearchQuery::parse_omnibar_text("type:file"),
            )
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.txt"]);
    }

    // ─── ごみ箱基点の検索（#1586）──────────────────────────────────────────

    use crate::domain::file_system::ShellActionFileSystem;
    use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;

    fn recycle_bin_base() -> VirtualPath {
        VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string())
    }

    /// ごみ箱の一覧が返す項目。**`path` は難読化された実体パス**（`SIGDN_DESKTOPABSOLUTEPARSING`）
    /// で、名前だけが元のファイル名（`SIGDN_PARENTRELATIVEFORUI`）——#1564 の実測どおり。
    /// この食い違いが「ローカル FS で `$Recycle.Bin` を走査しても目的の物は見つからない」理由。
    fn bin_item(name: &str, mangled: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\{mangled}")),
            FileType::File,
            4096,
            // シェルの列挙はサイズと更新日時を載せる（#1571）。**実在しない形を fixture に
            // 置かない**——0 / `None` のままにすると、この mock を使うテストが「値が無い前提」
            // でも通ってしまう（#1572 の教訓）。
            Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_704_067_200)),
            0,
        )
    }

    /// ごみ箱を平坦に列挙し、復元（シェル操作）も引き受ける基底 FS のスタブ。
    ///
    /// `capable` は実 `ShellFileSystem::supports_search` の答えを外から与えるための旗で、
    /// 判定そのもののテストは実装側（`shell_filesystem.rs`）が持つ。ここで見たいのは
    /// **バックエンドがその答えにどう従うか**。
    struct RecycleBinMock {
        capable: bool,
        listing: Vec<FileItem>,
        searched: std::sync::Mutex<Vec<PathBuf>>,
        listed: std::sync::Mutex<Vec<PathBuf>>,
    }

    impl RecycleBinMock {
        fn new(capable: bool, listing: Vec<FileItem>) -> Arc<Self> {
            Arc::new(Self {
                capable,
                listing,
                searched: std::sync::Mutex::new(Vec::new()),
                listed: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    impl FileSystem for RecycleBinMock {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.listed.lock().unwrap().push(path.to_path_buf());
            if !self.listing.is_empty() {
                sink.push_batch(self.listing.clone());
            }
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
            Err(AppError::PathNotFound(String::new()))
        }
        fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
            Some(self)
        }
        fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
            Some(self)
        }
    }

    impl SearchableFileSystem for RecycleBinMock {
        fn supports_search(&self, _base: &Path, _query: &SearchQuery) -> bool {
            self.capable
        }
        fn search(
            &self,
            base: &Path,
            _query: &SearchQuery,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.searched.lock().unwrap().push(base.to_path_buf());
            self.list_directory(base, sink, cancel)
        }
    }

    impl ShellActionFileSystem for RecycleBinMock {
        fn execute(&self, _path: &Path, _window: Option<isize>) -> Result<(), AppError> {
            Ok(())
        }
        fn edit(&self, _path: &Path, _window: Option<isize>) -> Result<(), AppError> {
            Ok(())
        }
        fn show_properties(&self, _path: &Path, _window: Option<isize>) -> Result<(), AppError> {
            Ok(())
        }
        fn restore_items(
            &self,
            _paths: &[PathBuf],
            _window: Option<isize>,
        ) -> (
            crate::domain::file_system::RestoreOutcome,
            Result<(), AppError>,
        ) {
            (
                crate::domain::file_system::RestoreOutcome::restored(),
                Ok(()),
            )
        }
        fn restore_all_items(
            &self,
            _window: Option<isize>,
        ) -> (
            crate::domain::file_system::RestoreOutcome,
            Result<(), AppError>,
        ) {
            (
                crate::domain::file_system::RestoreOutcome::restored(),
                Ok(()),
            )
        }
        fn empty_recycle_bin(
            &self,
            _window: Option<isize>,
        ) -> (
            crate::domain::file_system::DeleteOutcome,
            Result<(), AppError>,
        ) {
            (crate::domain::file_system::DeleteOutcome::none(), Ok(()))
        }
        fn delete_recycle_bin_items(
            &self,
            _paths: &[PathBuf],
            _window: Option<isize>,
        ) -> (
            crate::domain::file_system::DeleteOutcome,
            Result<(), AppError>,
        ) {
            (crate::domain::file_system::DeleteOutcome::none(), Ok(()))
        }
    }

    /// 基底がごみ箱なら引き受ける。他のシェル名前空間・ローカル・クラウドは引き受けない
    /// （引き受けてしまうと、PC やネットワークの検索がシェル越しの列挙に化ける）。
    #[test]
    fn recycle_bin_backend_supports_only_the_bin() {
        let backend = RecycleBinSearchBackend::new(stub_resolver(None), no_tags());
        let q = SearchQuery::new("x");
        assert!(backend.supports(&recycle_bin_base(), &q));
        // 条件では外さない（可否の宣言は基底 FS が持つ）。
        assert!(backend.supports(
            &recycle_bin_base(),
            &SearchQuery::parse_omnibar_text("content:needle")
        ));
        // 別のシェル名前空間（PC）。
        assert!(!backend.supports(
            &VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()),
            &q
        ));
        assert!(!backend.supports(&abs_local_base(), &q));
        assert!(!backend.supports(&dropbox_base(), &q));
    }

    /// ごみ箱**配下**（削除済みフォルダー）を基点にした検索は引き受けない（PR#1603 レビュー P2）。
    ///
    /// 引き受けると列挙されるのはそのフォルダーの中身で、`undelete` verb を持たない＝復元
    /// できない——**再帰しない設計で防いだはずの「押せるのに実らない」を、基点を下げる経路から
    /// 作ってしまう**。引き受けなければ「この場所では検索できません」のトーストへ落ちる。
    ///
    /// この形自体は現状シェルが解決せず生成もされない（#1604 の実測）ので、**いま塞いでいるのは
    /// 到達可能な穴ではなく将来の素通し**。文脈の述語（`is_recycle_bin()`）も #1604 でルート
    /// 一致へ揃えたため、ここは 2 つの述語が食い違わないことも併せて固定する。
    #[test]
    fn recycle_bin_backend_rejects_a_base_below_the_bin_root() {
        let backend = RecycleBinSearchBackend::new(stub_resolver(None), no_tags());
        let q = SearchQuery::new("x");
        let below = VirtualPath::from_shell(format!(r"{RECYCLE_BIN_PARSING_NAME}\DeletedFolder"));
        assert!(
            !below.is_recycle_bin(),
            "配下は文脈としてもごみ箱ではない（#1604 で揃えた）"
        );
        assert!(!backend.supports(&below, &q));
        // レジストリ全体でも誰も引き受けない。
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        assert!(backends.iter().all(|b| !b.supports(&below, &q)));
    }

    /// 引き受けるのは**シェル名前空間としての**ごみ箱だけで、`VirtualPath::is_recycle_bin` の
    /// 透過（#1586 の導線判定）には乗らない。
    ///
    /// 入れ子の `search://search://shell://…` は手打ちでしか作れない（`search_target` は基点を
    /// 引き継ぐので入れ子にならない）が、ここで引き受けてしまうと `to_fs_path()` が
    /// `search://…` を返し、基底の解決が [`AppError::InvalidPath`]（モーダル）で落ちる。
    /// 引き受けなければ全バックエンドを素通りして「この場所では検索できません」のトーストになる。
    #[test]
    fn recycle_bin_backend_does_not_claim_a_nested_search_over_the_bin() {
        let backend = RecycleBinSearchBackend::new(stub_resolver(None), no_tags());
        let nested = VirtualPath::Search {
            base: Box::new(recycle_bin_base()),
            query: Box::new(SearchQuery::new("inner")),
        };
        assert!(
            nested.is_recycle_bin(),
            "文脈としてはごみ箱（この前提が崩れると本テストは無意味）"
        );
        assert!(
            !backend.supports(&nested, &SearchQuery::new("outer")),
            "基点まで透過する述語で引き受けると、解析名でない値をシェルへ渡すことになる"
        );
        // レジストリ全体でも誰も引き受けない＝`SearchUnsupported` のトーストへ落ちる。
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        assert!(
            backends
                .iter()
                .all(|b| !b.supports(&nested, &SearchQuery::new("outer")))
        );
    }

    /// レジストリはごみ箱基底をこのバックエンドで受ける。**#1586 の実態はここ**——登録前は
    /// どのバックエンドも `Shell` を引き受けず、検索そのものが「この場所では検索できません」で
    /// 終わっていた（＝結果一覧が出ないので、導線の判定を直しても届かない）。
    #[test]
    fn registry_routes_the_recycle_bin_to_the_recycle_bin_backend() {
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        let base = recycle_bin_base();
        let q = SearchQuery::new("x");
        let hit = backends
            .iter()
            .position(|b| b.supports(&base, &q))
            .expect("ごみ箱基底を引き受けるバックエンドが登録されているべき");
        // 既存の 2 つ（クラウド・再帰走査）はどちらもごみ箱を引き受けない。先頭一致で
        // 選ばれたのが専用バックエンドであることを、後続が全て非対応であることで固定する。
        assert!(
            backends[hit + 1..].iter().all(|b| !b.supports(&base, &q)),
            "ごみ箱を引き受けるバックエンドは 1 つだけであるべき"
        );
        // 逆向き: 絶対ローカル基底がごみ箱バックエンドに先取りされていない（先頭に積んだので
        // 順序を誤ると通常の検索がすべてシェル越しになる）。
        assert!(!backends[hit].supports(&abs_local_base(), &q));
    }

    /// 平坦な列挙で答えを出せる条件なら、基底 FS の検索能力へ回す。
    ///
    /// 観測点は**起点として渡るパスがシェルの解析名であること**。ここが `search://…` や
    /// 正規 URL になると `SHCreateItemFromParsingName` が解決できず、型は通るのに 0 件になる。
    #[test]
    fn recycle_bin_backend_searches_the_bin_flat_through_the_shell() {
        let mock = RecycleBinMock::new(
            true,
            vec![
                bin_item("report.txt", "$R0AK2OO.txt"),
                bin_item("memo.txt", "$R0EJWML.txt"),
            ],
        );
        let backend = RecycleBinSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&recycle_bin_base(), &SearchQuery::new("report"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.txt"]);

        let searched = mock.searched.lock().unwrap();
        assert_eq!(searched.len(), 1, "ごみ箱を 1 度だけ列挙するべき");
        assert_eq!(searched[0], PathBuf::from(RECYCLE_BIN_PARSING_NAME));

        // 結果の `path` は難読化された実体パスのまま——復元（`undelete` verb）はこの形を取る。
        assert_eq!(
            items[0].path,
            PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R0AK2OO.txt")
        );
    }

    /// 引き受けられない条件（`content:` / `empty:folders`）は、**再帰走査へ落とさず**理由を返す。
    ///
    /// クラウド（[`CloudSearchBackend`]）は走査という代替手段があるので落とすが、ごみ箱には
    /// それが無い。黙って引き受けると、条件を満たすと確認できない項目を `SearchMatcher` が
    /// 全件落とし、**エラーもなく 0 件**になる。
    ///
    /// 条件は**実際に非対応であり続けるもの**を使う。`after:` は #1571 で引き受ける側へ移った
    /// ので、ここに残すと `capable=false` という実装があり得ない組み合わせを固定することになる。
    #[test]
    fn recycle_bin_backend_reports_conditions_it_cannot_answer() {
        let mock = RecycleBinMock::new(false, vec![bin_item("report.txt", "$R0AK2OO.txt")]);
        let backend = RecycleBinSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let result = backend.create(
            &recycle_bin_base(),
            &SearchQuery::parse_omnibar_text("report content:needle"),
        );
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
        assert!(
            mock.searched.lock().unwrap().is_empty() && mock.listed.lock().unwrap().is_empty(),
            "非対応と宣言した基底を走査で舐め直してはいけない"
        );
    }

    /// 検索結果の FS が**シェル操作の能力を見せる**こと（#1586 の導線の実行側）。
    ///
    /// 復元（`FileOperationController::handle_restore_items`）は**現在地の FS**へ
    /// `as_shell_actionable()` を尋ねる。ここが `None` だと、メニューに「元に戻す」が出ても
    /// 押した瞬間に何も起きない——#1326 が潰した「押せるのに実らない」の再来になる。
    #[test]
    fn recycle_bin_search_results_expose_shell_actions_for_restore() {
        let mock = RecycleBinMock::new(true, vec![bin_item("report.txt", "$R0AK2OO.txt")]);
        let backend = RecycleBinSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let search_fs = backend
            .create(&recycle_bin_base(), &SearchQuery::new("report"))
            .unwrap();
        assert!(
            search_fs.as_shell_actionable().is_some(),
            "検索結果からも復元できるよう、シェル操作の能力を基底へ委譲すべき"
        );
    }

    // ─── 外部索引（Everything, #651）─────────────────────────────────────────

    /// テスト用の [`SearchIndex`]。`covers` / `hits` / `fail` を固定できる。
    struct FakeIndex {
        covers: bool,
        hits: Vec<FileItem>,
        fail: bool,
        searched: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl SearchIndex for FakeIndex {
        fn supports_query(&self, _query: &SearchQuery) -> bool {
            true
        }

        fn covers(&self, _base: &Path, _cancel: Option<&AtomicBool>) -> bool {
            self.covers
        }

        fn search(
            &self,
            _base: &Path,
            _query: &SearchQuery,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            if self.fail {
                return Err(AppError::SearchUnsupported(ErrorDetail::key(
                    "search-everything-no-reply",
                )));
            }
            self.searched
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if !self.hits.is_empty() {
                sink.push_batch(self.hits.clone());
            }
            Ok(())
        }
    }

    /// 基底の絶対性・非ローカル種別・索引で表せない条件が可否に効く（設定のスイッチは効かない）。
    /// `content:` の非対応は索引の構文（[`EverythingIndex::supports_query`]）が実際に持つ
    /// 判定なので、常に真を返す `FakeIndex` ではなく実装を使う。**IPC は打たない**
    /// ——`supports` は `supports_query` しか呼ばず、`covers`/`search` に触れない。
    #[test]
    fn everything_backend_supports_only_absolute_local_bases_with_representable_conditions() {
        let backend = EverythingSearchBackend::new(
            Arc::new(EverythingIndex),
            Arc::new(LocalFileSystem::new()),
            no_tags(),
            SearchIndexToggle::default(),
        );
        let q = SearchQuery::new("report");

        assert!(backend.supports(&abs_local_base(), &q));

        // 相対パス（CWD 依存）は非対応。
        assert!(!backend.supports(&VirtualPath::Physical(PathBuf::from("rel")), &q));
        // 疑似ルート（`is_absolute()` が false）は非対応。
        assert!(!backend.supports(
            &VirtualPath::Physical(PathBuf::from("onedrive-root://")),
            &q
        ));
        // クラウド基底は非対応。
        assert!(!backend.supports(&gdrive_root(), &q));
        // シェル名前空間は非対応。
        assert!(!backend.supports(
            &VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()),
            &q
        ));
        // 索引で表せない条件（`content:`）は非対応。
        assert!(!backend.supports(
            &abs_local_base(),
            &SearchQuery::parse_omnibar_text("content:x")
        ));
        // 設定のスイッチは `supports` では見ない（引き受けたうえで列挙時に走査へ倒す。
        // `a_disabled_toggle_makes_an_existing_search_fs_walk_on_the_next_listing`）。ここで
        // 見ると、オフの間に開いたタブが走査バックエンドで固まり、オンに戻しても索引を使わない。
        let disabled_backend = EverythingSearchBackend::new(
            Arc::new(FakeIndex {
                covers: true,
                hits: Vec::new(),
                fail: false,
                searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
            Arc::new(LocalFileSystem::new()),
            no_tags(),
            SearchIndexToggle::new(false),
        );
        assert!(disabled_backend.supports(&abs_local_base(), &q));
    }

    /// 索引が基点を答えられなければ、`SearchFileSystem` 自前の再帰走査へその場で落ちる。
    #[test]
    fn an_index_that_does_not_cover_the_base_falls_back_to_walk() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("report.txt"), b"x").unwrap();
        fs::create_dir(temp.path().join("sub")).unwrap();
        fs::write(temp.path().join("sub").join("report2.txt"), b"x").unwrap();

        let searched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let index = Arc::new(FakeIndex {
            covers: false,
            hits: Vec::new(),
            fail: false,
            searched: searched.clone(),
        });
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(temp.path().to_path_buf()),
            SearchQuery::new("report"),
            index,
            SearchIndexToggle::default(),
        );
        assert_eq!(found_names(&search_fs), vec!["report.txt", "report2.txt"]);
        assert_eq!(
            searched.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "索引が基点を答えられないときは索引の search を呼んではいけない"
        );
    }

    /// 設定のスイッチは**列挙のたびに**見る。開いたままの検索タブは同じ `SearchFileSystem` を
    /// 再列挙するので、生成時にだけ見ると設定を切った後もそのタブは索引を使い続ける
    /// （PR#2096 のレビュー指摘）。
    #[test]
    fn a_disabled_toggle_makes_an_existing_search_fs_walk_on_the_next_listing() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("report-on-disk.txt"), b"x").unwrap();
        let base = temp.path().to_path_buf();
        // 索引はディスクに無い行を返す＝どちらの集め方が使われたかが名前で分かる。
        let searched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let index = Arc::new(FakeIndex {
            covers: true,
            hits: vec![cloud_item(
                "report-from-index.txt",
                base.join("report-from-index.txt")
                    .to_string_lossy()
                    .as_ref(),
                false,
            )],
            fail: false,
            searched: searched.clone(),
        });
        let toggle = SearchIndexToggle::new(true);
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base),
            SearchQuery::new("report"),
            index,
            toggle.clone(),
        );
        assert_eq!(found_names(&search_fs), vec!["report-from-index.txt"]);
        assert_eq!(searched.load(std::sync::atomic::Ordering::Relaxed), 1);

        toggle.set(false);
        assert_eq!(
            found_names(&search_fs),
            vec!["report-on-disk.txt"],
            "切った後の再列挙は走査でなければならない"
        );
        assert_eq!(
            searched.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "切った後は索引に聞かない"
        );

        toggle.set(true);
        assert_eq!(found_names(&search_fs), vec!["report-from-index.txt"]);
    }

    /// 索引が返した行も、他の集め方（サーバーサイド検索）と同じくメタデータ条件で再照合する。
    #[test]
    fn index_results_are_rechecked_against_metadata_conditions() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        let index = Arc::new(FakeIndex {
            covers: true,
            hits: vec![
                cloud_item(
                    "report.txt",
                    base.join("report.txt").to_string_lossy().as_ref(),
                    false,
                ),
                cloud_item(
                    "other.txt",
                    base.join("other.txt").to_string_lossy().as_ref(),
                    false,
                ),
            ],
            fail: false,
            searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base),
            SearchQuery::new("report"),
            index,
            SearchIndexToggle::default(),
        );
        assert_eq!(found_names(&search_fs), vec!["report.txt"]);
    }

    /// 途中で返信が途絶えたら、既に流した行があるので走査へは落とさずエラーとして見せる
    /// （落とすと同じ行が二重に出る）。
    #[test]
    fn an_index_that_stops_replying_surfaces_the_error_instead_of_walking() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("report.txt"), b"x").unwrap();

        let index = Arc::new(FakeIndex {
            covers: true,
            hits: Vec::new(),
            fail: true,
            searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(temp.path().to_path_buf()),
            SearchQuery::new("report"),
            index,
            SearchIndexToggle::default(),
        );
        let mut sink = VecSink::default();
        let result = search_fs.list_directory(&search_url(), &mut sink, None);
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
        assert!(
            sink.items.is_empty(),
            "エラーになったときは走査へ落とさず、行を二重に出してはいけない"
        );
    }

    // ─── 複数フォルダー基点検索（`in:`, #1400）─────────────────────────────

    #[test]
    fn multiple_roots_find_items_in_each_root() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        for sub in ["a", "b", "c"] {
            fs::create_dir(base.join(sub)).unwrap();
            fs::write(base.join(sub).join("x.txt"), b"x").unwrap();
        }
        fs::write(base.join("x.txt"), b"x").unwrap();

        let fs_multi = make_multi_root_fs(base, "x in:a;b");
        assert_eq!(
            found_locations(&fs_multi),
            vec![
                ("x.txt".to_string(), Some("a".to_string())),
                ("x.txt".to_string(), Some("b".to_string())),
            ],
            "a と b だけが起点になり、c と base 直下は出ないべき"
        );
    }

    #[test]
    fn roots_under_the_base_carry_the_relative_location() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("a").join("sub")).unwrap();
        fs::write(base.join("a").join("sub").join("report.txt"), b"x").unwrap();

        let fs_in = make_multi_root_fs(base, r"report in:a\sub");
        let items = collect_directory(&fs_in, &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        let loc = items[0].relative_dir.as_ref().expect("所在を持つ");
        assert_eq!(loc.display(), r"a\sub");
    }

    #[test]
    fn a_root_outside_the_base_is_prefixed_by_drive_and_folders() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("report.txt"), b"x").unwrap();

        let text = format!("report in:{}", outside.path().display());
        let fs_in = make_multi_root_fs(base, &text);
        let items = collect_directory(&fs_in, &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        let loc = items[0].relative_dir.as_ref().expect("所在を持つ");
        let first_seg = loc.segments().first().expect("先頭セグメントがあるべき");
        assert_eq!(
            first_seg.len(),
            1,
            "先頭はドライブ文字 1 字であるべき（`:` を含まない）: {first_seg}"
        );
        assert!(!first_seg.contains(':'));
        assert_eq!(
            loc.location().map(|l| l.to_fs_path()),
            Some(outside.path().to_path_buf()),
            "所在の正規ロケーションは起点そのもの"
        );
    }

    #[test]
    fn overlapping_roots_do_not_duplicate() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("a").join("sub")).unwrap();
        fs::write(base.join("a").join("item1.txt"), b"x").unwrap();
        fs::write(base.join("a").join("sub").join("item2.txt"), b"x").unwrap();

        // 親を後に書いても（セルフレビュー high）同じ——子を先に残すと親の走査が
        // `a\sub` 配下をもう一度拾う。
        for text in [r"item in:a;a\sub", r"item in:a\sub;a"] {
            let fs_in = make_multi_root_fs(base, text);
            assert_eq!(
                found_names(&fs_in),
                vec!["item1.txt", "item2.txt"],
                "重なる起点は 1 つに畳まれ、配下の項目が重複して出てはいけない: {text}"
            );
        }
    }

    /// UNC の起点は頭を `server` と `share` の 2 段に置き換える（`\\` や `:` を段に入れない）。
    #[test]
    fn a_unc_root_is_prefixed_by_server_and_share() {
        let base = VirtualPath::Physical(PathBuf::from(r"C:\work"));
        let query = SearchQuery::parse_omnibar_text(r"x in:\\nas\share\docs");
        let roots = local_search_roots(&base, &query).expect("UNC はローカル起点");
        assert_eq!(roots.len(), 1);
        let prefix = roots[0]
            .prefix
            .as_ref()
            .expect("基点の外なので前置きを持つ");
        let segments: Vec<&str> = prefix.segments().iter().map(|s| s.as_ref()).collect();
        assert_eq!(segments, vec!["nas", "share", "docs"]);
    }

    #[test]
    fn a_missing_root_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let fs_in = make_multi_root_fs(base, "report in:missing");
        let mut sink = VecSink::default();
        let result = fs_in.list_directory(&search_url(), &mut sink, None);
        assert!(
            result.is_err(),
            "存在しない起点の列挙失敗は 0 件と区別して伝播するべき"
        );
    }

    #[test]
    fn local_search_roots_rejects_urls() {
        let base = VirtualPath::Physical(PathBuf::from(r"C:\work"));
        let query = SearchQuery::parse_omnibar_text("report in:gdrive://x");
        let result = local_search_roots(&base, &query);
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
    }

    // ─── 除外パターン（`exclude:`, #1400）───────────────────────────────

    #[test]
    fn excluded_folder_is_not_descended() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("proj").join("node_modules")).unwrap();
        fs::write(base.join("proj").join("node_modules").join("lib.js"), b"x").unwrap();
        fs::create_dir(base.join("other")).unwrap();
        // ファイル（拡張子無し）の node_modules。dir_only の除外は効かず、結果に残るべき。
        fs::write(base.join("other").join("node_modules"), b"x").unwrap();

        let fs_ex = make_filtered_fs(base, "node_modules exclude:node_modules/");
        assert_eq!(
            found_names(&fs_ex),
            vec!["node_modules"],
            "フォルダーは除外されその配下も出ない。同名のファイルは出る"
        );
    }

    #[test]
    fn excluded_file_names_are_not_listed() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::write(base.join("report.tmp"), b"x").unwrap();

        let fs_ex = make_filtered_fs(base, "report exclude:*.tmp");
        assert_eq!(found_names(&fs_ex), vec!["report.txt"]);
    }

    #[test]
    fn excluded_content_keeps_a_folder_non_empty() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("cache")).unwrap();
        fs::write(base.join("cache").join("x.tmp"), b"x").unwrap();

        let fs_ex = make_filtered_fs(base, "empty:folders exclude:*.tmp");
        assert!(
            found_names(&fs_ex).is_empty(),
            "除外した中身を持つフォルダーは、除外後は空でも「空フォルダー」に出してはいけない \
             （安全側: 削除候補に挙げない）"
        );
    }

    #[test]
    fn index_results_are_excluded_by_ancestor_segments_and_prefixed() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let root_a = base.join("a");
        fs::create_dir_all(&root_a).unwrap();

        let prefix = RelativeLocation::new(vec![Arc::from("a")], LOCAL_LOCATION_SEPARATOR)
            .unwrap()
            .with_location(Some(VirtualPath::Physical(root_a.clone())));

        let kept = cloud_item(
            "item-keep.txt",
            root_a.join("item-keep.txt").to_string_lossy().as_ref(),
            false,
        );
        let mut dropped = cloud_item(
            "item-drop.txt",
            root_a
                .join("node_modules")
                .join("item-drop.txt")
                .to_string_lossy()
                .as_ref(),
            false,
        );
        dropped.relative_dir =
            RelativeLocation::new(vec![Arc::from("node_modules")], LOCAL_LOCATION_SEPARATOR);

        let index = Arc::new(FakeIndex {
            covers: true,
            hits: vec![kept, dropped],
            fail: false,
            searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::parse_omnibar_text("item exclude:node_modules/"),
            index,
            SearchIndexToggle::default(),
        )
        .with_roots(vec![SearchRoot {
            path: root_a,
            prefix: Some(prefix),
        }]);

        assert_eq!(
            found_locations(&search_fs),
            vec![("item-keep.txt".to_string(), Some("a".to_string()))],
            "祖先セグメントに一致する行は落ち、残った行の所在は起点の prefix の下になる"
        );
    }

    // ─── クラウド／ごみ箱バックエンドと in: / exclude:（#1400）───────────────

    #[test]
    fn cloud_backend_refuses_in() {
        let backend = CloudSearchBackend::new(stub_resolver(None), no_tags());
        let result = backend.create(
            &dropbox_base(),
            &SearchQuery::parse_omnibar_text("report in:sub"),
        );
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
    }

    #[test]
    fn cloud_backend_does_not_use_server_search_with_exclude() {
        let mock = SearchableMock::new(
            true,
            vec![cloud_item(
                "report.txt",
                "https://www.dropbox.com/home/Work/report.txt",
                false,
            )],
        );
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let query = SearchQuery::parse_omnibar_text("report exclude:*.tmp");
        let search_fs = backend.create(&dropbox_base(), &query).unwrap();
        collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        assert!(
            mock.searched.lock().unwrap().is_empty(),
            "exclude: 併用ではサーバーサイド検索を使ってはいけない（祖先を確かめられない）"
        );
    }

    #[test]
    fn cloud_backend_refuses_exclude_with_content() {
        let mock = SearchableMock::walkable(vec![]);
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let result = backend.create(
            &dropbox_base(),
            &SearchQuery::parse_omnibar_text("report exclude:*.tmp content:needle"),
        );
        let expected = ErrorDetail::key("search-unsupported-cloud-exclude-content");
        match result {
            Err(AppError::SearchUnsupported(detail)) => assert_eq!(
                detail, expected,
                "exclude と content の併用は専用の理由で断るべき（cloud-content と取り違えない）"
            ),
            other => panic!("got {:?}", other.err()),
        }
    }

    #[test]
    fn recycle_backend_refuses_in() {
        let backend = RecycleBinSearchBackend::new(stub_resolver(None), no_tags());
        let result = backend.create(
            &recycle_bin_base(),
            &SearchQuery::parse_omnibar_text("report in:sub"),
        );
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
    }

    // ─── ライブ検索の追従（`rematch`, #2250 M2）─────────────────────────────

    use crate::domain::live_search::LiveSearchChange;

    #[test]
    fn rematch_adds_a_matching_file_with_its_location() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs
            .as_live_search()
            .expect("ローカル走査検索は追従対象");

        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("sub\\x.txt".to_string())],
                None,
                None,
            )
            .unwrap();
        assert_eq!(changes.len(), 1);
        let LiveSearchChange::Upsert(item) = &changes[0] else {
            panic!("got {:?}", changes);
        };
        assert_eq!(item.path, base.join("sub").join("x.txt"));

        // walk と同じ所在（`relative_dir`）を導出すること。
        let listed = collect_directory(&search_fs, &search_url()).unwrap();
        let expected = listed
            .iter()
            .find(|i| i.name == "x.txt")
            .unwrap()
            .relative_dir
            .as_ref()
            .unwrap();
        let got = item.relative_dir.as_ref().unwrap();
        assert_eq!(got.display(), expected.display());
        assert_eq!(
            got.location().map(|l| l.to_fs_path()),
            expected.location().map(|l| l.to_fs_path())
        );
    }

    #[test]
    fn rematch_drops_a_file_that_stops_matching() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // ".txt" 拡張子は "x" を含んでしまうため、条件外を作るには拡張子ごと変える。
        fs::write(base.join("z.dat"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(base, &[FsEvent::Modified("z.dat".to_string())], None, None)
            .unwrap();
        assert_eq!(changes.len(), 1);
        match &changes[0] {
            LiveSearchChange::Remove { path, subtree } => {
                assert_eq!(path, &base.join("z.dat"));
                assert!(!subtree, "項目自身の不一致は subtree を巻き込まない");
            }
            other => panic!("got {:?}", other),
        }
    }

    #[test]
    fn rematch_removes_a_gone_path_with_its_subtree() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[
                    FsEvent::Added("gone-x.txt".to_string()),
                    FsEvent::Removed("also-gone.txt".to_string()),
                ],
                None,
                None,
            )
            .unwrap();
        assert_eq!(changes.len(), 2);
        for change in &changes {
            match change {
                LiveSearchChange::Remove { subtree, .. } => {
                    assert!(subtree, "消えたパスは配下ごと除くべき")
                }
                other => panic!("got {:?}", other),
            }
        }
    }

    #[test]
    fn rematch_walks_a_moved_in_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("d").join("e")).unwrap();
        fs::write(base.join("d").join("e").join("x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(base, &[FsEvent::Added("d".to_string())], None, None)
            .unwrap();

        let upserted: Vec<&FileItem> = changes
            .iter()
            .filter_map(|c| match c {
                LiveSearchChange::Upsert(item) => Some(item),
                _ => None,
            })
            .collect();
        let found = upserted
            .iter()
            .find(|i| i.name == "x.txt")
            .expect("配下の x.txt が Upsert されるべき");
        assert_eq!(
            found.relative_dir.as_ref().map(|r| r.display()),
            Some("d\\e")
        );
    }

    #[test]
    fn rematch_does_not_descend_on_modified_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("d").join("e")).unwrap();
        fs::write(base.join("d").join("e").join("x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(base, &[FsEvent::Modified("d".to_string())], None, None)
            .unwrap();

        assert!(
            !changes
                .iter()
                .any(|c| matches!(c, LiveSearchChange::Upsert(item) if item.name == "x.txt")),
            "Modified ではフォルダーの配下へ降りてはいけない: {:?}",
            changes
        );
    }

    #[test]
    fn rematch_ignores_paths_under_excluded_ancestors() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("skip")).unwrap();
        fs::write(base.join("skip").join("x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x exclude:skip/");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("skip\\x.txt".to_string())],
                None,
                None,
            )
            .unwrap();
        assert_eq!(changes.len(), 1);
        match &changes[0] {
            LiveSearchChange::Remove { path, subtree } => {
                assert_eq!(path, &base.join("skip").join("x.txt"));
                assert!(subtree);
            }
            other => panic!("got {:?}", other),
        }
    }

    #[test]
    fn rematch_prefixes_an_in_root_outside_the_base() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("report-existing.txt"), b"x").unwrap();
        fs::write(outside.path().join("report-new.txt"), b"x").unwrap();

        let text = format!("report in:{}", outside.path().display());
        let search_fs = make_multi_root_fs(base, &text);
        let live = search_fs
            .as_live_search()
            .expect("ローカル基点 + 走査は追従対象");
        assert_eq!(live.watch_roots(), vec![outside.path().to_path_buf()]);

        let changes = live
            .rematch(
                outside.path(),
                &[FsEvent::Added("report-new.txt".to_string())],
                None,
                None,
            )
            .unwrap();
        let LiveSearchChange::Upsert(item) = &changes[0] else {
            panic!("got {:?}", changes);
        };

        // 既存項目の list_directory 結果の所在（prefix 付き）と一致すること。
        let listed = collect_directory(&search_fs, &search_url()).unwrap();
        let expected = listed[0].relative_dir.as_ref().unwrap();
        assert_eq!(
            item.relative_dir.as_ref().unwrap().display(),
            expected.display()
        );
    }

    #[test]
    fn rematch_renamed_removes_old_and_matches_new() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("new-x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Renamed {
                    old_name: "old-x.txt".to_string(),
                    new_name: "new-x.txt".to_string(),
                }],
                None,
                None,
            )
            .unwrap();
        assert_eq!(changes.len(), 2);
        match &changes[0] {
            LiveSearchChange::Remove { path, subtree } => {
                assert_eq!(path, &base.join("old-x.txt"));
                assert!(subtree);
            }
            other => panic!("got {:?}", other),
        }
        match &changes[1] {
            LiveSearchChange::Upsert(item) => assert_eq!(item.path, base.join("new-x.txt")),
            other => panic!("got {:?}", other),
        }
    }

    #[test]
    fn empty_folder_search_is_not_live() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let search_fs = make_filtered_fs(base, "empty:folders");
        assert!(search_fs.as_live_search().is_none());
    }

    #[test]
    fn server_search_is_not_live() {
        let mock = SearchableMock::new(true, vec![]);
        let search_fs =
            SearchFileSystem::with_server_search(mock, dropbox_base(), SearchQuery::new("x"));
        assert!(search_fs.as_live_search().is_none());
    }

    #[test]
    fn walk_search_over_local_fs_is_live_with_its_roots() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("a")).unwrap();
        fs::create_dir_all(base.join("b")).unwrap();

        let search_fs = make_multi_root_fs(base, "x in:a;b");
        let live = search_fs
            .as_live_search()
            .expect("ローカル走査 + in: は追従対象");
        let mut roots = live.watch_roots();
        roots.sort();
        let mut expected = vec![base.join("a"), base.join("b")];
        expected.sort();
        assert_eq!(roots, expected);
    }

    /// 平坦化表示（flatten だけの条件、#1424）も追従対象で、足されたフォルダーは配下ごと
    /// 結果へ入る（条件が空と同じ扱いで外されると、平坦化表示だけが黙って追従しなくなる）。
    #[test]
    fn flatten_only_search_is_live_and_descends_into_an_added_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("new")).unwrap();
        fs::write(base.join("new").join("c.txt"), b"x").unwrap();

        let search_fs = SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        );
        let live = search_fs.as_live_search().expect("平坦化表示は追従対象");
        let changes = live
            .rematch(base, &[FsEvent::Added("new".to_string())], None, None)
            .unwrap();
        let mut names: Vec<String> = changes
            .iter()
            .filter_map(|c| match c {
                LiveSearchChange::Upsert(item) => Some(item.name.clone()),
                _ => None,
            })
            .collect();
        names.sort();
        assert_eq!(names, vec!["c.txt", "new"]);
    }

    /// 取り消し印が立っていれば、イベントを 1 件も stat せずに取り消しで返る（#2250）。
    /// 再照合は同じペインの差分適用の引換券を握っているので、検索を離れたら止まる必要がある。
    #[test]
    fn rematch_stops_when_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("x.txt"), b"hi").unwrap();
        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let cancel = AtomicBool::new(true);

        let result = live.rematch(
            base,
            &[FsEvent::Added("x.txt".to_string())],
            None,
            Some(&cancel),
        );

        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "取り消し済みの再照合は OperationCancelled で返るべき"
        );
    }

    // ─── 表示から落ちるフォルダーの配下（#2338）──────────────────────────────

    /// 表示の規則を持つ受け取り先（一覧の `StreamingSink` の代わり）。行を `admits` で落とし、
    /// [`ListingSink::visibility`] で規則を FS へ渡す。
    struct VisibleSink {
        items: Vec<FileItem>,
        visibility: VisibilityFilter,
    }

    impl ListingSink for VisibleSink {
        fn push_batch(&mut self, mut items: Vec<FileItem>) {
            items.retain(|i| self.visibility.admits(i));
            self.items.extend(items);
        }
        fn visibility(&self) -> Option<&VisibilityFilter> {
            Some(&self.visibility)
        }
    }

    fn visibility(show_hidden: bool, hide: Option<&str>) -> VisibilityFilter {
        VisibilityFilter {
            show_hidden,
            hide: hide.and_then(|m| {
                crate::domain::name_matcher::NameMatcher::parse_masks(m).map(Arc::new)
            }),
        }
    }

    /// 規則つきの受け取り先へ列挙し、項目名を昇順で返す。
    fn visible_names(search_fs: &SearchFileSystem, visibility: VisibilityFilter) -> Vec<String> {
        let mut sink = VisibleSink {
            items: Vec::new(),
            visibility,
        };
        search_fs
            .list_directory(&search_url(), &mut sink, None)
            .unwrap();
        let mut names: Vec<String> = sink.items.into_iter().map(|i| i.name).collect();
        names.sort();
        names
    }

    fn flatten_fs(base: &Path) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        )
    }

    /// 隠し属性のフォルダーの配下へは、受け取り先の規則が隠し項目を落とすときだけ降りない。
    ///
    /// 落ちる条件: 走査が規則を見ずに降りる（`b.txt` が出る）／隠し項目を表示する設定でも
    /// 降りない（`b.txt` が出ない）。
    #[test]
    fn walk_does_not_descend_into_a_hidden_folder_the_sink_hides() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("vis")).unwrap();
        fs::write(base.join("vis").join("a.txt"), b"x").unwrap();
        fs::create_dir(base.join("hid")).unwrap();
        fs::write(base.join("hid").join("b.txt"), b"x").unwrap();
        set_hidden(&base.join("hid"));

        let search_fs = flatten_fs(base);
        assert_eq!(
            visible_names(&search_fs, visibility(false, None)),
            vec!["a.txt", "vis"]
        );
        assert_eq!(
            visible_names(&search_fs, visibility(true, None)),
            vec!["a.txt", "b.txt", "hid", "vis"]
        );
    }

    /// 常時非表示パターンに当たるフォルダーの配下へも降りない（隠し項目の表示とは独立）。
    ///
    /// 落ちる条件: 走査がパターンを見ずに `.git` へ降りる。
    #[test]
    fn walk_does_not_descend_into_a_hide_pattern_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join(".git")).unwrap();
        fs::write(base.join(".git").join("c.txt"), b"x").unwrap();
        fs::write(base.join("a.txt"), b"x").unwrap();

        assert_eq!(
            visible_names(&flatten_fs(base), visibility(true, Some(".git"))),
            vec!["a.txt"]
        );
    }

    /// 表示から落ちるフォルダーは中身を確かめていないので、それを含む親を空フォルダー
    /// （#941）と言わない。
    ///
    /// 落ちる条件: 降りなかった隠しフォルダーを「空」と数え、`p` が削除候補に出る。
    #[test]
    fn a_hidden_subfolder_keeps_its_parent_out_of_empty_folders() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("p").join("hid")).unwrap();
        set_hidden(&base.join("p").join("hid"));

        let search_fs = make_filtered_fs(base, "empty:folders");
        assert!(
            visible_names(&search_fs, visibility(false, None)).is_empty(),
            "隠しフォルダーを含む p は空と言わない"
        );
    }

    /// `get_item` の回数を数えるローカル FS。
    struct CountingFs {
        inner: LocalFileSystem,
        stats: std::sync::atomic::AtomicUsize,
    }

    impl FileSystem for CountingFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.stats
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.get_item(path)
        }
    }

    /// 索引の行に、`base` から見た所在 `segments` を載せる。
    fn index_hit(base: &Path, segments: &[&str], name: &str) -> FileItem {
        let mut rel: Option<RelativeLocation> = None;
        let mut path = base.to_path_buf();
        for seg in segments {
            rel = RelativeLocation::child(rel.as_ref(), seg, '\\', None);
            path.push(seg);
        }
        FileItem::new(
            name.to_string(),
            path.join(name),
            FileType::File,
            1,
            None,
            0,
        )
        .with_relative_dir(rel)
    }

    /// 索引の行は祖先を辿らずに届くので、隠し属性の祖先・パターンに当たる祖先の配下を
    /// 祖先を確かめて落とす。祖先は 1 度だけ引き、隠し項目を表示する設定では引かない。
    ///
    /// 落ちる条件: 索引の行を祖先を見ずに通す／同じ祖先を行ごとに引く／表示する設定でも引く。
    #[test]
    fn index_hits_under_a_hidden_ancestor_are_dropped() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("hid").join("deep")).unwrap();
        fs::create_dir(base.join("vis")).unwrap();
        fs::create_dir(base.join(".git")).unwrap();
        set_hidden(&base.join("hid"));

        let hits = vec![
            index_hit(base, &["vis"], "a.txt"),
            index_hit(base, &["vis"], "a2.txt"),
            index_hit(base, &["hid"], "b.txt"),
            index_hit(base, &["hid", "deep"], "c.txt"),
            index_hit(base, &[".git"], "d.txt"),
        ];
        let counting = Arc::new(CountingFs {
            inner: LocalFileSystem::new(),
            stats: std::sync::atomic::AtomicUsize::new(0),
        });
        let search_fs = SearchFileSystem::with_index(
            counting.clone(),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
            Arc::new(FakeIndex {
                covers: true,
                hits,
                fail: false,
                searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
            SearchIndexToggle::default(),
        );

        assert_eq!(
            visible_names(&search_fs, visibility(false, Some(".git"))),
            vec!["a.txt", "a2.txt"]
        );
        // vis / hid の 2 段（vis は 2 行で 1 回）。hid\deep は hid で落ちるので引かず、.git は
        // 名前だけで落ちるので引かない。
        assert_eq!(
            counting.stats.load(std::sync::atomic::Ordering::Relaxed),
            2,
            "祖先は段ごとに 1 度だけ、名前で決まらない段だけ引く"
        );

        counting
            .stats
            .store(0, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            visible_names(&search_fs, visibility(true, Some(".git"))),
            vec!["a.txt", "a2.txt", "b.txt", "c.txt"]
        );
        assert_eq!(
            counting.stats.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "隠し項目を表示する設定では祖先の属性を引かない"
        );
    }

    /// サーバーサイド検索の行も、パターンに当たる祖先の配下を落とす（名前だけで判定する）。
    ///
    /// 落ちる条件: サーバーの行を祖先を見ずに通す。
    #[test]
    fn server_hits_under_a_hide_pattern_ancestor_are_dropped() {
        let located = |segments: &[&str], name: &str| {
            let mut rel: Option<RelativeLocation> = None;
            for seg in segments {
                rel = RelativeLocation::child(rel.as_ref(), seg, '/', None);
            }
            cloud_item(
                name,
                &format!("https://www.dropbox.com/home/Work/{name}"),
                false,
            )
            .with_relative_dir(rel)
        };
        let mock = SearchableMock::new(
            true,
            vec![
                located(&["src"], "report-a.txt"),
                located(&["repo", ".git"], "report-b.txt"),
            ],
        );
        let search_fs =
            SearchFileSystem::with_server_search(mock, dropbox_base(), SearchQuery::new("report"));
        assert_eq!(
            visible_names(&search_fs, visibility(false, Some(".git"))),
            vec!["report-a.txt"]
        );
    }

    /// 隠しフォルダーの中で起きた変更は、配下ごと除く変更になる。
    ///
    /// 落ちる条件: 再照合が祖先の隠し属性を見ずに `Upsert` する。
    #[test]
    fn rematch_removes_a_path_under_a_hidden_ancestor() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("hid")).unwrap();
        fs::write(base.join("hid").join("x.txt"), b"x").unwrap();
        set_hidden(&base.join("hid"));

        let search_fs = make_search_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("hid\\x.txt".to_string())],
                Some(&visibility(false, None)),
                None,
            )
            .unwrap();
        assert!(
            matches!(
                changes.as_slice(),
                [LiveSearchChange::Remove { path, subtree: true }]
                    if path == &base.join("hid").join("x.txt")
            ),
            "{changes:?}"
        );

        // 規則が隠し項目を表示するなら通常どおり出す。
        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("hid\\x.txt".to_string())],
                Some(&visibility(true, None)),
                None,
            )
            .unwrap();
        assert!(
            matches!(changes.as_slice(), [LiveSearchChange::Upsert(item)] if item.name == "x.txt"),
            "{changes:?}"
        );
    }

    /// フォルダーに隠し属性が付いた（`Modified`）ら、それまで出ていた配下ごと除く。
    ///
    /// 落ちる条件: 条件に一致しない項目として自身の行だけを除き、配下が残る。
    #[test]
    fn rematch_removes_the_subtree_of_a_folder_that_became_hidden() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("dir")).unwrap();
        set_hidden(&base.join("dir"));

        let search_fs = flatten_fs(base);
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Modified("dir".to_string())],
                Some(&visibility(false, None)),
                None,
            )
            .unwrap();
        assert!(
            matches!(
                changes.as_slice(),
                [LiveSearchChange::Remove { path, subtree: true }] if path == &base.join("dir")
            ),
            "{changes:?}"
        );
    }

    /// 持ち込まれたフォルダーの配下を辿るときも、表示から落ちるフォルダーへは降りない。
    ///
    /// 落ちる条件: 持ち込み時の走査に規則が渡らず、`moved\hid\b.txt` が `Upsert` される。
    #[test]
    fn rematch_walk_into_an_added_folder_prunes_hidden_subfolders() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("moved").join("hid")).unwrap();
        fs::write(base.join("moved").join("a.txt"), b"x").unwrap();
        fs::write(base.join("moved").join("hid").join("b.txt"), b"x").unwrap();
        set_hidden(&base.join("moved").join("hid"));

        let search_fs = flatten_fs(base);
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("moved".to_string())],
                Some(&visibility(false, None)),
                None,
            )
            .unwrap();
        let upserted: Vec<String> = changes
            .iter()
            .filter_map(|c| match c {
                LiveSearchChange::Upsert(item) => Some(item.name.clone()),
                LiveSearchChange::Remove { .. } => None,
            })
            .collect();
        assert!(
            !upserted.contains(&"b.txt".to_string()),
            "隠しフォルダーの配下を持ち込んではいけない: {upserted:?}"
        );
        assert!(upserted.contains(&"a.txt".to_string()), "{upserted:?}");
    }
}
