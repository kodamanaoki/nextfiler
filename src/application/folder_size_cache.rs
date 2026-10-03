//! フォルダーサイズの永続キャッシュ（#1415）。
//!
//! [`folder_size::measure_tree`](super::folder_size::measure_tree) は配下を毎回列挙し直す。
//! ネットワーク越しでは数十秒かかりうる計算を、起動のたびに・同じフォルダーを開き直すたびに
//! 繰り返すのは無駄が大きい。ここでは計算結果を**プロセス内で全窓が共有する**メモリ表として
//! 持ち、設定の保存（`save_config`。終了時のほか、設定を書き戻す操作の節目でも呼ばれる）の
//! ついでに `infrastructure::folder_size_cache_repository` 経由で、変更があったときだけ
//! ディスクへ書き出す（`tags.toml` / `tab_sets.toml` と同じく `config.toml` とは別ファイル）。
//!
//! # キー
//!
//! 場所は [`crate::application::navigator::item_location::canonical_url_of`] が作る正規 URL の
//! 文字列で持つ（タブの装飾・カーソル記憶と同じ表現）。**照合**は
//! [`crate::domain::virtual_path::location_match_key`]（#2302）で大小の綴り違いを畳む——
//! ローカルパスは大小を区別しないので、`C:\Work` で計算した結果を `c:\work` からでも引ける
//! べきで、逆にキーをそのまま比較すると同じ場所なのに別エントリになってしまう。保存する
//! `url` フィールドには元の綴りを残す（表示・書き出しのため）。
//!
//! # 陳腐化の3段構え
//!
//! フォルダーサイズは計算した瞬間から古くなりうる数字で、これを正しさの保証無しに使い続ける。
//! 検知の手段は限られており、**主役は 3 の表示**である:
//!
//! 1. **mtime 照合**（[`FolderSizeCache::lookup`]）。計算時点のフォルダー自身の
//!    `last_modified` を一緒に保存し、引くときに一覧が持つ現在の値と食い違えばそのエントリを
//!    捨てて `None` を返す。どちらかが `None`（取得できない FS）なら照合しない。
//!    **ローカルの NTFS ではほぼ効かない**（#1415 の実機検証で実測）: 子フォルダーの中へ
//!    書き込んでも、親を列挙したとき（`FindFirstFileW`）に載る子の更新日時は古いままで、
//!    フォルダーを直接 stat したときだけ新しい値が返る。一覧の値どうしを比べるこの照合は、
//!    一覧の値そのものが動く FS でしか働かない。害は無いので残している。**保存する mtime は
//!    ローカル（`Physical`）では一覧の値ではなく、`FolderSizeJob` が計算前に直接 stat した
//!    値**（#2327。[`crate::application::folder_size::FolderSizeTarget::modified`]）。
//!    **ローカルで実際に陳腐化を見抜くのは背景の直接 stat**（#2327、呼び出し側
//!    `FolderSizeController::begin_stale_check`）: 当たった行だけを UI スレッドの外で直接 stat し、
//!    記録と食い違えば [`FolderSizeCache::invalidate_if_unchanged`] で消して表示の `≈` も外す。
//!    分かるのはフォルダーの直下の変化まで（孫以下の変化はフォルダー自身の mtime を動かさない）。
//! 2. **監視による無効化**（[`FolderSizeCache::invalidate_with_ancestors`] /
//!    [`FolderSizeCache::invalidate_subtree`]）。表示中のフォルダーの監視が変更を見たら、
//!    そのフォルダーと祖先・変わった子（配下ごと）を無効化する。監視は非再帰なので、
//!    **表示中のフォルダーの直下の変化しか届かない**（孫以下への書き込みは、子フォルダーの
//!    変更としても通知されない。実測）。
//! 3. **表示で「計算時点の値」と示す**（呼び出し側）。1 と 2 をすり抜ける変化は普通に
//!    起きるので、キャッシュから復元した値は常に「その場で測った値」と見分けが付く形
//!    （サイズ列の薄い色と `≈`）で出す。
//!
//! # 保存しないもの
//!
//! [`FolderSizeTotals::is_partial`] が真の結果（読めない枝がある・reparse point を飛ばした）は
//! 記録しない。部分的な合計を「確定した値」として永続化すると、次に同じ場所を開いたときに
//! 但し書きの情報（どこが読めなかったか）を失ったまま数字だけが復元されてしまう。呼び出し側がマスク付きの
//! 計算を除外するのに加えて、`record` 自身もここで拒否する
//! （呼び出し側の絞り込み漏れに対する最後の砦）。
//!
//! # 上限
//!
//! [`MAX_ENTRIES`] 件を超えたら `measured_at` が最も古いものから捨てる（LRU 相当。ただし
//! 参照では若返らせない——「最後に計算した時刻」であって「最後に使った時刻」ではないので、
//! 頻繁に開くが計算し直していないフォルダーが優先的に残るわけではない）。

use crate::application::folder_size::FolderSizeTotals;
use crate::domain::virtual_path::{VirtualPath, location_match_key};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// 保持するエントリ数の上限。超えたら `measured_at` の古い順に捨てる。
pub const MAX_ENTRIES: usize = 4096;

/// キャッシュ 1 件分。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSizeCacheEntry {
    /// 正規 URL（元の綴り）。表示・書き出しに使う。
    pub url: String,
    pub bytes: u64,
    pub files: usize,
    pub dirs: usize,
    /// 計算した時刻（UNIX 秒）。
    pub measured_at: u64,
    /// 計算時点のフォルダー自身の `last_modified`（UNIX 秒）。取得できない FS では `None`。
    pub modified: Option<u64>,
}

/// プロセス内で全窓が共有するフォルダーサイズキャッシュ。`&self` で操作できるよう内部で
/// [`Mutex`] を持つ（複数窓・複数ジョブから同時に触られうる）。
pub struct FolderSizeCache {
    /// キーは [`location_match_key`]。
    inner: Mutex<HashMap<String, FolderSizeCacheEntry>>,
    /// 前回の保存より後に変更があったか。終了時の保存を「変更があったときだけ」に絞るための印。
    dirty: AtomicBool,
}

impl Default for FolderSizeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FolderSizeCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            dirty: AtomicBool::new(false),
        }
    }

    /// ロックの毒抜き。他スレッドがロック保持中に panic しても、キャッシュは消えない方が
    /// 「作り直せる」性質に合う（読み書き不能で毎回落ちるよりまし）。
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, FolderSizeCacheEntry>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 起動時、リポジトリから読み込んだ内容で丸ごと置き換える。上限を超えていれば
    /// [`MAX_ENTRIES`] まで（`measured_at` が新しい順に）間引く。読み込み直後なので
    /// `dirty` は立てない。
    pub fn load(&self, entries: Vec<FolderSizeCacheEntry>) {
        let mut map: HashMap<String, FolderSizeCacheEntry> = HashMap::new();
        for entry in entries {
            let key = location_match_key(&entry.url);
            map.insert(key, entry);
        }
        evict_to(&mut map, MAX_ENTRIES);
        *self.lock() = map;
        self.dirty.store(false, Ordering::Relaxed);
    }

    /// 保存用に全件を取り出す。`measured_at` の降順（新しい順）——同順位はキー文字列の昇順で
    /// 安定させる（保存のたびに順序が揺れて無意味な diff が出ないように）。
    pub fn snapshot(&self) -> Vec<FolderSizeCacheEntry> {
        let map = self.lock();
        let mut entries: Vec<(&String, &FolderSizeCacheEntry)> = map.iter().collect();
        entries
            .sort_by(|(ka, a), (kb, b)| b.measured_at.cmp(&a.measured_at).then_with(|| ka.cmp(kb)));
        entries.into_iter().map(|(_, v)| v.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// 前回の呼び出し以降に変更があったら `true` を返し、印を下ろす。終了時保存の要否判定用。
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }

    /// 保存に失敗したときに `dirty` を再度立てる。次の保存機会（次回終了時 or 次の変更）で
    /// 再試行できるようにするため。
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// 計算結果を記録する。`totals` が部分的（[`FolderSizeTotals::is_partial`]）なら何もせず
    /// `false` を返す（モジュール doc「保存しないもの」）。大小違いの綴りで既に別エントリが
    /// あれば、それを消して今回の綴りへ置き換える（同じ場所が 2 件になるのを防ぐ）。
    pub fn record(
        &self,
        url: &str,
        totals: FolderSizeTotals,
        modified: Option<SystemTime>,
        now: SystemTime,
    ) -> bool {
        if totals.is_partial() {
            return false;
        }
        let key = location_match_key(url);
        let entry = FolderSizeCacheEntry {
            url: url.to_string(),
            bytes: totals.bytes,
            files: totals.files,
            dirs: totals.dirs,
            measured_at: to_unix_secs(now),
            modified: modified.map(to_unix_secs),
        };
        let mut map = self.lock();
        // 間引いてから入れる。入れてから間引くと、同じ秒に記録したエントリどうし（1 回の計算で
        // 測った複数の対象は同じ `now` を持つ）の中で、今入れたばかりのものが捨てられうる。
        map.remove(&key);
        evict_to(&mut map, MAX_ENTRIES - 1);
        map.insert(key, entry);
        drop(map);
        self.dirty.store(true, Ordering::Relaxed);
        true
    }

    /// 記録を引く。`row_modified` は今の一覧が持つ、そのフォルダー自身の `last_modified`。
    ///
    /// 保存時の `modified` と `row_modified` が**両方** `Some` で食い違うなら、そのエントリを
    /// 削除して `None` を返す（測り直しが必要）。どちらかが `None`（mtime を取得できない FS。
    /// クラウドの一部等）なら照合できないので、キャッシュの値をそのまま返す。
    pub fn lookup(
        &self,
        url: &str,
        row_modified: Option<SystemTime>,
    ) -> Option<FolderSizeCacheEntry> {
        let key = location_match_key(url);
        let mut map = self.lock();
        let entry = map.get(&key)?;
        if let (Some(saved), Some(row)) = (entry.modified, row_modified)
            && saved != to_unix_secs(row)
        {
            map.remove(&key);
            drop(map);
            self.dirty.store(true, Ordering::Relaxed);
            return None;
        }
        Some(entry.clone())
    }

    /// `path` 自身と、その全祖先のエントリを削除する。配下の変更が祖先の合計にも効くため。
    pub fn invalidate_with_ancestors(&self, path: &VirtualPath) {
        let mut map = self.lock();
        let removed_any = remove_with_ancestors(&mut map, path);
        drop(map);
        if removed_any {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// 背景 stat（#2327）で陳腐化を見つけたときに使う。`url` のエントリが存在し、その
    /// `modified` と `measured_at` が `checked`（確認のために引いた記録）と**両方**一致する
    /// ときだけ、そのエントリと祖先を削除して `true` を返す。一致しない（確認中に別のジョブが
    /// 測り直して新しい記録に置き換わっていた）・存在しないなら何もせず `false`——確認後に
    /// 測り直された新しい記録を、古い確認結果で消してしまわないための条件付き削除。
    pub fn invalidate_if_unchanged(&self, url: &str, checked: &FolderSizeCacheEntry) -> bool {
        let key = location_match_key(url);
        let mut map = self.lock();
        let still_unchanged = match map.get(&key) {
            Some(entry) => {
                entry.modified == checked.modified && entry.measured_at == checked.measured_at
            }
            None => false,
        };
        if !still_unchanged {
            return false;
        }
        let path = VirtualPath::from_string(url);
        let removed_any = remove_with_ancestors(&mut map, &path);
        drop(map);
        if removed_any {
            self.dirty.store(true, Ordering::Relaxed);
        }
        true
    }

    /// `path` 自身とその配下すべてのエントリを削除する（祖先は触らない。祖先の無効化は
    /// [`invalidate_with_ancestors`](Self::invalidate_with_ancestors) と組み合わせて呼ぶ）。
    ///
    /// 「配下」の判定は正規 URL の区切り単位で行う。単純な文字列前方一致だと `C:/a` が
    /// `C:/ab` まで配下扱いしてしまうため、`<key>/` で始まるものだけを配下とみなす。
    pub fn invalidate_subtree(&self, path: &VirtualPath) {
        let key = location_match_key(&path.to_canonical_url());
        // ドライブのルートの正規 URL は `file:///C:/` と区切りで終わる。そこへもう 1 つ足すと
        // `file:///c://` になり、配下が 1 件も前方一致しない。
        let prefix = if key.ends_with('/') {
            key.clone()
        } else {
            format!("{key}/")
        };
        let mut removed_any = false;
        let mut map = self.lock();
        if map.remove(&key).is_some() {
            removed_any = true;
        }
        let before = map.len();
        map.retain(|k, _| !k.starts_with(&prefix));
        if map.len() != before {
            removed_any = true;
        }
        drop(map);
        if removed_any {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }
}

/// `path` 自身と、その全祖先のエントリを `map` から削除する。1 件でも消したら `true`。
/// [`FolderSizeCache::invalidate_with_ancestors`] と
/// [`FolderSizeCache::invalidate_if_unchanged`] が共有する。
fn remove_with_ancestors(
    map: &mut HashMap<String, FolderSizeCacheEntry>,
    path: &VirtualPath,
) -> bool {
    let mut removed_any = false;
    let mut current = Some(path.clone());
    while let Some(p) = current {
        let key = location_match_key(&p.to_canonical_url());
        if map.remove(&key).is_some() {
            removed_any = true;
        }
        current = p.parent();
    }
    removed_any
}

/// `measured_at` が最も新しい `limit` 件だけを残す。同じ時刻どうしはキーの順で決める
/// （`HashMap` の反復順に任せると、どれが残るかが実行ごとに変わる）。
fn evict_to(map: &mut HashMap<String, FolderSizeCacheEntry>, limit: usize) {
    if map.len() <= limit {
        return;
    }
    let mut keys: Vec<(String, u64)> = map
        .iter()
        .map(|(k, v)| (k.clone(), v.measured_at))
        .collect();
    // 古い順（昇順）に並べ、超過分を先頭から削る。
    keys.sort_by(|(ka, a), (kb, b)| a.cmp(b).then_with(|| ka.cmp(kb)));
    let excess = keys.len() - limit;
    for (key, _) in keys.into_iter().take(excess) {
        map.remove(&key);
    }
}

/// 記録（`measured_at` / `modified`）と同じ秒への丸め。背景確認（#2327）の比較も同じ丸めで行う
/// （片方だけ変えると `lookup` の照合と食い違う）。
pub(crate) fn to_unix_secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    fn totals(bytes: u64) -> FolderSizeTotals {
        FolderSizeTotals {
            bytes,
            files: 1,
            dirs: 0,
            unreadable: 0,
            skipped_links: 0,
            ..Default::default()
        }
    }

    fn partial_totals(bytes: u64) -> FolderSizeTotals {
        FolderSizeTotals {
            bytes,
            files: 1,
            dirs: 0,
            unreadable: 1,
            skipped_links: 0,
            ..Default::default()
        }
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    fn secs(n: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(n)
    }

    /// 大小の綴り違いは同じ場所として引ける。
    #[test]
    fn lookup_is_case_insensitive_for_file_urls() {
        let cache = FolderSizeCache::new();
        let recorded = vpath(r"C:\Work").to_canonical_url();
        assert!(cache.record(&recorded, totals(100), None, secs(1000)));

        let queried = vpath(r"C:\work").to_canonical_url();
        let found = cache
            .lookup(&queried, None)
            .expect("大小違いでも引けるはず");
        assert_eq!(found.bytes, 100);
    }

    /// 大小違いの綴りで記録し直すと、2 件に増えず今回の綴りへ置き換わる。
    #[test]
    fn record_replaces_a_differently_cased_key() {
        let cache = FolderSizeCache::new();
        let upper = vpath(r"C:\Work").to_canonical_url();
        let lower = vpath(r"C:\work").to_canonical_url();

        assert!(cache.record(&upper, totals(100), None, secs(1000)));
        assert!(cache.record(&lower, totals(200), None, secs(2000)));

        let snapshot = cache.snapshot();
        assert_eq!(snapshot.len(), 1, "同じ場所は 1 件のまま: {snapshot:?}");
        assert_eq!(snapshot[0].url, lower, "綴りは最新の記録へ更新されるはず");
        assert_eq!(snapshot[0].bytes, 200);
    }

    /// 保存時の mtime と一覧が今持つ mtime が食い違えば、そのエントリは捨てて `None`。
    #[test]
    fn mtime_mismatch_drops_the_entry() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();
        cache.record(&url, totals(100), Some(secs(500)), secs(1000));

        assert_eq!(
            cache.lookup(&url, Some(secs(600))),
            None,
            "mtime が違うので捨てるはず"
        );
        assert_eq!(
            cache.lookup(&url, Some(secs(600))),
            None,
            "既に消えているので再度引いても None"
        );
        assert!(cache.is_empty(), "食い違ったエントリは削除されているはず");
    }

    /// どちらかの mtime が取得できない（`None`）ときは照合せず、そのまま返す。
    #[test]
    fn missing_mtime_on_either_side_is_not_compared() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();

        // 保存時に mtime が無い。
        cache.record(&url, totals(100), None, secs(1000));
        assert_eq!(
            cache.lookup(&url, Some(secs(9999))).map(|e| e.bytes),
            Some(100),
            "保存側に mtime が無ければ照合せず返すはず"
        );

        // 保存時は mtime があるが、引く側が渡さない。
        let url2 = vpath(r"C:\Other").to_canonical_url();
        cache.record(&url2, totals(200), Some(secs(500)), secs(1000));
        assert_eq!(
            cache.lookup(&url2, None).map(|e| e.bytes),
            Some(200),
            "引く側に mtime が無ければ照合せず返すはず"
        );
    }

    /// partial な結果（読めない枝がある等）は記録されない。
    #[test]
    fn partial_totals_are_not_recorded() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();

        assert!(!cache.record(&url, partial_totals(100), None, secs(1000)));
        assert!(cache.is_empty());
        assert!(
            !cache.take_dirty(),
            "何も変わっていないので dirty は立たない"
        );
    }

    /// 上限を超えたら `measured_at` が最も古いものから捨てる。
    #[test]
    fn eviction_drops_the_oldest() {
        let cache = FolderSizeCache::new();
        for i in 0..MAX_ENTRIES {
            let url = vpath(&format!(r"C:\dir{i}")).to_canonical_url();
            cache.record(&url, totals(1), None, secs(1000 + i as u64));
        }
        assert_eq!(cache.snapshot().len(), MAX_ENTRIES);

        // 最古（dir0, measured_at=1000）より新しい 1 件を追加すると、最古が消えて件数は上限のまま。
        let newest_url = vpath(r"C:\newest").to_canonical_url();
        cache.record(
            &newest_url,
            totals(1),
            None,
            secs(1000 + MAX_ENTRIES as u64),
        );

        let snapshot = cache.snapshot();
        assert_eq!(snapshot.len(), MAX_ENTRIES, "上限を超えないはず");
        let oldest_key = vpath(r"C:\dir0").to_canonical_url();
        assert!(
            cache.lookup(&oldest_key, None).is_none(),
            "最も古いエントリは捨てられているはず"
        );
        assert!(
            cache.lookup(&newest_url, None).is_some(),
            "新しく足したエントリは残るはず"
        );
    }

    /// 全件が同じ時刻でも、今記録したエントリは捨てられない（1 回の計算で測った複数の対象は
    /// 同じ `now` を持つ）。入れてから間引くと、同時刻の中で `HashMap` の順に 1 件が落ち、
    /// それが今入れたものになりうる。
    #[test]
    fn a_just_recorded_entry_survives_eviction_among_equal_times() {
        let cache = FolderSizeCache::new();
        for i in 0..MAX_ENTRIES {
            let url = vpath(&format!(r"C:\dir{i}")).to_canonical_url();
            cache.record(&url, totals(1), None, secs(1000));
        }
        // 同時刻どうしはキー順の先頭から捨てるので、先頭に来る名前にする（入れてから間引くと
        // これが真っ先に落ちる）。
        let url = vpath(r"C:\aaa").to_canonical_url();
        cache.record(&url, totals(1), None, secs(1000));

        assert_eq!(cache.snapshot().len(), MAX_ENTRIES);
        assert!(
            cache.lookup(&url, None).is_some(),
            "今記録したエントリが捨てられている"
        );
    }

    /// ドライブのルートの配下も無効化できる。ルートの正規 URL は区切りで終わるので、素朴に
    /// `/` を足すと前方一致が 1 件も当たらない。
    #[test]
    fn invalidate_subtree_of_a_drive_root_removes_its_descendants() {
        let cache = FolderSizeCache::new();
        let root = vpath(r"C:\");
        let child = vpath(r"C:\sub");
        let other_drive = vpath(r"D:\sub");
        for p in [&root, &child, &other_drive] {
            cache.record(&p.to_canonical_url(), totals(1), None, secs(1000));
        }

        cache.invalidate_subtree(&root);

        assert!(cache.lookup(&root.to_canonical_url(), None).is_none());
        assert!(
            cache.lookup(&child.to_canonical_url(), None).is_none(),
            "ルートの配下が残っている"
        );
        assert!(
            cache
                .lookup(&other_drive.to_canonical_url(), None)
                .is_some(),
            "別ドライブまで消してはならない"
        );
    }

    /// `C:\a\b` の無効化で、`C:\a\b` 自身とその全祖先（`C:\a`・`C:\`）が消え、
    /// 兄弟（`C:\a\c`）は残る。
    #[test]
    fn invalidate_with_ancestors_keeps_siblings() {
        let cache = FolderSizeCache::new();
        let target = vpath(r"C:\a\b");
        let ancestor = vpath(r"C:\a");
        let root = vpath(r"C:\");
        let sibling = vpath(r"C:\a\c");

        for p in [&target, &ancestor, &root, &sibling] {
            cache.record(&p.to_canonical_url(), totals(1), None, secs(1000));
        }

        cache.invalidate_with_ancestors(&target);

        assert!(cache.lookup(&target.to_canonical_url(), None).is_none());
        assert!(cache.lookup(&ancestor.to_canonical_url(), None).is_none());
        assert!(cache.lookup(&root.to_canonical_url(), None).is_none());
        assert!(
            cache.lookup(&sibling.to_canonical_url(), None).is_some(),
            "兄弟フォルダーは残るはず"
        );
    }

    /// `C:\a` の配下無効化で `C:\a\b` は消えるが、`C:\ab`（前方一致するだけの別名）は残る。
    #[test]
    fn invalidate_subtree_removes_descendants_but_not_prefix_siblings() {
        let cache = FolderSizeCache::new();
        let target = vpath(r"C:\a");
        let descendant = vpath(r"C:\a\b");
        let lookalike = vpath(r"C:\ab");

        for p in [&target, &descendant, &lookalike] {
            cache.record(&p.to_canonical_url(), totals(1), None, secs(1000));
        }

        cache.invalidate_subtree(&target);

        assert!(cache.lookup(&target.to_canonical_url(), None).is_none());
        assert!(cache.lookup(&descendant.to_canonical_url(), None).is_none());
        assert!(
            cache.lookup(&lookalike.to_canonical_url(), None).is_some(),
            "前方一致するだけの別名は配下ではないはず"
        );
    }

    /// dirty は変更があったときだけ立ち、`take_dirty` で読むと下りる。
    #[test]
    fn dirty_is_set_on_changes_and_cleared_by_take_dirty() {
        let cache = FolderSizeCache::new();
        assert!(!cache.take_dirty(), "初期状態は dirty ではない");

        let url = vpath(r"C:\Work").to_canonical_url();
        cache.record(&url, totals(100), None, secs(1000));
        assert!(cache.take_dirty(), "record で dirty が立つはず");
        assert!(!cache.take_dirty(), "take_dirty で下りているはず");

        cache.invalidate_with_ancestors(&vpath(r"C:\Work"));
        assert!(cache.take_dirty(), "invalidate でも dirty が立つはず");

        // 無いものを無効化しても dirty は立たない。
        cache.invalidate_subtree(&vpath(r"C:\Nowhere"));
        assert!(
            !cache.take_dirty(),
            "何も削除しなければ dirty は立たないはず"
        );
    }

    /// `invalidate_if_unchanged` は、確認した記録が今もそのままなら消し、祖先も一緒に消す。
    /// 無関係な場所は残る。
    #[test]
    fn invalidate_if_unchanged_removes_the_entry_and_ancestors() {
        let cache = FolderSizeCache::new();
        let parent = vpath(r"C:\P");
        let child = vpath(r"C:\P\A");
        let other = vpath(r"C:\Q");
        for p in [&parent, &child, &other] {
            cache.record(
                &p.to_canonical_url(),
                totals(1),
                Some(secs(500)),
                secs(1000),
            );
        }
        cache.take_dirty();

        let child_url = child.to_canonical_url();
        let checked = cache
            .lookup(&child_url, Some(secs(500)))
            .expect("記録を引けるはず");

        assert!(cache.invalidate_if_unchanged(&child_url, &checked));
        assert!(cache.take_dirty(), "無効化で dirty が立つはず");

        assert!(cache.lookup(&child_url, None).is_none(), "子は消えるはず");
        assert!(
            cache.lookup(&parent.to_canonical_url(), None).is_none(),
            "親（祖先）も消えるはず"
        );
        assert!(
            cache.lookup(&other.to_canonical_url(), None).is_some(),
            "無関係な場所は残るはず"
        );
    }

    /// 確認した後に測り直されて新しい記録に置き換わっていたら、消さず `false` を返す。
    #[test]
    fn invalidate_if_unchanged_keeps_a_rerecorded_entry() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();
        cache.record(&url, totals(100), Some(secs(500)), secs(1000));

        let checked = cache
            .lookup(&url, Some(secs(500)))
            .expect("記録を引けるはず");

        // 確認後に別のジョブが測り直し、新しい measured_at で記録し直した。
        cache.record(&url, totals(200), Some(secs(500)), secs(2000));
        cache.take_dirty();

        assert!(!cache.invalidate_if_unchanged(&url, &checked));
        assert!(
            !cache.take_dirty(),
            "何も削除しなければ dirty は立たないはず"
        );
        assert_eq!(
            cache.lookup(&url, Some(secs(500))).map(|e| e.bytes),
            Some(200),
            "測り直された新しい記録が残るはず"
        );
    }

    /// `load` は既存内容を置き換え、dirty を立てない（起動時の読み込みは「変更」ではない）。
    #[test]
    fn load_replaces_and_does_not_mark_dirty() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();
        cache.record(&url, totals(100), None, secs(1000));
        cache.take_dirty();

        let loaded_url = vpath(r"C:\Loaded").to_canonical_url();
        cache.load(vec![FolderSizeCacheEntry {
            url: loaded_url.clone(),
            bytes: 42,
            files: 1,
            dirs: 0,
            measured_at: 5,
            modified: None,
        }]);

        assert!(!cache.take_dirty(), "load は dirty を立てないはず");
        assert!(
            cache.lookup(&url, None).is_none(),
            "load は既存内容を置き換えるはず"
        );
        assert_eq!(cache.lookup(&loaded_url, None).map(|e| e.bytes), Some(42));
    }
}
