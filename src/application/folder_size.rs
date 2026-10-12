//! フォルダーサイズのオンデマンド計算（#39）。
//!
//! 一覧が持つ `FileItem::size` は**そのフォルダー自身のサイズ**（多くの FS で 0）でしかない。
//! 「このフォルダーは何バイトか」を答えるには配下を全部列挙して足すしかなく、それは
//! ネットワーク越しでは数十秒かかりうる。だから UI スレッドでは決してやらず、
//! [`FolderSizeJob`](crate::application::job_manager::FolderSizeJob) から呼ぶ
//! （`Path::exists()` ひとつで SMB が 47 秒ブロックした #1198 と同じ轍）。
//!
//! 列挙しかしないので、`list_directory` を持つ FS すべて（ローカル / アーカイブ内 /
//! クラウド / 接続型）でそのまま動く。
//!
//! **フォルダーは、中身を透過的に読めない reparse point には降りない**（#2409。判定は
//! [`crate::domain::file_system::FileItem::is_opaque_reparse_point`]、コピー・同期・重複検索と
//! 同じ #2402 の基準）。ジャンクション / シンボリックリンクに加え、DFS link（降りると DFS
//! クライアントが別の共有を列挙し、選んだ木の外＝別のサーバー・ボリュームの中身まで数える）・
//! HSM・ProjFS などの名前代理でないフォルダーも飛ばす。透過 tag のフォルダー（expose モードの
//! Cloud Files）は降りる。DFS 名前空間のルートは 0 バイト＋但し書きになる（リンク先は、その
//! DFS link 自体を起点に選べば下の例外で測れる）。
//!
//! **ファイルは名前代理だけ飛ばす**（[`crate::domain::file_system::FileItem::is_link_reparse_point`],
//! #1481）。ファイルは数えるだけで中身を読まない（列挙のサイズと、属性オープンでの占有 probe
//! だけ）ので、AppExecLink は 0 バイトとして、HSM のファイルは論理サイズで数えてよい。
//! tag を持たない FS（0）はどちらでもリンク扱い。なお OneDrive などクラウドのプレースホルダーは
//! 本アプリの既定モードでは reparse に見えないので、この区別に関係なく数えられる
//! （[`crate::domain::file_system::FileItem::is_reparse_point`] の表, #2397）。
//! `LocalFileSystem` はジャンクションも通常の `Directory` として返すため、辿ると junction cycle
//! （例: `C:\Users\...\Application Data`）で走査が終わらない。加えて実体を二重に数えることに
//! なる（リンク先は本来の場所でも数えられる）。飛ばした件数は
//! [`FolderSizeTotals::skipped_links`] に残し、黙って落とさない。
//!
//! ただし**ユーザーが明示的に選んだ起点だけは、それ自体が reparse point でも 1 回降りる**。
//! 「このジャンクションの中身は何バイトか」と尋ねられて 0 と答えるのは答えになっていない。
//! 起点の中で出会う reparse point は上の規則どおり飛ばすので、循環には入らない。

use crate::application::roles_updater::RoleResolver;
use crate::application::subtree_mask::SubtreeMask;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, FileType, VecSink};
use crate::domain::virtual_path::VirtualPath;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

/// 集計の対象 1 件（選択項目 1 つ）。
///
/// 表示名を運ぶのはパスから導けない FS があるため（Google Drive の `gdrive://{id}`。#467 と
/// 同じ理由）。`size` は一覧が持つ値で、ファイルのときだけ意味を持つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSizeTarget {
    pub path: VirtualPath,
    pub name: String,
    /// 一覧が持つサイズ。フォルダーでは無意味（走査して求め直す）。
    pub size: u64,
    pub is_dir: bool,
    /// 永続キャッシュ（#1415）のキー。`canonical_url_of` が作る正規 URL 文字列で、
    /// フォルダーだけ `Some`（ファイルはキャッシュしない）。
    pub cache_key: Option<String>,
    /// このフォルダー自身の最終更新日時。キャッシュへ記録するときの mtime 照合用
    /// （`FolderSizeCache::lookup` 参照）。投入時は一覧が持つ値だが、**ローカル
    /// （`VirtualPath::Physical`）のフォルダーは `FolderSizeJob::execute` が計算の前に
    /// 直接 stat した値（`query::direct_modified`）へ置き換えて記録する**（#2327）。ローカル
    /// NTFS では、子フォルダーの中身が変わっても親を列挙したときの子の更新日時が無期限に古い
    /// ままで、一覧の値どうしの照合では陳腐化を検知できないため。クラウド・書庫・接続型は
    /// 一覧の値のまま。取得できない FS では `None`。
    pub modified: Option<std::time::SystemTime>,
}

/// ファイル 1 件のディスク占有の実測値（#1481）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileAllocation {
    /// 実際にディスクを占める量（NTFS 圧縮・スパース・クラウドのオンライン専用を反映）。
    pub allocated: u64,
    /// ハードリンクの同一性（ボリュームのシリアル, FileId128）。リンク数が 2 以上のときだけ
    /// `Some`。同じ値の名前は同じ実体なので占有は 1 回だけ数える。
    pub link_id: Option<(u64, u128)>,
}

/// ディスク占有の計測器（#1481）。
///
/// `seen` は対象をまたいで重複を除くためのもので、ジョブが 1 個作って全対象で使い回す。
/// `probe` はファイル 1 件のハンドルを開くので、UI スレッドで呼ばせてはならない。
pub struct AllocationTally<'a> {
    pub probe: &'a dyn Fn(&std::path::Path) -> Result<FileAllocation, AppError>,
    pub seen: HashSet<(u64, u128)>,
}

impl<'a> AllocationTally<'a> {
    pub fn new(probe: &'a dyn Fn(&std::path::Path) -> Result<FileAllocation, AppError>) -> Self {
        Self {
            probe,
            seen: HashSet::new(),
        }
    }

    /// `path` の占有を `totals` へ足す。取れなければ論理サイズで代用して `alloc_unknown` に数える。
    fn add_file(&mut self, totals: &mut FolderSizeTotals, path: &std::path::Path, logical: u64) {
        match (self.probe)(path) {
            Ok(a) => match a.link_id {
                Some(id) if !self.seen.insert(id) => totals.deduped_links += 1,
                _ => totals.allocated = totals.allocated.saturating_add(a.allocated),
            },
            Err(_) => {
                totals.alloc_unknown += 1;
                totals.allocated = totals.allocated.saturating_add(logical);
            }
        }
    }
}

/// 集計結果。
///
/// `bytes` 以外を持つのは、数字が何を含んで何を含まないかを言えるようにするため。
/// エクスプローラーの「サイズ」と食い違ったとき、読めなかった枝があったのか、リンクを
/// 飛ばしたのかが分からないと、ユーザーはどちらが正しいのか判断できない。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderSizeTotals {
    /// 合計バイト数（ファイルのサイズの総和）。
    pub bytes: u64,
    /// 数えたファイル数。
    pub files: usize,
    /// 数えたフォルダー数（起点自身は含まない）。
    pub dirs: usize,
    /// 列挙に失敗して走査できなかったフォルダーの件数（アクセス拒否・通信断など）。
    /// その枝のバイト数は `bytes` に入っていない。
    pub unreadable: usize,
    /// 降りずに飛ばした reparse point の件数（モジュールドキュメント参照）。
    pub skipped_links: usize,
    /// ディスク占有の合計（#1481）。`AllocationTally` を渡した計測でだけ求める。
    /// ハードリンクは 1 回だけ数え、占有を取れなかったファイルは論理サイズで代用する。
    /// tally が無い計測では `allocated` / `deduped_links` / `alloc_unknown` は 0。
    pub allocated: u64,
    /// 既出のハードリンクとして占有を足さなかった件数。
    pub deduped_links: usize,
    /// 占有を取れず論理サイズで代用した件数。
    pub alloc_unknown: usize,
}

impl FolderSizeTotals {
    /// 別の集計結果を足し込む（対象が複数ある場合の総計用）。
    pub fn add(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.files += other.files;
        self.dirs += other.dirs;
        self.unreadable += other.unreadable;
        self.skipped_links += other.skipped_links;
        self.allocated = self.allocated.saturating_add(other.allocated);
        self.deduped_links += other.deduped_links;
        self.alloc_unknown += other.alloc_unknown;
    }

    /// 数字に但し書きが要るか（読めなかった枝・飛ばしたリンクがあるか）。
    /// 占有の代用（`alloc_unknown`）は含めない（キャッシュの可否は論理の完全性だけで決める）。
    pub fn is_partial(&self) -> bool {
        self.unreadable > 0 || self.skipped_links > 0
    }
}

/// 対象 1 件の結果。
///
/// **1 件の失敗でバッチを捨てない**（#643 の `FileHashEntry` と同じ判断）。読めないフォルダーが
/// 混ざっても他の対象の結果は返し、失敗は文言として残す。`AppError` は `Clone` できず、
/// UI スレッドへ渡すにはどのみち文字列化が要る。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSizeEntry {
    pub target: FolderSizeTarget,
    pub outcome: Result<FolderSizeTotals, String>,
}

/// 占有モード（tally あり）で、1 フォルダー内でも途中経過を出すファイル数の間隔（#1481）。
/// probe は 1 件約 70µs かかり、10 万件のフォルダーでは数秒間 `progress` が呼ばれず
/// 止まって見えるため。tally 無しは従来どおりフォルダー境界だけ。
const ALLOC_PROGRESS_EVERY_FILES: usize = 256;

/// `root` 配下を再帰的に列挙し、合計サイズを求める。
///
/// - `cancel` が立ったら [`AppError::OperationCancelled`] で抜ける。判定はフォルダー境界ごとで、
///   `list_directory` にもトークンを渡すのでバッチ境界でも効く。
/// - **起点自身が列挙できないときだけ `Err`** を返す。「サイズが分からなかった」と
///   「配下の一部が読めなかった」は別物で、後者は [`FolderSizeTotals::unreadable`] に数えて
///   走査を続ける（読めた分の合計は返す価値がある）。
/// - `progress` にはフォルダーを 1 つ読み終えるたびに、その時点の累計を渡す。呼び出し側が
///   間引く前提で、ここでは間引かない。
/// - `mask` は保持フィルター（#1347・#2229）の照合語。`Some` でトークンが残っていれば、
///   **ファイルだけ**一致したものに絞って `files` / `bytes` へ足す。フォルダーは絞らず必ず
///   辿る（`dirs` の数え方は変えない）——「配下の一致しないファイルまで含めた総量」ではなく
///   「マスクに合う分だけ」を答えるための絞り込みであって、木の形そのものを刈るわけではない。
///   `mask` が `None`、または `SubtreeMask::is_empty()` なら絞らない。メタデータ条件（`width:` 等,
///   #2577）は `metadata` で 1 件ずつ読んで評価し、読むマスクではファイルごとにもキャンセルを見る。
///
/// - `alloc` が `Some` ならディスク占有も求める（#1481）。数えるファイルごとに probe し、
///   **ファイル 1 件ごとにキャンセルを見る**（tally 無しはフォルダー境界のみ）。進捗も
///   `ALLOC_PROGRESS_EVERY_FILES` 件ごとに出す。
///
/// reparse point の扱いはモジュールドキュメントのとおり。フォルダーは
/// [`FileItem::is_opaque_reparse_point`](crate::domain::file_system::FileItem::is_opaque_reparse_point)
/// で降りるかを決め（#2409）、ファイルは名前代理だけ飛ばす（#1481）。tag を持たない FS（0）は
/// どちらでもリンク扱い。
///
/// 再帰ではなく明示スタックで持つのは、深い階層でネイティブスタックを溢れさせないため
/// （アーカイブやクラウドのパスは Windows のパス長制限に縛られない）。
pub fn measure_tree(
    fs: &dyn FileSystem,
    root: &VirtualPath,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(FolderSizeTotals),
    mask: Option<&SubtreeMask>,
    metadata: &dyn RoleResolver,
    mut alloc: Option<&mut AllocationTally<'_>>,
) -> Result<FolderSizeTotals, AppError> {
    // 1 回だけ組んで走査全体で使い回す（項目ごとに組むと小文字化やタイムゾーン解決が
    // 項目数ぶん繰り返される。`ItemCondition::matcher` のドキュメントと同じ理由）。
    let matcher = mask.filter(|m| !m.is_empty()).map(|m| m.matcher(metadata));
    // メタデータ条件（#2577）の読み取りは 1 件ずつハンドラーを起動する I/O なので、
    // フォルダー境界の確認だけでは止まるのが遅い。ファイルごとにも確認する。
    let reads_metadata = mask.is_some_and(SubtreeMask::reads_metadata);

    let mut totals = FolderSizeTotals::default();
    let mut pending = vec![root.clone()];
    // 起点だけは扱いが違う（列挙失敗が `Err`）。最初に取り出す 1 つがそれ。
    let mut root_pending = true;

    while let Some(dir) = pending.pop() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }
        let is_root = std::mem::replace(&mut root_pending, false);

        let mut sink = VecSink::default();
        match fs.list_directory(&dir.to_fs_path(), &mut sink, cancel) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) if is_root => return Err(e),
            Err(_) => {
                totals.unreadable += 1;
                continue;
            }
        }

        for item in sink.items {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            // フォルダーは中身を透過的に読めない reparse point すべてで止め（#2409。DFS link は別の
            // 共有を数え、HSM・ProjFS は降りると 1920 か取り戻しになる）、ファイルは名前代理だけ
            // 飛ばす（数えるだけで中身を読まないので、AppExecLink は 0 バイトとして数えてよい。#1481）。
            if item.is_link_reparse_point()
                || (item.file_type.is_dir() && item.is_opaque_reparse_point())
            {
                totals.skipped_links += 1;
                continue;
            }
            if item.file_type.is_dir() {
                totals.dirs += 1;
                // 子の導出はダブルクリック・ナビゲートと同一（`ApplyViewPropsJob` と同じ単一ソース）。
                pending.push(dir.child_for_listing_item(&item.path.to_string_lossy(), &item.name));
            } else {
                if let Some(matcher) = &matcher {
                    if reads_metadata && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    if !matcher.matches(&item) {
                        // 一致しないファイルは黙って飛ばす（読めなかったわけではないので
                        // `unreadable` には数えない）。
                        continue;
                    }
                }
                if let Some(tally) = alloc.as_deref_mut() {
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    tally.add_file(&mut totals, &item.path, item.size);
                    totals.files += 1;
                    totals.bytes = totals.bytes.saturating_add(item.size);
                    if totals.files % ALLOC_PROGRESS_EVERY_FILES == 0 {
                        progress(totals);
                    }
                    continue;
                }
                totals.files += 1;
                totals.bytes = totals.bytes.saturating_add(item.size);
            }
        }
        progress(totals);
    }

    Ok(totals)
}

/// 対象 1 件を測る。フォルダーは [`measure_tree`] で走査し、ファイルは一覧が持つサイズを返す。
///
/// ファイルを混ぜて選べるのは「選択したものの合計は何バイトか」に答えるため。ファイル側で
/// 改めて `get_item` を叩かないのは、一覧の値で足りるうえ、クラウドでは 1 件 1 往復になるため。
///
/// `mask` はフォルダー対象の配下だけに効く。**トップレベルの対象がファイルなら、`mask` に
/// 関わらず必ず数える**——利用者が選択で明示的に指した 1 件を、保持フィルターの照合語だけで
/// 黙って除くのは筋が通らない。
///
/// `alloc` が `Some` のとき、`target.path` が `Physical` なら probe で占有を求める。`Physical`
/// でなければ（クラウド・書庫・接続型など。対応する実体が無く占有を求められない）tally を使わず
/// 論理サイズで測り、そのファイル数を `alloc_unknown` に、バイト数を `allocated` に足して返す
/// （代用の規則はここだけ。ファイル・フォルダーとも同じ）。`None` なら FS を叩かない。
pub fn measure_target(
    fs: &dyn FileSystem,
    target: &FolderSizeTarget,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(FolderSizeTotals),
    mask: Option<&SubtreeMask>,
    metadata: &dyn RoleResolver,
    alloc: Option<&mut AllocationTally<'_>>,
) -> Result<FolderSizeTotals, AppError> {
    let physical = matches!(target.path, VirtualPath::Physical(_));
    let substitute = alloc.is_some() && !physical;
    let alloc = if physical { alloc } else { None };

    let mut totals = if !target.is_dir {
        let mut totals = FolderSizeTotals {
            bytes: target.size,
            files: 1,
            ..Default::default()
        };
        if let (Some(tally), VirtualPath::Physical(p)) = (alloc, &target.path) {
            tally.add_file(&mut totals, p, target.size);
        }
        totals
    } else {
        measure_tree(fs, &target.path, cancel, progress, mask, metadata, alloc)?
    };
    if substitute {
        totals.alloc_unknown += totals.files;
        totals.allocated = totals.allocated.saturating_add(totals.bytes);
    }
    Ok(totals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileItem;
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// reparse point の属性ビット（`FILE_ATTRIBUTE_REPARSE_POINT`）。
    const REPARSE: u32 = 0x0000_0400;

    /// メタデータを持たないリゾルバ（メタデータ条件を使わないテスト用）。
    struct NoMetadata;

    impl RoleResolver for NoMetadata {
        fn resolve(
            &self,
            _item: &crate::application::roles_updater::RoleItem,
            _kind: crate::application::roles_updater::RoleKind,
        ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
            Ok(crate::application::roles_updater::RoleValue::Metadata(None))
        }
    }

    /// パス → 幅の表を引くリゾルバ（表に無いパスは値なし）。
    struct WidthTable(Vec<(PathBuf, u32)>);

    impl RoleResolver for WidthTable {
        fn resolve(
            &self,
            item: &crate::application::roles_updater::RoleItem,
            _kind: crate::application::roles_updater::RoleKind,
        ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
            let meta = self.0.iter().find(|(p, _)| *p == item.path).map(|(_, w)| {
                std::sync::Arc::new(crate::domain::item_metadata::ItemMetadata {
                    width: Some(*w),
                    ..Default::default()
                })
            });
            Ok(crate::application::roles_updater::RoleValue::Metadata(meta))
        }
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    fn file(name: &str, parent: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(parent).join(name),
            FileType::File,
            size,
            None,
            0,
        )
    }

    fn dir_with(name: &str, parent: &str, attributes: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(parent).join(name),
            FileType::Directory,
            0,
            None,
            attributes,
        )
    }

    fn dir_tagged(name: &str, parent: &str, tag: u32) -> FileItem {
        dir_with(name, parent, REPARSE).with_reparse_tag(tag)
    }

    fn dir(name: &str, parent: &str) -> FileItem {
        dir_with(name, parent, 0)
    }

    fn measure(fs: &MockFileSystem, root: &str) -> Result<FolderSizeTotals, AppError> {
        measure_tree(fs, &vpath(root), None, &|_| {}, None, &NoMetadata, None)
    }

    /// 配下を再帰的に足し合わせること。深さ 2 まで降り、途中のフォルダー自身は 0 のまま
    /// （フォルダーの `size` を足してしまうと二重計上になる）。
    #[test]
    fn sums_file_sizes_recursively() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), dir("sub", r"C:\root")],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![
                file("b.txt", r"C:\root\sub", 20),
                dir("deep", r"C:\root\sub"),
            ],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub\deep"),
            vec![file("c.txt", r"C:\root\sub\deep", 30)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 60, "全階層のファイルを足すべき");
        assert_eq!(totals.files, 3);
        assert_eq!(totals.dirs, 2, "起点自身は数えない");
        assert!(!totals.is_partial());
    }

    /// `..` は数えない。数えると親フォルダーが子として混ざり、走査が親側へ広がる。
    #[test]
    fn parent_dir_entry_is_ignored() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                FileItem::new(
                    "..".to_string(),
                    PathBuf::from(r"C:\"),
                    FileType::ParentDir,
                    0,
                    None,
                    0,
                ),
                file("a.txt", r"C:\root", 10),
            ],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 10);
        assert_eq!(totals.dirs, 0, "`..` をフォルダーとして数えてはならない");
    }

    /// 配下の 1 枝が読めなくても、読めた分の合計は返す。飛ばした枝は数える
    /// （黙って落とすと、実際より小さい数字が正しい顔で出る）。
    #[test]
    fn unreadable_branch_is_counted_and_walk_continues() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("a.txt", r"C:\root", 10),
                dir("denied", r"C:\root"),
                dir("ok", r"C:\root"),
            ],
        );
        // `denied` は登録しない＝列挙が `PathNotFound` で失敗する。
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\ok"),
            vec![file("b.txt", r"C:\root\ok", 5)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 15, "読めた枝の合計は返すべき");
        assert_eq!(totals.unreadable, 1);
        assert!(totals.is_partial(), "但し書きが要る状態のはず");
    }

    /// 起点そのものが読めないのは `Err`。配下の失敗（上のテスト）とは別物で、
    /// 0 バイトとして返すと「空のフォルダー」と区別が付かない。
    #[test]
    fn unreadable_root_is_an_error() {
        let fs = MockFileSystem::new(vec![]);
        let err = measure(&fs, r"C:\missing").unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "実際: {err:?}");
    }

    /// reparse point は降りずに数える。辿ると junction cycle で終わらないうえ、
    /// リンク先の実体を二重に数えることになる。
    #[test]
    fn reparse_points_are_skipped_not_followed() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("a.txt", r"C:\root", 10),
                dir_with("junction", r"C:\root", REPARSE),
            ],
        );
        // 辿ってしまった場合にだけ効く中身。件数で気付けるよう十分大きくしておく。
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\junction"),
            vec![file("huge.bin", r"C:\root\junction", 1_000_000)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 10, "リンクの先を数えてはならない");
        assert_eq!(totals.skipped_links, 1);
        assert_eq!(totals.dirs, 0, "降りないフォルダーは数に入れない");
        assert!(
            !fs.get_calls()
                .contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                    r"C:\root\junction"
                ))),
            "reparse point を列挙してはならない"
        );
    }

    /// クラウドのプレースホルダー（tag 0x9000601A）のフォルダーは名前代理でないので降りて
    /// 中を数える（#1481）。本アプリの既定モードの列挙ではこの形（reparse 属性つき）では
    /// 届かず（#2397）、届く経路は確認していない。名前代理でない tag の扱いを固定する
    /// テストとして残す。
    #[test]
    fn cloud_placeholder_folder_is_descended() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![dir_tagged("OneDrive", r"C:\root", 0x9000_601A)],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\OneDrive"),
            vec![file("a.txt", r"C:\root\OneDrive", 70)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 70);
        assert_eq!(totals.files, 1);
        assert_eq!(totals.dirs, 1);
        assert_eq!(totals.skipped_links, 0);
    }

    /// クラウドのプレースホルダーのファイルも数える（#1481）。
    ///
    /// 実ローカルの既定モードでは Cloud Files はそもそも reparse に見えず、expose モードで
    /// 見えても透過 tag なので `classify_file_type` が `File` 型にする（#2402）。ここでは
    /// tag が見えている側を材料にし、種別も実態どおり `File` にする。
    #[test]
    fn cloud_placeholder_file_is_counted() {
        let fs = MockFileSystem::new(vec![]);
        let placeholder = FileItem::new(
            "p.bin".to_string(),
            PathBuf::from(r"C:\root").join("p.bin"),
            FileType::File,
            500,
            None,
            REPARSE,
        )
        .with_reparse_tag(0x9000_601A);
        fs.set_directory_listing(PathBuf::from(r"C:\root"), vec![placeholder]);

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 500);
        assert_eq!(totals.files, 1);
        assert_eq!(totals.skipped_links, 0);
    }

    /// 名前代理（ジャンクション 0xA0000003・シンボリックリンク 0xA000000C）は降りない（#1481）。
    #[test]
    fn name_surrogate_reparse_is_skipped() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                dir_tagged("junc", r"C:\root", 0xA000_0003),
                dir_tagged("sym", r"C:\root", 0xA000_000C),
            ],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\junc"),
            vec![file("huge.bin", r"C:\root\junc", 1_000_000)],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sym"),
            vec![file("huge.bin", r"C:\root\sym", 1_000_000)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 0);
        assert_eq!(totals.skipped_links, 2);
        let calls = fs.get_calls();
        for d in [r"C:\root\junc", r"C:\root\sym"] {
            assert!(
                !calls.contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                    d
                ))),
                "{d} を列挙してはならない"
            );
        }
    }

    /// 名前代理でない opaque なフォルダー（DFS link 0x8000000A・HSM 0x80000004・ProjFS
    /// 0x9000001C）にも降りない（#2409）。DFS link へ降りると DFS クライアントが別の共有を列挙し、
    /// その中身まで合計に入る。
    ///
    /// 落ちる条件: フォルダーの判定を `is_link_reparse_point()` に戻す（子の 1,000,000 バイトが
    /// 足され、`dirs` にも数える）。
    #[test]
    fn opaque_non_surrogate_folders_are_skipped() {
        let fs = MockFileSystem::new(vec![]);
        let tagged = [
            ("dfs", 0x8000_000A),
            ("hsm", 0x8000_0004),
            ("projfs", 0x9000_001C),
        ];
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            tagged
                .iter()
                .map(|(name, tag)| dir_tagged(name, r"C:\root", *tag))
                .collect(),
        );
        for (name, _) in tagged {
            let d = format!(r"C:\root\{name}");
            fs.set_directory_listing(PathBuf::from(&d), vec![file("huge.bin", &d, 1_000_000)]);
        }

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(
            totals.bytes, 0,
            "別の共有・取り戻し先の中身を数えてはならない"
        );
        assert_eq!(totals.skipped_links, 3);
        assert_eq!(totals.dirs, 0, "降りないフォルダーは数に入れない");
        assert_eq!(totals.unreadable, 0);
        let calls = fs.get_calls();
        for (name, _) in tagged {
            let d = format!(r"C:\root\{name}");
            assert!(
                !calls.contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                    &d
                ))),
                "{d} を列挙してはならない"
            );
        }
    }

    /// ファイルは名前代理でない reparse point を数える（#1481 の扱いを #2409 でも保つ）。
    /// AppExecLink（`Symlink` 型・0x8000001B）は 0 バイト、重複除去（0x80000013）は論理サイズで。
    ///
    /// 落ちる条件: ファイル側まで `is_opaque_reparse_point()` で飛ばす（AppExecLink が
    /// `skipped_links` に入り `files` が減る）。
    #[test]
    fn non_surrogate_reparse_files_are_still_counted() {
        let fs = MockFileSystem::new(vec![]);
        let tagged_file = |name: &str, file_type: FileType, size: u64, tag: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(r"C:\root").join(name),
                file_type,
                size,
                None,
                REPARSE | 0x20,
            )
            .with_reparse_tag(tag)
        };
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                tagged_file("app.exe", FileType::Symlink, 0, 0x8000_001B),
                tagged_file("dedup.bin", FileType::File, 7, 0x8000_0013),
            ],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.files, 2, "AppExecLink も重複除去ファイルも数える");
        assert_eq!(totals.bytes, 7);
        assert_eq!(totals.skipped_links, 0);
    }

    /// ファイルでも名前代理（シンボリックリンク 0xA000000C）と tag 0（tag を持たない FS）の
    /// reparse point は数えずに飛ばす（#1481。#2409 でフォルダーと判定が分かれた後も保つ）。
    ///
    /// 落ちる条件: 判定を `is_dir() && is_opaque_reparse_point()` だけにする（ファイル側の
    /// `is_link_reparse_point()` を落とす。リンクが `files` / `bytes` に入る）。
    #[test]
    fn name_surrogate_and_untagged_reparse_files_are_skipped() {
        let fs = MockFileSystem::new(vec![]);
        let reparse_file = |name: &str, tag: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(r"C:\root").join(name),
                FileType::Symlink,
                123,
                None,
                REPARSE | 0x20,
            )
            .with_reparse_tag(tag)
        };
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                reparse_file("link.txt", 0xA000_000C),
                reparse_file("untagged.txt", 0),
                file("a.txt", r"C:\root", 10),
            ],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.skipped_links, 2);
        assert_eq!(totals.files, 1, "リンクをファイルとして数えてはならない");
        assert_eq!(totals.bytes, 10);
    }

    /// ユーザーが明示的に選んだ起点は、それ自体が reparse point でも 1 回は降りる。
    /// 「このジャンクションの中身は何バイトか」に 0 と答えるのは答えになっていない。
    #[test]
    fn an_explicitly_chosen_reparse_point_root_is_measured() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\link"),
            vec![file("a.txt", r"C:\link", 42)],
        );

        let target = FolderSizeTarget {
            path: vpath(r"C:\link"),
            name: "link".to_string(),
            size: 0,
            is_dir: true,
            cache_key: None,
            modified: None,
        };
        let totals = measure_target(&fs, &target, None, &|_| {}, None, &NoMetadata, None).unwrap();
        assert_eq!(totals.bytes, 42);
    }

    /// ファイルは走査せず一覧のサイズをそのまま使う（クラウドで 1 件 1 往復にしない）。
    #[test]
    fn a_file_target_uses_the_listed_size_without_listing() {
        let fs = MockFileSystem::new(vec![]);
        let target = FolderSizeTarget {
            path: vpath(r"C:\root\a.txt"),
            name: "a.txt".to_string(),
            size: 123,
            is_dir: false,
            cache_key: None,
            modified: None,
        };

        let totals = measure_target(&fs, &target, None, &|_| {}, None, &NoMetadata, None).unwrap();
        assert_eq!(totals.bytes, 123);
        assert_eq!(totals.files, 1);
        assert!(
            fs.get_calls().is_empty(),
            "ファイルのために FS を叩いてはならない: {:?}",
            fs.get_calls()
        );
    }

    /// 既に立っているキャンセルは 1 フォルダーも列挙せずに抜ける。
    #[test]
    fn cancellation_aborts_before_listing() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10)],
        );
        let cancel = AtomicBool::new(true);

        let err = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            Some(&cancel),
            &|_| {},
            None,
            &NoMetadata,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, AppError::OperationCancelled));
        assert!(fs.get_calls().is_empty(), "キャンセル時は列挙しない");
    }

    /// 走査の途中で立ったキャンセルもフォルダー境界で効く。**残りの枝を読まない**ことまで見る
    /// （キャンセルが効かなければ `sub` が列挙され、呼び出し記録に現れる）。
    #[test]
    fn cancellation_aborts_midway() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![dir("sub", r"C:\root"), file("a.txt", r"C:\root", 10)],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![file("b.txt", r"C:\root\sub", 20)],
        );
        let cancel = AtomicBool::new(false);

        let err = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            Some(&cancel),
            &|_| {
                cancel.store(true, Ordering::Relaxed);
            },
            None,
            &NoMetadata,
            None,
        )
        .unwrap_err();

        assert!(matches!(err, AppError::OperationCancelled));
        assert!(
            !fs.get_calls()
                .contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                    r"C:\root\sub"
                ))),
            "キャンセル後に残りの枝を読んではならない"
        );
    }

    /// 進捗はフォルダーを読み終えるたびに、その時点の累計で届く。
    #[test]
    fn progress_reports_running_totals_per_folder() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), dir("sub", r"C:\root")],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![file("b.txt", r"C:\root\sub", 20)],
        );

        let seen = Mutex::new(Vec::new());
        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|t| seen.lock().unwrap().push(t.bytes),
            None,
            &NoMetadata,
            None,
        )
        .unwrap();

        let seen = seen.into_inner().unwrap();
        assert_eq!(seen, vec![10, 30], "フォルダーごとに累計が届くべき");
        assert_eq!(seen.last().copied(), Some(totals.bytes));
    }

    /// 複数対象の総計は各結果の足し合わせで、但し書きの根拠も伝播する。
    #[test]
    fn totals_add_up_across_targets() {
        let mut sum = FolderSizeTotals::default();
        sum.add(FolderSizeTotals {
            bytes: 10,
            files: 1,
            ..Default::default()
        });
        sum.add(FolderSizeTotals {
            bytes: 20,
            files: 2,
            dirs: 1,
            unreadable: 1,
            skipped_links: 0,
            ..Default::default()
        });

        assert_eq!(sum.bytes, 30);
        assert_eq!(sum.files, 3);
        assert_eq!(sum.dirs, 1);
        assert_eq!(sum.unreadable, 1);
        assert!(sum.is_partial(), "1 つでも不完全なら総計も不完全");
    }

    // ─── 保持フィルターのマスク（#1347・#2229） ─────────────────────────────────

    /// マスクに一致するファイルだけを足す。フォルダーは絞らず必ず辿る（`dirs` の数え方は
    /// マスク無しと変わらない）。
    #[test]
    fn masked_measure_counts_matching_files_only() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("x.jpg", r"C:\root", 10),
                file("y.txt", r"C:\root", 20),
                dir("sub", r"C:\root"),
            ],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![file("z.jpg", r"C:\root\sub", 5)],
        );

        let parsed = SubtreeMask::parse("*.jpg");
        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            Some(&parsed),
            &NoMetadata,
            None,
        )
        .unwrap();

        assert_eq!(totals.bytes, 15, "*.jpg に一致するファイルだけを足すべき");
        assert_eq!(totals.files, 2);
        assert_eq!(totals.dirs, 1, "マスクがあってもフォルダーは必ず辿る");

        // 対照: マスクを外すと `y.txt` の分も足されて 35 になる。
        let unmasked = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            None,
        )
        .unwrap();
        assert_eq!(unmasked.bytes, 35);
    }

    /// メタデータ条件のマスク（#2577）は、ファイルごとに値を読んで一致したものだけを数える。
    /// 落ちる条件: メタデータ条件を落とす（全 jpg を数える）、または値なしを一致扱いにする。
    #[test]
    fn masked_measure_reads_metadata() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("big.jpg", r"C:\root", 10),
                file("small.jpg", r"C:\root", 20),
                file("none.jpg", r"C:\root", 40),
                dir("sub", r"C:\root"),
            ],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![file("big2.jpg", r"C:\root\sub", 5)],
        );
        let resolver = WidthTable(vec![
            (PathBuf::from(r"C:\root\big.jpg"), 4000),
            (PathBuf::from(r"C:\root\small.jpg"), 800),
            (PathBuf::from(r"C:\root\sub\big2.jpg"), 2000),
        ]);
        let mask = SubtreeMask::parse("*.jpg width:>1000");

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            Some(&mask),
            &resolver,
            None,
        )
        .unwrap();

        assert_eq!(totals.bytes, 15, "幅 > 1000 の 2 件だけを足すべき");
        assert_eq!(totals.files, 2);
        assert_eq!(totals.dirs, 1);
    }

    /// 読むたびに呼び出しを数え、最初の 1 回で中断を立てるリゾルバ。
    struct CancelOnRead<'a> {
        cancel: &'a AtomicBool,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl RoleResolver for CancelOnRead<'_> {
        fn resolve(
            &self,
            _item: &crate::application::roles_updater::RoleItem,
            _kind: crate::application::roles_updater::RoleKind,
        ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.cancel.store(true, Ordering::Relaxed);
            Ok(crate::application::roles_updater::RoleValue::Metadata(None))
        }
    }

    /// メタデータ条件のマスク（#2577）では、同じフォルダーの中でもファイルごとに中断を見る。
    ///
    /// 落ちる条件: 中断の確認がフォルダー境界だけで、1 件目の読み取り中に中断されても同じ
    /// フォルダーの残りを読み続ける。
    #[test]
    fn masked_measure_stops_reading_metadata_at_cancellation() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("a.jpg", r"C:\root", 1),
                file("b.jpg", r"C:\root", 1),
                file("c.jpg", r"C:\root", 1),
            ],
        );
        let cancel = AtomicBool::new(false);
        let resolver = CancelOnRead {
            cancel: &cancel,
            calls: Default::default(),
        };
        let mask = SubtreeMask::parse("*.jpg width:>1000");

        let res = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            Some(&cancel),
            &|_| {},
            Some(&mask),
            &resolver,
            None,
        );

        assert!(matches!(res, Err(AppError::OperationCancelled)));
        assert_eq!(resolver.calls.load(Ordering::Relaxed), 1);
    }

    /// トップレベルの対象がファイルなら、マスクに関わらず必ず数える（利用者が明示的に
    /// 選んだ 1 件を、保持フィルターの照合語だけで黙って除くのは筋が通らない）。
    #[test]
    fn masked_measure_still_counts_a_selected_file() {
        let fs = MockFileSystem::new(vec![]);
        let target = FolderSizeTarget {
            path: vpath(r"C:\root\a.txt"),
            name: "a.txt".to_string(),
            size: 123,
            is_dir: false,
            cache_key: None,
            modified: None,
        };
        let parsed = SubtreeMask::parse("*.jpg");

        let totals = measure_target(
            &fs,
            &target,
            None,
            &|_| {},
            Some(&parsed),
            &NoMetadata,
            None,
        )
        .unwrap();

        assert_eq!(
            totals.bytes, 123,
            "名前が一致しなくても、選んだファイルそのものは従来どおり数えるべき"
        );
        assert_eq!(totals.files, 1);
    }

    // ─── ディスク占有（#1481） ─────────────────────────────────────────────────

    /// `MockProbe::new` の 1 行（パス, 占有, link_id）。
    type ProbeRow<'a> = (&'a str, u64, Option<(u64, u128)>);

    /// モック probe の応答表。載っていないパスは `Err`。呼ばれたパスを記録する。
    struct MockProbe {
        table: std::collections::HashMap<PathBuf, FileAllocation>,
        calls: Mutex<Vec<PathBuf>>,
    }

    impl MockProbe {
        fn new(entries: &[ProbeRow<'_>]) -> Self {
            Self {
                table: entries
                    .iter()
                    .map(|(p, allocated, link_id)| {
                        (
                            PathBuf::from(p),
                            FileAllocation {
                                allocated: *allocated,
                                link_id: *link_id,
                            },
                        )
                    })
                    .collect(),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn probe(&self, path: &std::path::Path) -> Result<FileAllocation, AppError> {
            self.calls.lock().unwrap().push(path.to_path_buf());
            self.table
                .get(path)
                .copied()
                .ok_or_else(|| AppError::PathNotFound(path.display().to_string()))
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    fn file_target(path: &str, size: u64) -> FolderSizeTarget {
        FolderSizeTarget {
            path: vpath(path),
            name: "f".to_string(),
            size,
            is_dir: false,
            cache_key: None,
            modified: None,
        }
    }

    fn dir_target(path: &str) -> FolderSizeTarget {
        FolderSizeTarget {
            path: vpath(path),
            name: "d".to_string(),
            size: 0,
            is_dir: true,
            cache_key: None,
            modified: None,
        }
    }

    /// 占有は probe の返した値の和になる（論理サイズではない）。
    #[test]
    fn allocation_sums_probe_results() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), file("b.txt", r"C:\root", 20)],
        );
        let mock = MockProbe::new(&[
            (r"C:\root\a.txt", 4096, None),
            (r"C:\root\b.txt", 8192, None),
        ]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(totals.allocated, 12288);
        assert_eq!(totals.bytes, 30, "論理サイズは別に数える");
        assert_eq!(totals.alloc_unknown, 0);
        assert_eq!(totals.deduped_links, 0);
    }

    /// 同じ実体の 2 つの名前は占有を 1 回だけ数える。論理サイズは名前ごとに足す。
    #[test]
    fn hardlink_counted_once_within_tree() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), file("b.txt", r"C:\root", 10)],
        );
        let id = Some((1, 7));
        let mock = MockProbe::new(&[(r"C:\root\a.txt", 4096, id), (r"C:\root\b.txt", 4096, id)]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(totals.allocated, 4096, "占有は 1 回だけ");
        assert_eq!(totals.deduped_links, 1);
        assert_eq!(totals.bytes, 20, "論理サイズは 2 回とも足す");
        assert_eq!(totals.files, 2);
    }

    /// tally を共有すれば、対象をまたいでも二重に足さない。
    #[test]
    fn hardlink_counted_once_across_targets() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(PathBuf::from(r"C:\one"), vec![file("a.txt", r"C:\one", 10)]);
        fs.set_directory_listing(PathBuf::from(r"C:\two"), vec![file("b.txt", r"C:\two", 10)]);
        let id = Some((1, 7));
        let mock = MockProbe::new(&[(r"C:\one\a.txt", 4096, id), (r"C:\two\b.txt", 4096, id)]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let mut sum = FolderSizeTotals::default();
        for t in [dir_target(r"C:\one"), dir_target(r"C:\two")] {
            sum.add(
                measure_target(&fs, &t, None, &|_| {}, None, &NoMetadata, Some(&mut tally))
                    .unwrap(),
            );
        }

        assert_eq!(sum.allocated, 4096);
        assert_eq!(sum.deduped_links, 1);
    }

    /// 占有を取れなければ論理サイズで代用し、数える。論理の完全性は損なわないので
    /// `is_partial` は立たない（キャッシュの可否は論理だけで決める）。
    #[test]
    fn probe_failure_falls_back_to_logical_size() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10)],
        );
        let mock = MockProbe::new(&[]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(totals.alloc_unknown, 1);
        assert_eq!(totals.allocated, 10);
        assert!(!totals.is_partial());
    }

    /// tally が無ければ probe を一切呼ばず、占有は 0 のまま。
    #[test]
    fn no_tally_never_probes() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10)],
        );
        let mock = MockProbe::new(&[(r"C:\root\a.txt", 4096, None)]);

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            None,
        )
        .unwrap();

        assert_eq!(mock.call_count(), 0);
        assert_eq!(totals.allocated, 0);
        assert_eq!(totals.alloc_unknown, 0);
    }

    /// ファイル対象も Physical なら probe して占有を足す（非 Physical の代用は別テスト）。
    #[test]
    fn file_target_is_probed_in_on_disk_mode() {
        let fs = MockFileSystem::new(vec![]);
        let mock = MockProbe::new(&[(r"C:\root\a.txt", 4096, None)]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let totals = measure_target(
            &fs,
            &file_target(r"C:\root\a.txt", 10),
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(mock.call_count(), 1);
        assert_eq!(totals.allocated, 4096);
        assert_eq!(totals.bytes, 10);
    }

    /// マスクで除外されたファイルは probe しない（占有にも足さない）。
    #[test]
    fn masked_out_files_are_not_probed() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("x.jpg", r"C:\root", 10), file("y.txt", r"C:\root", 20)],
        );
        let mock = MockProbe::new(&[
            (r"C:\root\x.jpg", 4096, None),
            (r"C:\root\y.txt", 4096, None),
        ]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);
        let parsed = SubtreeMask::parse("*.jpg");

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            Some(&parsed),
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(
            *mock.calls.lock().unwrap(),
            vec![PathBuf::from(r"C:\root\x.jpg")]
        );
        assert_eq!(totals.allocated, 4096);
    }

    /// tally があるときはファイルごとにキャンセルを見る。probe の中で立てたら、同じフォルダーの
    /// 次のファイルは probe しない。
    #[test]
    fn cancellation_checked_per_file_with_tally() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), file("b.txt", r"C:\root", 10)],
        );
        let cancel = AtomicBool::new(false);
        let calls = Mutex::new(0usize);
        let probe = |_: &std::path::Path| {
            *calls.lock().unwrap() += 1;
            cancel.store(true, Ordering::Relaxed);
            Ok(FileAllocation {
                allocated: 4096,
                link_id: None,
            })
        };
        let mut tally = AllocationTally::new(&probe);

        let err = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            Some(&cancel),
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap_err();

        assert!(matches!(err, AppError::OperationCancelled));
        assert_eq!(*calls.lock().unwrap(), 1, "2 件目は probe してはならない");
    }

    /// Physical でない `VirtualPath`（`to_fs_path()` が mock の登録パスと一致する `Shell`）。
    fn non_physical(path: &str) -> VirtualPath {
        VirtualPath::Shell(path.to_string())
    }

    /// Physical でないフォルダー対象は tally を使わず（probe 0 回）、論理サイズで代用して
    /// ファイル数ぶんを `alloc_unknown` に数える。
    #[test]
    fn non_physical_folder_target_substitutes_logical_size() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), file("b.txt", r"C:\root", 20)],
        );
        let mock = MockProbe::new(&[
            (r"C:\root\a.txt", 4096, None),
            (r"C:\root\b.txt", 4096, None),
        ]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);
        let target = FolderSizeTarget {
            path: non_physical(r"C:\root"),
            ..dir_target(r"C:\root")
        };

        let totals = measure_target(
            &fs,
            &target,
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(mock.call_count(), 0);
        assert_eq!(totals.files, 2);
        assert_eq!(totals.bytes, 30);
        assert_eq!(totals.alloc_unknown, totals.files);
        assert_eq!(totals.allocated, totals.bytes);
    }

    /// Physical でないファイル対象も probe せず、論理サイズで代用して 1 件を数える。
    #[test]
    fn non_physical_file_target_substitutes_logical_size() {
        let fs = MockFileSystem::new(vec![]);
        let mock = MockProbe::new(&[(r"C:\root\a.txt", 4096, None)]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);
        let target = FolderSizeTarget {
            path: non_physical(r"C:\root\a.txt"),
            ..file_target(r"C:\root\a.txt", 10)
        };

        let totals = measure_target(
            &fs,
            &target,
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(mock.call_count(), 0);
        assert_eq!(totals.alloc_unknown, 1);
        assert_eq!(totals.allocated, 10);
    }

    /// 占有モードでは 1 フォルダー内でも途中経過を出す（600 件で 256・512 件目と終端の 3 回）。
    /// tally 無しはフォルダー境界の 1 回だけ。
    #[test]
    fn progress_is_reported_within_a_folder_with_tally() {
        let fs = MockFileSystem::new(vec![]);
        let items: Vec<FileItem> = (0..600)
            .map(|i| file(&format!("f{i}.txt"), r"C:\root", 1))
            .collect();
        fs.set_directory_listing(PathBuf::from(r"C:\root"), items);
        let probe = |_: &std::path::Path| {
            Ok(FileAllocation {
                allocated: 4096,
                link_id: None,
            })
        };

        let count = std::cell::Cell::new(0usize);
        let mut tally = AllocationTally::new(&probe);
        measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| count.set(count.get() + 1),
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();
        assert!(count.get() >= 3, "実際: {}", count.get());

        count.set(0);
        measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| count.set(count.get() + 1),
            None,
            &NoMetadata,
            None,
        )
        .unwrap();
        assert_eq!(count.get(), 1);
    }
}
