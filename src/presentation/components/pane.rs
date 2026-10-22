use crate::application::auth_services::AuthServices;
use crate::application::navigator::CloudFileSystems;
use crate::application::roles_updater::ViewId;
use crate::application::tab_decoration_manager::TabDecorationManager;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::config::NewTabPosition;
use crate::domain::tag::TagColor;
use crate::domain::virtual_path::{VirtualPath, same_location};
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use crate::presentation::components::specs::TabControlOperation;
use crate::presentation::components::tab_control::drag::follow_index;
use crate::presentation::icon_helper;
use crate::presentation::windows::window_state::tab::{Tab, TabAttributes};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// 「アクティブタブの隣」で連続して開いたタブの連鎖（#1994）。
///
/// `anchor` は連鎖を始めたときのアクティブタブ、`last` は直前に挿したタブ。
/// **2 つ持つのが要点**——`last` だけだと、別のタブへ移ってから開いたときに前の連鎖の
/// 続きへ挿してしまう（手元とは無関係な場所にタブが生える）。
#[derive(Debug, Clone, Copy)]
struct AdjacentAnchor {
    anchor: ViewId,
    last: ViewId,
}

/// 「アクティブタブの隣」（#1994）の挿入位置を決める。返すのは
/// [`Pane::add_tab_at`] へ渡す index。`from` は開いた基準のタブ
/// （[`Pane::add_tab_positioned`] の `anchor`）。
///
/// 素直に毎回 `from + 1` へ挿すと、**中クリックを連打したとき開いた順と並びが逆になる**
/// （DOpus の「隣」設定がそうなる）。そこで直前に挿したタブ (`chain.1`) を覚えて
/// その右へ続ける——「最初の 1 枚だけ隣、以降はその右」。連鎖は**入口で分けない**ので、
/// 同じタブから開いたものは前面・背景・複製が混ざっても開いた順に並ぶ。
///
/// 連鎖は次の**どれか 1 つでも外れたらやり直す**（`from + 1` へ戻る）。どれも
/// 「利用者の手元が動いた／連鎖の足場が消えた」ことを意味するため:
///
/// - 連鎖を始めたときの基準タブが、今の基準タブでない（別の場所から開いた）。
/// - 直前に挿したタブがもう無い（閉じられた）。
/// - 直前に挿したタブが基準タブより**手前**へ動かされた（#901 のドラッグ並べ替え）。
///   そのまま続けると、新しいタブが基準タブより左に生える。
///
/// この関数が毎回両方の `ViewId` を引き直すので、[`Pane::remove_tab`] /
/// [`Pane::move_tab`] 側に連鎖の後始末は要らない。
pub(crate) fn adjacent_insert_index(
    view_ids: &[ViewId],
    from: usize,
    chain: Option<(ViewId, ViewId)>,
) -> usize {
    let restart = (from + 1).min(view_ids.len());
    let Some((chain_anchor, last)) = chain else {
        return restart;
    };
    if view_ids.get(from) != Some(&chain_anchor) {
        return restart;
    }
    match view_ids.iter().position(|id| *id == last) {
        Some(pos) if pos >= from => pos + 1,
        _ => restart,
    }
}

/// ペインの同一性（#1343）。ペイン番号
/// （[`PaneManager::panes`](crate::presentation::windows::window_state::pane_manager::PaneManager::panes)
/// の index）は左ペインを畳むと右ペインが 0 へ昇格し、1 ペイン→2 ペインで作り直すと同じ 1 番を
/// 別物が使うので、番号は同一性にならない。生成時に発行し、二度と再利用しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaneId(pub u64);

static NEXT_PANE_ID: AtomicU64 = AtomicU64::new(1);

fn next_pane_id() -> PaneId {
    PaneId(NEXT_PANE_ID.fetch_add(1, Ordering::Relaxed))
}

pub struct Pane {
    /// ペインの同一性（#1343）。ペイン番号は左ペインの昇格や作り直しで別物を指しうるため、
    /// 閉じたタブ履歴（`ClosedTab::pane_id`）の同一性判定にはこちらを使う。
    pub id: PaneId,
    pub tabs: Vec<Tab>,
    /// 表示中のタブ。**private なのは書き込みを 1 か所へ集めるため**（#1992）。
    /// 読みは [`active_tab_index`](Self::active_tab_index)、書きは
    /// [`set_active_tab_index`](Self::set_active_tab_index) を通す——後者が
    /// [`activation_history`](Self::activation_history) を更新するので、公開フィールドの
    /// ままだと「履歴に載らない活性化」が静かに生まれる。
    active_tab_index: usize,
    /// このペインでタブがアクティブになった順（[`Tab::view_id`] を古い順に並べ、
    /// **末尾が現在のアクティブタブ**）。外へ出る口は
    /// [`activation_history_recent_first`](Self::activation_history_recent_first) だけで、
    /// 読み手はそちらの doc に列挙してある（閉じたあとの落とし先 #1992 とタブ一覧 #1392）。
    ///
    /// index ではなく view_id で持つのは、並べ替え（[`move_tab`](Self::move_tab)）と
    /// 削除（[`remove_tab`](Self::remove_tab)）で番号が動くため。同じ view_id は 1 度しか
    /// 現れない（再活性化のたびに末尾へ移す）ので、長さはタブ数を超えない。
    ///
    /// セッション内だけの状態で、config へは保存しない。
    activation_history: Vec<ViewId>,
    /// 「アクティブタブの隣」（#1994）で**連続して背景タブを開いた**ときの連鎖。
    /// [`add_tab_positioned`](Self::add_tab_positioned) が背景タブのときだけ更新し、
    /// 読むのは [`adjacent_insert_index`] 1 か所。
    ///
    /// 削除・並べ替えの後始末を持たないのは、[`adjacent_insert_index`] が**毎回 2 つの
    /// `ViewId` を引き直して成立を確かめる**ため（外れていれば連鎖をやり直す）。
    ///
    /// セッション内だけの状態で、config へは保存しない。
    adjacent_anchor: Option<AdjacentAnchor>,
    pub tab_control: Option<Box<dyn TabControlOperation>>,
    /// ホーム画面（#681）。**ペインに 1 枚**で、一覧ビューと同じ矩形に重ねて `home://` を
    /// 表示している間だけ可視にする。タブごとに持たないのは、ホームの中身がタブではなく
    /// 「今の環境」（ドライブ構成・ピン・Recent）で決まり、タブ間で変わらないため。
    pub home_view: Option<crate::presentation::components::home_view::HomeView>,
    pub fs: Arc<dyn FileSystem>,
    pub shell_fs: Arc<dyn FileSystem>,
    pub cloud_fs: Arc<CloudFileSystems>,
    pub auth_services: Arc<AuthServices>,
    pub sftp_connections: Arc<SftpConnections>,
    pub ftp_connections: Arc<FtpConnections>,
    pub webdav_connections: Arc<WebDavConnections>,
    pub s3_connections: Arc<S3Connections>,
    pub seafile_connections: Arc<SeafileConnections>,
    pub mega_connections: Arc<MegaConnections>,
    pub wpd_devices: Arc<WpdDevices>,
    pub archive_factory: Arc<dyn ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn ArchiveProvider>>,
    /// タブの色分け・カスタム名（#1437）。キーはタブが開いているパスの正規 URL
    /// （[`VirtualPath::to_canonical_url`]）。[`tab_caption`](Self::tab_caption) と
    /// [`tab_color`](Self::tab_color) がここから引く。
    pub tab_decorations: Arc<TabDecorationManager>,
}

impl Pane {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        start_path: VirtualPath,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        cloud_fs: Arc<CloudFileSystems>,
        auth_services: Arc<AuthServices>,
        sftp_connections: Arc<SftpConnections>,
        ftp_connections: Arc<FtpConnections>,
        webdav_connections: Arc<WebDavConnections>,
        s3_connections: Arc<S3Connections>,
        seafile_connections: Arc<SeafileConnections>,
        mega_connections: Arc<MegaConnections>,
        wpd_devices: Arc<WpdDevices>,
        factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
        tab_decorations: Arc<TabDecorationManager>,
    ) -> Self {
        let initial_tab = Tab::new(
            start_path,
            fs.clone(),
            shell_fs.clone(),
            cloud_fs.clone(),
            auth_services.clone(),
            sftp_connections.clone(),
            ftp_connections.clone(),
            webdav_connections.clone(),
            s3_connections.clone(),
            seafile_connections.clone(),
            mega_connections.clone(),
            wpd_devices.clone(),
            factory.clone_box(),
            providers.clone(),
        );
        let initial_view_id = initial_tab.view_id;
        Self {
            id: next_pane_id(),
            tabs: vec![initial_tab],
            active_tab_index: 0,
            activation_history: vec![initial_view_id],
            adjacent_anchor: None,
            tab_control: None,
            home_view: None,
            fs,
            shell_fs,
            cloud_fs,
            auth_services,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            s3_connections,
            seafile_connections,
            mega_connections,
            wpd_devices,
            archive_factory: Arc::from(factory),
            archive_providers: providers,
            tab_decorations,
        }
    }

    /// 表示中のタブの index。
    pub fn active_tab_index(&self) -> usize {
        self.active_tab_index
    }

    /// 表示中のタブを `index` にして、活性化履歴へ記録する（#1992）。
    ///
    /// **タブバーの選択（`TCM_SETCURSEL`）は動かさない。** 呼び出し側には帯を持たない経路
    /// （起動時のペイン構築）や、別の理由で既に帯を合わせている経路があるため。
    ///
    /// 範囲外の index は無視する（履歴も動かさない）。同じ index を渡し直しても履歴の順は
    /// 変わらない——既に末尾にあるものを末尾へ移すだけになる。
    pub fn set_active_tab_index(&mut self, index: usize) {
        let Some(view_id) = self.tabs.get(index).map(|tab| tab.view_id) else {
            return;
        };
        self.active_tab_index = index;
        self.note_activation(view_id);
    }

    /// 起動時の復元でアクティブタブを据える（#1992）。
    /// [`set_active_tab_index`](Self::set_active_tab_index) と違い、**活性化履歴をそのタブ
    /// 1 件へ畳む**。
    ///
    /// [`Pane::new`](Self::new) は先頭タブを「表示中」として履歴に積むが、復元では先頭タブが
    /// **画面に出ないまま** `active_index` のタブへ差し替わる。そのまま残すと、起動直後に
    /// アクティブタブを閉じた 1 回目で「直前にアクティブだったタブ」（[`CloseTabFocus::Recent`]）
    /// が**このセッションで一度も表示していない先頭タブ**を指す——タブが多いほど、隣でも
    /// 端でもない位置へ飛んで見える。
    ///
    /// 畳んだあとは履歴が 1 件になるので、そこで閉じると `Recent` は
    /// [`CloseTabFocus::Right`] の規則へ倒れる（履歴に残るタブが無いため）。
    ///
    /// [`CloseTabFocus::Recent`]: crate::domain::config::CloseTabFocus::Recent
    /// [`CloseTabFocus::Right`]: crate::domain::config::CloseTabFocus::Right
    pub fn restore_active_tab_index(&mut self, index: usize) {
        self.set_active_tab_index(index);
        let active = self.tabs[self.active_tab_index].view_id;
        self.activation_history.clear();
        self.activation_history.push(active);
    }

    /// 活性化履歴の末尾へ `view_id` を移す（重複させない）。
    fn note_activation(&mut self, view_id: ViewId) {
        self.activation_history.retain(|&id| id != view_id);
        self.activation_history.push(view_id);
    }

    /// 活性化履歴を**新しい順**で返す（先頭が現在のアクティブタブ）。
    ///
    /// 読み手は 2 用途 3 か所:
    ///
    /// - タブを閉じたあとの落とし先
    ///   [`CloseTabFocus::Recent`](crate::domain::config::CloseTabFocus::Recent)（#1992）。
    ///   帯のクリックで 1 枚を閉じる `PaneLifecycleController::close_tab` と、それ以外の
    ///   全経路（コマンド / キー・帯メニューの一括クローズ・#1991 の自動クローズ）が合流する
    ///   `tab_ops::close_tabs` の 2 経路が、この列を `tab_ops::next_active_after_close` へ渡す。
    /// - タブ一覧ポップアップ（`window_state::tab_list`、#1392）の「最終アクティブ順」。
    pub fn activation_history_recent_first(&self) -> impl Iterator<Item = ViewId> + '_ {
        self.activation_history.iter().rev().copied()
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_tab_index]
    }

    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab_index]
    }

    pub fn get_current_path(&self) -> &VirtualPath {
        self.active_tab().navigator.get_current_path()
    }

    pub fn get_current_fs(&self) -> Arc<dyn FileSystem> {
        self.active_tab().navigator.get_current_fs()
    }

    /// 選択中アイテムの (path, 表示名) ペアを返す。表示名は `FileItem.name` で、
    /// パス由来の `file_name()` ではないため、Google Drive の `gdrive://{id}` のように
    /// パスと表示名が一致しない FS でも実名を保持できる。
    ///
    /// 対象の規則（`..` の除外を含む）は [`get_selected_file_items`](Self::get_selected_file_items)
    /// と同一——同じ関数から導く。
    pub fn get_selected_items(&self) -> Vec<(PathBuf, String)> {
        self.get_selected_file_items()
            .into_iter()
            .map(|item| (item.path, item.name))
            .collect()
    }

    pub fn get_selected_paths(&self) -> Vec<PathBuf> {
        self.get_selected_items()
            .into_iter()
            .map(|(path, _)| path)
            .collect()
    }

    /// 選択中アイテムの完全な [`FileItem`] を返す（#939）。属性・更新日時を含むため、属性/
    /// タイムスタンプ一括変更の対象収集と旧値捕捉に使う。選択が無いときはフォーカス行 1 件へ
    /// フォールバックする。
    ///
    /// **`..`（[`FileType::ParentDir`](crate::domain::FileType::ParentDir)）は返さない**（#1274）。
    /// `..` の `FileItem` は **path が親フォルダー自身**（`local_filesystem/query.rs` の合成）
    /// なので、通した先の操作はカレントではなく親フォルダーを対象にしてしまう（圧縮は親配下を
    /// まるごと書庫にし、改名ダイアログは親フォルダーの名前を変える）。チェックでは `..` を
    /// 選べないが、上のフォールバックが `..` にフォーカスのある状態を拾うため、ここで落とす。
    ///
    /// **落とすのは中央のここ 1 か所**。ガードを入口ごとに置いていた頃は、入口を足すたびに
    /// 取りこぼしが再発した（削除 #862 / 複製 #1103 / プロパティ #1113 / 一括リネーム #935 は
    /// 個別に手当てされ、圧縮と改名ダイアログが漏れていた ＝ #1274）。`..` を対象にしたい
    /// 呼び出しは無い——「開く」「上へ」はここではなく `NavigationController::get_focused_item`
    /// を見るので影響しない。
    pub fn get_selected_file_items(&self) -> Vec<crate::domain::FileItem> {
        // `..` を落とす**前**に空かどうかを見る（`..` だけがマークされた状態でカーソル行へ
        // フォールバックすると、従来は空だった結果が変わる）。
        let mut items = self.marked_rows_including_parent_dir();
        if items.is_empty()
            && let Some(lv) = &self.active_tab().list_view
            && let Some(index) = lv.get_focused_item_index()
            && let Some(item) = lv.item_at(index as usize)
        {
            items.push(item);
        }
        items.retain(|item| item.file_type != crate::domain::FileType::ParentDir);
        items
    }

    /// [`get_selected_file_items`](Self::get_selected_file_items) と**同じ選び方・同じ順**で、各項目に
    /// 一覧モデルの走査済みメタデータ（#2578）を添えて返す。値は一覧モデルの `metadata_at`
    /// から複製する。取れない（モデル無し・値を持たないモデル）ときは `Unscanned`。
    /// タグ自動付与ルールとユーザーコマンドの `when` が、選択項目のメタデータ条件を評価するのに使う。
    pub fn get_selected_file_items_with_metadata(
        &self,
    ) -> Vec<(
        crate::domain::FileItem,
        crate::application::item_model::MetadataKey,
    )> {
        use crate::application::item_model::MetadataKey;
        let mut rows = self.marked_rows_with_metadata_including_parent_dir();
        if rows.is_empty()
            && let Some(lv) = &self.active_tab().list_view
            && let Some(index) = lv.get_focused_item_index()
            && let Some(item) = lv.item_at(index as usize)
        {
            let metadata = lv
                .metadata_at(index as usize)
                .unwrap_or(MetadataKey::Unscanned);
            rows.push((item, metadata));
        }
        rows.retain(|(item, _)| item.file_type != crate::domain::FileType::ParentDir);
        rows
    }

    /// [`get_marked_file_items`](Self::get_marked_file_items) に走査済みメタデータ（#2578）を添えた
    /// 版。詳細タブのタグが、マーク全部の値を引くのに使う。
    pub fn get_marked_file_items_with_metadata(
        &self,
    ) -> Vec<(
        crate::domain::FileItem,
        crate::application::item_model::MetadataKey,
    )> {
        let mut rows = self.marked_rows_with_metadata_including_parent_dir();
        rows.retain(|(item, _)| item.file_type != crate::domain::FileType::ParentDir);
        rows
    }

    /// マーク（チェック）済みの [`FileItem`] だけを一覧の順に返す。**カーソル行へのフォールバックを
    /// しない**版の [`get_selected_file_items`](Self::get_selected_file_items)（`..` は同じく除く）。
    ///
    /// 差分の対象選定（#1382）は「マーク 0 件」と「カーソルだけ」を区別する必要がある
    /// （マーク 1 件と逆ペインのカーソルの組み合わせを許すため）。
    ///
    /// [`FileItem`]: crate::domain::FileItem
    pub fn get_marked_file_items(&self) -> Vec<crate::domain::FileItem> {
        let mut items = self.marked_rows_including_parent_dir();
        items.retain(|item| item.file_type != crate::domain::FileType::ParentDir);
        items
    }

    /// [`marked_rows_including_parent_dir`](Self::marked_rows_including_parent_dir) と同じ走査で、
    /// 各行に一覧モデルの走査済みメタデータ（取れなければ `Unscanned`）を添える（#2578）。
    fn marked_rows_with_metadata_including_parent_dir(
        &self,
    ) -> Vec<(
        crate::domain::FileItem,
        crate::application::item_model::MetadataKey,
    )> {
        use crate::application::item_model::MetadataKey;
        let mut rows = Vec::new();
        if let Some(lv) = &self.active_tab().list_view {
            let count = lv.get_item_count();
            for i in 0..count {
                if lv.is_selected(i)
                    && let Some(item) = lv.item_at(i as usize)
                {
                    let metadata = lv.metadata_at(i as usize).unwrap_or(MetadataKey::Unscanned);
                    rows.push((item, metadata));
                }
            }
        }
        rows
    }

    /// マーク済みの行を一覧の順に返す（`..` を落とさない）。上の 2 つの共通の走査。
    fn marked_rows_including_parent_dir(&self) -> Vec<crate::domain::FileItem> {
        let mut items = Vec::new();
        if let Some(lv) = &self.active_tab().list_view {
            let count = lv.get_item_count();
            for i in 0..count {
                if lv.is_selected(i)
                    && let Some(item) = lv.item_at(i as usize)
                {
                    items.push(item);
                }
            }
        }
        items
    }

    /// 一覧に表示されているフォルダーを一覧の順に返す（`..` は含めない）。
    ///
    /// 自動仕分け（#1368）が仕分け先の候補を採るのに使う。**表示行だけ**を見る——即時フィルター
    /// などで隠れているフォルダーは候補にならない（画面に無い場所へ黙って運ばない）。読むのは
    /// 一覧が既に持っている行だけで、FS には触れない。
    pub fn listed_folders(&self) -> Vec<crate::domain::FileItem> {
        let Some(lv) = &self.active_tab().list_view else {
            return Vec::new();
        };
        (0..lv.get_item_count())
            .filter_map(|i| lv.item_at(i as usize))
            .filter(|item| item.is_dir())
            .collect()
    }

    /// 操作対象が**ちょうど 1 件のフォルダー**のとき、その [`FileItem`] を返す（#1501）。
    ///
    /// [`FileItem`]: crate::domain::FileItem
    ///
    /// 対象の決め方は [`Self::get_selected_file_items`] と同じ規則
    /// （チェック集合が空ならフォーカス行へフォールバックし、`..` は対象にしない）だが、
    /// **全行を走査しない**。「対象がちょうど 1 件のフォルダーか」は選択が動くたびに組み直す
    /// `CommandContext`（#1266 のホットパス）が問い合わせるため、10 万件の一覧で
    /// `get_selected_file_items` を通すと打鍵 1 回ごとに全行ぶんの `FileItem` 複製が走る。
    ///
    /// **判定と実行はこの 1 か所を共有する。** 淡色表示（`needs_paste_into_folder`）と実行
    /// （`FileOperationController::handle_paste_into_folder`）で別々に数えると、片方だけ規則が
    /// 変わったときに「押せるのに何も起きない」／「実行できるのに押せない」ができる（#1753 の型）。
    ///
    /// `..` を除くのは種別で見る——`ParentDir` は `Directory` ではないので、フォーカスが `..` に
    /// あるだけの状態は自然に `None` になる（`get_selected_file_items` の `retain` と同じ結果）。
    pub fn single_selected_folder(&self) -> Option<crate::domain::FileItem> {
        let lv = self.active_tab().list_view.as_ref()?;
        let index = if lv.has_any_checked() {
            // チェックが 2 件以上なら宛先が 1 つに定まらない（`None`）。
            lv.single_checked_index()?
        } else {
            usize::try_from(lv.get_focused_item_index()?).ok()?
        };
        let item = lv.item_at(index)?;
        (item.file_type == crate::domain::FileType::Directory).then_some(item)
    }

    pub fn get_focused_index(&self) -> Option<i32> {
        self.active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index())
    }

    pub fn sync_tabs(&mut self) {
        if self.tab_control.is_none() {
            return;
        }
        // 見出しは先に組む（`tab_caption` は `&self` を借りるので、帯を可変で借りる前に）。
        let rows: Vec<_> = self
            .tabs
            .iter()
            .map(|tab| {
                (
                    icon_helper::get_tab_icon(tab.navigator.get_current_path()),
                    self.tab_caption(tab),
                    self.tab_color(tab),
                    tab.attrs.locked,
                )
            })
            .collect();
        let active = self.active_tab_index;
        if let Some(tc) = self.tab_control.as_mut() {
            for (i, (icon, caption, color, locked)) in rows.into_iter().enumerate() {
                tc.insert_tab(i, &caption, Some(icon));
                // `insert_tab` は常に未ロックで挿す。帯を後から付ける起動時の経路
                // （`main_window_initializer` / 2 ペイン化）では、復元済みのロック（#1395）を
                // 渡せるのはここしか無い。同じ理由で色分け（#1437）もここでしか届かない。
                tc.set_tab_locked(i, locked);
                tc.set_tab_color(i, color);
            }
            tc.set_current_sel(active);
        }
    }

    /// タブの帯へ表示する名前（#1437）。カスタム名（`TabDecorationManager`）があればそれを
    /// （疑わしい制御文字を無害化した上で）、無ければフォルダー名を返す。
    pub fn tab_caption(&self, tab: &Tab) -> String {
        self.custom_caption(tab.navigator.get_current_path())
            .unwrap_or_else(|| tab.get_name())
    }

    /// 場所 `path` に付いているカスタム名（#1437）を、疑わしい制御文字を無害化して返す。
    /// 未登録なら `None`。開いているタブ（[`tab_caption`](Self::tab_caption)）と、タブ一覧の
    /// 「閉じたタブ」の行（#2301）が同じ規則で引くための共通部分。
    pub fn custom_caption(&self, path: &VirtualPath) -> Option<String> {
        self.tab_decorations
            .get(&path.to_canonical_url())
            .and_then(|decoration| decoration.label)
            .map(|label| crate::domain::suspicious_name::display_safe(&label).into_owned())
    }

    /// タブの色分け（#1437）。`TabDecorationManager` に登録が無ければ `None`。
    fn tab_color(&self, tab: &Tab) -> Option<TagColor> {
        let key = tab.navigator.get_current_path().to_canonical_url();
        self.tab_decorations.get(&key).and_then(|d| d.color)
    }

    /// パス `key`（正規 URL）の装飾（色・カスタム名, #1437）が変わったとき、そのパスを
    /// **今開いている**タブだけへ反映する。
    ///
    /// `text_changed` が真のときだけキャプション文字列を書き直す（色だけの変更で毎回
    /// [`tab_caption`](Self::tab_caption) を組んで `set_item_text` を呼ぶ必要は無い）。
    /// キーが違うタブには触らない — 帯の見出しを [`get_display_name`] 相当（FS 問い合わせ）で
    /// 作り直す形にすると、到達不能な NAS を開いている無関係なタブで UI が固まる
    /// （[`relabel_tab_for_locale`](Self::relabel_tab_for_locale) の doc と同じ理由）。
    pub fn apply_decoration(&mut self, key: &str, text_changed: bool) {
        for i in 0..self.tabs.len() {
            if !same_location(
                &self.tabs[i].navigator.get_current_path().to_canonical_url(),
                key,
            ) {
                continue;
            }
            let color = self.tab_color(&self.tabs[i]);
            let caption = if text_changed {
                Some(self.tab_caption(&self.tabs[i]))
            } else {
                None
            };
            if let Some(tc) = self.tab_control.as_mut() {
                tc.set_tab_color(i, color);
                if let Some(caption) = caption {
                    tc.set_item_text(i, &caption);
                }
            }
        }
    }

    /// 各タブの「読み込み中」表示をバーへ反映する（#679）。
    ///
    /// 出どころは [`Tab::in_flight_listing`](crate::presentation::windows::window_state::Tab::in_flight_listing)。
    /// **列挙ジョブを投入した後と、完了で落とした後に呼ぶ。**全タブを毎回押し込むのは、
    /// 変化した 1 枚だけを渡す形にすると呼び出し側が index を持ち回る必要があり、タブの
    /// 増減・並べ替え（#901）と食い違う余地ができるため。バー側は値が変わったときだけ
    /// 再描画するので、空振りは安い。
    pub fn sync_tab_loading(&mut self) {
        if let Some(tc) = self.tab_control.as_mut() {
            for (i, tab) in self.tabs.iter().enumerate() {
                tc.set_tab_loading(i, tab.in_flight_listing.is_some());
            }
        }
    }

    /// 各タブのロック表示（#1395）を帯へ反映する。
    ///
    /// 出どころは [`Tab::attrs`](crate::presentation::windows::window_state::Tab::attrs) の
    /// `locked`。[`sync_tab_loading`](Self::sync_tab_loading) と同じ理由で全タブを毎回押し込む
    /// （変化した 1 枚だけを渡す形は index を持ち回る必要があり、増減・並べ替えと食い違う余地が
    /// できる）。バー側は値が変わったときだけ再描画するので空振りは安い。
    ///
    /// 呼ぶのはロックの書き込み口（`tab_ops::set_tab_locked`）。起動時の復元は帯がまだ無い
    /// うちにタブを作るので、ここではなく帯を付けたときの [`sync_tabs`](Self::sync_tabs) が
    /// 属性ごと押し込む。新規タブは常に未ロックで作られ、タブバー側の初期値も未ロックなので、
    /// 通常の `add_tab`/`add_tab_at` はこれを呼ばなくても一致している。
    pub fn sync_tab_locks(&mut self) {
        if let Some(tc) = self.tab_control.as_mut() {
            for (i, tab) in self.tabs.iter().enumerate() {
                tc.set_tab_locked(i, tab.attrs.locked);
            }
        }
    }

    /// `index` のタブの見出し（名前とアイコン）を現在地から作り直す。**選択は動かさない**。
    ///
    /// 通常は列挙完了時にアクティブタブぶんだけ更新すれば足りるが、無効化された接続を開いて
    /// いた**背面タブをその場でホームへ据え直す**経路（#1593）では、列挙を伴わないまま見出し
    /// だけが古い接続先を指したままになる。選択を動かさないのは、この経路が背面タブを触るため
    /// （`set_current_sel` するとタブが切り替わってしまう）。
    pub fn refresh_tab_label(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let name = self.tab_caption(tab);
        let color = self.tab_color(tab);
        let icon = icon_helper::get_tab_icon(tab.navigator.get_current_path());
        if let Some(tc) = self.tab_control.as_mut() {
            tc.set_item_text(index, &name);
            tc.set_tab_icon(index, icon);
            tc.set_tab_color(index, color);
        }
    }

    /// `index` のタブの見出しを**ロケール切替のために**載せ直す（#1675）。
    ///
    /// [`refresh_tab_label`](Self::refresh_tab_label) と違い、**セクション見出し（`home://` 等）を
    /// 開いているタブだけ**を、アイコンに触らず文字列だけ書き換える。言語で変わるのはその
    /// 見出しだけで、フォルダーのタブはフォルダー名なので変わらないため。
    ///
    /// 「変わらないものも一律に作り直す」形にしないのは値段のため——見出しの合成
    /// （`Navigator::get_display_name`）は FS へ表示名を問い合わせ、アイコンは実パスへ
    /// `SHGetFileInfoW` を投げる。どちらも UI スレッドで走るので、**切断ドライブや到達不能な
    /// NAS のタブが 1 つ開いているだけで、言語を変えた瞬間にアプリが固まる**。
    pub fn relabel_tab_for_locale(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        // カスタム名（#1437）が付いているタブはロケールで変わらないので何もしない。
        let key = tab.navigator.get_current_path().to_canonical_url();
        if self
            .tab_decorations
            .get(&key)
            .is_some_and(|d| d.label.is_some())
        {
            return;
        }
        // セクション見出し（`home://` 等）を開いているタブだけが対象。フォルダーのタブは
        // 言語で変わらないので触らない。
        if crate::presentation::utils::section_display_name(tab.navigator.get_current_path())
            .is_none()
        {
            return;
        }
        let name = self.tab_caption(tab);
        if let Some(tc) = self.tab_control.as_mut() {
            tc.set_item_text(index, &name);
        }
    }

    pub fn update_active_tab_text(&mut self) {
        let index = self.active_tab_index;
        self.refresh_tab_label(index);
        if let Some(tc) = self.tab_control.as_mut() {
            tc.set_current_sel(index);
        }
    }

    /// タブを**末尾へ**足す。
    ///
    /// **起動時のタブ復元（#1472）が使うのはこちら。** 挿入位置の設定（#1994）を通さないので、
    /// 保存された並びがそのまま戻る——復元に「アクティブタブの隣」を掛けると前回の並びが
    /// 壊れる。設定に従わせたい経路は [`add_tab_positioned`](Self::add_tab_positioned) を使う。
    pub fn add_tab(&mut self, path: VirtualPath) -> usize {
        self.add_tab_at(path, self.tabs.len())
    }

    /// タブを `index` へ挿す。範囲外の `index` は末尾へ丸める。返すのは**実際に入った位置**。
    ///
    /// **タブを作る経路はすべてここへ合流する**（[`add_tab`](Self::add_tab) も
    /// [`add_tab_positioned`](Self::add_tab_positioned) もここへ委譲する）。帯への反映と
    /// 番号の追随を 1 か所に持つためで、別々に書くと片方だけ
    /// [`active_tab_index`](Self::active_tab_index) の繰り下がりを落とす。
    ///
    /// アクティブタブは **index ではなく位置関係で追随する**——挿し込みが表示中のタブより
    /// 手前なら番号が 1 つ後ろへずれる。ここを飛ばすと、表示中の一覧はそのままなのに別の
    /// タブが選択中として描かれる（[`move_tab`](Self::move_tab) と同じ形）。
    /// 帯の選択（`selected_index`）は `TabControlOperation::insert_tab` が同じ規則で
    /// ずらすので、ここから `set_current_sel` は呼ばない。
    pub fn add_tab_at(&mut self, path: VirtualPath, index: usize) -> usize {
        let new_tab = Tab::new(
            path,
            self.fs.clone(),
            self.shell_fs.clone(),
            self.cloud_fs.clone(),
            self.auth_services.clone(),
            self.sftp_connections.clone(),
            self.ftp_connections.clone(),
            self.webdav_connections.clone(),
            self.s3_connections.clone(),
            self.seafile_connections.clone(),
            self.mega_connections.clone(),
            self.wpd_devices.clone(),
            self.archive_factory.clone_box(),
            self.archive_providers.clone(),
        );
        let new_index = index.min(self.tabs.len());
        self.tabs.insert(new_index, new_tab);
        // 生まれたタブはまだアクティブではない（#1418 の背景タブがある）。履歴へは
        // `set_active_tab_index` が実際に切り替わったときだけ載せる。
        if new_index <= self.active_tab_index {
            self.active_tab_index += 1;
        }

        if self.tab_control.is_some() {
            let icon = icon_helper::get_tab_icon(self.tabs[new_index].navigator.get_current_path());
            let caption = self.tab_caption(&self.tabs[new_index]);
            let color = self.tab_color(&self.tabs[new_index]);
            if let Some(tc) = self.tab_control.as_mut() {
                tc.insert_tab(new_index, &caption, Some(icon));
                tc.set_tab_color(new_index, color);
            }
        }
        new_index
    }

    /// 設定（#1994）に従った位置へタブを挿す。**挿入位置の規則を持つ唯一の場所**で、
    /// 前面で開く経路（`NavigationController::open_path_in_new_tab`）と背景タブ
    /// （`tab_ops::open_path_in_background_tab`）が共有する。
    ///
    /// `anchor` は**そのタブから開いた**とみなす基準（「隣」はここの右隣）。ほとんどの経路は
    /// アクティブタブだが、**タブの複製（#1993）は押されたタブ**を渡す——右クリックメニューは
    /// 非アクティブなタブを押せるので、アクティブ基準にすると押した場所から離れて複製が生える。
    /// 場所も履歴も表示状態も押したタブから採る #1993 の規約に、挿し先も揃える。
    ///
    /// **連鎖（[`adjacent_insert_index`]）は入口で分けない。** `Adjacent` で挿した回は必ず
    /// 「`anchor` から最後に開いたタブ」を更新する——読むときだけ連鎖を見て更新しない経路が
    /// あると、その次に同じ `anchor` から開いたタブが**先に開いたタブより左**へ入り、
    /// #1994 が消したはずの逆順がそのまま戻る（セルフレビュー high）。前面で開く経路は開いた
    /// タブへ移るので、次回の `anchor` が連鎖の基準と一致せず自然にやり直しになる。
    pub fn add_tab_positioned(
        &mut self,
        path: VirtualPath,
        position: NewTabPosition,
        anchor: usize,
    ) -> usize {
        let anchor = anchor.min(self.tabs.len() - 1);
        let index = match position {
            NewTabPosition::End => self.tabs.len(),
            NewTabPosition::Adjacent => {
                let view_ids: Vec<ViewId> = self.tabs.iter().map(|tab| tab.view_id).collect();
                adjacent_insert_index(
                    &view_ids,
                    anchor,
                    self.adjacent_anchor.as_ref().map(|a| (a.anchor, a.last)),
                )
            }
        };
        let anchor_view = self.tabs[anchor].view_id;
        let inserted = self.add_tab_at(path, index);
        if position == NewTabPosition::Adjacent {
            self.adjacent_anchor = Some(AdjacentAnchor {
                anchor: anchor_view,
                last: self.tabs[inserted].view_id,
            });
        }
        inserted
    }

    /// `index` のタブを消す。最後の 1 枚は消さない（`false` を返す）。
    ///
    /// # アクティブタブの扱い（#1992）
    ///
    /// ここが行うのは**範囲の丸め込みだけ**で、活性化履歴には何も書かない。落とし先を選ぶのは
    /// 呼び出し側（`tab_ops::close_tabs` と `PaneLifecycleController::close_tab`）の責務で、
    /// どちらも**削除の前に**落とし先を view_id で確定し、削除後に
    /// [`set_active_tab_index`](Self::set_active_tab_index) で据える。
    ///
    /// 丸め込みで履歴を書かないのは、一括クローズが降順で 1 枚ずつ消すため——途中の丸め込みを
    /// 履歴に載せると、**一度も表示していないタブ**が「直前にアクティブだったタブ」の先頭へ
    /// 割り込む。
    ///
    /// **本番の呼び出しは
    /// [`PaneManager::remove_tab`](crate::presentation::windows::window_state::pane_manager::PaneManager::remove_tab)
    /// を通す**（閉じたタブ履歴 #1343 がそこで記録される）。ここを直接呼ぶ経路は記録されない。
    pub fn remove_tab(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }

        let removed = self.tabs.remove(index);
        // 消えたタブは履歴からも落とす（#1992）。残しておくと、同じ view_id が二度と
        // 現れないぶん無害には見えるが、履歴がタブ数を超えて伸び続ける。
        self.activation_history.retain(|&id| id != removed.view_id);
        if let Some(tc) = self.tab_control.as_mut() {
            tc.delete_tab(index);
        }

        if self.active_tab_index >= self.tabs.len() {
            self.active_tab_index = self.tabs.len() - 1;
        }

        if let Some(tc) = self.tab_control.as_mut() {
            tc.set_current_sel(self.active_tab_index);
        }
        true
    }

    /// タブを `from` から `to` へ移す（ドラッグ並べ替え, #901）。実際に動いたら `true`。
    ///
    /// `to` は **`from` を取り除いたあとの列**に対する挿入位置（`Vec::remove` → `Vec::insert`
    /// と同じ規約）。タブバーが落とし先として渡してくる値がこれ。
    ///
    /// アクティブタブは index ではなく**同一性で追随**する。並べ替えで
    /// [`active_tab_index`](Self::active_tab_index) を据え置くと、表示中の一覧はそのままなのに
    /// 別のタブが選択中として描かれ、以後の操作が食い違う。
    pub fn move_tab(&mut self, from: usize, to: usize) -> bool {
        let len = self.tabs.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        // 表示中のタブは変わらない（番号だけが動く）ので、活性化履歴は触らない——履歴は
        // view_id で持っており、並べ替えで同一性は動かないため（#1992）。
        self.active_tab_index = follow_index(self.active_tab_index, from, to);

        if let Some(tc) = self.tab_control.as_mut() {
            tc.move_tab(from, to);
            tc.set_current_sel(self.active_tab_index);
        }
        true
    }

    pub fn switch_tab(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.set_active_tab_index(index);
            if let Some(tc) = self.tab_control.as_mut() {
                tc.set_current_sel(self.active_tab_index);
            }
        }
    }

    pub fn get_tab_paths(&self) -> Vec<String> {
        self.tabs.iter().map(Self::tab_path_string).collect()
    }

    /// [`get_tab_paths`](Self::get_tab_paths) と同じ変換に、各タブの
    /// [`TabAttributes`] を添えて返す（#1395）。保存側（`LayoutController::save_config` →
    /// `compute_pane_save_fields`）がロックを path と対で扱うための入口。
    pub fn get_tab_paths_with_attrs(&self) -> Vec<(String, TabAttributes)> {
        self.tabs
            .iter()
            .map(|t| (Self::tab_path_string(t), t.attrs))
            .collect()
    }

    fn tab_path_string(t: &Tab) -> String {
        let path = t.navigator.get_current_path();
        match path {
            VirtualPath::Archive { archive_path, .. } => archive_path
                .outermost_physical_path()
                .map(|p| {
                    p.parent()
                        .map(|pp| pp.to_string_lossy().to_string())
                        .unwrap_or_else(|| p.to_string_lossy().to_string())
                })
                .unwrap_or_default(),
            _ => path.to_string_lossy(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveProvider;

    use crate::tests::mocks::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    fn create_dummy_pane() -> Pane {
        create_dummy_pane_with_fs().0
    }

    /// [`create_dummy_pane`] と同じ Pane を、注入した FS ごと返す。`get_current_fs()` の
    /// 解決先を**参照同一性**で突き合わせるために、ローカル FS とシェル FS を呼び出し側へ
    /// 渡す（#894）。両者は別インスタンスなので、取り違えを `Arc::ptr_eq` で区別できる。
    fn create_dummy_pane_with_fs() -> (Pane, Arc<dyn FileSystem>, Arc<dyn FileSystem>) {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let shell_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let cloud_fs = Arc::new(CloudFileSystems::new());
        let auth_services = Arc::new(AuthServices::new());
        let factory = Box::new(MockFactory);
        let providers = vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>];
        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs.clone(),
            shell_fs.clone(),
            cloud_fs,
            auth_services,
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            factory,
            providers,
            Arc::new(TabDecorationManager::new()),
        );
        (pane, fs, shell_fs)
    }

    #[test]
    fn test_sync_tabs() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls: Arc<Mutex<Vec<String>>> = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.sync_tabs();

        let calls = calls.lock().unwrap();
        // Initial tab is created in Pane::new
        assert!(calls.iter().any(|c: &String| c.starts_with("insert_tab(0")));
        assert!(
            calls
                .iter()
                .any(|c: &String| c.contains("set_current_sel(0)"))
        );
    }

    /// カスタム名（#1437）が付いているタブは、帯へフォルダー名ではなくその名前を書く。
    #[test]
    fn caption_prefers_decoration_label() {
        let pane = create_dummy_pane();
        let key = pane.get_current_path().to_canonical_url();
        pane.tab_decorations
            .set_label(&key, Some("お気に入り".to_string()));

        let caption = pane.tab_caption(pane.active_tab());
        assert_eq!(caption, "お気に入り");
    }

    /// `sync_tabs` は色付きのタブへ `set_tab_color` を色つきで押し込む（#1437）。
    /// 起動時は帯が後付けなので、ここでしか色が届かない（#1395 と同じ型）。
    #[test]
    fn sync_tabs_pushes_decoration_color() {
        let mut pane = create_dummy_pane();
        let key = pane.get_current_path().to_canonical_url();
        pane.tab_decorations.set_color(&key, Some(TagColor::Red));

        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.sync_tabs();

        let calls = calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c: &String| c == &format!("set_tab_color(0, {:?})", Some(TagColor::Red))),
            "色付きタブの set_tab_color が呼ばれていない: {calls:?}"
        );
    }

    /// `apply_decoration` は正規 URL が一致するタブだけへ触る。無関係なタブへ
    /// `set_item_text` / `set_tab_color` が呼ばれれば落ちる。
    #[test]
    fn apply_decoration_touches_only_matching_tabs() {
        let mut pane = create_dummy_pane();
        let target_key = pane.get_current_path().to_canonical_url();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        calls.lock().unwrap().clear();

        pane.tab_decorations
            .set_label(&target_key, Some("Custom".to_string()));
        pane.tab_decorations
            .set_color(&target_key, Some(TagColor::Blue));
        pane.apply_decoration(&target_key, true);

        let calls = calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c: &String| c.starts_with("set_item_text(0")),
            "一致したタブ(0)へ set_item_text が呼ばれていない: {calls:?}"
        );
        assert!(
            !calls.iter().any(|c: &String| c.contains("(1,")),
            "無関係なタブ(1)へ呼ばれてはならない: {calls:?}"
        );
    }

    /// `apply_decoration` はキーが大小違いの綴りでも同じ場所として一致させる（#2302）。
    #[test]
    fn apply_decoration_matches_other_case() {
        let mut pane = create_dummy_pane();
        let other_case_key = VirtualPath::from_physical(PathBuf::from("c:\\")).to_canonical_url();

        pane.tab_decorations
            .set_color(&other_case_key, Some(TagColor::Red));
        pane.apply_decoration(&other_case_key, false);

        assert_eq!(pane.tab_color(&pane.tabs[0]), Some(TagColor::Red));
    }

    /// `text_changed = false` なら `apply_decoration` はキャプションを書き直さない
    /// （色だけの変更で毎回 `set_item_text` を呼ぶと安くならない）。
    #[test]
    fn apply_decoration_color_only_does_not_rewrite_text() {
        let mut pane = create_dummy_pane();
        let key = pane.get_current_path().to_canonical_url();

        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        calls.lock().unwrap().clear();

        pane.tab_decorations.set_color(&key, Some(TagColor::Green));
        pane.apply_decoration(&key, false);

        let calls = calls.lock().unwrap();
        assert!(
            !calls
                .iter()
                .any(|c: &String| c.starts_with("set_item_text")),
            "text_changed=false では set_item_text を呼んではならない: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c: &String| c == &format!("set_tab_color(0, {:?})", Some(TagColor::Green))),
            "set_tab_color は呼ばれる必要がある: {calls:?}"
        );
    }

    /// カスタム名（#1437）が付いたセクションタブは、ロケール切替の載せ直しで書き換わらない。
    #[test]
    fn locale_relabel_keeps_custom_label() {
        let mut pane = create_dummy_pane();
        let home = VirtualPath::from_string("home://");
        let index = pane.add_tab(home.clone());
        let key = home.to_canonical_url();
        pane.tab_decorations
            .set_label(&key, Some("My Home".to_string()));

        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        calls.lock().unwrap().clear();

        pane.relabel_tab_for_locale(index);

        let calls = calls.lock().unwrap();
        assert!(
            !calls
                .iter()
                .any(|c: &String| c.starts_with(&format!("set_item_text({index}"))),
            "カスタム名のあるタブはロケール載せ直しで書き換わってはならない: {calls:?}"
        );
    }

    /// 列挙中のタブだけがスピナー（#679）を立て、完了で落ちる。
    #[test]
    fn sync_tab_loading_mirrors_in_flight_listing() {
        use crate::application::job_manager::JobId;

        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let loading = mock_tc.loading.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        // 2 枚目だけ列挙中。
        pane.tabs[1].in_flight_listing = Some(JobId::from_raw(1));
        pane.sync_tab_loading();
        assert_eq!(*loading.lock().unwrap(), vec![false, true]);

        // 完了して in-flight が落ちればスピナーも消える。
        pane.tabs[1].in_flight_listing = None;
        pane.sync_tab_loading();
        assert_eq!(*loading.lock().unwrap(), vec![false, false]);
    }

    /// 読み込み中の印は index ではなく**タブ**に付く（#679）。並べ替え（#901）で
    /// 追随しないと、止まっているタブが回り続ける。
    #[test]
    fn the_loading_mark_follows_the_tab_through_a_reorder() {
        use crate::application::job_manager::JobId;

        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let loading = mock_tc.loading.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("E:\\")));

        pane.tabs[2].in_flight_listing = Some(JobId::from_raw(1));
        pane.sync_tab_loading();
        assert_eq!(*loading.lock().unwrap(), vec![false, false, true]);

        // 末尾を先頭へ。バー側の印も一緒に動く。
        pane.move_tab(2, 0);
        assert_eq!(*loading.lock().unwrap(), vec![true, false, false]);
    }

    #[test]
    fn test_add_tab_updates_control() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls: Arc<Mutex<Vec<String>>> = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        calls.lock().unwrap().clear();

        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        let calls = calls.lock().unwrap();
        // Index 1 (second tab)
        assert!(calls.iter().any(|c: &String| c.starts_with("insert_tab(1")));
    }

    #[test]
    fn test_remove_tab_updates_control() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls: Arc<Mutex<Vec<String>>> = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();

        // Add a second tab so we can remove one
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        // Clear history to focus on remove_tab
        calls.lock().unwrap().clear();

        // Remove the first tab (index 0)
        let removed = pane.remove_tab(0);
        assert!(removed);

        let calls = calls.lock().unwrap();
        assert!(calls.iter().any(|c: &String| c.contains("delete_tab(0)")));
        // Should update selection
        assert!(calls.iter().any(|c: &String| c.contains("set_current_sel")));
    }

    #[test]
    fn test_update_active_tab_text() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls: Arc<Mutex<Vec<String>>> = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.update_active_tab_text();

        let calls = calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c: &String| c.starts_with("set_item_text(0"))
        );
        assert!(
            calls
                .iter()
                .any(|c: &String| c.contains("set_current_sel(0)"))
        );
    }

    #[test]
    fn test_get_selected_paths() {
        let mut pane = create_dummy_pane();
        let mock_lv = Box::new(MockListView::new());

        // 単一ソース化 (#625): items はモデル経由で供給する。
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use crate::presentation::components::specs::ListViewOperation;
        let items = vec![
            FileItem::new(
                "item1".to_string(),
                PathBuf::from("C:\\item1"),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "item2".to_string(),
                PathBuf::from("C:\\item2"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];
        // set_model は選択状態をリセットするため、チェック設定より先に呼ぶ。
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        mock_lv.checked_indices.lock().unwrap().push(1); // Select item at index 1

        pane.active_tab_mut().list_view = Some(mock_lv);

        let paths = pane.get_selected_paths();

        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], PathBuf::from("C:\\item2"));
    }

    /// `..` を先頭に、通常ファイルを 1 件持つ一覧を据える（フォルダーを開いた直後の形）。
    /// `..` の `FileItem` は実装（`local_filesystem/query.rs`）と同じく **path が親フォルダー
    /// 自身**にする——ここを `..` という相対パスにすると、落とし損ねても無害に見えてしまう。
    #[allow(clippy::type_complexity)]
    fn attach_parent_dir_listing(
        pane: &mut Pane,
    ) -> (
        Arc<std::sync::Mutex<Option<i32>>>,
        Arc<std::sync::Mutex<Vec<i32>>>,
    ) {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use crate::presentation::components::specs::ListViewOperation;

        let mock_lv = Box::new(MockListView::new());
        let focused = mock_lv.selected_index.clone();
        let checked = mock_lv.checked_indices.clone();
        let items = vec![
            FileItem::new(
                "..".to_string(),
                PathBuf::from("C:\\parent"),
                FileType::ParentDir,
                0,
                None,
                0,
            ),
            FileItem::new(
                "item1".to_string(),
                PathBuf::from("C:\\parent\\current\\item1"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];
        // set_model は選択状態をリセットするため、チェック設定より先に呼ぶ。
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        pane.active_tab_mut().list_view = Some(mock_lv);
        (focused, checked)
    }

    /// `..` にフォーカスがあるだけ（チェック 0 件）のとき、操作対象は空になる（#1274）。
    ///
    /// チェックが空のときのフォーカス行へのフォールバックがそのまま `..` を拾うと、その path は
    /// **親フォルダー自身**なので、圧縮は親配下をまるごと書庫にし、改名ダイアログは親フォルダー
    /// の名前を変えてしまう。3 アクセサすべてを見るのは、入口によってどれを使うかが違うため。
    #[test]
    fn selection_excludes_the_parent_dir_entry_on_focus_fallback() {
        let mut pane = create_dummy_pane();
        let (focused, _checked) = attach_parent_dir_listing(&mut pane);
        *focused.lock().unwrap() = Some(0);

        assert!(
            pane.get_selected_file_items().is_empty(),
            "`..` を操作対象にしてはならない"
        );
        assert!(pane.get_selected_items().is_empty());
        assert!(pane.get_selected_paths().is_empty());

        // 対照: 通常行にフォーカスがあればフォールバックはこれまでどおり効く。
        *focused.lock().unwrap() = Some(1);
        assert_eq!(
            pane.get_selected_paths(),
            vec![PathBuf::from("C:\\parent\\current\\item1")]
        );
    }

    /// ステータスバーの「N 個選択」（`selection_summary`）は操作の対象と同じ件数を数える（#2424）。
    /// モックの要約がチェック集合の分岐を持たない（常にフォーカス行を数える）と、「マーク 1 件・
    /// フォーカスは `..`」で 0 件になって落ちる。実ビュー側の規則は
    /// `item_list_view::selection_ops::tests` が守る。
    #[test]
    fn selection_summary_counts_the_same_items_as_the_operation_targets() {
        let mut pane = create_dummy_pane();
        let (focused, checked) = attach_parent_dir_listing(&mut pane);
        let summary_count = |pane: &Pane| {
            pane.active_tab()
                .list_view
                .as_ref()
                .expect("一覧が無い")
                .selection_summary()
                .count
        };

        for (focus, marks, expected) in [
            (Some(1), vec![], 1),  // マーク無し → カーソル行
            (Some(0), vec![], 0),  // マーク無し・カーソルが `..` → 数えない
            (Some(0), vec![1], 1), // マーク 1 件 → カーソル（`..`）ではなくマーク
            (Some(1), vec![0], 0), // `..` だけがマーク → フォールバックせず 0
        ] {
            *focused.lock().unwrap() = focus;
            *checked.lock().unwrap() = marks.clone();
            assert_eq!(
                pane.get_selected_file_items().len(),
                expected,
                "操作対象 focus={focus:?} marks={marks:?}"
            );
            assert_eq!(
                summary_count(&pane),
                expected,
                "要約 focus={focus:?} marks={marks:?}"
            );
        }
    }

    /// チェック集合に `..` が混ざっても落とす（#1274）。
    ///
    /// 実ビューの `select_all` / `toggle_selection` は `..` を除外するが、除外の根拠を
    /// 「チェックできないこと」に置くと、選択経路が増えたときに黙って通る。
    #[test]
    fn selection_excludes_the_parent_dir_entry_even_when_checked() {
        let mut pane = create_dummy_pane();
        let (_focused, checked) = attach_parent_dir_listing(&mut pane);
        // `MockListView` のチェック集合は表示 index の生の列。ここへ `..` を混ぜる。
        *checked.lock().unwrap() = vec![0, 1];

        assert_eq!(
            pane.get_selected_paths(),
            vec![PathBuf::from("C:\\parent\\current\\item1")],
            "`..` だけが落ち、通常の選択は残るべき"
        );
    }

    /// `..` を先頭に、フォルダー 2 件とファイル 1 件を持つ一覧を据える（#1501）。
    /// index は `0=..` / `1=dirA` / `2=dirB` / `3=file.txt`。
    #[allow(clippy::type_complexity)]
    fn attach_folders_and_file_listing(
        pane: &mut Pane,
    ) -> (
        Arc<std::sync::Mutex<Option<i32>>>,
        Arc<std::sync::Mutex<Vec<i32>>>,
    ) {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use crate::presentation::components::specs::ListViewOperation;

        let mock_lv = Box::new(MockListView::new());
        let focused = mock_lv.selected_index.clone();
        let checked = mock_lv.checked_indices.clone();
        let items = vec![
            FileItem::new(
                "..".to_string(),
                PathBuf::from("C:\\parent"),
                FileType::ParentDir,
                0,
                None,
                0,
            ),
            FileItem::new(
                "dirA".to_string(),
                PathBuf::from("C:\\parent\\current\\dirA"),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "dirB".to_string(),
                PathBuf::from("C:\\parent\\current\\dirB"),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "file.txt".to_string(),
                PathBuf::from("C:\\parent\\current\\file.txt"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];
        // set_model は選択状態をリセットするため、チェック設定より先に呼ぶ。
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        pane.active_tab_mut().list_view = Some(mock_lv);
        (focused, checked)
    }

    /// 「対象がちょうど 1 件のフォルダーか」は `get_selected_file_items` と**同じ規則**で答える
    /// （#1501）。
    ///
    /// 走査を避けた別実装なので、規則がずれると淡色表示と実行で対象が食い違う。ここでは
    /// 両者を同じ入力で突き合わせ、ずれたら落ちるようにしてある。
    #[test]
    fn a_single_selected_folder_follows_the_same_rule_as_the_selection() {
        let mut pane = create_dummy_pane();
        let (focused, checked) = attach_folders_and_file_listing(&mut pane);

        for (why, focus, checks, expected) in [
            ("チェック 1 件がフォルダー", None, vec![1], Some("dirA")),
            ("チェック 1 件がファイル", None, vec![3], None),
            ("チェック 2 件", None, vec![1, 2], None),
            (
                "チェック 0 件・カーソルがフォルダー",
                Some(2),
                vec![],
                Some("dirB"),
            ),
            ("チェック 0 件・カーソルがファイル", Some(3), vec![], None),
            ("チェック 0 件・カーソルが `..`", Some(0), vec![], None),
            ("チェック 0 件・カーソルも無い", None, vec![], None),
            // チェックがあればカーソルは見ない（`get_selected_file_items` と同じ優先順）。
            (
                "チェック 1 件・カーソルは別行",
                Some(3),
                vec![2],
                Some("dirB"),
            ),
        ] {
            *focused.lock().unwrap() = focus;
            *checked.lock().unwrap() = checks;

            let got = pane.single_selected_folder();
            assert_eq!(
                got.as_ref().map(|i| i.name.as_str()),
                expected,
                "{why}: 想定と違うフォルダーを返している"
            );

            // 対象の集め方そのものは中央の 1 か所（`get_selected_file_items`）が正典。
            // こちらが「1 件のフォルダー」と答えるなら、あちらも同じ 1 件を返すはず。
            let items = pane.get_selected_file_items();
            match got {
                Some(folder) => {
                    assert_eq!(items.len(), 1, "{why}: 中央の対象収集と件数が食い違う");
                    assert_eq!(items[0].path, folder.path, "{why}: 対象そのものが食い違う");
                }
                None => assert!(
                    items.len() != 1 || items[0].file_type != crate::domain::FileType::Directory,
                    "{why}: 中央の対象収集は 1 件のフォルダーを返しているのに `None` にしている"
                ),
            }
        }
    }

    #[test]
    fn test_get_tab_paths() {
        let mut pane = create_dummy_pane();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        let paths = pane.get_tab_paths();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], "file:///C:/");
        assert_eq!(paths[1], "file:///D:/");
    }

    #[test]
    fn test_get_tab_paths_archive_returns_parent_dir() {
        let mut pane = create_dummy_pane();
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(
                    "C:\\docs\\archive.zip",
                ))),
                internal_path: PathBuf::from("folder\\sub"),
            });

        let paths = pane.get_tab_paths();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], "C:\\docs");
    }

    #[test]
    fn test_get_tab_paths_archive_root_returns_parent_dir() {
        let mut pane = create_dummy_pane();
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\archive.zip"))),
                internal_path: PathBuf::new(),
            });

        let paths = pane.get_tab_paths();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], "C:\\");
    }
    #[test]
    fn test_switch_tab_updates_active_path() {
        let mut pane = create_dummy_pane(); // Initial tab is C:\
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        // Initial active tab is 0 (C:\)
        assert_eq!(pane.active_tab_index, 0);
        assert_eq!(pane.get_current_path().address_bar_path(), "C:\\");

        // Switch to tab 1 (D:\)
        pane.switch_tab(1);
        assert_eq!(pane.active_tab_index, 1);
        assert_eq!(pane.get_current_path().address_bar_path(), "D:\\");
    }

    /// モックのタブバーが見せている並びと選択（[`pane_with_three_tabs`] が返す覗き窓）。
    struct BarView {
        tabs: Arc<Mutex<Vec<String>>>,
        selected: Arc<Mutex<usize>>,
        /// タブロック（#1395）の表示状態。
        locked: Arc<Mutex<Vec<bool>>>,
    }

    /// タブ 3 枚（`C:\` / `D:\` / `E:\`）にモックのタブバーを繋いだペイン。
    fn pane_with_three_tabs() -> (Pane, BarView) {
        let mut pane = create_dummy_pane(); // 初期タブは C:\
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("E:\\")));

        let mut mock_tc = Box::new(MockTabControl::new());
        let tabs = mock_tc.tabs.clone();
        let sel = mock_tc.current_sel.clone();
        let locked = mock_tc.locked.clone();
        // バーの並びはモデルと 1:1。`sync_tabs` は経由しない（シェルからアイコンと表示名を
        // 引くため、ここで見たい「並び」がドライブの表示名に左右されてしまう）。
        for (i, drive) in ["C", "D", "E"].iter().enumerate() {
            mock_tc.insert_tab(i, drive, None);
        }
        pane.tab_control = Some(mock_tc);
        (
            pane,
            BarView {
                tabs,
                selected: sel,
                locked,
            },
        )
    }

    fn tab_drives(pane: &Pane) -> Vec<String> {
        pane.tabs
            .iter()
            .map(|t| t.navigator.get_current_path().address_bar_path())
            .collect()
    }

    /// 掴んだタブ自身がアクティブなら、アクティブは移動先へ付いていく（#901）。
    ///
    /// `active_tab_index` を据え置くと、一覧の中身は動いていないのに別のタブが選択中として
    /// 描かれる。受け入れ条件「並べ替え後もアクティブタブ・表示内容が維持される」はここ。
    #[test]
    fn test_move_tab_active_follows_the_dragged_tab() {
        let (mut pane, bar) = pane_with_three_tabs();
        pane.switch_tab(0); // C:\ をアクティブに

        assert!(pane.move_tab(0, 2), "先頭タブを末尾へ");

        assert_eq!(tab_drives(&pane), vec!["D:\\", "E:\\", "C:\\"]);
        assert_eq!(pane.active_tab_index, 2);
        assert_eq!(
            pane.get_current_path().address_bar_path(),
            "C:\\",
            "アクティブタブの中身は変わらない"
        );
        // バーの並びと選択もモデルと一致する。
        assert_eq!(*bar.tabs.lock().unwrap(), vec!["D", "E", "C"]);
        assert_eq!(*bar.selected.lock().unwrap(), 2);
    }

    /// 掴んだタブに追い越された側がアクティブなら、アクティブ index はずれて追随する（#901）。
    #[test]
    fn test_move_tab_active_bystander_shifts() {
        let (mut pane, bar) = pane_with_three_tabs();
        pane.switch_tab(1); // D:\ をアクティブに

        // 末尾 E:\ を先頭へ → [E, C, D]。D は 1 → 2 へずれる。
        assert!(pane.move_tab(2, 0));

        assert_eq!(tab_drives(&pane), vec!["E:\\", "C:\\", "D:\\"]);
        assert_eq!(pane.active_tab_index, 2);
        assert_eq!(pane.get_current_path().address_bar_path(), "D:\\");
        assert_eq!(*bar.tabs.lock().unwrap(), vec!["E", "C", "D"]);
        assert_eq!(*bar.selected.lock().unwrap(), 2);
    }

    /// 起動時の復元（#1395）は帯を付ける前にタブへロックを載せる。帯を後から付けたときの
    /// `sync_tabs` がそのロックを帯へ届けないと、錠が出ず × が押せそうに見えたまま、押すと
    /// 「ロック中」で拒否される（`insert_tab` は常に未ロックで挿すため）。
    #[test]
    fn sync_tabs_pushes_restored_locks_to_the_bar() {
        let mut pane = create_dummy_pane(); // 初期タブは C:\
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));
        pane.tabs[1].attrs.locked = true;

        let mock_tc = Box::new(MockTabControl::new());
        let locked = mock_tc.locked.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();

        assert_eq!(*locked.lock().unwrap(), vec![false, true]);
    }

    /// 並べ替えでロック印（#1395）が別のタブへ移らない。`Tab::attrs`（モデル側）と
    /// `TabItem.locked`（帯側、モックで観測）の両方が、移動後も同じタブへ付いていることを見る。
    #[test]
    fn move_tab_carries_locked_flag() {
        let (mut pane, bar) = pane_with_three_tabs();
        // D:\（index 1）をロックする。
        pane.tabs[1].attrs.locked = true;
        if let Some(tc) = pane.tab_control.as_mut() {
            tc.set_tab_locked(1, true);
        }

        // 先頭 C:\ を末尾へ → [D, E, C]。ロックは D に付いたまま先頭(index 0)へ移る。
        assert!(pane.move_tab(0, 2));

        assert_eq!(tab_drives(&pane), vec!["D:\\", "E:\\", "C:\\"]);
        assert!(pane.tabs[0].attrs.locked, "D:\\ のロックが残っていない");
        assert!(!pane.tabs[1].attrs.locked, "E:\\ がロックされてしまった");
        assert!(!pane.tabs[2].attrs.locked, "C:\\ がロックされてしまった");
        assert_eq!(*bar.locked.lock().unwrap(), vec![true, false, false]);
    }

    /// 動かない指定は何もせず `false`（バーへも伝えない）。
    #[test]
    fn test_move_tab_rejects_no_op_and_out_of_range() {
        let (mut pane, bar) = pane_with_three_tabs();
        let before = tab_drives(&pane);

        assert!(!pane.move_tab(1, 1), "同じ位置");
        assert!(!pane.move_tab(3, 0), "存在しない移動元");
        assert!(!pane.move_tab(0, 3), "存在しない移動先");

        assert_eq!(tab_drives(&pane), before);
        assert_eq!(*bar.tabs.lock().unwrap(), vec!["C", "D", "E"]);
        assert_eq!(pane.active_tab_index, 0);
    }

    /// `get_current_fs()` は **アクティブタブの現在地に対応する FS** を返す。
    ///
    /// 呼ぶだけの旧テスト（#894）では、常にローカル FS を返す退行も、非アクティブタブの
    /// FS を返す退行も緑のままだった。参照同一性で「どの FS か」まで押さえる。
    #[test]
    fn test_get_current_fs_follows_active_tab() {
        let (mut pane, local_fs, shell_fs) = create_dummy_pane_with_fs();

        // 初期タブは Physical `C:\` ＝ 注入したローカル FS そのもの（シェル FS ではない）。
        assert!(
            Arc::ptr_eq(&pane.get_current_fs(), &local_fs),
            "物理パスのタブではローカル FS が返る"
        );
        assert!(!Arc::ptr_eq(&pane.get_current_fs(), &shell_fs));

        // アーカイブ内を開くタブでは、ファクトリが作った別の FS になる（#1199）。
        pane.add_tab(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\archive.zip"))),
            internal_path: PathBuf::new(),
        });
        pane.switch_tab(1);
        let archive_fs = pane.get_current_fs();
        assert!(
            !Arc::ptr_eq(&archive_fs, &local_fs),
            "アーカイブのタブでローカル FS が返ってはいけない"
        );

        // タブを戻せばローカル FS へ戻る ＝ アクティブタブに追従している。
        pane.switch_tab(0);
        assert!(Arc::ptr_eq(&pane.get_current_fs(), &local_fs));
        // 非アクティブになったタブの FS は保持されたまま（作り直されない）。
        pane.switch_tab(1);
        assert!(Arc::ptr_eq(&pane.get_current_fs(), &archive_fs));
    }

    /// 活性化履歴は**切り替えたときだけ**伸び、同じタブを何度選んでも重複しない（#1992）。
    ///
    /// 「直前にアクティブだったタブ」はこの順だけで決まるので、順そのものを見る。
    /// 期待は**新しい順**（`activation_history_recent_first`）で、先頭が現在のアクティブ。
    #[test]
    fn the_activation_history_orders_tabs_by_when_they_were_last_shown() {
        let mut pane = create_dummy_pane();
        for name in [r"D:\one", r"D:\two", r"D:\three"] {
            pane.add_tab(VirtualPath::from_physical(PathBuf::from(name)));
        }
        let ids: Vec<_> = pane.tabs.iter().map(|tab| tab.view_id).collect();

        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            vec![ids[0]],
            "生まれただけのタブは履歴に載らない（#1418 の背景タブ）"
        );

        pane.switch_tab(2);
        pane.switch_tab(1);
        pane.switch_tab(1); // 同じタブをもう一度: 重複させない
        pane.switch_tab(3);

        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            vec![ids[3], ids[1], ids[2], ids[0]],
            "新しい順に並ばない"
        );
    }

    /// 起動時の復元は履歴を**アクティブタブ 1 件へ畳む**（#1992）。
    ///
    /// `Pane::new` は先頭タブを履歴に積むので、素の `set_active_tab_index` で据えると
    /// 履歴が 2 件（`[先頭, 復元したアクティブ]`）になり、起動直後に閉じた 1 回目で
    /// **一度も表示していない先頭タブ**へ落ちる。畳んだあとは `Recent` が既定の規則へ倒れる。
    #[test]
    fn restoring_the_active_tab_collapses_the_history_to_that_tab() {
        let mut pane = create_dummy_pane();
        for name in [r"D:\one", r"D:\two"] {
            pane.add_tab(VirtualPath::from_physical(PathBuf::from(name)));
        }
        let ids: Vec<_> = pane.tabs.iter().map(|tab| tab.view_id).collect();

        pane.restore_active_tab_index(2);

        assert_eq!(pane.active_tab_index(), 2);
        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            vec![ids[2]],
            "先頭タブ（画面に出ていない）が履歴に残っている"
        );
    }

    /// 範囲外の index では履歴が動かない（#1992）。`set_active_tab_index` は
    /// 「あるタブをアクティブにする」以外の副作用を持たない。
    #[test]
    fn setting_an_out_of_range_active_index_changes_nothing() {
        let mut pane = create_dummy_pane();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"D:\one")));
        pane.switch_tab(1);
        let before: Vec<_> = pane.activation_history_recent_first().collect();

        pane.set_active_tab_index(99);

        assert_eq!(pane.active_tab_index(), 1, "アクティブが動いてはいけない");
        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            before,
            "履歴も動いてはいけない"
        );
    }

    /// 閉じたタブは履歴から落ちる（#1992）。残すと履歴がタブ数を超えて伸び続ける。
    #[test]
    fn removing_a_tab_drops_it_from_the_activation_history() {
        let mut pane = create_dummy_pane();
        for name in [r"D:\one", r"D:\two"] {
            pane.add_tab(VirtualPath::from_physical(PathBuf::from(name)));
        }
        pane.switch_tab(1);
        pane.switch_tab(2);
        let ids: Vec<_> = pane.tabs.iter().map(|tab| tab.view_id).collect();

        pane.remove_tab(1);

        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            vec![ids[2], ids[0]],
            "閉じたタブが履歴に残っている"
        );
    }

    /// 並べ替えでは履歴が動かない（#1992）。履歴は view_id で持っているので、番号が動いても
    /// 「いつ表示したか」の順は変わらない。
    #[test]
    fn reordering_tabs_leaves_the_activation_history_alone() {
        let mut pane = create_dummy_pane();
        for name in [r"D:\one", r"D:\two"] {
            pane.add_tab(VirtualPath::from_physical(PathBuf::from(name)));
        }
        pane.switch_tab(1);
        pane.switch_tab(2);
        let before: Vec<_> = pane.activation_history_recent_first().collect();

        pane.move_tab(0, 2);

        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            before
        );
    }

    // -----------------------------------------------------------------------
    // 新規タブの挿入位置（#1994）
    // -----------------------------------------------------------------------

    /// `D:\one` のような綴りから 1 枚ぶんのパスを作る。
    fn vpath(name: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(name))
    }

    /// タブの並びを場所で読む（`get_tab_paths` は書庫の畳み込みが入るので素で見る）。
    fn tab_paths(pane: &Pane) -> Vec<VirtualPath> {
        pane.tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect()
    }

    /// 期待する並びを綴りから組む。
    fn paths(names: &[&str]) -> Vec<VirtualPath> {
        names.iter().map(|n| vpath(n)).collect()
    }

    /// `n` 枚のタブ（`C:\` ＋ `D:\1`..）を持ち、`active` を表示中にしたペイン。
    /// 帯（モック）も繋いで、モデルと帯がずれたら分かるようにする。
    fn pane_with_tabs(extra: usize, active: usize) -> (Pane, Arc<Mutex<usize>>) {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let current_sel = mock_tc.current_sel.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        for i in 1..=extra {
            pane.add_tab(vpath(&format!("D:\\{i}")));
        }
        pane.switch_tab(active);
        (pane, current_sel)
    }

    /// **`add_tab` は末尾へ足したまま。** 起動時のタブ復元がこれを使うので、挿入位置の設定
    /// （#1994）が入っても意味が変わってはいけない。表示中のタブの番号も動かない。
    #[test]
    fn add_tab_still_appends_at_the_end() {
        let (mut pane, current_sel) = pane_with_tabs(2, 1);

        let index = pane.add_tab(vpath(r"E:\new"));

        assert_eq!(index, 3, "末尾へ入る");
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\1", r"D:\2", r"E:\new"]),
            "並びは保存順のまま"
        );
        assert_eq!(pane.active_tab_index(), 1, "表示中のタブは動かない");
        assert_eq!(*current_sel.lock().unwrap(), 1, "帯の選択も動かない");
    }

    /// 表示中のタブより**手前**へ挿すと、表示中のタブの番号が 1 つ後ろへずれる。
    ///
    /// 本番の 2 経路はどちらも `active + 1` 以降にしか挿さないので、この枝は
    /// [`Pane::add_tab_at`] を直接呼ばないと通らない。追随を落とすと、見えている一覧は
    /// そのままなのに別のタブが選択中として描かれる（`move_tab` と同じ形）。
    #[test]
    fn add_tab_at_shifts_the_active_index_when_inserted_before_it() {
        let (mut pane, current_sel) = pane_with_tabs(3, 2);
        let active_before = pane.active_tab().view_id;

        let index = pane.add_tab_at(vpath(r"E:\new"), 0);

        assert_eq!(index, 0);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"E:\new", r"C:\", r"D:\1", r"D:\2", r"D:\3"])
        );
        assert_eq!(
            pane.active_tab_index(),
            3,
            "表示中のタブが 1 つ後ろへずれる"
        );
        assert_eq!(
            pane.active_tab().view_id,
            active_before,
            "指しているタブ自体は変わらない"
        );
        assert_eq!(
            *current_sel.lock().unwrap(),
            3,
            "帯の選択も同じタブを指したまま（`insert_tab` が同じ規則でずらす）"
        );
    }

    /// 範囲外の index は末尾へ丸める。
    #[test]
    fn add_tab_at_clamps_an_out_of_range_index_to_the_end() {
        let (mut pane, _) = pane_with_tabs(1, 0);

        assert_eq!(pane.add_tab_at(vpath(r"E:\new"), 99), 2);
        assert_eq!(tab_paths(&pane), paths(&[r"C:\", r"D:\1", r"E:\new"]));
    }

    /// 連鎖が無ければ「アクティブタブの隣」＝ `active + 1`。
    #[test]
    fn adjacent_insert_index_lands_next_to_the_active_tab_without_a_chain() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();
        assert_eq!(adjacent_insert_index(&ids, 1, None), 2);
        assert_eq!(adjacent_insert_index(&ids, 3, None), 4, "末尾でも溢れない");
    }

    /// 連鎖の足場が生きているあいだは**直前に挿したタブの右**へ続ける（開いた順を保つ）。
    #[test]
    fn adjacent_insert_index_continues_the_chain_while_the_anchor_is_active() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();

        // アクティブ = ids[0] から連鎖を始め、直前に挿したのが ids[2]。
        assert_eq!(adjacent_insert_index(&ids, 0, Some((ids[0], ids[2]))), 3);
    }

    /// 別のタブへ移ってから開いたら連鎖をやり直す。続けると手元と無関係な場所にタブが生える。
    #[test]
    fn adjacent_insert_index_restarts_when_the_active_tab_changed() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();

        assert_eq!(adjacent_insert_index(&ids, 1, Some((ids[0], ids[2]))), 2);
    }

    /// 直前に挿したタブが閉じられていたら連鎖をやり直す。
    #[test]
    fn adjacent_insert_index_restarts_when_the_last_tab_is_gone() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();
        let gone = ViewId(99);

        assert_eq!(adjacent_insert_index(&ids, 0, Some((ids[0], gone))), 1);
    }

    /// 直前に挿したタブがアクティブタブより手前へ動かされていたら連鎖をやり直す（#901）。
    /// そのまま続けると、新しいタブがアクティブタブより左に生える。
    #[test]
    fn adjacent_insert_index_restarts_when_the_last_tab_moved_before_the_active_tab() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();

        assert_eq!(adjacent_insert_index(&ids, 2, Some((ids[2], ids[0]))), 3);
    }

    /// **連続して開いても開いた順に右へ並ぶ**（#1994 の本命）。毎回「アクティブの隣」へ挿す
    /// 実装だと `[C:\, C, B, A]` と逆順になる。
    #[test]
    fn consecutive_adjacent_inserts_keep_the_opening_order() {
        let (mut pane, current_sel) = pane_with_tabs(0, 0);

        for name in ["A", "B", "C"] {
            pane.add_tab_positioned(vpath(&format!("D:\\{name}")), NewTabPosition::Adjacent, 0);
        }

        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\B", r"D:\C"]),
            "開いた順に右へ並ぶ"
        );
        assert_eq!(pane.active_tab_index(), 0, "背景タブは手元を動かさない");
        assert_eq!(*current_sel.lock().unwrap(), 0);
    }

    /// 連鎖の途中で別のタブへ移ったら、そこから新しい連鎖が始まる。
    #[test]
    fn switching_tabs_starts_a_new_adjacent_chain() {
        let (mut pane, _) = pane_with_tabs(1, 0);

        pane.add_tab_positioned(vpath(r"D:\A"), NewTabPosition::Adjacent, 0);
        pane.add_tab_positioned(vpath(r"D:\B"), NewTabPosition::Adjacent, 0);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\B", r"D:\1"])
        );

        // 末尾の `D:\1` へ移ってから開く。前の連鎖（`D:\B` の右）へは続かない。
        pane.switch_tab(3);
        pane.add_tab_positioned(vpath(r"D:\C"), NewTabPosition::Adjacent, 3);

        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\B", r"D:\1", r"D:\C"])
        );
    }

    /// **入口が混ざっても、同じタブから開いたものは開いた順に右へ並ぶ**（セルフレビュー high）。
    ///
    /// 連鎖を「読むが更新しない」経路があると、ここで後から開いた `C` が先に開いた `B` の左へ
    /// 入る——#1994 が消したはずの逆順が、背景と前面をまたいだときだけ戻ってくる。
    #[test]
    fn a_live_chain_keeps_the_opening_order_across_entry_points() {
        let (mut pane, _) = pane_with_tabs(1, 0);

        // 先頭タブから背景で 1 枚（例: 中クリック）。
        pane.add_tab_positioned(vpath(r"D:\A"), NewTabPosition::Adjacent, 0);
        // 同じ先頭タブから前面で 1 枚（例: 複製・`Ctrl+Insert`）。
        pane.add_tab_positioned(vpath(r"D:\B"), NewTabPosition::Adjacent, 0);
        // また背景で 1 枚。
        pane.add_tab_positioned(vpath(r"D:\C"), NewTabPosition::Adjacent, 0);

        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\B", r"D:\C", r"D:\1"]),
            "前面で開いた 1 枚を挟んでも開いた順のまま"
        );
    }

    /// 挿し先が**表示中のタブと同じ位置**になる回（`new_index == active_tab_index`）。
    ///
    /// 本番では設定「隣」＋「アクティブの 1 つ手前のタブを右クリック複製」で踏む。
    /// [`Pane::add_tab_at`] の追随条件が `<=` から `<` へ退化すると、`active_tab_index` が
    /// **新しいタブ自身**を指し、呼び出し側（`open_path_in_new_tab`）が隠すつもりで
    /// 掴む一覧が空の新タブになって旧一覧が可視のまま残る。帯だけは正しくずれるので、
    /// モデルと帯が食い違う（セルフレビュー medium）。
    #[test]
    fn inserting_exactly_at_the_active_index_shifts_it() {
        let (mut pane, current_sel) = pane_with_tabs(2, 2);
        let active_before = pane.active_tab().view_id;

        // 表示中は 2 番目。基準はその 1 つ手前なので挿し先は 2＝表示中と同じ位置。
        let index = pane.add_tab_positioned(vpath(r"E:\new"), NewTabPosition::Adjacent, 1);

        assert_eq!(index, 2);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\1", r"E:\new", r"D:\2"])
        );
        assert_eq!(
            pane.active_tab_index(),
            3,
            "表示中のタブが 1 つ後ろへずれる"
        );
        assert_eq!(
            pane.active_tab().view_id,
            active_before,
            "指しているタブ自体は変わらない（新しいタブを指してはいけない）"
        );
        assert_eq!(*current_sel.lock().unwrap(), 3, "帯の選択も同じタブを指す");
    }

    /// 挿し先の基準は**渡された `anchor`** であって、表示中のタブではない（#1993 の複製）。
    /// アクティブタブ基準に読み替えると、右クリックで押した非アクティブなタブの複製が
    /// 押した場所から離れて生える。
    #[test]
    fn the_anchor_decides_where_the_tab_lands_not_the_active_tab() {
        let (mut pane, _) = pane_with_tabs(3, 0);

        // 表示中は先頭（0）だが、基準は 2 番目のタブ。
        let index = pane.add_tab_positioned(vpath(r"E:\new"), NewTabPosition::Adjacent, 2);

        assert_eq!(index, 3);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\1", r"D:\2", r"E:\new", r"D:\3"])
        );
        assert_eq!(pane.active_tab_index(), 0, "表示中のタブは動かない");
    }

    /// 範囲外の `anchor` は末尾のタブへ丸める（呼び出し側が古い index を持っていても落ちない）。
    #[test]
    fn an_out_of_range_anchor_clamps_to_the_last_tab() {
        let (mut pane, _) = pane_with_tabs(1, 0);

        let index = pane.add_tab_positioned(vpath(r"E:\new"), NewTabPosition::Adjacent, 99);

        assert_eq!(index, 2);
        assert_eq!(tab_paths(&pane), paths(&[r"C:\", r"D:\1", r"E:\new"]));
    }

    /// 既定（末尾）は連鎖が立っていても末尾へ足す。**設定を読まずに常に隣へ挿す実装との差**が
    /// ここで出る。
    #[test]
    fn end_placement_appends_even_when_a_chain_exists() {
        let (mut pane, _) = pane_with_tabs(2, 0);
        pane.add_tab_positioned(vpath(r"D:\A"), NewTabPosition::Adjacent, 0);

        let index = pane.add_tab_positioned(vpath(r"D:\B"), NewTabPosition::End, 0);

        assert_eq!(index, 4);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\1", r"D:\2", r"D:\B"])
        );
    }

    /// `..` と 3 行の一覧を据え、カーソルを `cursor`、マークを `marked` にしたペインを作る。
    fn pane_with_marks(cursor: i32, marked: &[i32]) -> Pane {
        use crate::domain::{FileItem, FileType};
        let mut pane = create_dummy_pane();
        let view = MockListView::new();
        let mut items = vec![FileItem::new(
            "..".to_string(),
            PathBuf::from(r"C:\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )];
        for name in ["a.txt", "b.txt", "c.txt"] {
            items.push(FileItem::new(
                name.to_string(),
                PathBuf::from(format!(r"C:\d\{name}")),
                FileType::File,
                0,
                None,
                0,
            ));
        }
        *view.item_count.lock().unwrap() = items.len() as i32;
        *view.model_items.lock().unwrap() = items;
        *view.selected_index.lock().unwrap() = Some(cursor);
        *view.checked_indices.lock().unwrap() = marked.to_vec();
        pane.active_tab_mut().list_view = Some(Box::new(view));
        pane
    }

    /// マークが 0 件のとき `get_marked_file_items` はカーソル行へ落ちず空を返す（#1382）。
    /// 差分の対象選定は「マーク 0 件」と「カーソルだけ」を区別する必要がある。対して
    /// `get_selected_file_items` は従来どおりカーソル行へフォールバックする。
    #[test]
    fn marked_items_do_not_fall_back_to_cursor() {
        let pane = pane_with_marks(2, &[]);

        assert!(pane.get_marked_file_items().is_empty());
        let selected = pane.get_selected_file_items();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "b.txt");
    }

    /// マークがあればその行だけを一覧の順に返し、`..` は含めない。
    #[test]
    fn marked_items_are_the_marked_rows_without_parent_dir() {
        let pane = pane_with_marks(1, &[0, 3, 1]);

        let names: Vec<String> = pane
            .get_marked_file_items()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert_eq!(names, ["a.txt", "c.txt"]);
    }
}
