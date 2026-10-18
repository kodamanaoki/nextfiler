//! クリップボード履歴（#1433）。
//!
//! NextFiler 自身の「クリップボードへコピー / 切り取り」（`IDM_CLIPBOARD_COPY` / `CUT`）で載せた
//! 中身を、新しい順に [`AppConfig::clipboard_history_size`] 世代まで覚える。履歴から選ぶと、その
//! 世代を**クリップボードへ載せ直してから**通常の貼り付けへ流す（選んだ世代がクリップボードの
//! 中身になるので、Explorer へも貼れる）。載せ直しも同じ投入の合流点
//! （`FileOperationController::place_on_clipboard`）を通るので、ここへの記録もそこが行う。
//!
//! - **記録するのは自前の投入だけ。** 他アプリのコピーは取り込まない（取り込むには
//!   `WM_CLIPBOARDUPDATE` のたびに他アプリのデータを読む必要があり、遅延レンダリングを起こす）。
//! - **同じ集合をもう一度載せたら、行を足さずに先頭へ移す**。種別（コピー / 切り取り）は最新の
//!   操作が勝つ。
//! - **切り取りの世代は、NextFiler の貼り付けで移動し終えたら消す。** 貼り付けの move が成功
//!   したら（`finish_paste_move`）、同じ集合の切り取り世代を [`ClipboardHistory::consume_cut`] で
//!   消す。移動済みの場所を指す行を残すと、選んだときに「見つからない」で失敗するだけになる。
//!   **Explorer など他アプリへ貼って移動された場合は分からないので残る**（選ぶと転送が
//!   「見つからない」で失敗する。選ぶ時点でパスを確かめるのは、UI スレッドで SMB に触れるので
//!   しない）。
//! - セッション中だけ保持する。仮想ソースは FS のインスタンス（`Arc<dyn FileSystem>`）を握るので
//!   永続化できず、ローカルのパスも再起動の後には動いているかもしれない。
//! - 仮想の世代は、その FS のインスタンスを世代が追い出されるまで握り続ける（タブを閉じても）。
//!   ネストした書庫なら展開済みの一時ディレクトリもそれまで残る。上限（既定 15・最大 100）で
//!   打ち切られるので、受け入れている。
//! - 世代数を減らしたときの切り詰めは、次に載せたとき（[`ClipboardHistory::push`]）と一覧を
//!   開いたとき（[`ClipboardHistory::truncate`]）に行う。
//!
//! 行の同一性は [`HistoryEntry::id`]（採番は単調増加）で表す。ポップアップのモーダルループの
//! 間に履歴が動いても（世代の追い出し・切り取りの消費）、閉じた後に id で引き直せば、表示した行と
//! 別の世代を取り違えない（ナビゲーション履歴の一覧 #1389 と同じ考え方）。
//!
//! [`AppConfig::clipboard_history_size`]: crate::domain::config::AppConfig::clipboard_history_size

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

use super::VirtualClipboardSource;
use crate::presentation::itemviews::virtual_data_object::collect::SourceItem;

/// 履歴 1 世代の中身。
#[derive(Clone)]
pub enum HistoryPayload {
    /// ローカルの実体パス（`CF_HDROP`）。`cut` は切り取りか。
    Local { paths: Vec<PathBuf>, cut: bool },
    /// クラウド / 書庫の項目（遅延レンダリング, #874）。コピーのみ。
    Virtual(VirtualHistorySource),
}

/// 仮想データの世代。載せ直しにはデータオブジェクトの記述子集合（`EntrySet`）が要るが、
/// それは**持たずに上位項目から作り直す**。載せたときの集合は、クリップボードが別の中身へ
/// 置き換わった時点で収集を打ち切られている（`VirtualFileDataObject` の `Drop`）。
#[derive(Clone)]
pub struct VirtualHistorySource {
    /// 自インスタンス内の貼り付けが使う記録（FS・上位項目・出所キー）。
    pub source: VirtualClipboardSource,
    /// 記述子集合を作り直すための上位項目（種別・サイズつき）。
    pub top: Vec<SourceItem>,
}

impl HistoryPayload {
    /// 同じ集合か（並び順は問わない）。種別（コピー / 切り取り）は見ない——同じ集合を
    /// 切り取り直したら、それは同じ世代の種別が変わったと扱う。
    fn same_set(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local { paths: a, .. }, Self::Local { paths: b, .. }) => same_paths(a, b),
            (Self::Virtual(a), Self::Virtual(b)) => {
                std::ptr::addr_eq(
                    std::sync::Arc::as_ptr(&a.source.fs),
                    std::sync::Arc::as_ptr(&b.source.fs),
                ) && same_paths(
                    a.source.items.iter().map(|(p, _)| p.as_path()),
                    b.source.items.iter().map(|(p, _)| p.as_path()),
                )
            }
            _ => false,
        }
    }

    /// 切り取りの世代か。
    pub fn is_cut(&self) -> bool {
        matches!(self, Self::Local { cut: true, .. })
    }

    /// 行に出す先頭項目の名前と、残りの件数。
    pub fn display_names(&self) -> (String, usize) {
        let (first, len) = match self {
            Self::Local { paths, .. } => (
                paths
                    .first()
                    .map(|p| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.to_string_lossy().into_owned())
                    })
                    .unwrap_or_default(),
                paths.len(),
            ),
            Self::Virtual(v) => (
                v.source
                    .items
                    .first()
                    .map(|(_, n)| n.clone())
                    .unwrap_or_default(),
                v.source.items.len(),
            ),
        };
        (first, len.saturating_sub(1))
    }
}

/// 2 つのパス列が集合として等しいか。
fn same_paths<A, B>(a: A, b: B) -> bool
where
    A: IntoIterator,
    A::Item: AsRef<Path>,
    B: IntoIterator,
    B::Item: AsRef<Path>,
{
    let a: HashSet<PathBuf> = a.into_iter().map(|p| p.as_ref().to_path_buf()).collect();
    let b: HashSet<PathBuf> = b.into_iter().map(|p| p.as_ref().to_path_buf()).collect();
    a == b
}

/// 履歴の 1 行。
#[derive(Clone)]
pub struct HistoryEntry {
    /// 世代の同一性。履歴の中で一意で、追い出した後も使い回さない。
    pub id: u64,
    pub payload: HistoryPayload,
    /// 最後に載せた時刻。
    pub at: DateTime<Local>,
}

/// 新しい順の履歴。
#[derive(Default)]
pub struct ClipboardHistory {
    /// 先頭が最新。
    entries: Vec<HistoryEntry>,
    /// 次に振る id。
    next_id: u64,
}

impl ClipboardHistory {
    /// 載せた中身を先頭へ記録し、その世代の id を返す。`limit` が 0 なら記録せず `None`
    /// （残っている世代も捨てる——設定で 0 にしたら履歴は空であるべき）。
    ///
    /// 同じ集合の世代が既にあれば、それを外して先頭へ置き直す（id は新しく振る）。
    pub fn push(
        &mut self,
        payload: HistoryPayload,
        at: DateTime<Local>,
        limit: usize,
    ) -> Option<u64> {
        if limit == 0 {
            self.entries.clear();
            return None;
        }
        self.entries.retain(|e| !e.payload.same_set(&payload));
        let id = self.next_id;
        self.next_id += 1;
        self.entries.insert(0, HistoryEntry { id, payload, at });
        self.entries.truncate(limit);
        Some(id)
    }

    /// 新しい順で `limit` 世代を超える分を捨てる（設定で世代数を減らした後に一覧を開いたとき）。
    pub fn truncate(&mut self, limit: usize) {
        self.entries.truncate(limit);
    }

    /// 新しい順の全行。
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// 履歴が空か。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `id` の世代。追い出された・消費された世代は `None`。
    pub fn get(&self, id: u64) -> Option<&HistoryEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// `paths` と同じ集合の**切り取り**世代を消す（貼り付けの move が成功した後, #1433）。
    /// 消したら `true`。同じ集合のコピー世代は消さない（コピーした中身は移動の後も元の場所を
    /// 指してはいないが、そもそも同じ集合はコピーと切り取りで 1 行にまとまっている）。
    pub fn consume_cut(&mut self, paths: &[PathBuf]) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| match &e.payload {
            HistoryPayload::Local {
                paths: p,
                cut: true,
            } => !same_paths(p, paths),
            _ => true,
        });
        self.entries.len() != before
    }
}

/// 行に出す時刻。今日なら `HH:MM`、それ以外は `MM/DD HH:MM`。
pub fn time_label(at: &DateTime<Local>, now: &DateTime<Local>) -> String {
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%m/%d %H:%M").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::tag_follow::TagSourceKeys;
    use crate::domain::FileSystem;
    use chrono::TimeZone;
    use std::sync::Arc;

    fn at(h: u32, m: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 10, 18, h, m, 0).unwrap()
    }

    fn local(paths: &[&str], cut: bool) -> HistoryPayload {
        HistoryPayload::Local {
            paths: paths.iter().map(PathBuf::from).collect(),
            cut,
        }
    }

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]))
    }

    fn virtual_of(fs: &Arc<dyn FileSystem>, paths: &[&str]) -> HistoryPayload {
        HistoryPayload::Virtual(VirtualHistorySource {
            source: VirtualClipboardSource {
                fs: fs.clone(),
                items: paths
                    .iter()
                    .map(|p| (PathBuf::from(p), p.trim_start_matches('/').to_string()))
                    .collect(),
                tag_keys: TagSourceKeys::default(),
            },
            top: Vec::new(),
        })
    }

    fn first_paths(h: &ClipboardHistory) -> Vec<Vec<PathBuf>> {
        h.entries()
            .iter()
            .map(|e| match &e.payload {
                HistoryPayload::Local { paths, .. } => paths.clone(),
                HistoryPayload::Virtual(v) => {
                    v.source.items.iter().map(|(p, _)| p.clone()).collect()
                }
            })
            .collect()
    }

    #[test]
    fn push_puts_newest_first() {
        let mut h = ClipboardHistory::default();
        h.push(local(&["C:\\a"], false), at(9, 0), 15);
        h.push(local(&["C:\\b"], false), at(9, 1), 15);
        assert_eq!(
            first_paths(&h),
            vec![vec![PathBuf::from("C:\\b")], vec![PathBuf::from("C:\\a")]]
        );
    }

    #[test]
    fn same_set_moves_to_top_and_takes_latest_kind() {
        let mut h = ClipboardHistory::default();
        h.push(local(&["C:\\a", "C:\\b"], false), at(9, 0), 15);
        h.push(local(&["C:\\c"], false), at(9, 1), 15);
        // 並びが違っても同じ集合。切り取り直したので種別は切り取りになる。
        h.push(local(&["C:\\b", "C:\\a"], true), at(9, 2), 15);
        assert_eq!(h.entries().len(), 2);
        assert!(h.entries()[0].payload.is_cut());
        assert_eq!(h.entries()[0].at, at(9, 2));
        assert!(!h.entries()[1].payload.is_cut());
    }

    #[test]
    fn limit_evicts_oldest() {
        let mut h = ClipboardHistory::default();
        for name in ["C:\\a", "C:\\b", "C:\\c"] {
            h.push(local(&[name], false), at(9, 0), 2);
        }
        assert_eq!(
            first_paths(&h),
            vec![vec![PathBuf::from("C:\\c")], vec![PathBuf::from("C:\\b")]]
        );
    }

    #[test]
    fn limit_zero_records_nothing() {
        let mut h = ClipboardHistory::default();
        h.push(local(&["C:\\a"], false), at(9, 0), 15);
        assert_eq!(h.push(local(&["C:\\b"], false), at(9, 1), 0), None);
        assert!(h.is_empty());
    }

    /// 世代数を減らした後の切り詰めは、新しい世代を残す。0 なら空になる。
    #[test]
    fn truncate_keeps_the_newest() {
        let mut h = ClipboardHistory::default();
        for name in ["C:\\a", "C:\\b", "C:\\c"] {
            h.push(local(&[name], false), at(9, 0), 15);
        }
        h.truncate(2);
        assert_eq!(
            first_paths(&h),
            vec![vec![PathBuf::from("C:\\c")], vec![PathBuf::from("C:\\b")]]
        );
        h.truncate(0);
        assert!(h.is_empty());
    }

    #[test]
    fn consume_cut_removes_only_matching_cut() {
        let mut h = ClipboardHistory::default();
        h.push(local(&["C:\\copy"], false), at(9, 0), 15);
        h.push(local(&["C:\\other"], true), at(9, 1), 15);
        h.push(local(&["C:\\a", "C:\\b"], true), at(9, 2), 15);

        assert!(h.consume_cut(&[PathBuf::from("C:\\b"), PathBuf::from("C:\\a")]));
        assert_eq!(
            first_paths(&h),
            vec![
                vec![PathBuf::from("C:\\other")],
                vec![PathBuf::from("C:\\copy")]
            ]
        );
        // コピーの世代は同じパスでも消さない。
        assert!(!h.consume_cut(&[PathBuf::from("C:\\copy")]));
        assert_eq!(h.entries().len(), 2);
    }

    #[test]
    fn ids_stay_unique_after_eviction() {
        let mut h = ClipboardHistory::default();
        let a = h.push(local(&["C:\\a"], false), at(9, 0), 1).unwrap();
        let b = h.push(local(&["C:\\b"], false), at(9, 1), 1).unwrap();
        assert_ne!(a, b);
        // 追い出された世代の id では引けない（別の世代を取り違えない）。
        assert!(h.get(a).is_none());
        assert!(h.get(b).is_some());
        // 同じ集合を載せ直すと新しい id になる。
        let b2 = h.push(local(&["C:\\b"], false), at(9, 2), 1).unwrap();
        assert_ne!(b, b2);
        assert!(h.get(b).is_none());
    }

    #[test]
    fn virtual_entries_dedupe_by_fs_and_paths() {
        let fs1 = mock_fs();
        let fs2 = mock_fs();
        let mut h = ClipboardHistory::default();
        h.push(virtual_of(&fs1, &["/a"]), at(9, 0), 15);
        // 別の FS インスタンスの同じパスは別の世代。
        h.push(virtual_of(&fs2, &["/a"]), at(9, 1), 15);
        assert_eq!(h.entries().len(), 2);
        // 同じ FS の同じ集合は 1 行にまとまる。
        h.push(virtual_of(&fs1, &["/a"]), at(9, 2), 15);
        assert_eq!(h.entries().len(), 2);
        // ローカルの同名パスとは混ざらない。
        h.push(local(&["/a"], false), at(9, 3), 15);
        assert_eq!(h.entries().len(), 3);
    }

    #[test]
    fn row_label_counts_others() {
        assert_eq!(
            local(&["C:\\dir\\report.docx"], false).display_names(),
            ("report.docx".to_string(), 0)
        );
        assert_eq!(
            local(&["C:\\x\\a.txt", "C:\\x\\b.txt", "C:\\x\\c"], true).display_names(),
            ("a.txt".to_string(), 2)
        );
        // ドライブのルートは名前が無いのでパスそのものを出す。
        assert_eq!(
            local(&["C:\\"], false).display_names(),
            ("C:\\".to_string(), 0)
        );
        let fs = mock_fs();
        assert_eq!(
            virtual_of(&fs, &["/a", "/b"]).display_names(),
            ("a".to_string(), 1)
        );
    }

    #[test]
    fn time_label_adds_date_when_not_today() {
        let now = at(15, 0);
        assert_eq!(time_label(&at(9, 5), &now), "09:05");
        let yesterday = Local.with_ymd_and_hms(2026, 10, 17, 23, 59, 0).unwrap();
        assert_eq!(time_label(&yesterday, &now), "10/17 23:59");
    }
}
