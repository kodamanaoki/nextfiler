//! voidtools Everything を `search://` の外部索引として使う（#651）。
//!
//! 既定の再帰走査（`RecursiveWalkSearchBackend`）は大きなドライブで遅い。Everything が
//! 常駐していれば NTFS の索引から即答できるので、ローカルフォルダーを基底とする検索を
//! [`SearchIndex`] 経由で先取りし、居なければ・索引に無ければ**同じ `SearchFileSystem` が
//! その場で走査へ落ちる**。結果が変わるのは速さだけで、行の実体（開く・消す・コピー）は
//! すべてローカル FS へ委譲されたまま。
//!
//! 構成:
//!
//! - [`ipc`] — `WM_COPYDATA` の QUERY2 プロトコル（要求の組み立て・返信の解釈・返信窓と待ち）。
//! - [`coverage`] — Everything の除外設定を読み、基底**全体**が索引にあるかを判定する。
//! - [`syntax`] — [`SearchQuery`] → Everything の検索文字列と、引き受けない条件の判定。
//! - [`EverythingIndex`] — 2 つを束ねた [`SearchIndex`] 実装。行の組み立て（所在・種別）もここ。
//! - [`EverythingSearchBackend`] — 検索バックエンドのレジストリへ登録する
//!   [`SearchBackendProvider`](crate::domain::search_backend::SearchBackendProvider) 実装。
//!
//! **Everything の答えをそのまま信じない**のは他のサーバーサイド検索（#1301）と同じで、行は
//! `SearchFileSystem` の `FilteringSink` で名前・種類・更新日時・タグを再照合してから出る。
//! ここでは「索引で絞れるだけ絞る」。
//!
//! 索引の鮮度は Everything に依る（NTFS は USN ジャーナルでほぼ即時、それ以外の媒体は再走査
//! 間隔）。索引対象外の場所（既定ではネットワークドライブ・除外フォルダー）は
//! [`SearchIndex::covers`] が偽を返して走査へ落ちる。

pub mod coverage;
pub mod ipc;
pub mod syntax;

use crate::domain::FileSystem;
use crate::domain::archive_provider::is_archive_extension;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{FileItem, FileType, ListingSink, RelativeLocation};
use crate::domain::search_backend::{SearchBackendProvider, SearchIndex, SearchIndexToggle};
use crate::domain::tag::TagStoreSource;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::search_filesystem::SearchFileSystem;
use ipc::{Hit, IpcError, ReplyWindow, find_everything_window};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

pub use ipc::probe_version;

/// 1 往復で受け取る行数。1000 件で ~250 KB・数十 ms（実測）。ページ境界でキャンセルを見る
/// ので、これ以上大きくしても速くならず、取り消しの応答だけ鈍る。
const PAGE_SIZE: u32 = 1000;

/// [`SearchIndex::covers`] の締切。Everything が新しいボリュームを索引化している最中は
/// 返信が数秒遅れる（`subst` 直後に 7 秒を実測）。ここで待ち切れなければ走査へ落ちるだけで
/// 結果は変わらないので、短めにして「Everything を待つより走査したほうが速い」場面を切る。
const COVERS_DEADLINE: Duration = Duration::from_secs(3);

/// [`SearchIndex::search`] の 1 ページあたりの締切。途中で切れると走査へは落とせない
/// （既に流した行が重複する）ので、こちらは余裕を持たせる。
const PAGE_DEADLINE: Duration = Duration::from_secs(15);

/// 「場所」列（#1303）の区切り。ローカル基底なので `\`。
const SEPARATOR: char = '\\';

/// Everything の索引を [`SearchIndex`] として見せる。状態は持たない（窓は往復ごとに引く）。
#[derive(Debug, Default, Clone, Copy)]
pub struct EverythingIndex;

impl SearchIndex for EverythingIndex {
    fn supports_query(&self, query: &SearchQuery) -> bool {
        syntax::supports_query(query)
    }

    fn covers(&self, base: &Path, cancel: Option<&AtomicBool>) -> bool {
        let Some(everything) = find_everything_window() else {
            log::info!(
                "search(everything): base={} Everything is not running → recursive walk",
                base.display()
            );
            return false;
        };
        // 1.4.x 以外（1.5 alpha が 1.4 の窓を出しているとき）は設定の形が違い、被覆を証明
        // できないので引き受けない。
        match ipc::probe_version_parts(everything) {
            Some(parts) if ipc::is_supported_version(parts) => {}
            Some(parts) => {
                log::info!(
                    "search(everything): base={} Everything {}.{}.{}.{} is not 1.4 → recursive walk",
                    base.display(),
                    parts[0],
                    parts[1],
                    parts[2],
                    parts[3]
                );
                return false;
            }
            None => {
                log::info!(
                    "search(everything): base={} Everything did not report its version → recursive walk",
                    base.display()
                );
                return false;
            }
        }
        let Ok(window) = ReplyWindow::new() else {
            log::warn!("search(everything): could not create the reply window → recursive walk");
            return false;
        };
        // 「基底配下に 1 件でもあるか」。索引に無い場所（ネットワーク・除外）と実在しない
        // フォルダーは 0 件・エラー無しで返る（実測）ので、これが「答えられるか」の判定になる。
        // 索引に載っているが本当に空のフォルダーも偽になるが、その走査は一瞬で終わる。
        let prefix = syntax::base_prefix(base);
        let probe = format!("\"{prefix}\"");
        match window.query(everything, &probe, 0, 1, COVERS_DEADLINE, cancel) {
            // 1 件あっても、基底の一部が Everything の除外設定に当たっていれば索引はその部分を
            // 返さず、後段の再照合は無いものを回収できない。設定を読んで基底**全体**の被覆を
            // 確かめ、証明できなければ走査へ（[`coverage`]）。
            Ok(reply) if reply.total > 0 => match coverage::base_fully_indexed(everything, &prefix)
            {
                Ok(()) => true,
                Err(why) => {
                    log::info!(
                        "search(everything): base={} not fully covered ({why}) → recursive walk",
                        base.display()
                    );
                    false
                }
            },
            Ok(_) => {
                log::info!(
                    "search(everything): base={} not covered by the index → recursive walk",
                    base.display()
                );
                false
            }
            Err(e) => {
                log::warn!(
                    "search(everything): base={} probe failed ({e}) → recursive walk",
                    base.display()
                );
                false
            }
        }
    }

    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let everything = find_everything_window().ok_or_else(no_reply)?;
        let window = ReplyWindow::new().map_err(|_| no_reply())?;
        let prefix = syntax::base_prefix(base);
        let search = syntax::build_search(base, query);
        let mut locations: HashMap<String, Option<RelativeLocation>> = HashMap::new();
        let mut offset: u32 = 0;
        let mut pages: u32 = 0;
        let total = loop {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(AppError::OperationCancelled);
            }
            let reply = window
                .query(
                    everything,
                    &search,
                    offset,
                    PAGE_SIZE,
                    PAGE_DEADLINE,
                    cancel,
                )
                .map_err(|e| match e {
                    IpcError::Cancelled => AppError::OperationCancelled,
                    other => {
                        log::warn!(
                            "search(everything): base={} page at {offset} failed: {other}",
                            base.display()
                        );
                        no_reply()
                    }
                })?;
            pages += 1;
            let received = reply.hits.len() as u32;
            let items = hits_to_items(&prefix, reply.hits, &mut locations);
            if !items.is_empty() {
                sink.push_batch(items);
            }
            offset = offset.saturating_add(received);
            if received == 0 || offset >= reply.total {
                break reply.total;
            }
        };
        log::info!(
            "search(everything): base={} total={total} pages={pages}",
            base.display()
        );
        Ok(())
    }
}

/// 途中で返信が途絶えた。走査へは落とさず（重複するので）検索のエラーとして見せる。
fn no_reply() -> AppError {
    AppError::SearchUnsupported(ErrorDetail::key("search-everything-no-reply"))
}

/// 返信の行を一覧の項目へ組み替える。
///
/// - **基底の外の行は捨てる。** 検索文字列の先頭に置いた `"C:\base\"` は全パスに対する
///   部分一致で、ドライブ文字と `:` の並びはパスの途中に現れないので実際には前方一致に
///   なるが、契約としてはここで確かめる。比較は**大文字小文字を無視**する——Everything は
///   ディスク上の綴りで返し、基底は利用者が打った綴りのままだから。
/// - 所在（`relative_dir`, #1303）は親フォルダーから基底を剥がした名前列。フォルダー単位で
///   1 本作って `locations` で共有する（走査が 1 フレーム 1 本にしているのと同じ費用感）。
///   正規ロケーションは `VirtualPath::Physical(親)`——ローカル基底では組み立てに application
///   層の助けが要らない。
/// - 種別はローカル FS の列挙（`local_filesystem::query`）と同じ規則で決める。
pub(crate) fn hits_to_items(
    prefix: &str,
    hits: Vec<Hit>,
    locations: &mut HashMap<String, Option<RelativeLocation>>,
) -> Vec<FileItem> {
    hits.into_iter()
        .filter_map(|hit| {
            let Some(rest) = strip_prefix_ci(&hit.full_path, prefix) else {
                log::debug!(
                    "search(everything): dropped a hit outside the base: {}",
                    hit.full_path
                );
                return None;
            };
            // 親の相対部分 = 剥がした残りからファイル名を除いたもの。
            let relative_parent = rest.rfind(SEPARATOR).map(|cut| &rest[..cut]).unwrap_or("");
            let parent_len = hit.full_path.len() - rest.len() + relative_parent.len();
            let parent = &hit.full_path[..parent_len];
            let rel = locations
                .entry(parent.to_string())
                .or_insert_with(|| {
                    let segments: Vec<std::sync::Arc<str>> = relative_parent
                        .split(SEPARATOR)
                        .filter(|s| !s.is_empty())
                        .map(std::sync::Arc::from)
                        .collect();
                    RelativeLocation::new(segments, SEPARATOR).map(|rel| {
                        rel.with_location(Some(VirtualPath::Physical(PathBuf::from(parent))))
                    })
                })
                .clone();
            let is_directory = hit.is_folder || hit.attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
            // reparse tag は載せない（`reparse_tag` は 0 のまま）。Everything の IPC（QUERY2）の
            // 要求フラグに tag は無く、取るには結果 1 件ごとに `FindFirstFileW` を引くしかない。
            // そのため重複除去ファイル（tag 0x80000013）は、ローカル一覧（`classify_file_type`
            // が File にする）と違ってここでは `Symlink` になる（#2407）。
            //
            // 載せないで済むのは、この `FileItem` が**表示にしか使われない**から。検索ビューの FS
            // （`SearchFileSystem`）は結果項目の `get_item` / `list_directory` を基底のローカル FS へ
            // 委譲するので、コピー（`copy_one_item` は `get_item` で引き直す）・D&D（上位の
            // `Symlink` は `resolve_kind` が `get_item` で引き直す）・集中複写・重複検索・
            // フォルダーサイズは、どれも tag の載ったローカルの項目を見る。表示側は `Symlink` と
            // `File` を区別しない（開く操作は同じ分岐、色分けも拡張子規則）。この行の
            // `FileItem` をそのまま走査の判定（`is_opaque_reparse_point` 等）へ渡す経路を
            // 足すなら、先に tag を引くこと。
            let is_reparse = hit.attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
            let file_type = if is_directory {
                FileType::Directory
            } else if is_archive_extension(&hit.name) {
                FileType::Archive
            } else if is_reparse {
                FileType::Symlink
            } else {
                FileType::File
            };
            Some(
                FileItem::new(
                    hit.name,
                    PathBuf::from(&hit.full_path),
                    file_type,
                    hit.size,
                    hit.modified,
                    hit.attributes,
                )
                .with_created(hit.created)
                .with_relative_dir(rel),
            )
        })
        .collect()
}

/// `haystack` が `prefix` で始まるか（大文字小文字を無視）を見て、残りを返す。
///
/// 文字単位で小文字化して比べる。Windows のパス比較は厳密には NTFS の大文字表で行われるが、
/// ここで見るのは「Everything が返した綴り」と「利用者が打った綴り」の同一パスなので、
/// Unicode の単純な大文字小文字の違いを吸収できれば足りる。
fn strip_prefix_ci<'a>(haystack: &'a str, prefix: &str) -> Option<&'a str> {
    let mut rest = haystack.char_indices();
    let mut consumed = 0;
    for expected in prefix.chars() {
        let (i, actual) = rest.next()?;
        if !actual.to_lowercase().eq(expected.to_lowercase()) {
            return None;
        }
        consumed = i + actual.len_utf8();
    }
    Some(&haystack[consumed..])
}

/// 検索バックエンドのレジストリへ登録する [`SearchBackendProvider`] 実装（#651）。
///
/// [`SearchIndex`] は「索引に基点を答えられるか」を知っているが、それは**列挙ワーカーから
/// 外部プロセスへ往復して**しか分からない。レジストリの `supports` は UI スレッドから
/// 呼ばれるため、ここでは静的な [`SearchIndex::supports_query`] だけを見る——IPC は打たない。
///
/// 引き受けない条件（相対パス・疑似ルート・非ローカル基底・索引で表せないクエリ）は [`RecursiveWalkSearchBackend`](crate::infrastructure::search_filesystem::RecursiveWalkSearchBackend)
/// が拾う。基点が実際に索引に載っているかは列挙時（`SearchFileSystem::list_directory`）に
/// [`SearchIndex::covers`] が見る。
pub struct EverythingSearchBackend {
    index: Arc<dyn SearchIndex>,
    local_fs: Arc<dyn FileSystem>,
    tags: Arc<dyn TagStoreSource>,
    toggle: SearchIndexToggle,
}

impl EverythingSearchBackend {
    pub fn new(
        index: Arc<dyn SearchIndex>,
        local_fs: Arc<dyn FileSystem>,
        tags: Arc<dyn TagStoreSource>,
        toggle: SearchIndexToggle,
    ) -> Self {
        Self {
            index,
            local_fs,
            tags,
            toggle,
        }
    }
}

impl SearchBackendProvider for EverythingSearchBackend {
    /// **設定のスイッチはここでは見ない。** 見るのは列挙時（`SearchStrategy::Index`）の 1 か所
    /// で、そこなら開いたままのタブにもオフ→オンの両方向で効く。ここで見ると、オフの間に
    /// 開いたタブが走査バックエンドの FS で固まり、オンに戻しても索引を使わない。
    fn supports(&self, base: &VirtualPath, query: &SearchQuery) -> bool {
        matches!(base, VirtualPath::Physical(p) if p.is_absolute())
            && self.index.supports_query(query)
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !self.supports(base, query) {
            return Err(AppError::InvalidPath(
                format!(
                    "everything search backend supports only absolute local folders: {}",
                    base.to_string_lossy()
                )
                .into(),
            ));
        }
        let roots = crate::infrastructure::search_filesystem::local_search_roots(base, query)?;
        Ok(Arc::new(
            SearchFileSystem::with_index(
                self.local_fs.clone(),
                base.clone(),
                query.clone(),
                self.index.clone(),
                self.toggle.clone(),
            )
            .with_tag_store(self.tags.tag_store())
            .with_roots(roots),
        ))
    }
}

#[cfg(test)]
mod tests;
