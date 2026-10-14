//! タグの横断集約（`tag://{id}`）を供給する読み取り専用の疑似 FS（#1318）。
//!
//! ツリーの「タグ」セクションからタグを選ぶと、そのタグが付いた**あらゆる場所の実体**が
//! 1 つの一覧に並ぶ。付与表（[`TagManager`]）が持つのはアイテムの正規 URL（#1317）なので、
//! ここはそれを [`VirtualPath::from_string`] で復元し、**項目ごとに出所 FS を解決して**
//! `get_item` で実体を引く。
//!
//! # `pinned://` との違い
//!
//! 「タグ」セクション見出し（`tag://`）そのものは `pinned://` と同型で、
//! [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) に
//! [`build_tag_children`] を注げば済む。違うのは**その子**——ピンの子は行き先が実体
//! フォルダーで終わるが、タグの子は `tag://{id}` という**もう 1 段の合成ビュー**になる。
//! この 1 段のために本モジュールがある。
//!
//! また `build_pinned_children` は全項目を `FileType::Directory` 固定・サイズ 0 で返す
//! （ピンはフォルダーだけなので成り立つ）。タグはファイルが主対象なので、種別・サイズ・
//! 日時を実体から埋めなければ一覧として使えない。**保存はしない**——`tags.toml` に写した
//! 値は別プロセスの更新で古くなり、画面が嘘をつく。そもそも「実体が消えたキーは列挙から
//! 落とす」という要件が `get_item` を要求するので、写しても往復は減らない。
//!
//! # path 引数のディスパッチ規約
//!
//! [`SearchFileSystem`](crate::infrastructure::search_filesystem) と同じ形をとる。渡された
//! パスが**自分の集約ロケーション**（`tag://{id}`）なら合成応答、それ以外（結果項目の実体
//! パス）は**その項目自身の FS へ委譲**する。委譲しないと「任意のパスに集約全体を返す」
//! ことになり、再帰列挙（`collect_directory`）が無限再帰する。
//!
//! 違いは委譲先で、あちらは基底 FS 1 つ、こちらは**パスごとに解決**する
//! （[`LocationFileSystemResolver`]）。タグの一覧はローカルとクラウドが同居する。
//!
//! # 能力アクセサを持たない理由
//!
//! `as_writable()` / `as_shell_actionable()` などは**引数にパスを取らない**。項目ごとに
//! FS が違う一覧では、どの FS の能力を返せばよいか決めようがない——先頭項目の FS を返せば、
//! 2 件目以降が黙って別の FS の実装で処理される。したがってすべて `None`（既定）にし、
//! 項目ごとの解決が要る操作は**呼び出し側で**行う:
//!
//! - コピー / 移動 … `is_cross_fs_listing` の経路（#1644）が項目ごとに FS を解決する。
//! - 開く（実行・外部オープン）… `FileExecuteController` が同じ判定で項目の FS を引く。
//! - 削除 … `DeleteJob` が項目ごとの出所 FS を受け、FS ごとに束ね直して消す（#1757）。
//!   対象の収集はコピー / 移動と同じ `selection_transfer_sources` の 1 か所。
//!
//! 集約ビュー「への」貼り付け・新規作成は、実体を持たない場所なので presentation 層が
//! 事前に拒否する（`has_real_dest`）。

use crate::application::tag_manager::TagManager;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink, RelativeLocation};
use crate::domain::fs_resolver::{LocationFileSystemResolver, ScopedLocationResolver};
use crate::domain::tag::{Tag, TagId, TagStore};
use crate::domain::virtual_path::{TAG_URL_PREFIX, VirtualPath, is_pseudo_root_path};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 「タグ」セクション見出しの疑似パス。スキーム接頭辞（domain の単一定義）そのもの。
///
/// `pinned://` 等と違って**別の綴りを作らない**のは、集約ロケーション `tag://{id}` と
/// 同じスキームで階層を表すため（詳細は [`TAG_URL_PREFIX`]）。
pub const TAG_ROOT_PATH: &str = TAG_URL_PREFIX;

/// 一度に sink へ流す件数。クラウドの項目は 1 件につき 1 往復かかるので、全件そろうまで
/// 待たずに届いた分から一覧へ出す（#533 のストリーミング列挙と同じ契約）。
const BATCH_SIZE: usize = 32;

/// 「タグ」セクション（`tag://`）直下の項目＝定義済みタグを表示順（作成順）で構築する。
///
/// 行き先は `tag://{id}`。**名前ではなく ID を載せる**のは、改名で行き先が変わらない
/// ようにするため（#1317 が付与表を ID 参照にしたのと同じ理由）——タブや履歴に残った
/// ロケーションが、タグを改名しただけで迷子にならない。
pub fn build_tag_children(store: &Option<Arc<TagManager>>) -> Vec<FileItem> {
    let Some(store) = store else {
        return Vec::new();
    };
    store
        .tags()
        .into_iter()
        .map(|tag| {
            let label = tag_label(&tag);
            FileItem::new(
                label,
                PathBuf::from(tag_location(&tag.id)),
                FileType::Directory,
                0,
                None,
                0,
            )
        })
        .collect()
}

/// タグ 1 件の集約ロケーション文字列（`tag://{id}`）。
fn tag_location(id: &TagId) -> String {
    format!("{TAG_URL_PREFIX}{id}")
}

/// タグを**場所・選択肢として出す面**の表示名（#1769）。一時タグなら
/// `tag-temporary-label`（`{ $name }（一時）`）を、そうでなければ素の名前を返す。
///
/// 通す面は [`build_tag_children`]（ツリーの「タグ」直下）と [`tag_display_name`]
/// （タブ名・パンくず経由）——タグを場所や選択肢として選ばせる箇所。**項目側の表示**
/// （バッジ・「タグ」列・インフォチップ、いずれも [`TagStore::tags_for`] /
/// [`TagStore::tags_for_item`] が返す [`Tag`] の `name` を直接使う）と `tag:` 検索
/// （`TagRule` の条件照合）は素の名前のまま——項目に何十個も並ぶ場所で毎回「（一時）」を
/// 付けると読みづらく、検索条件の一致にも一時かどうかは関係ないため。
pub fn tag_label(tag: &Tag) -> String {
    if tag.temporary {
        crate::fl!("tag-temporary-label", name = tag.name.as_str())
    } else {
        tag.name.clone()
    }
}

/// タグの**名前**を定義表から引く（#1318）。`tag://{id}` の URL は安定 ID しか持たないので、
/// 名前はここを通さないと出せない。
///
/// **名前を出す全経路がここを通る**——タブ名（[`tag_view_label`] 経由）・パンくず
/// （`breadcrumb::apply_tag_labels`）・ツリーのノード（[`build_tag_children`] が
/// `TagStore::tags()` から直に取る同じ値）。
///
/// 定義が見つからなければ ID へフォールバックする。開いたままタグを削除した場合に通る経路で、
/// 空文字を返さないのが要点（名前の無い項目は描画側で扱いに困る, #487）。
///
/// 一時タグ（#1769）は [`tag_label`] を通した表示名（`… （一時）`）を返す。
pub fn tag_display_name(store: Option<&TagManager>, id: &TagId) -> String {
    store
        .and_then(|s| s.tags().into_iter().find(|t| &t.id == id))
        .map(|t| tag_label(&t))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| id.to_string())
}

/// タグ集約ロケーションの**単独で意味が通る表示名**（`タグ: 作業中`）。
///
/// タブ名・`get_item` の名前に使う。**そこだけが「タグの中に居る」という文脈を自前で
/// 示す必要がある**——タブは 1 枚で場所を表すので、名前だけだと普通のフォルダーと区別が
/// 付かない。パンくずとツリーは親（「タグ」見出し）が文脈を出しているので、
/// [`tag_display_name`] の素の名前を使う（「タグ > タグ: 作業中」にしない）。
pub fn tag_view_label(store: Option<&TagManager>, id: &TagId) -> String {
    let name = tag_display_name(store, id);
    crate::fl!("tag-view-name", name = name.as_str())
}

/// 所在を遡るときのループ上限。パスの深さは実際にはこれよりずっと浅いので、効くのは
/// `parent()` が縮まない形を返す FS を将来足してしまったときだけ（保険）。
const MAX_LOCATION_DEPTH: usize = 256;

/// 「場所」列（#1303）の区切り文字を、その項目の出所で決める。
///
/// バックスラッシュの世界は物理パス・アーカイブ内部パス・シェル名前空間で、残り
/// （URL 系クラウド・SFTP / FTP / WebDAV / S3）は `/`。
fn location_separator(vpath: &VirtualPath) -> char {
    match vpath {
        VirtualPath::Physical(_) | VirtualPath::Archive { .. } | VirtualPath::Shell(_) => '\\',
        _ => '/',
    }
}

/// ロケーションが疑似ルートか——セクション見出し（`drives://` / `cloud://` / `tag://` …）と
/// サービスの疑似ルート（`onedrive-root://` / `sharepoint-root://` / `sharepoint-site://`）。
///
/// どちらも `Physical` にスキーム付きの文字列を入れた形で表され（#797）、判定は
/// [`is_pseudo_root_path`] の 1 つに乗る。**実体のある場所ではない**ので、所在を遡るのは
/// その 1 つ手前で止め、遡った先がここなら所在そのものを出さない。
fn is_section_root(vpath: &VirtualPath) -> bool {
    matches!(vpath, VirtualPath::Physical(p) if is_pseudo_root_path(p))
}

/// 所在を「割り戻せない頭」と「名前の列」へ分ける（#1772）。
///
/// **文字列を割らずに [`VirtualPath::parent`] / [`VirtualPath::file_name`] で遡る。** 名前に
/// 区切りを置ける FS（Google Drive はフォルダー名に `/` を置ける）でも境界を失わないのが
/// 要点で、これは `RelativeLocation::from_joined` にはできない（#1645）。
///
/// 遡りはセクション見出しの 1 つ手前で止め、そこを頭にする——ドライブルート `C:\`・
/// サーバールート `sftp://alice@host:22/`・SharePoint のライブラリルート。頭は区切りの 2 連
/// （`://`）を含みうるので割り戻せず、[`RelativeLocation::absolute`] の root として載せる。
fn decompose(location: &VirtualPath) -> (String, Vec<Arc<str>>) {
    let mut segments: Vec<Arc<str>> = Vec::new();
    let mut current = location.clone();
    for _ in 0..MAX_LOCATION_DEPTH {
        let Some(parent) = current.parent() else {
            break;
        };
        if is_section_root(&parent) {
            break;
        }
        let Some(name) = current.file_name() else {
            break;
        };
        segments.push(Arc::from(name.as_str()));
        current = parent;
    }
    segments.reverse();
    (current.address_bar_path(), segments)
}

/// 項目の「場所」＝親ロケーションの表示（#1303 / #1318）。導出できないものは `None`。
///
/// 検索結果の所在が**起点からの相対**なのに対し、タグ集約の所在は**絶対**になる。起点が
/// 無いのだから相対にしようがなく、`C:\work\docs` の `docs` だけを見せても、別ドライブの
/// 同名フォルダーと区別が付かない。
///
/// # 割り戻せない頭はセグメントの外へ置く（#1772）
///
/// [`RelativeLocation`] は**セグメント列を正**とし、表示はそこから区切りで連結して導く
/// （#1645。名前に区切りを置ける FS で階層再現の宛先を取り違えないための設計）。したがって
/// **連結で元へ戻らない表記はセグメントにできない**——URL 形式の `sftp://host/…` は `://` が
/// 区切りの 2 連なので、割ると空セグメントが落ちて `sftp:/host/…` に化ける。ローカルの
/// `C:` や UNC の `\\server\share` も同じで、これらは「フォルダー名」ではない。
///
/// そこで**割らずに [`decompose`] で遡り**、割り戻せない頭は
/// [`RelativeLocation::absolute`] の root（表示専用）に、残りは真の名前の列として載せる。
///
/// 導いた表示が元の [`VirtualPath::address_bar_path`] と一致するかは最後に照合する。
/// **バリアントごとの許可リストを持たない**のが要点で、遡りが噛み合わない FS を将来足しても
/// 化けた文字列を出さずに空欄へ倒れる。末尾の区切り（ドライブルート `C:\`）だけは
/// [`RelativeLocation`] 側が持たないので、比較の前に落とす。
///
/// # 親がセクション見出しなら所在は無い
///
/// 祖先を持たないパスがここへ落ちる。フラット ID のクラウド（Google Drive / Box）の付与キーは
/// **その項目自身の不透明 ID**（#1317）なので、親を引くと実体のある場所ではなく
/// 「クラウドドライブ」見出し（`cloud://`）へ飛ぶ。**バリアント名では判定しない**——
/// `gdrive://` でも祖先チェーンが揃っていれば所在は出せるので、見ているのは
/// 「親が見出しか」だけにする。
///
/// チェーンを API で調達してからここを通し直すのは [`item_location_or_ask_fs`] の役目で、
/// **この関数は与えられたパスだけを見る**（#1778）。
fn item_location_of(vpath: &VirtualPath) -> Option<RelativeLocation> {
    let parent = vpath.parent()?;
    if is_section_root(&parent) {
        return None;
    }
    let separator = location_separator(vpath);
    let (root, segments) = decompose(&parent);
    let location = RelativeLocation::absolute(&root, segments, separator)?;
    let display = parent.address_bar_path();
    (location.display() == display.trim_end_matches(separator)).then_some(location)
}

/// 1 件ぶんの「場所」。キーだけで出せなければ**出所 FS に祖先を補ってもらう**（#1778）。
///
/// フラット ID のクラウド（Google Drive / Box）の付与キーは**その項目自身の不透明 ID**
/// （#1317）なので、キーだけを遡っても「クラウドドライブ」見出しへ出てしまう。祖先は API を
/// 引かなければ分からない——その口が [`FileSystem::resolve_virtual_path`] で、ここはその
/// 戻り値へ**同じ [`item_location_of`] を通す**。所在の導出を 2 通り持たせないのが要点で、
/// FS ごとに別の組み立てを書くと片方だけ直された形で綴りが割れる（#1645 / #1757）。
///
/// 補完は**キーだけでは出せなかったときにだけ**要求する。1 件につき往復が増える（Box は深さに
/// 依らず 1 回、Google Drive は段の数だけ＝祖先キャッシュで共有）ので、祖先が揃っているパスに
/// まで撃たない。補えない FS では素通しの既定実装が同じ値を返すため、もう一度 `None` になって
/// 空欄のままになる。
fn item_location_or_ask_fs(
    fs: &Arc<dyn FileSystem>,
    vpath: &VirtualPath,
) -> Option<RelativeLocation> {
    item_location_of(vpath).or_else(|| item_location_of(&fs.resolve_virtual_path(vpath.clone())))
}

/// 1 つのタグに付いたアイテムを、あらゆる場所から集めて見せる読み取り専用の疑似 FS。
pub struct TagAggregateFileSystem {
    /// 付与表。列挙のたびに引き直す（付け外しは別ペインからも起こる）。
    store: Arc<TagManager>,
    /// このビューが見ているタグ。
    tag: TagId,
    /// 項目 1 件ごとの出所 FS を解決する口。**このビュー自身は解決先に含まれない**ので、
    /// 委譲が自分へ戻る循環は構造で起きない（`SchemeLocationResolver` 参照）。
    resolver: Arc<dyn LocationFileSystemResolver>,
}

impl TagAggregateFileSystem {
    pub fn new(
        store: Arc<TagManager>,
        tag: TagId,
        resolver: Arc<dyn LocationFileSystemResolver>,
    ) -> Self {
        Self {
            store,
            tag,
            resolver,
        }
    }

    /// このビュー自身のロケーション文字列。
    fn own_location(&self) -> String {
        tag_location(&self.tag)
    }

    /// 渡されたパスがこのビュー自身か。偽なら結果項目の実体パスであり、委譲する。
    ///
    /// **接頭辞一致にしない。** `tag://` で始まるだけの別のタグ（`tag://t2`）をこの FS が
    /// 引き受けると、開いているのと違うタグの中身が返る。判定は自分の 1 点だけ。
    fn is_own_location(&self, path: &Path) -> bool {
        path.to_string_lossy() == self.own_location()
    }

    /// 表示名（タブ名・`get_item` の名前）。定義が消えていれば ID にフォールバックする。
    ///
    /// 開いたままタグを削除した場合に通る。空文字を返さないのが要点で、名前の無い項目は
    /// 描画側で扱いに困る（#487）。
    fn label(&self) -> String {
        tag_view_label(Some(&self.store), &self.tag)
    }

    /// 実体パス（結果項目）を、その項目自身の FS と FS 境界パスへ解決する。
    ///
    /// `tag://…` は**ここへ来てはならない**。来たら（手編集された `tags.toml` に集約 URL が
    /// 書かれていた等）明示エラーで止める——素通しすると解決が自分へ戻り、
    /// `collect_directory` が無限再帰する。
    ///
    /// 解決は実在の門番を持たない `resolve_location_unverified`（#2142）。`resolve_location`
    /// は書庫・シェルで「そのパスが在るか」を先に確かめるので、委譲先のメソッド（`get_item` /
    /// `try_exists` / `open_read`…）と合わせて同じ書庫を 2 回読んでいた。実在の答えは委譲先の
    /// 各メソッドが出す——無いパスの `try_exists` は門番の `Err(PathNotFound)` ではなく
    /// `Ok(false)` になる（`try_exists` 本来の契約）。
    fn delegate(&self, path: &Path) -> Result<(Arc<dyn FileSystem>, PathBuf), AppError> {
        let raw = path.to_string_lossy();
        let vpath = VirtualPath::from_string(&raw);
        if matches!(vpath, VirtualPath::TagQuery { .. }) {
            return Err(AppError::PathNotFound(raw.to_string()));
        }
        let fs = self.resolver.resolve_location_unverified(&vpath)?;
        Ok((fs, vpath.fs_boundary_path()))
    }

    /// 付与済みキー 1 件を、一覧に出す [`FileItem`] へ起こす。出せないものは `None`。
    ///
    /// `None` になるのは 3 通りで、いずれも**黙って落とす**のが正しい:
    ///
    /// - キーが集約 URL 自身（手編集された `tags.toml`）… 再帰の入口なので入れない。
    /// - 出所 FS を解決できない（未ログインのクラウド・未設定の接続先）… その 1 件のために
    ///   一覧全体をエラーにすると、ローカルのタグまで見えなくなる。
    /// - 実体が無い（`get_item` が失敗）… 移動・削除された項目。`tags.toml` からの掃除は
    ///   移動追従（#1319）の担当で、列挙は現状を見せるだけにする。
    ///
    /// 実体の有無を答えるのは `get_item` の 1 回だけ。解決は門番なしの
    /// `resolve_location_unverified`（#2142）——`resolve_location` の `try_exists` 門番を通すと
    /// `archive://` のキーは項目 1 件につき書庫を 2 回読む。
    ///
    /// 解決は `ScopedLocationResolver` 経由（#2146）。1 回の列挙の中では同じ書庫
    /// （`archive_path`）のキーが書庫 FS を共有する——共有しないと同じ書庫の項目が N 件あれば
    /// 書庫 FS を N 回作り、ネスト書庫では項目ごとに内側を一時ファイルへ書き出す。
    fn item_for_key(
        &self,
        resolver: &mut ScopedLocationResolver<'_>,
        key: &str,
    ) -> Option<FileItem> {
        let vpath = VirtualPath::from_string(key);
        if matches!(vpath, VirtualPath::TagQuery { .. }) {
            return None;
        }
        let fs = resolver.resolve_unverified(&vpath).ok()?;
        let resolved = fs.get_item(&vpath.fs_boundary_path()).ok()?;

        // 行が持つパスは**付与キーそのもの**にする（`pinned://` と同じ規約）。ローカルは実体の
        // 絶対パスにして、ダブルクリック・転送・ロール解決が通常のローカル項目と同じ経路で動く
        // ようにする。それ以外は round-trip 可能な正規 URL のまま（`to_path_buf()` は
        // GD / Box で ID に潰れて情報を失う）。
        //
        // **所在のために補完したチェーン（#1778）をここへ載せてはいけない。** 合成一覧の
        // 同一性キーは行のパスから導かれる（`child_location_of` が `from_string` する）ので、
        // `gdrive://{id}` が `gdrive://root:Google%20Drive/…/{id}:報告書` に変わると付与表の
        // キーと一致しなくなり、集約ビュー上のバッジとタグ解除が黙って外れる。所在は
        // 表示専用の `relative_dir` に閉じる。
        let item_path = match &vpath {
            VirtualPath::Physical(p) => p.clone(),
            _ => PathBuf::from(vpath.to_canonical_url()),
        };
        // 名前・種別・サイズ・日時は実体から。**`resolved.path` は使わない**——FS ごとに
        // 何を載せるかが違う（ID だけ返す FS がある）ので、ロケーションはこちらで決める。
        Some(
            FileItem::new(
                resolved.name,
                item_path,
                resolved.file_type,
                resolved.size,
                resolved.last_modified,
                resolved.attributes,
            )
            .with_created(resolved.created)
            // 細分種別（#1873）も実体から運ぶ。落とすと、この合成一覧から Box のブックマークを
            // パスコピーしたときだけ `/file/{id}`（Box 内の 404）に戻る。
            .with_subkind(resolved.subkind)
            .with_relative_dir(item_location_or_ask_fs(&fs, &vpath)),
        )
    }
}

impl FileSystem for TagAggregateFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if !self.is_own_location(path) {
            return self
                .delegate(path)
                .and_then(|(fs, target)| fs.list_directory(&target, sink, cancel));
        }
        let mut batch: Vec<FileItem> = Vec::with_capacity(BATCH_SIZE);
        let mut scope = ScopedLocationResolver::new(self.resolver.as_ref());
        for key in self.store.items_with(&self.tag) {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Ok(());
            }
            let Some(item) = self.item_for_key(&mut scope, &key) else {
                continue;
            };
            batch.push(item);
            if batch.len() >= BATCH_SIZE {
                sink.push_batch(std::mem::take(&mut batch));
                batch.reserve(BATCH_SIZE);
            }
        }
        if !batch.is_empty() {
            sink.push_batch(batch);
        }
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        if self.is_own_location(path) {
            // 定義が残っているあいだは存在する。付与が 0 件でも「空のタグ」として開ける
            // （空だから場所ごと消える、では削除との区別が付かない）。
            return Ok(self.store.tags().iter().any(|t| t.id == self.tag));
        }
        let (fs, target) = self.delegate(path)?;
        fs.try_exists(&target)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_display_name(&self, path: &Path) -> Option<String> {
        if self.is_own_location(path) {
            return Some(self.label());
        }
        self.delegate(path)
            .ok()
            .and_then(|(fs, target)| fs.get_display_name(&target))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if self.is_own_location(path) {
            return Ok(FileItem::new(
                self.label(),
                path.to_path_buf(),
                FileType::Directory,
                0,
                None,
                0,
            ));
        }
        let (fs, target) = self.delegate(path)?;
        fs.get_item(&target)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (fs, target) = self.delegate(path)?;
        fs.open_read(&target)
    }

    /// 委譲先へそのまま転送する（#1387。`open_read_bounded` と同じ理由）。
    fn open_read_for_verify(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (fs, target) = self.delegate(path)?;
        fs.open_read_for_verify(&target)
    }

    /// 委譲先へそのまま転送する（#1091 と同じ理由）。既定実装（`open_read()` + `take()`）に
    /// すると、項目がアーカイブ内のファイルだったときに全量展開へ戻る。
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (fs, target) = self.delegate(path)?;
        fs.open_read_bounded(&target, limit, cancel)
    }

    /// 委譲先へそのまま転送する（#2187、#1091 と同じ理由）。既定実装（`open_read()`）のままだと、
    /// タグ一覧をコピー元にした項目が書庫の中にあっても鍵を尋ねる経路ごと消える。
    fn open_read_with_password(
        &self,
        path: &Path,
        source: crate::domain::file_system::PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (fs, target) = self.delegate(path)?;
        fs.open_read_with_password(&target, source)
    }

    /// 委譲先へそのまま転送する。項目は委譲先の実体を指すので、識別子も委譲先で引く。
    fn file_identity(&self, path: &Path) -> Option<crate::domain::file_system::FileIdentity> {
        let (fs, target) = self.delegate(path).ok()?;
        fs.file_identity(&target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{ItemSubkind, collect_directory};
    use crate::domain::tag::TagColor;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// 実体を持つ場所だけに応える最小の FS。`list_directory` に来たパスを記録して、
    /// 委譲が**その FS へ**届いたことを確かめられるようにする。
    struct StubFs {
        /// パス → (種別, サイズ)。ここに無いパスは `get_item` が失敗する（＝実体が無い）。
        items: HashMap<String, (FileType, u64)>,
        /// パス → 細分種別（#1873）。既定は空＝どの項目も持たない。
        subkinds: HashMap<String, ItemSubkind>,
        listed: Mutex<Vec<String>>,
        /// `try_exists` に来たパス（#2142）。集約側が実在の門番を再実装していないこと
        /// （列挙中に 1 度も呼ばれない）を確かめる。
        probed: Mutex<Vec<String>>,
        /// `get_item` に来たパス（#2142）。項目 1 件につき 1 回だけであることを確かめる。
        fetched: Mutex<Vec<String>>,
        /// `true` なら `try_exists` は読み口の失敗として `Err` を返す
        /// （#2127 の委譲テスト用。既定は無効）。
        fail_exists: bool,
    }

    impl StubFs {
        fn new(items: &[(&str, FileType, u64)]) -> Arc<Self> {
            Arc::new(Self {
                items: items
                    .iter()
                    .map(|(p, t, s)| ((*p).to_string(), (*t, *s)))
                    .collect(),
                subkinds: HashMap::new(),
                listed: Mutex::new(Vec::new()),
                probed: Mutex::new(Vec::new()),
                fetched: Mutex::new(Vec::new()),
                fail_exists: false,
            })
        }

        /// `path` の項目が細分種別を持つ FS（Box のブックマーク相当、#1873）。
        fn with_subkind(path: &str, subkind: ItemSubkind) -> Arc<Self> {
            Arc::new(Self {
                items: HashMap::from([(path.to_string(), (FileType::File, 0))]),
                subkinds: HashMap::from([(path.to_string(), subkind)]),
                listed: Mutex::new(Vec::new()),
                probed: Mutex::new(Vec::new()),
                fetched: Mutex::new(Vec::new()),
                fail_exists: false,
            })
        }

        /// `try_exists` が常に `Err(Io)` を返す FS（委譲先の失敗を確かめる用）。
        fn failing_exists() -> Arc<Self> {
            Arc::new(Self {
                items: HashMap::new(),
                subkinds: HashMap::new(),
                listed: Mutex::new(Vec::new()),
                probed: Mutex::new(Vec::new()),
                fetched: Mutex::new(Vec::new()),
                fail_exists: true,
            })
        }

        fn listed(&self) -> Vec<String> {
            self.listed.lock().unwrap().clone()
        }

        fn probed(&self) -> Vec<String> {
            self.probed.lock().unwrap().clone()
        }

        fn fetched(&self) -> Vec<String> {
            self.fetched.lock().unwrap().clone()
        }
    }

    impl FileSystem for StubFs {
        fn list_directory(
            &self,
            path: &Path,
            _sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.listed
                .lock()
                .unwrap()
                .push(path.to_string_lossy().to_string());
            Ok(())
        }

        fn exists(&self, path: &Path) -> bool {
            self.items.contains_key(path.to_string_lossy().as_ref())
        }

        fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
            self.probed
                .lock()
                .unwrap()
                .push(path.to_string_lossy().to_string());
            if self.fail_exists {
                return Err(AppError::Io(std::io::Error::from_raw_os_error(59)));
            }
            Ok(self.exists(path))
        }

        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }

        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            let key = path.to_string_lossy().to_string();
            self.fetched.lock().unwrap().push(key.clone());
            let Some((file_type, size)) = self.items.get(&key) else {
                return Err(AppError::PathNotFound(key));
            };
            let name = key.rsplit(['\\', '/']).next().unwrap_or(&key).to_string();
            Ok(
                FileItem::new(name, PathBuf::from(&key), *file_type, *size, None, 0)
                    .with_subkind(self.subkinds.get(&key).copied()),
            )
        }
    }

    /// 接頭辞で FS を振り分けるスタブ解決器。**どれにも一致しないロケーションはエラー**で、
    /// 未ログインのクラウド・未設定の接続先に相当する。
    ///
    /// 答えるのは `resolve_location_unverified` だけで、`resolve_location` は常に
    /// `PathNotFound`（#2142）。書庫・シェルの解決は実在の門番を持ち、集約側がそちらを引くと
    /// 項目ごとに書庫を 2 回読む。門番が弾く形を固定しておくと、集約側の解決口を
    /// `resolve_location` へ戻す変異で、本モジュールのうち**項目が出る／委譲先へ届くことを
    /// 期待する**テストが赤になる（解決口に触れないテストは変異でも緑）。
    #[derive(Default)]
    struct StubResolver {
        by_prefix: Vec<(String, Arc<dyn FileSystem>)>,
        /// `resolve_location_unverified` に来たロケーションの正規 URL（#2146）。
        /// `ScopedLocationResolver` が同じ書庫を共有していれば、その書庫のキーが何件あっても
        /// ここには 1 件しか積まれない。
        resolved: Mutex<Vec<String>>,
    }

    impl StubResolver {
        fn with(mut self, prefix: &str, fs: Arc<dyn FileSystem>) -> Self {
            self.by_prefix.push((prefix.to_string(), fs));
            self
        }
    }

    impl LocationFileSystemResolver for StubResolver {
        fn resolve_location(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            Err(AppError::PathNotFound(format!(
                "existence gate rejected: {}",
                location.to_canonical_url()
            )))
        }

        fn resolve_location_unverified(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            let url = location.to_canonical_url();
            self.resolved.lock().unwrap().push(url.clone());
            match self
                .by_prefix
                .iter()
                .find(|(prefix, _)| url.starts_with(prefix.as_str()))
            {
                Some((_, fs)) => Ok(fs.clone()),
                None => Err(AppError::PathNotFound(url)),
            }
        }
    }

    /// タグ 1 つと、`keys` の付与を持つストア。
    fn store_with(keys: &[&str]) -> (Arc<TagManager>, TagId) {
        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        for key in keys {
            store.assign(key, &tag);
        }
        (store, tag)
    }

    fn names(items: &[FileItem]) -> Vec<String> {
        let mut out: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        out.sort();
        out
    }

    fn local_url(path: &str) -> String {
        VirtualPath::from_string(path).to_canonical_url()
    }

    // ─── build_tag_children（「タグ」見出しの中身）────────────────────────────

    #[test]
    fn tag_children_point_at_the_id_not_the_name() {
        let store = Arc::new(TagManager::new());
        let first = store.create("作業中", TagColor::Red).id;
        let second = store.create("あとで読む", TagColor::Blue).id;
        let items = build_tag_children(&Some(store));

        // 表示は名前、行き先は ID。改名で行き先が変わらないための分担（#1317）。
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["作業中", "あとで読む"],
            "定義順（作成順）で並ぶ"
        );
        assert_eq!(
            items
                .iter()
                .map(|i| i.path.to_string_lossy().to_string())
                .collect::<Vec<_>>(),
            vec![format!("tag://{first}"), format!("tag://{second}")]
        );
    }

    #[test]
    fn tag_children_are_empty_without_a_store() {
        assert!(build_tag_children(&None).is_empty());
    }

    /// 一時タグ（#1769）は「タグ」直下の項目名にも `tag_display_name` の戻り値にも
    /// `tag-temporary-label` が掛かる。場所・選択肢として出す面のラベルが揃うことを見る。
    #[test]
    fn temporary_tags_are_labelled_in_children_and_display_name() {
        crate::tests::i18n::init_i18n();
        let store = Arc::new(TagManager::new());
        let temp = store
            .create_temporary(&["file:///C:/work/a.txt".to_string()])
            .unwrap();

        let items = build_tag_children(&Some(store.clone()));
        let expected = crate::fl!("tag-temporary-label", name = temp.name.as_str());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, expected);

        assert_eq!(tag_display_name(Some(&store), &temp.id), expected);
    }

    /// 通常タグは素の名前のまま——`tag-temporary-label` を掛けるのは一時タグだけ。
    #[test]
    fn plain_tags_keep_their_name() {
        let store = Arc::new(TagManager::new());
        let plain = store.create("作業中", TagColor::Red).id;

        let items = build_tag_children(&Some(store.clone()));
        assert_eq!(items[0].name, "作業中");
        assert_eq!(tag_display_name(Some(&store), &plain), "作業中");
    }

    // ─── 集約の列挙 ─────────────────────────────────────────────────────────

    /// 付与されたアイテムが、**別々の FS にまたがっていても** 1 つの一覧に並ぶ。
    /// 種別・サイズは実体から埋まる（`build_pinned_children` のようにディレクトリ固定にしない）。
    #[test]
    fn lists_items_across_filesystems_with_real_metadata() {
        let local = StubFs::new(&[(r"C:\work\report.txt", FileType::File, 42)]);
        let cloud = StubFs::new(&[("abc123", FileType::Directory, 0)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\report.txt"), "gdrive://abc123"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(
                StubResolver::default()
                    .with("file://", local)
                    .with("gdrive://", cloud),
            ),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["abc123", "report.txt"]);
        let report = items.iter().find(|i| i.name == "report.txt").unwrap();
        assert_eq!(report.file_type, FileType::File);
        assert_eq!(report.size, 42);
        // 行のパスは**その項目自身の完全なロケーション**（ローカルは実体の絶対パス）。
        assert_eq!(report.path, PathBuf::from(r"C:\work\report.txt"));
        let cloud_item = items.iter().find(|i| i.name == "abc123").unwrap();
        assert_eq!(cloud_item.path, PathBuf::from("gdrive://abc123"));
    }

    /// 合成一覧は `FileItem` を**作り直す**ので、細分種別（#1873）も実体から運び直す。
    ///
    /// 落とすと、集約ビューから Box のブックマークをパスコピーしたときだけ `/file/{id}`
    /// （Box 内の 404）に戻る——通常の一覧では直っているので、症状はこの一覧に閉じる。
    #[test]
    fn carries_the_subkind_from_the_real_item() {
        let cloud = StubFs::with_subkind("48284096920", ItemSubkind::Bookmark);
        let (store, tag) = store_with(&["box://48284096920"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("box://", cloud)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(
            items.iter().map(|i| i.subkind).collect::<Vec<_>>(),
            vec![Some(ItemSubkind::Bookmark)]
        );
    }

    /// 実体が消えたキーは列挙から落ちる。**残りは出る**のが要点で、1 件の欠落で一覧全体を
    /// エラーにすると、消えたファイルが 1 つあるだけでタグが使えなくなる。
    #[test]
    fn drops_keys_whose_entity_is_gone() {
        let local = StubFs::new(&[(r"C:\work\alive.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[
            &local_url(r"C:\work\alive.txt"),
            &local_url(r"C:\work\deleted.txt"),
        ]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["alive.txt"]);
    }

    /// 出所 FS を解決できないキー（未ログインのクラウド等）も落ちる。ローカルのタグまで
    /// 見えなくなってはいけない。
    #[test]
    fn drops_keys_whose_filesystem_cannot_be_resolved() {
        let local = StubFs::new(&[(r"C:\work\alive.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\alive.txt"), "gdrive://abc123"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["alive.txt"]);
    }

    /// 手編集された `tags.toml` に集約 URL が入っていても、**自分自身を列挙し返さない**。
    /// 素通しすると解決が自分へ戻り、再帰列挙がスタックオーバーフローする（#660 と同型）。
    #[test]
    fn never_recurses_through_a_tag_url_key() {
        let local = StubFs::new(&[(r"C:\work\alive.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\alive.txt"), "tag://t1", "tag://t9"]);
        let resolver = Arc::new(StubResolver::default().with("file://", local));
        let fs = TagAggregateFileSystem::new(store, tag.clone(), resolver);

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["alive.txt"]);
    }

    /// 出所 FS の解決は実在の門番を通さない（#2142）。書庫内の実在項目が一覧に出ることに
    /// 加え、委譲先の `try_exists` は列挙中に **1 度も呼ばれず**、`get_item` は項目 1 件に
    /// つき **1 回**。解決口を `resolve_location` へ戻す変異（`StubResolver` の門番が弾く）と、
    /// 集約側で `try_exists` を先に引く変異（門番の再実装）で落ちる。
    #[test]
    fn archive_keys_are_resolved_without_the_existence_gate() {
        let inner = StubFs::new(&[(r"dir\x.txt", FileType::File, 7)]);
        let (store, tag) = store_with(&[r"archive:///C:/a.zip!/dir/x.txt"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("archive://", inner.clone())),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["x.txt"]);
        assert_eq!(items[0].size, 7, "種別・サイズは実体から埋まる");
        assert!(
            inner.probed().is_empty(),
            "列挙は実在の門番を引かない（書庫を 2 回読む）: {:?}",
            inner.probed()
        );
        assert_eq!(
            inner.fetched(),
            vec![r"dir\x.txt".to_string()],
            "実体は get_item の 1 回で引く"
        );
    }

    /// 書庫内の実体が消えたキーも `get_item` の失敗で落ちる（#2142）。門番を外しても
    /// 「実体が無い項目は出ない」は変わらない——`item_for_key` の `.ok()?` を外す変異で落ちる。
    #[test]
    fn drops_archive_keys_whose_entry_is_gone() {
        let inner = StubFs::new(&[(r"dir\alive.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[
            r"archive:///C:/a.zip!/dir/alive.txt",
            r"archive:///C:/a.zip!/dir/deleted.txt",
        ]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("archive://", inner.clone())),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["alive.txt"]);
        // `items_with` の順は付与順を保証しないので並べてから比べる。
        let mut fetched = inner.fetched();
        fetched.sort();
        assert_eq!(
            fetched,
            vec![r"dir\alive.txt".to_string(), r"dir\deleted.txt".to_string()],
            "無いキーも get_item で 1 回だけ確かめ、失敗で落とす"
        );
    }

    /// **同じ書庫を指すキーは 1 回の列挙で書庫 FS を 1 回しか解決しない**（#2146）。
    ///
    /// `item_for_key` が `ScopedLocationResolver` を通さず `self.resolver` を直接引く変異に
    /// 戻すと、`resolved` に 3 件（項目ごと）積まれて落ちる。実体の取得（`get_item`）は
    /// 共有の対象外なので項目ごとに 1 回のまま。
    #[test]
    fn listing_resolves_each_archive_once() {
        let archive = StubFs::new(&[
            ("a.txt", FileType::File, 1),
            ("b.txt", FileType::File, 2),
            ("c.txt", FileType::File, 3),
        ]);
        let keys: Vec<String> = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|name| {
                VirtualPath::from_archive(PathBuf::from(r"C:\x\a.zip"), PathBuf::from(name))
                    .to_canonical_url()
            })
            .collect();
        let (store, tag) = store_with(&keys.iter().map(String::as_str).collect::<Vec<_>>());
        let resolver = Arc::new(StubResolver::default().with("archive://", archive.clone()));
        let fs = TagAggregateFileSystem::new(store, tag.clone(), resolver.clone());

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();

        assert_eq!(names(&items), vec!["a.txt", "b.txt", "c.txt"]);
        assert_eq!(
            resolver.resolved.lock().unwrap().len(),
            1,
            "同じ書庫の 3 キーは 1 回しか解決しない"
        );
        assert_eq!(
            archive.fetched().len(),
            3,
            "get_item は共有の対象外で項目ごとに 1 回"
        );
    }

    // ─── path 引数のディスパッチ規約 ─────────────────────────────────────────

    /// 自ロケーション以外は**その項目自身の FS へ委譲**する。委譲しないと「任意のパスに
    /// 集約全体を返す」ことになり、再帰列挙が無限再帰する。
    #[test]
    fn delegates_real_paths_to_the_items_own_filesystem() {
        let local = StubFs::new(&[(r"C:\work\dir", FileType::Directory, 0)]);
        let cloud = StubFs::new(&[("abc123", FileType::Directory, 0)]);
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(
                StubResolver::default()
                    .with("file://", local.clone())
                    .with("gdrive://", cloud.clone()),
            ),
        );

        assert!(collect_directory(&fs, Path::new(r"C:\work\dir")).is_ok());
        assert_eq!(local.listed(), vec![r"C:\work\dir".to_string()]);
        assert!(fs.exists(Path::new(r"C:\work\dir")));
        assert_eq!(fs.get_item(Path::new(r"C:\work\dir")).unwrap().name, "dir");

        // クラウドの行は **FS 境界形**（末尾 id）で届く。ロケーションのまま渡すと 404 になる。
        assert!(collect_directory(&fs, Path::new("gdrive://abc123")).is_ok());
        assert_eq!(cloud.listed(), vec!["abc123".to_string()]);
    }

    /// **委譲先の失敗は `try_exists` へそのまま伝わり、`exists` はそれを `false` に畳む**
    /// （#2127）。`try_exists` が畳む変異、`exists` が失敗で panic する変異で落ちる。
    #[test]
    fn try_exists_delegates_the_failure() {
        let local = StubFs::failing_exists();
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let result = fs.try_exists(Path::new(r"C:\work\dir"));
        assert!(
            matches!(&result, Err(AppError::Io(e)) if e.raw_os_error() == Some(59)),
            "try_exists は委譲先の失敗をそのまま伝えるべき: {result:?}"
        );

        assert!(
            !fs.exists(Path::new(r"C:\work\dir")),
            "exists は失敗を false に畳むべき"
        );
    }

    /// 委譲先に無いパスの `try_exists` は **`Ok(false)`**（#2142）。解決を門番つきの
    /// `resolve_location` で行うと、書庫内の無いエントリは門番の `Err(PathNotFound)` になり、
    /// 「確かに無い」と「分からない」の区別（#2127）が呼び出し側に届かない。
    #[test]
    fn try_exists_reports_a_missing_delegated_entry_as_false() {
        let inner = StubFs::new(&[(r"dir\x.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("archive://", inner.clone())),
        );

        let result = fs.try_exists(Path::new(r"archive:///C:/a.zip!/dir/missing.txt"));
        assert!(
            matches!(result, Ok(false)),
            "確かに無いエントリは Ok(false) で答えるべき: {result:?}"
        );
        assert_eq!(
            inner.probed(),
            vec![r"dir\missing.txt".to_string()],
            "実在の判定は委譲先の try_exists の 1 回"
        );
        assert!(
            matches!(
                fs.try_exists(Path::new(r"archive:///C:/a.zip!/dir/x.txt")),
                Ok(true)
            ),
            "在るエントリは Ok(true)"
        );
    }

    /// `open_read_bounded` は中断トークンも委譲先の FS へそのまま転送する（#2108）。
    /// `StubFs` は `open_read_bounded` を持たない（実体読み取りを試さない最小 FS）ため、
    /// 転送を測れる [`MockFileSystem`] を使う。
    #[test]
    fn bounded_read_forwards_the_cancel_token() {
        use crate::tests::mocks::file_system_mock::MockFileSystem;

        let local = Arc::new(MockFileSystem::new(vec![r"C:\work\a.txt"]));
        local.set_read_data(PathBuf::from(r"C:\work\a.txt"), b"data".to_vec());
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local.clone())),
        );

        let token = AtomicBool::new(false);
        fs.open_read_bounded(Path::new(r"C:\work\a.txt"), 10, Some(&token))
            .expect("bounded read failed");

        assert_eq!(
            *local.open_read_bounded_cancel_supplied.lock().unwrap(),
            vec![true],
            "委譲先へキャンセルトークンも転送すべき"
        );
    }

    /// `open_read_with_password` は委譲先へそのまま転送する（#2187）。既定実装（`open_read()`）
    /// のままだと、タグ一覧をコピー元にした項目が書庫の中にあっても鍵を尋ねる経路ごと消える。
    /// `MockFileSystem` は `open_read_with_password` を上書きしていない（既定のまま）ので、
    /// 記録には自前の基底 FS を使う。
    #[test]
    fn open_read_with_password_forwards_the_source() {
        use crate::tests::mocks::file_system_mock::MockFileSystem;

        /// `open_read_with_password` に渡された `source` が `Some` だったかを記録する基底 FS。
        struct RecordingPasswordFs {
            inner: Arc<MockFileSystem>,
            seen_source: Mutex<Option<bool>>,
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

        let inner = Arc::new(MockFileSystem::new(vec![r"C:\work\a.txt"]));
        inner.set_read_data(PathBuf::from(r"C:\work\a.txt"), b"data".to_vec());
        let local = Arc::new(RecordingPasswordFs {
            inner,
            seen_source: Mutex::new(None),
        });
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local.clone())),
        );

        let source = NoopSource;
        fs.open_read_with_password(Path::new(r"C:\work\a.txt"), Some(&source))
            .expect("read failed");

        assert_eq!(
            *local.seen_source.lock().unwrap(),
            Some(true),
            "委譲先へ source が Some のまま届いていない"
        );
    }

    /// **別のタグの集約ロケーションには応えない。** 接頭辞一致で引き受けると、開いているのと
    /// 違うタグの中身が返る。
    #[test]
    fn does_not_answer_for_another_tags_location() {
        let (store, tag) = store_with(&[&local_url(r"C:\a.txt")]);
        let other = format!("tag://{tag}other");
        let fs = TagAggregateFileSystem::new(store, tag, Arc::new(StubResolver::default()));

        // 解決器がタグを引き受けないので委譲も失敗する＝自分の中身は絶対に返らない。
        assert!(collect_directory(&fs, Path::new(&other)).is_err());
        assert!(!fs.exists(Path::new(&other)));
        assert!(fs.get_item(Path::new(&other)).is_err());
    }

    /// 自ロケーションだけが合成応答を返す（名前はタグ名、種別はディレクトリ）。
    #[test]
    fn answers_for_its_own_location() {
        crate::tests::i18n::init_i18n();
        let (store, tag) = store_with(&[]);
        let own = format!("tag://{tag}");
        let fs = TagAggregateFileSystem::new(store, tag, Arc::new(StubResolver::default()));

        assert!(fs.exists(Path::new(&own)), "定義があるあいだは存在する");
        let item = fs.get_item(Path::new(&own)).unwrap();
        assert_eq!(item.file_type, FileType::Directory);
        assert_eq!(item.name, crate::fl!("tag-view-name", name = "作業中"));
        assert_eq!(
            fs.get_display_name(Path::new(&own)),
            Some(crate::fl!("tag-view-name", name = "作業中"))
        );
    }

    /// 開いたままタグを削除しても、名前は空にならず ID へ落ちる（#487: 空文字は描画側で困る）。
    #[test]
    fn falls_back_to_the_id_when_the_tag_is_deleted() {
        crate::tests::i18n::init_i18n();
        let (store, tag) = store_with(&[]);
        let own = format!("tag://{tag}");
        store.delete(&tag);
        let fs = TagAggregateFileSystem::new(store, tag.clone(), Arc::new(StubResolver::default()));

        assert!(!fs.exists(Path::new(&own)), "定義が消えたら存在しない");
        assert_eq!(
            fs.get_item(Path::new(&own)).unwrap().name,
            crate::fl!("tag-view-name", name = tag.as_str())
        );
    }

    // ─── 能力アクセサ ───────────────────────────────────────────────────────

    /// 能力アクセサは**すべて `None`**（#1318）。項目ごとに FS が違う一覧では、パスを取らない
    /// アクセサでどの FS を返すか決めようがない。ここが `Some` になると、先頭項目の FS の
    /// 実装で 2 件目以降が黙って処理される。
    #[test]
    fn exposes_no_capabilities() {
        let local = StubFs::new(&[(r"C:\a.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local)),
        );
        assert!(fs.as_writable().is_none());
        assert!(fs.as_shell_actionable().is_none());
        assert!(fs.as_web_openable().is_none());
        assert!(fs.as_compressible().is_none());
        assert!(fs.as_watchable().is_none());
    }

    // ─── 「場所」列（#1303 / #1318）─────────────────────────────────────────

    /// 所在は**親の絶対ロケーション**。起点が無いので相対にしようがない。
    #[test]
    fn items_carry_their_absolute_parent_as_location() {
        let local = StubFs::new(&[(r"C:\work\docs\report.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\docs\report.txt")]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0].relative_dir.as_ref().expect("所在が載る");
        assert_eq!(rel.display(), r"C:\work\docs");
        // **ドライブレターはセグメントではない**（#1772）。`C:` はフォルダー名ではないので、
        // 割り戻せない頭として root に載せ、セグメントには真のフォルダー名だけを置く。
        assert_eq!(rel.root(), Some(r"C:\"));
        assert_eq!(
            rel.segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["work", "docs"]
        );
    }

    /// 祖先を持たないパスは、**それだけを見るかぎり**所在を出せない。フラット ID の
    /// クラウドの付与キー（項目自身の ID）がこれで、親は実体のある場所ではなく
    /// 「クラウドドライブ」見出し（`cloud://`）になる。
    ///
    /// **落ちる理由はバリアント名ではなく「親がセクション見出し」**（#1772）。同じ
    /// `GoogleDrive` でも祖先チェーンが揃っていれば所在が出ることを対で見る——ここを
    /// バリアントで弾いていたら、FS が補ったチェーン（#1778）ごと巻き添えになる。
    #[test]
    fn a_key_without_ancestors_has_no_location_of_its_own() {
        let bare = VirtualPath::from_string("gdrive://abc123");
        assert!(
            bare.parent().is_some_and(|p| is_section_root(&p)),
            "前提: 祖先を持たないキーの親はセクション見出し（`cloud://`）"
        );
        assert!(item_location_of(&bare).is_none());

        let filled = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".to_string(), "Google Drive".to_string()),
                ("w1".to_string(), "work".to_string()),
                ("abc123".to_string(), "報告書.docx".to_string()),
            ],
        };
        assert_eq!(
            item_location_of(&filled).map(|r| r.display().to_string()),
            Some("Google Drive/work".to_string())
        );
    }
    /// ドライブ直下のファイルも所在を持つ。末尾の区切り（`C:\`）は連結側が持たないため、
    /// 割り戻しの照合はそこを落としてから行う——落とさないと、この 1 ケースだけが空欄になる。
    #[test]
    fn an_item_at_a_drive_root_still_carries_its_location() {
        let local = StubFs::new(&[(r"C:\report.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\report.txt")]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0].relative_dir.as_ref().expect("所在が載る");
        assert_eq!(rel.display(), "C:");
    }

    /// **URL 形式の所在は、頭を表示専用の root に載せて出す**（#1772）。
    ///
    /// `://` は区切りの 2 連なので、連結済み文字列を割る形（`from_joined`）では空セグメントが
    /// 落ちて `sftp:/host/…` に化ける（#1645 の「セグメント列が正」の裏返し）。そこで割らずに
    /// 遡り、割り戻せない頭 `sftp://alice@example.com:22/` は
    /// [`RelativeLocation::root`]、その下は真のフォルダー名だけをセグメントに置く。
    ///
    /// ローカルと**対で**見るのが要点——頭の切り出しを間違えると、両方に所在が載って片方が
    /// 化ける。
    #[test]
    fn url_form_locations_keep_their_unsplittable_head_as_a_root() {
        let sftp_key = VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 22,
            user: "alice".to_string(),
            path: "/home/alice/report.txt".to_string(),
        }
        .to_canonical_url();
        let remote = StubFs::new(&[("/home/alice/report.txt", FileType::File, 1)]);
        let local = StubFs::new(&[(r"C:\work\report.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&sftp_key, &local_url(r"C:\work\report.txt")]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(
                StubResolver::default()
                    .with("sftp://", remote)
                    .with("file://", local),
            ),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let mut located: Vec<(String, Option<String>)> = items
            .iter()
            .map(|i| {
                (
                    i.path.to_string_lossy().to_string(),
                    i.relative_dir.as_ref().map(|r| r.display().to_string()),
                )
            })
            .collect();
        located.sort();
        assert_eq!(
            located,
            vec![
                (
                    r"C:\work\report.txt".to_string(),
                    Some(r"C:\work".to_string())
                ),
                (
                    "sftp://alice@example.com:22/home/alice/report.txt".to_string(),
                    Some("sftp://alice@example.com:22/home/alice".to_string())
                ),
            ]
        );

        // セグメントは**真のフォルダー名だけ**。`sftp:`・`alice@example.com:22` は
        // フォルダー名ではないので、割って混ぜてはならない。
        let remote_rel = items
            .iter()
            .find(|i| i.path.to_string_lossy().starts_with("sftp://"))
            .and_then(|i| i.relative_dir.as_ref())
            .expect("所在が載る");
        assert_eq!(
            remote_rel
                .segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["home", "alice"]
        );
    }

    /// 接続型・クラウドの各スキームが**同じ 1 本の一覧**で所在を出す（#1772）。
    ///
    /// スキームごとに別々のテストへ割らないのは、タグの一覧が「ローカルとクラウドが同居する」
    /// ものだから——1 件だけ通るのに混在で崩れる形（頭の切り出しが片方のスキームに引きずられる）
    /// を、この 1 本で拾う。
    ///
    /// UNC も入れてあるのは、**これも `\\` が区切りの 2 連で今まで空欄だった**ため（Issue 本文に
    /// は無い実測結果）。「URL 形式」だけの話ではないことをここで固定する。
    #[test]
    fn every_scheme_carries_its_absolute_location_in_one_listing() {
        let webdav_key = VirtualPath::WebDav {
            host: "cloud.example.com".to_string(),
            port: 443,
            user: "alice".to_string(),
            path: "/remote.php/dav/files/alice/Docs/note.md".to_string(),
            secure: true,
        }
        .to_canonical_url();
        let s3_key = VirtualPath::S3 {
            host: "s3.ap-northeast-1.amazonaws.com".to_string(),
            port: 443,
            user: "AKIAEXAMPLE".to_string(),
            path: "/my-bucket/reports/q1.csv".to_string(),
            secure: true,
        }
        .to_canonical_url();
        // Seafile はライブラリを名前でなく repo_id で持つ（同名ライブラリが並ぶため、#2537）。
        // 場所の列にも ID が出る——それを含めて「頭の切り出し」が崩れないことを見る。
        let seafile_key = VirtualPath::Seafile {
            host: "seafile.example.com".to_string(),
            port: 443,
            user: "alice@example.com".to_string(),
            path: "/0f3c2b1a-0000-4000-8000-000000000000/Docs/plan.txt".to_string(),
            secure: true,
        }
        .to_canonical_url();
        let sharepoint_key = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/q1.xlsx"
                .to_string(),
        }
        .to_canonical_url();

        let dav = StubFs::new(&[(
            "/remote.php/dav/files/alice/Docs/note.md",
            FileType::File,
            1,
        )]);
        let s3 = StubFs::new(&[("/my-bucket/reports/q1.csv", FileType::File, 1)]);
        let seafile = StubFs::new(&[(
            "/0f3c2b1a-0000-4000-8000-000000000000/Docs/plan.txt",
            FileType::File,
            1,
        )]);
        let sp = StubFs::new(&[(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/q1.xlsx",
            FileType::File,
            1,
        )]);
        let unc = StubFs::new(&[(r"\\server\share\folder\a.txt", FileType::File, 1)]);

        let (store, tag) = store_with(&[
            &webdav_key,
            &s3_key,
            &seafile_key,
            &sharepoint_key,
            &local_url(r"\\server\share\folder\a.txt"),
        ]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(
                StubResolver::default()
                    .with("davs://", dav)
                    .with("s3://", s3)
                    .with("seafile://", seafile)
                    .with("https://", sp)
                    .with("file://", unc),
            ),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let mut located: Vec<(String, Option<String>)> = items
            .iter()
            .map(|i| {
                (
                    i.name.clone(),
                    i.relative_dir.as_ref().map(|r| r.display().to_string()),
                )
            })
            .collect();
        located.sort();
        assert_eq!(
            located,
            vec![
                (
                    "a.txt".to_string(),
                    Some(r"\\server\share\folder".to_string())
                ),
                (
                    "note.md".to_string(),
                    Some(
                        "davs://alice@cloud.example.com:443/remote.php/dav/files/alice/Docs"
                            .to_string()
                    )
                ),
                (
                    "plan.txt".to_string(),
                    Some(
                        "seafile://alice@example.com@seafile.example.com:443/0f3c2b1a-0000-4000-8000-000000000000/Docs"
                            .to_string()
                    )
                ),
                (
                    "q1.csv".to_string(),
                    Some(
                        "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports"
                            .to_string()
                    )
                ),
                (
                    "q1.xlsx".to_string(),
                    Some(
                        "https://contoso.sharepoint.com/sites/Team/Shared Documents/Reports"
                            .to_string()
                    )
                ),
            ]
        );
    }

    /// **サーバールート直下の項目も所在を持つ。** セグメントが空でも頭だけで場所は決まる
    /// （#1772）——ドライブ直下（`C:`）の URL 版で、ここが `None` に倒れると
    /// 「所在は root そのもの」を表せなくなる。
    #[test]
    fn an_item_at_a_server_root_carries_the_root_alone() {
        let key = VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 22,
            user: "alice".to_string(),
            path: "/report.txt".to_string(),
        }
        .to_canonical_url();
        let remote = StubFs::new(&[("/report.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&key]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("sftp://", remote)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0].relative_dir.as_ref().expect("所在が載る");
        assert_eq!(rel.display(), "sftp://alice@example.com:22");
        assert!(rel.segments().is_empty());
    }

    /// **アドレス欄と食い違う所在は出さない**（#1772 の照合ガード）。
    ///
    /// 実例は**表示名を持たない ID セグメント**。`gdrive://{id}` を `from_string` で復元すると
    /// 親チェーンを失って名前が空になり、`join(child)` も `(child, "")` を積む。この形では
    /// `address_bar_path` が名前を連結するので空の片が落ちて `Google Drive/` になるのに、
    /// `file_name` は空名を ID で補って `1AbC` を返す——**同じ場所なのに綴りが 2 通り**。
    /// どちらを出すかをここで決めてしまうと画面ごとに違う綴りが並ぶので、空欄に倒す。
    ///
    /// 名前が揃っている同じチェーンでは出るので、**対で**見るのが要点——ガードごと外れると
    /// 両方に載って片方がアドレス欄と食い違う。
    ///
    /// **バリアント名では判定していない**ことも、この 2 例が同じ `GoogleDrive` であることで
    /// 示される。見ているのは「遡って組んだ表示がアドレス欄と一致するか」だけである。
    #[test]
    fn a_location_that_disagrees_with_the_address_bar_is_left_empty() {
        let nameless = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".to_string(), "Google Drive".to_string()),
                ("1AbC".to_string(), String::new()),
                ("xyz".to_string(), "a.txt".to_string()),
            ],
        };
        assert_eq!(
            nameless.parent().map(|p| p.address_bar_path()),
            Some("Google Drive/".to_string()),
            "前提: 空の表示名はアドレス欄で空の片になる"
        );
        assert!(item_location_of(&nameless).is_none());

        let named = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".to_string(), "Google Drive".to_string()),
                ("1AbC".to_string(), "年次 報告".to_string()),
                ("xyz".to_string(), "a.txt".to_string()),
            ],
        };
        assert_eq!(
            item_location_of(&named).map(|r| r.display().to_string()),
            Some("Google Drive/年次 報告".to_string())
        );
    }

    /// URL 形式のクラウドは**空白・非 ASCII を含む名前でも所在が出る**（#1779）。
    ///
    /// かつてここで空欄に倒れていたのが Dropbox で、`address_bar_path` が URL をパーセント
    /// エンコードされたまま返すのに `file_name` は復号していた。遡って組むと `…/My Work`、
    /// アドレス欄は `…/My%20Work` で照合が必ず外れる。**直すべきは綴りのほうだった**ので、
    /// #1779 で `address_bar_path` を復号へ揃え、ここは出る側へ移った。
    ///
    /// 綴りが 1 通りに揃っていた SharePoint / OneDrive と**同じ結果になる**ことを対で見る。
    /// 片方だけ直すと、同じ名前のフォルダーがサービスによって出たり出なかったりする。
    #[test]
    fn url_shaped_clouds_report_the_location_with_decoded_names() {
        let dropbox = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/My%20Work/a.txt".to_string(),
        };
        assert_eq!(
            item_location_of(&dropbox).map(|r| r.display().to_string()),
            Some("https://www.dropbox.com/home/My Work".to_string())
        );

        let onedrive = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/a.txt"
                .to_string(),
        };
        assert_eq!(
            item_location_of(&onedrive).map(|r| r.display().to_string()),
            Some("https://contoso-my.sharepoint.com/personal/u/Documents/My Work".to_string())
        );

        // 日本語のフォルダー——`%E6%…` のまま出ていた最も日常的な形。
        let ja = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E/a.txt".to_string(),
        };
        let ja_location = item_location_of(&ja).expect("所在が載る");
        assert_eq!(ja_location.display(), "https://www.dropbox.com/home/日本語");
        assert_eq!(
            ja_location
                .segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["日本語"]
        );
    }

    /// アーカイブ内部は**書庫ファイル自身がセグメントの 1 つ**になる（#1772）。
    ///
    /// 遡りは「セクション見出しの 1 つ手前」で止めるので、書庫の境界（`Archive` →
    /// `Physical`）は素通しして最外のドライブルートまで届く。ここで止め方を間違えると、
    /// 書庫の中の項目だけ所在が `C:\a.zip` で切れる。
    #[test]
    fn archive_internal_items_carry_the_archive_as_a_segment() {
        let inner = StubFs::new(&[(r"dir\x.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[r"archive:///C:/a.zip!/dir/x.txt"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("archive://", inner)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0].relative_dir.as_ref().expect("所在が載る");
        assert_eq!(rel.display(), r"C:\a.zip\dir");
        assert_eq!(
            rel.segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["a.zip", "dir"]
        );
    }

    // ─── フラット ID のクラウド（#1778）──────────────────────────────────────

    /// フラット ID のクラウドを模した FS。付与キー（`gdrive://{id}`）は祖先を持たないので、
    /// 所在は [`FileSystem::resolve_virtual_path`] が補ったチェーンからしか出せない。
    struct FlatIdCloudFs {
        /// ID → 表示名。ここに無い ID は `get_item` が失敗する（＝実体が無い）。
        names: HashMap<String, String>,
        /// ID → ルートからのチェーン。**無い ID は補完しない**（未対応 FS の側）。
        chains: HashMap<String, Vec<(String, String)>>,
        /// 補完を要求された ID。撃たれていないことを確かめるために記録する。
        asked: Mutex<Vec<String>>,
    }

    /// [`FlatIdCloudFs`] の 1 件ぶんの材料——`(ID, 表示名, ルートからの祖先チェーン)`。
    /// チェーンが空なら「補完できない FS」を表す。
    type CloudItemFixture<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

    impl FlatIdCloudFs {
        fn new(items: &[CloudItemFixture]) -> Arc<Self> {
            let mut names = HashMap::new();
            let mut chains = HashMap::new();
            for (id, name, chain) in items {
                names.insert((*id).to_string(), (*name).to_string());
                if !chain.is_empty() {
                    chains.insert(
                        (*id).to_string(),
                        chain
                            .iter()
                            .map(|(i, n)| ((*i).to_string(), (*n).to_string()))
                            .collect(),
                    );
                }
            }
            Arc::new(Self {
                names,
                chains,
                asked: Mutex::new(Vec::new()),
            })
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl FileSystem for FlatIdCloudFs {
        fn list_directory(
            &self,
            _path: &Path,
            _sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }

        fn exists(&self, path: &Path) -> bool {
            self.names.contains_key(path.to_string_lossy().as_ref())
        }

        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }

        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            // 境界パスは**裸の ID**（`VirtualPath::fs_boundary_path`）。
            let id = path.to_string_lossy().to_string();
            let Some(name) = self.names.get(&id) else {
                return Err(AppError::PathNotFound(id));
            };
            Ok(FileItem::new(
                name.clone(),
                PathBuf::from(format!("gdrive://{id}")),
                FileType::File,
                1,
                None,
                0,
            ))
        }

        fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
            let VirtualPath::GoogleDrive { ref segments } = path else {
                return path;
            };
            let [(id, _)] = &segments[..] else {
                return path;
            };
            self.asked.lock().unwrap().push(id.clone());
            match self.chains.get(id) {
                Some(chain) => {
                    let mut segments = chain.clone();
                    segments.push((id.clone(), self.names[id].clone()));
                    VirtualPath::GoogleDrive { segments }
                }
                None => path,
            }
        }
    }

    /// 付与キーが祖先を持たない FS では、**FS に補ってもらった**チェーンから所在を出す
    /// （#1778）。導出そのものは他の FS と同じ [`item_location_of`] を通す。
    #[test]
    fn flat_id_clouds_report_the_location_the_fs_filled_in() {
        let cloud = FlatIdCloudFs::new(&[(
            "xyz",
            "報告書.docx",
            &[("root", "Google Drive"), ("w1", "work")],
        )]);
        let (store, tag) = store_with(&["gdrive://xyz"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("gdrive://", cloud.clone())),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0].relative_dir.as_ref().expect("所在が載る");
        assert_eq!(rel.display(), "Google Drive/work");
        assert_eq!(
            rel.segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["work"]
        );
        assert_eq!(cloud.asked(), vec!["xyz"], "補完は 1 件につき 1 回だけ");
    }

    /// 所在を埋めても**行のパスは付与キーのまま**で、同一性キーが変わらない（#1778）。
    ///
    /// 補完したチェーンを `FileItem.path` へ載せると、合成一覧の同一性キーは行のパスから
    /// 導かれる（`child_location_of` が `from_string` する）ので
    /// `gdrive://root:Google%20Drive/w1:work/xyz:報告書.docx` になり、付与表のキー
    /// `gdrive://xyz` と一致しなくなる——集約ビューの上でだけバッジが消え、そこからの
    /// タグ解除がどこも指さないキーへ流れる。**所在が出ることと対で**見る。
    #[test]
    fn filling_the_chain_does_not_move_the_identity_key() {
        use crate::application::navigator::item_identity_key;

        let cloud = FlatIdCloudFs::new(&[(
            "xyz",
            "報告書.docx",
            &[("root", "Google Drive"), ("w1", "work")],
        )]);
        let (store, tag) = store_with(&["gdrive://xyz"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("gdrive://", cloud)),
        );

        let listing = VirtualPath::from_string(&format!("tag://{tag}"));
        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert!(items[0].relative_dir.is_some(), "前提: 所在は埋まっている");
        assert_eq!(
            item_identity_key(&listing, &items[0]).as_deref(),
            Some("gdrive://xyz"),
            "一覧の行から引いた同一性キーが付与表のキーと一致する"
        );
    }

    /// 補完できない FS では**空欄のまま**（#1778）。部分的な所在は出さない。
    #[test]
    fn a_cloud_that_cannot_fill_the_chain_leaves_the_location_empty() {
        let cloud = FlatIdCloudFs::new(&[("xyz", "報告書.docx", &[])]);
        let (store, tag) = store_with(&["gdrive://xyz"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("gdrive://", cloud.clone())),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert!(items[0].relative_dir.is_none());
        assert_eq!(cloud.asked(), vec!["xyz"]);
    }

    /// 付与キーだけで所在が出る FS には**補完を要求しない**（#1778）。
    ///
    /// 補完は 1 件につき API 往復が増えるので、祖先が揃っているパスにまで撃たない。ローカルの
    /// 項目で確かめる——ここが崩れると、タグ集約はローカルだけの一覧でもクラウドの口を叩く。
    #[test]
    fn locations_that_the_key_already_carries_do_not_ask_the_fs() {
        let cloud = FlatIdCloudFs::new(&[(
            "xyz",
            "報告書.docx",
            &[("root", "Google Drive"), ("w1", "work")],
        )]);
        let local = StubFs::new(&[(r"C:\work\a.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\a.txt")]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(
                StubResolver::default()
                    .with("file://", local)
                    .with("gdrive://", cloud.clone()),
            ),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(
            items[0]
                .relative_dir
                .as_ref()
                .map(|r| r.display().to_string()),
            Some(r"C:\work".to_string())
        );
        assert!(cloud.asked().is_empty());
    }
}
