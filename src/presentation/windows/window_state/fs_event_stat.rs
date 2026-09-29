//! 監視イベントの差分適用に要る per-item stat を背景スレッドへ出すための道具立て（#1206）。
//!
//! # UI スレッドで stat しないこと（実測）
//!
//! ディレクトリ監視（#536/#537）の [`FsEvent`] は**基底名しか運ばない**ため、一覧・ツリーへ
//! 差分適用するには 1 件ごとに `get_item` でメタデータを取る必要がある。これが
//! `AppMessage::FsChanged` / `TreeFsChanged` ハンドラー＝ UI スレッドで走っていた。
//!
//! `get_item` の実体はローカル FS では `FindFirstFileW`。実機のマップネットワークドライブ
//! （`\\NAS\Share` を `L:` へ割り当て）の `L:\pic` に対し 1 秒間隔で 29 サンプル取ると、通常
//! 0.1〜0.3ms のところ **12,319 / 9,546 / 20,593 / 13,451 ms** と周期的にブロックした。
//!
//! **同一ループ内で直後に呼んだ `std::fs::metadata` は 1.9〜2.5ms。** つまり `CreateFileW` 固有の
//! 問題ではなく「**キャッシュに乗っていない最初のメタデータ往復が数十秒かかる**」現象で、先に
//! 走った API がコストを丸ごと被る（#1198 で `Path::exists()` が 13〜47 秒かかったのと同じ根っこ）。
//! 呼ぶ API を軽いものへ替えても逃げられないので、**問い合わせごと UI スレッドから外す**。
//!
//! # 名前だけで差分を入れない理由
//!
//! [`FsEvent`] の情報だけで差分を組む（stat をやめる）ことはできない。一覧はソート済みモデルへの
//! 挿入で**サイズ/更新日時というソートキー**が要り、ツリーは「ディレクトリか」の判定が要る。
//! そこで stat を捨てるのではなく、**バッチまとめて背景で済ませてから**、判定ロジックは
//! 今までどおり UI スレッドで回す（[`FsEventStats`] を引くだけにする）。
//!
//! # 追い越させないこと
//!
//! 背景で待っている間にも監視イベントは溜まる。ここでドレインしてしまうと `Added(a)` の stat を
//! 待つ間に届いた `Removed(a)` が先に適用されうる。**確認中はドレインしない**（watcher の
//! バッファに残す）という作法で順序を保ち、結果の適用が済んでから改めて処理する。そのための
//! 印が [`begin_stat`] の引換券で、一覧はペインごと 1 本・ツリーは 1 本だけを許す。

use crate::domain::file_system::{FileItem, FileSystem};
use crate::domain::watcher::FsEvent;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 背景で取った stat 結果。キーは `dir.join(name)`（要求時と参照時で同じ組み立て方をする）。
///
/// 値が `None` なのは stat に失敗したとき（リネーム直後に消えた等）。`get` は**要求していない
/// パス**でも `None` を返すが、呼び出し側の扱いはどちらも同じ「差分適用不能」でよい。
#[derive(Default, Debug)]
pub struct FsEventStats(HashMap<PathBuf, Option<FileItem>>);

impl FsEventStats {
    /// `path` の stat 結果。取れていなければ `None`（＝差分適用不能）。
    pub fn get(&self, path: &Path) -> Option<&FileItem> {
        self.0.get(path).and_then(|v| v.as_ref())
    }
}

/// 一覧の差分適用（#548）で stat が要る基底名。`Added` / `Modified` / `Renamed` の新名。
///
/// `Removed` は名前だけで消せるので不要。`Overflow` はフル再列挙へ倒す（呼び出し側が先に弾く）。
pub fn list_stat_targets(events: &[FsEvent]) -> Vec<String> {
    stat_targets(events, true)
}

/// ツリーの差分適用（#549）で stat が要る基底名。`Added` / `Renamed` の新名。
///
/// ツリーは名前とアイコンしか表示しないため、既存エントリの `Modified`（サイズ/更新日時/属性）は
/// 差分適用の対象外。**一覧と違い stat しない**（その分ネットワーク往復を減らす）。
pub fn tree_stat_targets(events: &[FsEvent]) -> Vec<String> {
    stat_targets(events, false)
}

fn stat_targets(events: &[FsEvent], include_modified: bool) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    let mut push = |name: &str| {
        if seen.insert(name.to_string()) {
            names.push(name.to_string());
        }
    };
    for ev in events {
        match ev {
            FsEvent::Added(name) => push(name),
            FsEvent::Modified(name) if include_modified => push(name),
            FsEvent::Renamed { new_name, .. } => push(new_name),
            FsEvent::Modified(_) | FsEvent::Removed(_) | FsEvent::Overflow => {}
        }
    }
    names
}

/// `dir` 直下の `names` をまとめて stat する。**背景スレッドで呼ぶ**（テストからは同期に呼ぶ）。
pub fn collect(fs: &Arc<dyn FileSystem>, dir: &Path, names: &[String]) -> FsEventStats {
    let mut stats = FsEventStats::default();
    for name in names {
        let path = dir.join(name);
        let item = fs.get_item(&path).ok();
        stats.0.insert(path, item);
    }
    stats
}

/// 複数の親ディレクトリにまたがるバッチ（ツリー #549）をまとめて stat する。
pub fn collect_batches(
    fs: &Arc<dyn FileSystem>,
    batches: &[TreeStatBatch],
    targets: impl Fn(&[FsEvent]) -> Vec<String>,
) -> FsEventStats {
    let mut stats = FsEventStats::default();
    for batch in batches {
        for name in targets(&batch.events) {
            let path = batch.dir.join(&name);
            let item = fs.get_item(&path).ok();
            stats.0.insert(path, item);
        }
    }
    stats
}

/// 一覧の背景 stat（#1206）1 バッチ分の結果。`AppMessage::FsEventsStatted` のペイロード。
///
/// `dir` / `view_id` は stat 中にペインが移動・タブが切り替わっていないかの照合用。`events` は
/// ドレイン済みのバッチで、`stats` に結果が無い項目はフル再列挙へフォールバックする（#536 経路）。
pub struct ListStatResult {
    pub pane_index: usize,
    pub dir: PathBuf,
    pub view_id: crate::application::roles_updater::ViewId,
    /// ドレイン時点のモデル世代（`Tab::sort_generation`）。
    ///
    /// **場所とタブの照合だけでは足りない。** 同じタブで `A → B → A` と往復したり、同じ
    /// フォルダーを refresh したりすると、`dir` も `view_id` も監視先も元に戻るので、
    /// stat 中に挟まった再列挙を見逃す。再列挙後の一覧は権威的（`a` の削除も織り込み済み）
    /// なので、そこへ古い `FileItem` を Insert すると存在しない行が復活する。世代は新規列挙で
    /// 必ず進むので、これを照合すれば「間に列挙が挟まったか」をそのまま検出できる。
    pub sort_generation: u64,
    pub events: Vec<FsEvent>,
    pub stats: FsEventStats,
    /// 「このペインの stat が進行中」の印そのもの。**受信側が差分適用を終えてから落とす**
    /// （詳細は [`StatTicket`]）。
    pub ticket: StatTicket,
}

/// 検索結果一覧（`search://`）の追従 (#2250) 1 バッチ分の再照合結果。`AppMessage::SearchEventsRematched`
/// のペイロード。
///
/// `listing` / `view_id` / `sort_generation` は [`ListStatResult`] と同じ理由で照合に使う——
/// stat の代わりに背景で `rematch` する点が違うだけで、間に列挙・タブ切替・移動が挟まっていないか
/// を見る規約は一覧の通常の差分適用と同じ。
pub struct SearchRematchResult {
    pub pane_index: usize,
    pub listing: crate::domain::virtual_path::VirtualPath,
    pub view_id: crate::application::roles_updater::ViewId,
    pub sort_generation: u64,
    pub changes: Vec<crate::domain::live_search::LiveSearchChange>,
    /// どれかの起点の再照合が失敗した（`rematch` が `Err`）ので、`changes` を当てず全体を
    /// 再列挙すべきという印。
    pub needs_refresh: bool,
    /// 再照合に使った表示の規則（#2338）。適用側も同じ値で行を落とす——配信時と適用時で
    /// 別々に引くと、再照合は通した行を適用が弾く（またはその逆）食い違いの余地が残る。
    pub visibility: crate::domain::visibility_filter::VisibilityFilter,
    /// [`ListStatResult::ticket`] と同じ扱い。受信側が適用を終えてから落とす。
    pub ticket: StatTicket,
}

/// ツリーの背景 stat（#1206）で、1 つの親ディレクトリへ当てるドレイン済みイベント列。
pub struct TreeStatBatch {
    pub dir: PathBuf,
    pub events: Vec<FsEvent>,
    /// ドレイン時点の**この親の**子ノード取り付け世代
    /// （`TreeViewState::population_generation_of`）。
    ///
    /// 一覧の [`ListStatResult::sort_generation`] と同じ理由。ノードの在否・展開/ロード済みを
    /// 引き直すだけでは、stat 中に**同じノードが畳まれて再展開された**場合を見逃す。再展開後の
    /// 子は権威的なので、そこへ古い `Added` を入れると存在しないノードが生え、古い `Removed` は
    /// 生き残っているノードを消す。
    ///
    /// **親ごとに持つ**（PR#1213 再レビュー指摘）。ツリー全体で 1 個だと、無関係なノードの展開
    /// 完了でも全バッチが捨てられ、ドレイン済みイベントが失われる。
    pub population_generation: u64,
}

/// ツリーの背景 stat（#1206）1 回分の結果。`AppMessage::TreeFsEventsStatted` のペイロード。
pub struct TreeStatResult {
    pub batches: Vec<TreeStatBatch>,
    pub stats: FsEventStats,
    /// [`ListStatResult::ticket`] と同じ扱い。
    pub ticket: StatTicket,
}

/// 進行中の stat の単位。一覧はペインごと、ツリーは全体で 1 本。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum StatKey {
    /// `pane_index` の一覧（#548）。
    List(usize),
    /// ツリー全体（#549）。watcher は複数あるが、ドレインは全 watcher 一括なので単位も 1 つ。
    Tree,
}

/// 監視イベントの stat（#1206）の進行状態。表示に載る値は持たない。
#[derive(Default)]
pub struct FsEventStatState {
    /// 確認中の単位。同じ単位へ重複してワーカーを起こさず、**その間ドレインもしない**ための印。
    in_flight: Arc<Mutex<HashSet<StatKey>>>,
}

/// 進行中の stat 1 件を表す引換券。**`Drop` で印が下りる。**
///
/// 明示的な「印を下ろす」呼び出しにしないのは、スレッドを起こせなかった場合（`Builder::spawn`
/// の失敗）や、結果の通知が届かなかった場合（ウィンドウ消滅で `post_app_message` が失敗）にも
/// 確実に下ろすため。下ろし損ねるとその単位は二度と差分適用されなくなる。
///
/// **券はワーカーではなく結果メッセージに載せ、UI スレッドが差分適用を終えてから落とす。**
/// ワーカー側で落とすと、落としてから通知するまでの隙間に UI スレッドが次のバッチの stat を
/// 起こせてしまい、後発のバッチが先に完了・通知されるとイベント順序が入れ替わる
/// （`Added(a)` より先に `Removed(a)` が適用され、消えたはずの行が残る）。
pub struct StatTicket {
    key: StatKey,
    in_flight: Arc<Mutex<HashSet<StatKey>>>,
}

impl Drop for StatTicket {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.key);
        }
    }
}

/// `key` の stat が進行中か。進行中なら呼び出し側はイベントをドレインしない（順序を保つ）。
pub fn is_in_flight(state: &FsEventStatState, key: StatKey) -> bool {
    state
        .in_flight
        .lock()
        .map(|set| set.contains(&key))
        .unwrap_or(false)
}

/// `key` の stat を始められるなら引換券を返す。既に同じ単位が進行中なら `None`。
///
/// 受け取った [`StatTicket`] はワーカーのクロージャへ move し、そのまま結果メッセージへ載せて
/// UI スレッドまで運ぶこと。差分適用を終えたところで落とす。スレッドを起こせなかったとき
/// （`Builder::spawn` の失敗）や通知が届かなかったときもクロージャ／メッセージごと落ちて印が下りる。
pub fn begin_stat(state: &FsEventStatState, key: StatKey) -> Option<StatTicket> {
    let is_new = state
        .in_flight
        .lock()
        .map(|mut set| set.insert(key))
        .unwrap_or(false);
    is_new.then(|| StatTicket {
        key,
        in_flight: Arc::clone(&state.in_flight),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;

    #[test]
    fn list_targets_cover_added_modified_and_renamed_new_name() {
        let events = vec![
            FsEvent::Added("a".into()),
            FsEvent::Modified("b".into()),
            FsEvent::Removed("c".into()),
            FsEvent::Renamed {
                old_name: "d".into(),
                new_name: "e".into(),
            },
            FsEvent::Overflow,
        ];
        // 削除は名前だけで消せる。Overflow はフル再列挙。旧名は stat しない。
        assert_eq!(list_stat_targets(&events), vec!["a", "b", "e"]);
    }

    #[test]
    fn tree_targets_skip_modified() {
        let events = vec![
            FsEvent::Added("a".into()),
            FsEvent::Modified("b".into()),
            FsEvent::Renamed {
                old_name: "d".into(),
                new_name: "e".into(),
            },
        ];
        // ツリーは名前とアイコンしか出さないので既存エントリの Modified は無関係。
        assert_eq!(tree_stat_targets(&events), vec!["a", "e"]);
    }

    #[test]
    fn targets_are_deduplicated() {
        let events = vec![
            FsEvent::Added("a".into()),
            FsEvent::Modified("a".into()),
            FsEvent::Modified("a".into()),
        ];
        // 同じ名前へ複数イベントが来ても往復は 1 回でよい。
        assert_eq!(list_stat_targets(&events), vec!["a"]);
    }

    #[test]
    fn collect_returns_item_per_requested_name() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\p\\a.txt"]));

        let stats = collect(&fs, Path::new("C:\\p"), &["a.txt".to_string()]);

        assert_eq!(stats.get(Path::new("C:\\p\\a.txt")).unwrap().name, "a.txt");
        // 要求していないパスは None（差分適用不能として stat 失敗と同じ扱いでよい）。
        assert!(stats.get(Path::new("C:\\p\\other.txt")).is_none());
    }

    #[test]
    fn collect_maps_failed_stat_to_none() {
        let mock = MockFileSystem::new(vec!["C:\\p\\a.txt"]);
        // stat 失敗（リネーム直後に消えた等）。呼び出し側はフル再列挙へ倒す。
        mock.set_should_fail(true);
        let fs: Arc<dyn FileSystem> = Arc::new(mock);

        let stats = collect(&fs, Path::new("C:\\p"), &["a.txt".to_string()]);

        assert!(stats.get(Path::new("C:\\p\\a.txt")).is_none());
    }

    #[test]
    fn collect_batches_spans_multiple_parents() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let batches = vec![
            TreeStatBatch {
                dir: PathBuf::from("C:\\p"),
                events: vec![FsEvent::Added("a".into())],
                population_generation: 0,
            },
            TreeStatBatch {
                dir: PathBuf::from("C:\\q"),
                events: vec![FsEvent::Added("a".into())],
                population_generation: 0,
            },
        ];

        let stats = collect_batches(&fs, &batches, tree_stat_targets);

        // 同名でも親が違えば別のキー。取り違えない。
        assert_eq!(
            stats.get(Path::new("C:\\p\\a")).unwrap().path,
            PathBuf::from("C:\\p\\a")
        );
        assert_eq!(
            stats.get(Path::new("C:\\q\\a")).unwrap().path,
            PathBuf::from("C:\\q\\a")
        );
    }

    #[test]
    fn begin_stat_yields_one_ticket_per_key_until_dropped() {
        let state = FsEventStatState::default();

        // 1 本目は取れる。引換券を持ったままにする＝確認中。
        let held = begin_stat(&state, StatKey::List(0));
        assert!(held.is_some());
        assert!(is_in_flight(&state, StatKey::List(0)));

        // 同じ単位への 2 本目は取れない＝呼び出し側はドレインを見送る。
        assert!(begin_stat(&state, StatKey::List(0)).is_none());

        // 別ペイン・ツリーは独立に取れる。
        assert!(begin_stat(&state, StatKey::List(1)).is_some());
        assert!(begin_stat(&state, StatKey::Tree).is_some());
        assert!(!is_in_flight(&state, StatKey::List(2)));

        // 引換券を落とせば印が下り、同じ単位を再び確認できる。
        drop(held);
        assert!(!is_in_flight(&state, StatKey::List(0)));
        assert!(begin_stat(&state, StatKey::List(0)).is_some());
    }
}
