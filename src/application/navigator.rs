mod ancestry;
mod cloud_file_systems;
mod filesystem_router;
mod item_location;
mod navigation_history;
mod path_resolver;
mod scheme_provider;
mod scheme_registry;
mod sharing_url_resolver;

pub use ancestry::ancestor_chain;
pub use cloud_file_systems::CloudFileSystems;
pub use filesystem_router::FileSystemRouter;
pub use item_location::{
    canonical_url_of, child_location_of, identity_key_of, is_cross_fs_listing, is_key_at_or_under,
    is_synthetic_listing, item_canonical_url, item_identity_key, location_identity_key,
    names_by_identity, natively_moved_identity_key, rebase_identity_key, relanded_flat_id_key,
    relanded_handle_key, renamed_identity_key, row_location_of, scope_witness, search_hit_parent,
    transferred_identity_key,
};
pub use navigation_history::NavigationHistory;
pub use path_resolver::PathResolver;
pub use scheme_registry::{
    CloudServiceSpec, SchemeDescriptor, SchemeKind, SectionSpec, build_cloud_children,
    cloud_services, descriptor_for, descriptor_for_service, descriptor_for_vpath, is_real_location,
    is_section_root, root_vpath_for, root_vpath_for_service, scheme_descriptors, section_spec_for,
    section_specs, service_display_label, service_enabled, service_svg_id, svg_res_id_for_service,
};
pub use sharing_url_resolver::SharingUrlResolver;

use crate::application::auth_services::AuthServices;
use crate::application::visibility_filter::{VisibilityFilter, VisibilitySource};
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::domain::file_system::{ListingSink, collect_directory};
use crate::domain::fs_resolver::LocationFileSystemResolver;
use crate::domain::virtual_path::VirtualPath;
use crate::domain::{FileItem, FileSystem};
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// ナビゲーションの種別。`commit_navigation` での履歴操作を決める。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NavKind {
    /// 新しいパスへの遷移。成功時に履歴へ push する。
    Push,
    /// 履歴を一つ戻る。成功時に index を確定する。
    Back,
    /// 履歴を一つ進む。成功時に index を確定する。
    Forward,
    /// 履歴の任意位置（stack の index）へ移動する（#1389）。成功時に index をその位置へ
    /// 確定する。`Push` ではないので現在位置より先の履歴は切り捨てない。
    Jump(usize),
    /// 現在パスの再列挙（refresh）。履歴は変更しない。
    Replace,
    /// 新規タブの初回列挙（#2013）。パスの正規化は `Push` と同じで、履歴は
    /// [`Tab::new`](crate::presentation::windows::window_state::tab::Tab::new) が仮置きした
    /// 現在の 1 件を確定パスで**置き換える**（積まない）。
    ///
    /// `Push` だと仮置きの 1 件に同じ場所がもう 1 件重なって、開いた直後から「戻る」が立つ。
    /// `Replace` だと `canonicalize_path` / `resolve_virtual_path` / 共有リンク解決（#772）を
    /// 通らず、IPC（argv）から届いた綴りがそのまま現在地に残る。どちらでもないので種別を分ける。
    Settle,
}

/// 列挙の実行前に UI スレッドで軽量に組み立てる要求。
///
/// `fs` の解決まで行うが Navigator の状態は変更しない。Concurrent レーンの
/// ワーカースレッドへ move されるため全フィールドは `Send`。
pub struct NavigationRequest {
    pub path: VirtualPath,
    pub fs: Arc<dyn FileSystem>,
    pub kind: NavKind,
    /// 列挙完了後にフォーカスする項目名（`go_up` で元のフォルダー名等）。
    pub target_name: Option<String>,
    /// 隠しファイル表示（#835）と常時非表示パターン（#1457）を引く材料。UI 側
    /// （`request_navigation`）が集めてセットし、[`Navigator::list_for_request`] が**列挙する
    /// パス**（Push / Settle なら実表記へ直した後）で確定する（#2265）。
    pub visibility: VisibilitySource,
}

/// 列挙成功後に navigator 状態を確定するための情報（`PreparedListing` から items を
/// 除いたもの）。確定パス・FS・種別・フォーカス対象名を運ぶ。
///
/// 列挙完了時 (`commit_navigation`) と、ストリーミング初回バッチ到着時
/// (`begin_navigation`, #557) の両方で使う。初回バッチで navigator を確定することで、
/// 列挙完了前の数秒間に `current_path` が遷移元に取り残される split-brain を防ぐ。
#[derive(Clone)]
pub struct NavCommit {
    pub path: VirtualPath,
    pub fs: Arc<dyn FileSystem>,
    pub kind: NavKind,
    /// 列挙完了後にフォーカスする項目名（`go_up` で元のフォルダー名等）。
    pub target_name: Option<String>,
}

/// 列挙と後処理が完了した結果。UI スレッドで `commit_navigation` に渡す。
pub struct PreparedListing {
    pub path: VirtualPath,
    pub fs: Arc<dyn FileSystem>,
    pub items: Vec<FileItem>,
    pub kind: NavKind,
    /// 列挙完了後にフォーカスする項目名（`go_up` で元のフォルダー名等）。
    pub target_name: Option<String>,
    /// `items` を **どの自然順モード**（#1357）で整列したか。`None` は固定配置の合成リスティング
    /// （`preserves_listing_order()`）で、名前順に整列していない＝**再整列してはいけない**。
    ///
    /// UI スレッドは `Some(mode)` がその時点の設定と一致するときだけ再整列を省く
    /// （`presorted`, #540 Phase 2b）。ワーカーが整列してから UI が受け取るまでの間に
    /// 設定ダイアログで自然順が切り替わると、並びと照合キーが食い違ったモデルができて
    /// 差分挿入の二分探索の前提が崩れるため、モードを一緒に運んで突き合わせる。
    pub sorted_natural: Option<bool>,
}

/// `list_for_request` 用の [`ListingSink`]。各バッチを `on_batch` フックへ転送しつつ
/// 全件を `items` に蓄積する。最終的な `PreparedListing.items` に使う (#533)。
///
/// 初回バッチには確定情報 [`NavCommit`] を同梱し、UI 側が到着時点で
/// `begin_navigation` を呼べるようにする (#557)。
struct StreamingSink<'a> {
    items: Vec<FileItem>,
    on_batch: Option<&'a dyn Fn(Vec<FileItem>, Option<NavCommit>)>,
    /// 初回バッチに載せる確定情報。1 回 take して以降は `None`。
    commit: Option<NavCommit>,
    /// 初回バッチ commit の共有リンク解決に使う FS (#772)。共有リンク（/:f:/s/ 等）は
    /// `list_directory` が `sharing_url_cache` を埋めた後に push_batch されるため、この
    /// 時点で解決すると正規 URL になる（列挙前に解決すると生 URL にフォールバックする）。
    fs: &'a Arc<dyn FileSystem>,
    /// 隠しファイル表示（#835）と常時非表示パターン（#1457）。各バッチから対象を除外してから
    /// 逐次表示フックと蓄積 `items` の双方へ渡す。これにより、ストリーミング中のライブ表示と
    /// 完了時の最終 `items` が同一の（フィルター済み）並びになる。
    visibility: VisibilityFilter,
}

impl ListingSink for StreamingSink<'_> {
    fn push_batch(&mut self, batch: Vec<FileItem>) {
        let mut batch = batch;
        batch.retain(|item| self.visibility.admits(item));
        if let Some(cb) = self.on_batch {
            // 初回バッチの確定情報。共有リンクはこの時点でキャッシュ済みのため正規 URL へ
            // 解決する。非共有パスでは no-op (#772)。
            let commit = self.commit.take().map(|mut c| {
                c.path = SharingUrlResolver::resolve(c.path, self.fs);
                c
            });
            cb(batch.clone(), commit);
        }
        self.items.extend(batch);
    }

    fn visibility(&self) -> Option<&VisibilityFilter> {
        Some(&self.visibility)
    }
}

/// [`Navigator::list_current_visible`] 用の [`ListingSink`]。各バッチから対象を除外してから
/// 蓄積し、規則を [`ListingSink::visibility`] 経由で FS へも渡す（#2338）。
struct VisibleSink {
    items: Vec<FileItem>,
    visibility: VisibilityFilter,
}

impl ListingSink for VisibleSink {
    fn push_batch(&mut self, mut batch: Vec<FileItem>) {
        batch.retain(|item| self.visibility.admits(item));
        self.items.extend(batch);
    }

    fn visibility(&self) -> Option<&VisibilityFilter> {
        Some(&self.visibility)
    }
}

pub struct Navigator {
    router: FileSystemRouter,
    history: NavigationHistory,
    current_fs: Arc<dyn FileSystem>,
    current_path: VirtualPath,
}

/// スキーム解決に失敗した場所を埋める（#1802）。
///
/// タブは必ず何らかの `FileSystem` を持つので、「解決できなかった」を表す器が要る。**ローカル
/// FS で埋めない**——それは落ちないための最後の砦であって正しい答えではなく、そのタブだけが
/// 名前も操作も別物になる（[`UnresolvedFileSystem`] のモジュール解説）。
///
/// 使うのは `Navigator::new` と [`Navigator::relocate_without_listing`]、そして再列挙のたびに
/// 引き直す [`Navigator::prepare_refresh`] の 3 か所だけ。`prepare_*` 系は解決の失敗を `Err`
/// のまま呼び出し元へ返せるので、埋め草を挟む必要が無い。
fn unresolved_fs(cause: AppError) -> Arc<dyn FileSystem> {
    Arc::new(UnresolvedFileSystem::new(cause))
}

/// Physical パスをファイルシステム上の実際の表記（大文字小文字・8.3 短縮名の展開）へ直す。
/// 例: 利用者が `c:\home` と入力しても `C:\home` になる。Physical 以外はそのまま返す。
///
/// **列挙より前に**呼び、直したパスで列挙する（#2260）。項目のパスは列挙に渡したディレクトリの
/// `join(name)` で組まれるので、現在パスだけを直して列挙を入力どおりの表記で行うと、
/// その 1 回の一覧だけ項目と現在パスの表記が食い違う。`VirtualPath::Physical` の等値は
/// 大文字小文字を区別するため、F5 のマーク復元（`SelectionRestore::checked_paths`）が
/// 全件外れてマークが黙って消えた（実機で確認）。
fn canonical_physical(fs: &dyn FileSystem, path: VirtualPath) -> VirtualPath {
    match path {
        VirtualPath::Physical(p) => VirtualPath::Physical(fs.canonicalize_path(&p)),
        other => other,
    }
}

impl Navigator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local_fs: Arc<dyn FileSystem>,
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
        archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
        start_path: VirtualPath,
    ) -> Self {
        let initial_path = start_path;
        let router = FileSystemRouter::new(
            local_fs.clone(),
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
            archive_fs_factory,
            providers,
        );
        // 生成時点は「まだどこにも居ない」。`initial_path` を現在地として渡すと、アーカイブの
        // FS 再利用条件（現在地が同じアーカイブなら作り直さない）がパスだけで成立し、
        // まだそのアーカイブの FS ではない `local_fs` がそのまま返ってしまう（#1199）。
        //
        // 解決できないときは**ローカル FS で埋めない**（#1802）。前回終了時に開いていた
        // クラウド／接続型のタブは、ログイン・接続の前に復元されうる。ローカルで埋めると
        // そのタブだけが別の場所を見に行き、名前も操作も別物になる
        // （[`UnresolvedFileSystem`] のモジュール解説）。
        let initial_fs = router
            .resolve_initial(&initial_path)
            .unwrap_or_else(unresolved_fs);
        Self {
            router,
            history: NavigationHistory::new(initial_path.clone()),
            current_fs: initial_fs,
            current_path: initial_path,
        }
    }

    pub fn get_current_path(&self) -> &VirtualPath {
        &self.current_path
    }

    /// FS 解決までを行う共通処理（`prepare_set_path` / `set_path` の合流点、#2299）。
    ///
    /// 実フォルダーへ解決する Shell の場所（`shell:Downloads` 等）は、解決した FS 越しに
    /// [`FileSystem::filesystem_location`] を引き、`Some` なら `Physical` へ正規化して
    /// もう一度 `router.resolve` する——`ShellFileSystem`（読み書き不可）のまま開くと同期・
    /// 比較・書き込みが成立しない。名前空間のルート（`shell:Desktop` 等）は
    /// `filesystem_location` が `None` を返すので対象にならない（詳細は
    /// [`shell_location_filesystem_path`](crate::infrastructure::shell_filesystem::shell_location_filesystem_path)）。
    ///
    /// 実フォルダーへ解決しない Shell の場所のうち、名前空間の場所を指す `shell:` の別名
    /// （`shell:RecycleBinFolder` 等）は、[`FileSystem::namespace_parsing_name`] が返す正規の
    /// 解析名（`::{645FF040-…}`）の `Shell` へ揃える（#2416）。ごみ箱の文脈の判定
    /// （[`VirtualPath::is_recycle_bin`]）は解析名で照合するので、別名のまま開くと一覧は同じなのに
    /// 復元・ごみ箱内の削除・ごみ箱基点の検索が効かなかった。判定側で別名を受けると、パスを鍵に
    /// する他の消費者（フォルダー別のビュー設定・ツリーの選択同期）で同一性が割れたまま残る。
    ///
    /// Shell でなかった場合・Shell だがどちらの正規化も要らない場合は、解決した FS をそのまま
    /// 返す。`Physical` パスの実表記（大文字小文字・8.3 短縮名の展開、#2260）への正規化は
    /// [`canonical_physical`] が別に担う——呼び出し元がそれぞれの規約に沿って呼ぶ
    /// （`set_path` は列挙の直前、`prepare_set_path` 経由の非同期列挙は `list_for_request`）。
    ///
    /// ごみ箱内部表現ガード（`is_recycle_bin_internal`）はここでは見ない。`prepare_set_path` は
    /// 正規化の前後で見る。同期版 `set_path` はもともと見ていない（#1672 のガードは非同期経路
    /// だけで、この変更でも足していない）。
    fn resolve_location(
        &self,
        path: VirtualPath,
    ) -> Result<(VirtualPath, Arc<dyn FileSystem>), AppError> {
        let fs = self
            .router
            .resolve(&path, &self.current_fs, &self.current_path)?;
        if let VirtualPath::Shell(parsing_name) = &path {
            let parsing_name = Path::new(parsing_name);
            if let Some(location) = fs.filesystem_location(parsing_name) {
                let physical = VirtualPath::Physical(location);
                let physical_fs =
                    self.router
                        .resolve(&physical, &self.current_fs, &self.current_path)?;
                return Ok((physical, physical_fs));
            }
            // 名前空間の場所の別名（`shell:RecycleBinFolder` 等）は正規の解析名へ揃える（#2416）。
            // 別名のままだと解析名で照合する判定（`is_recycle_bin` 等）が偽になる。
            if let Some(canonical) = fs.namespace_parsing_name(parsing_name) {
                let shell = VirtualPath::Shell(canonical.to_string_lossy().into_owned());
                let shell_fs = self
                    .router
                    .resolve(&shell, &self.current_fs, &self.current_path)?;
                return Ok((shell, shell_fs));
            }
        }
        Ok((path, fs))
    }

    pub fn get_history(&self) -> (&[VirtualPath], usize) {
        self.history.as_slice_with_index()
    }

    pub fn get_current_fs(&self) -> Arc<dyn FileSystem> {
        self.current_fs.clone()
    }

    /// **列挙せずに**現在地を `path` へ据え直す（#1593）。
    ///
    /// 無効化された接続・ログアウトしたクラウドを開いていた**背面タブ**を、その場で退避させる
    /// ために使う。背面タブは表示されていないので、ここで列挙まで走らせるのは無駄になる
    /// （切り替えたときに `refresh_pane` が列挙する）。要点は**保持していた
    /// `Arc<dyn FileSystem>` をここで手放すこと**で、それをしない限り、切り替えるまで背面タブが
    /// 手放したはずの接続を掴み続ける。
    ///
    /// 遷移先の FS は [`FileSystemRouter::resolve_initial`] で引き直す。現在地を渡す
    /// `resolve` ではないのは、**現在地がもう無効だから**——アーカイブの再利用条件のように
    /// 現在の FS を返しうる経路へ、退避させたい当の FS を渡すことになる（#1199 と同型）。
    /// 解決できない場合は理由を抱えた埋め草を挟む（`Navigator::new` と同じ最後の砦。#1802）。
    ///
    /// 履歴には通常の遷移と同じく push する。**元の場所を履歴から消さない**のは、アクティブ
    /// タブの退避（`navigate_to_path`）と挙動を揃えるため。戻れば再解決が走り、削除済みなら
    /// 接続ダイアログへ、切断しただけなら保存済み設定で繋ぎ直す——どちらも利用者の意図どおり。
    pub fn relocate_without_listing(&mut self, path: VirtualPath) {
        let fs = self
            .router
            .resolve_initial(&path)
            .unwrap_or_else(unresolved_fs);
        self.current_fs = fs;
        self.current_path = path.clone();
        self.history.push(path);
    }

    /// 現在地の FS を引き直し、掴んでいるものと**別のインスタンスが返ったら**差し替える
    /// （#2877）。差し替えたら `true`。
    ///
    /// 同じエンドポイントへ接続し直す（接続管理の編集で資格情報だけ直す）と、ホルダーは旧
    /// インスタンスを retire して新しいものをキャッシュする。タブは旧 `Arc` を掴んだままなので、
    /// 再列挙（[`prepare_refresh`](Self::prepare_refresh) は掴んでいる FS をそのまま使う）では
    /// 戻れない。ここで新しいインスタンスへ付け替える。
    ///
    /// [`relocate_without_listing`](Self::relocate_without_listing) と違い**現在地も履歴も
    /// 動かさない**——場所は変わっておらず、繋ぎ方が変わっただけ。解決できなければ何もしない
    /// （掴んでいる FS の失敗がそのまま見えるほうが、埋め草に替えて理由を失うより正しい）。
    /// 引き直しは `resolve_initial`（現在の FS を再利用しうる経路へ旧 FS を渡さない。#1199）。
    pub fn rebind_current_fs(&mut self) -> bool {
        let Ok(fs) = self.router.resolve_initial(&self.current_path) else {
            return false;
        };
        if std::ptr::eq(
            Arc::as_ptr(&fs) as *const (),
            Arc::as_ptr(&self.current_fs) as *const (),
        ) {
            return false;
        }
        self.current_fs = fs;
        true
    }

    /// 現在地と履歴の各エントリーに `f` を当て、`Some` を返したものを置き換える（#2886）。
    /// 一つでも変わったら `true`。
    ///
    /// 接続し直したエンドポイントの表示上のユーザーを追従させる。場所（host・port・サーバー上の
    /// パス）は変わらないので、`FileSystem` も履歴の位置も動かさない（`current_fs` は触らない）。
    pub fn rewrite_paths(
        &mut self,
        mut f: impl FnMut(&VirtualPath) -> Option<VirtualPath>,
    ) -> bool {
        let history_changed = self.history.rewrite_entries(&mut f);
        let current_changed = match f(&self.current_path) {
            Some(new) => {
                self.current_path = new;
                true
            }
            None => false,
        };
        history_changed || current_changed
    }

    /// 履歴（スタックと現在位置）だけを据え直す（#1993）。据えられたら `true`。
    ///
    /// **現在地も `FileSystem` も動かさず、列挙もしない。** そのため `history[index]` が現在地と
    /// 一致しない履歴は**受け取らずに `false` を返す**——据えてしまうと、以後の「戻る」が現在地と
    /// 無関係な場所へ飛ぶ。しかも症状は履歴の 2 手目以降にしか出ないので、投入直後を見ても
    /// 分からない。
    ///
    /// **一致を呼び出し側の約束にしない**のが要点。タブ複製は複製元のタブ 1 つから場所と履歴の
    /// 両方を採るので構造的には成立するが、その材料を運ぶ [`TabSeed`] のフィールドは `pub` で
    /// 構造体リテラルから直に組めるため、型では防げない（#1992 の「`pub` フィールドは合流点に
    /// ならない」と同型）。呼び出し口が増えたときに、コンパイルもテストも通ったまま壊れる形を
    /// 残さない。
    ///
    /// [`TabSeed`]: crate::presentation::windows::window_state::TabSeed
    ///
    /// 前身の `restore_history` は現在地を `history[index]` へ移したうえで `apply_path` を
    /// 呼んでおり、その中で**同期列挙**（`list_current`）が走っていた。本番から一度も
    /// 呼ばれていなかったため表に出ていなかったが、UI スレッドから呼べばそのまま数十秒の
    /// ブロックになる（NAS の実測）。複製はまさにその UI スレッドの経路なので、列挙は通常の
    /// 非同期レーンへ任せてここでは持たない。
    #[must_use]
    pub fn adopt_history(&mut self, history: Vec<VirtualPath>, index: usize) -> bool {
        if history.get(index) != Some(&self.current_path) {
            return false;
        }
        self.history.restore(history, index)
    }

    pub fn set_path(&mut self, path: VirtualPath) -> Result<Vec<FileItem>, AppError> {
        let path = PathResolver::normalize(&self.current_path, path);

        // 実フォルダーへ解決する Shell の場所を Physical へ正規化する（#2299。理由は
        // `resolve_location`）。
        let (path, next_fs) = self.resolve_location(path)?;

        // Physical パスを実表記へ直してから列挙する（#2260。理由は `canonical_physical`）。
        let path = canonical_physical(next_fs.as_ref(), path);

        // そのパスでリスト取得ができるか試みる
        let items = collect_directory(next_fs.as_ref(), &path.to_fs_path())?;

        // 成功した場合のみ状態を更新
        self.current_fs = next_fs;

        // 共有リンク（/:f:/s/、/:f:/g/ 等）でナビゲートした場合、解決済みの正規 URL に差し替える。
        // 共有リンクのまま current_path に格納すると parent() が誤解析してしまうため。
        let path = SharingUrlResolver::resolve(path, &self.current_fs);

        // 単一セグメントの GoogleDrive パス（アドレスバー直接入力等）に
        // 親フォルダー情報を API で補完し、go_up() が機能するようにする。
        let path = self.current_fs.resolve_virtual_path(path);

        self.history.push(path.clone());
        self.current_path = path;

        Ok(items)
    }

    // ─── 非同期ナビゲーション用の prepare / list / commit ──────────────────
    // set_path 等の同期処理を「FS解決(prepare, UIスレッド・状態不変)」「列挙+後処理
    // (list, ワーカースレッド)」「状態コミット(commit, 完了時UIスレッド)」に分割したもの。
    // list_for_request は `&self` を取らない関連関数で、Concurrent レーンで実行する。

    /// set_path 相当の要求を組み立てる。`list_directory` は呼ばず状態も変えない。
    ///
    /// # ごみ箱の内部表現はここで止める（#1672）
    ///
    /// ごみ箱の項目を開くと遷移先は `C:\$Recycle.Bin\{SID}\$R…`（#1564 の実測）になる。これは
    /// 「削除された項目の置き場所」であって利用者に見せる場所ではなく、中身がリンク切れの
    /// シンボリックリンクなら列挙が `ERROR_PATH_NOT_FOUND` で落ちてエラーにもなる。
    ///
    /// **入口ごとではなくここで塞ぐ。** 本番の遷移は `navigate_to_path` へ集まり（呼び出し元の
    /// 一覧は下の #2299 節）、そこへ一覧の活性化・スプリング遷移・`IDM_FILE_OPEN`・コマンドパレット・**ツリーの選択**・
    /// **アドレスバー直打ち**が全て集まる。入口ごとに手当てすると入口が増えたときに漏れる
    /// （#1274 と同型）。判定は [`VirtualPath::is_recycle_bin_internal`] が単一の根拠。
    ///
    /// `normalize` の**後**に見るのは、`..` を含む入力が解決された後の実際の遷移先で判定するため。
    /// FS 解決（`router.resolve`）の**前**に落とすのは、開けないと分かっている場所のために
    /// FS を引かないため。
    ///
    /// # 実フォルダーへ解決する Shell の場所は Physical へ正規化する（#2299）
    ///
    /// `shell:Downloads` / `shell:SendTo` / `shell:Personal` 等は実フォルダーへ解決するが、
    /// 正規化しないと現在地が `VirtualPath::Shell` のまま `ShellFileSystem`（読み書き不可）で
    /// 開かれ、同期・比較・書き込みが成立しない。判定・変換は共通の [`Self::resolve_location`]
    /// に委ねる（Shell に限らない `Physical` の実表記整えは別途 `set_path` / `list_for_request`
    /// が `canonical_physical` で行う）。
    ///
    /// 同じ場所で、名前空間の場所の `shell:` 別名（`shell:RecycleBinFolder` 等）も正規の解析名
    /// （`::{645FF040-…}`）へ揃える（#2416。理由は [`Self::resolve_location`]）。下の「戻る・
    /// 進む・再読込は正規化しない」もこちらに同じく効く。別名を受けた新規タブ（argv 等）の
    /// 初回列挙が失敗すると現在地と履歴が別名のまま残り、その後の再読込は別名のまま開く。
    ///
    /// ごみ箱の内部表現ガード（`is_recycle_bin_internal`）は、正規化の**前**（生の入力）と
    /// **後**（変換後の実パス）の両方で見る——変換先が `C:\$Recycle.Bin\{SID}\$R…` 形になる
    /// 経路は無いはずだが、あれば同じ理由でここへ集約したい。
    ///
    /// **本番でこの関数を呼ぶのは `navigate_to_path` / `navigate_to_path_as_fallback`
    /// （どちらも navigation_controller）と、`prepare_settle` / `prepare_go_up`（ここから
    /// 呼ぶ）を通じて集まる。** 戻る・進む・履歴ジャンプ・再読込（`prepare_go_back` /
    /// `prepare_go_forward` / `prepare_go_history` / `prepare_refresh`）は正規化しない——
    /// 履歴に積まれている値と、正規化しうる現在地の解決結果がずれると、[`Self::adopt_history`]
    /// の「`history[index]` は現在地と一致する」という不変条件が壊れるため。この関数経由で
    /// 積まれる履歴は正規化済みなので、戻る・進む側は素直に運べばよい（旧設定に保存された
    /// `shell:` の履歴は Shell のまま開く）。
    ///
    /// 対象は `SFGAO_FILESYSTEM` が立つ Shell の場所のうち名前空間のルート（デスクトップ）以外
    /// 全部で、`shell:` 形式に限らない。`shell:Fonts` / `shell:History` も実フォルダーの一覧
    /// （フォントはファミリー単位でなくファイル単位）になる——ファイラーとして実ファイルを
    /// 見せる方を採った。
    pub fn prepare_set_path(&mut self, path: VirtualPath) -> Result<NavigationRequest, AppError> {
        let path = PathResolver::normalize(&self.current_path, path);
        if path.is_recycle_bin_internal() {
            return Err(AppError::RecycleBinItemNotOpenable);
        }
        let (path, fs) = self.resolve_location(path)?;
        if path.is_recycle_bin_internal() {
            return Err(AppError::RecycleBinItemNotOpenable);
        }
        Ok(NavigationRequest {
            path,
            fs,
            kind: NavKind::Push,
            target_name: None,
            // 既定は非表示・パターン無し。UI 側 request_navigation が遷移先フォルダーの
            // 設定で上書きする（#835 / #1457）。
            visibility: VisibilitySource::default(),
        })
    }

    /// 新規タブの初回列挙の要求を組み立てる（#2013）。`prepare_set_path` を現在地で呼び、種別だけ
    /// [`NavKind::Settle`] にしたもの。
    ///
    /// **引数を取らない**のは、`Tab::new` が指した場所以外へ「着く」経路を作らないため。着く先が
    /// 現在地と別なら `Settle` の「仮置きの 1 件を置き換える」は履歴の改竄になる。
    ///
    /// ごみ箱の内部表現（#1672）は `prepare_set_path` がここでも止める——`navigate_to_path` 経由
    /// だった頃と同じ場所で同じエラーになる。
    pub fn prepare_settle(&mut self) -> Result<NavigationRequest, AppError> {
        let mut req = self.prepare_set_path(self.current_path.clone())?;
        req.kind = NavKind::Settle;
        Ok(req)
    }

    /// go_up 相当の要求を組み立てる。親があれば Push (元フォルダー名にフォーカス)、
    /// なければ現在パスの再列挙。
    pub fn prepare_go_up(&mut self) -> Result<NavigationRequest, AppError> {
        if let Some(parent) = self.current_path.parent() {
            // UNC 共有ルート（`\\server\share`）は `file_name()` が `None` だが（#2107）、親の
            // `\\server` の一覧では共有名の行になるので、上へ行った先でその行に戻す（#1489）。
            let current_name = self
                .current_path
                .file_name()
                .or_else(|| match &self.current_path {
                    VirtualPath::Physical(p) => {
                        crate::domain::virtual_path::unc_share_parts(p).map(|(_, share)| share)
                    }
                    _ => None,
                });
            let mut req = self.prepare_set_path(parent)?;
            req.target_name = current_name;
            Ok(req)
        } else {
            Ok(self.prepare_refresh())
        }
    }

    /// go_back 相当の要求を組み立てる。履歴は peek のみで index は変えない。
    pub fn prepare_go_back(&mut self) -> Result<NavigationRequest, AppError> {
        if let Some(path) = self.history.peek_back() {
            let path = path.clone();
            let fs = self
                .router
                .resolve(&path, &self.current_fs, &self.current_path)?;
            Ok(NavigationRequest {
                path,
                fs,
                kind: NavKind::Back,
                target_name: None,
                visibility: VisibilitySource::default(),
            })
        } else {
            Ok(self.prepare_refresh())
        }
    }

    /// go_forward 相当の要求を組み立てる。履歴は peek のみで index は変えない。
    pub fn prepare_go_forward(&mut self) -> Result<NavigationRequest, AppError> {
        if let Some(path) = self.history.peek_forward() {
            let path = path.clone();
            let fs = self
                .router
                .resolve(&path, &self.current_fs, &self.current_path)?;
            Ok(NavigationRequest {
                path,
                fs,
                kind: NavKind::Forward,
                target_name: None,
                visibility: VisibilitySource::default(),
            })
        } else {
            Ok(self.prepare_refresh())
        }
    }

    /// 履歴の任意位置（stack の index）へジャンプする要求を組み立てる。履歴は peek のみで
    /// index は変えない（#1389）。現在位置と同じ index、または範囲外なら `prepare_refresh`
    /// へフォールバックする。
    pub fn prepare_go_history(&mut self, index: usize) -> Result<NavigationRequest, AppError> {
        let current_index = self.history.as_slice_with_index().1;
        if index != current_index
            && let Some(path) = self.history.peek_at(index)
        {
            let path = path.clone();
            let fs = self
                .router
                .resolve(&path, &self.current_fs, &self.current_path)?;
            return Ok(NavigationRequest {
                path,
                fs,
                kind: NavKind::Jump(index),
                target_name: None,
                visibility: VisibilitySource::default(),
            });
        }
        Ok(self.prepare_refresh())
    }

    /// 現在の fs/path で再列挙する要求を組み立てる（履歴は変更しない）。
    ///
    /// # 未解決のまま持ち越している場所はここで引き直す（#1802）
    ///
    /// 掴んでいるのが埋め草（[`UnresolvedFileSystem`]）なら、現在地の FS を解決し直す。
    /// **タブは切り替えのたびにここを通る**（`activate_tab` → `refresh_pane` →
    /// `navigate_refresh`）ので、引き直さないと未解決のタブは永久に未解決のまま——
    /// ログイン・接続を済ませても、そのタブから離れて戻ってくるまで復帰しない。
    ///
    /// 引き直しても解決できなければ**新しい理由で埋め草を作り直す**。使い回すと、
    /// 「未ログイン」で埋めたタブが、その後ログアウトから接続削除へ状況が変わっても古い理由を
    /// 言い続ける。
    ///
    /// 解決した FS をここで `current_fs` へ書かない（`&self`）のは、確定は列挙が通ってから
    /// という規約（`begin_navigation` / `commit_navigation`）に合わせるため。列挙が失敗すれば
    /// タブは埋め草を掴んだままで、次の再列挙でまた引き直す。
    ///
    /// [`UnresolvedFileSystem`]: crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem
    pub fn prepare_refresh(&self) -> NavigationRequest {
        let fs = if self.current_fs.unresolved_cause().is_some() {
            self.router
                .resolve_initial(&self.current_path)
                .unwrap_or_else(unresolved_fs)
        } else {
            self.current_fs.clone()
        };
        NavigationRequest {
            path: self.current_path.clone(),
            fs,
            kind: NavKind::Replace,
            target_name: None,
            visibility: VisibilitySource::default(),
        }
    }

    /// ワーカースレッドで列挙と（Push 時のみ）パス後処理を実行する。`&self` を取らない。
    ///
    /// `cancel` は列挙スキャンの中途キャンセル用トークン。巨大ディレクトリのスキャン中に
    /// 新しいナビゲーションが来た場合、ジョブ側がこのトークンをセットすることで
    /// `list_directory` がバッチ境界で `OperationCancelled` を返して停止する。
    ///
    /// `on_batch` は各バッチ到着ごとに呼ばれるフック (#533)。UI への逐次 append 通知に使う。
    /// `Some` の場合でも最終的な全件 `Vec` は従来どおり `PreparedListing.items` に入る。
    /// 初回バッチの第 2 引数には確定情報 [`NavCommit`] が `Some` で渡る (#557)。
    pub fn list_for_request(
        req: &NavigationRequest,
        cancel: Option<&AtomicBool>,
        on_batch: Option<&dyn Fn(Vec<FileItem>, Option<NavCommit>)>,
    ) -> Result<PreparedListing, AppError> {
        // 応答の無いサーバーは、OS の問い合わせ（到達不能 IP の UNC は初回約 21 秒ブロック）へ
        // 進む前にここで失敗させる（#1376）。正規化（`canonical_physical`）も実 I/O を伴うので
        // その前に置く。判定できない（Unknown）・到達可は従来どおり進む。
        if let VirtualPath::Physical(p) = &req.path
            && let Some(server) = crate::infrastructure::network_reachability::unreachable_host(p)
        {
            return Err(AppError::NetworkUnreachable { server });
        }
        // 確定パスの正規化を列挙の前に済ませ、初回バッチへ同梱する確定情報を組み立てる
        // (#557)。列挙は実表記へ直したパス（`listing_path`）で行う（#2260）。
        // Push と Settle（新規タブの初回列挙, #2013）のみ set_path と同じパス正規化を行う。
        // Back/Forward/Replace は履歴/現在の正規化済みパスをそのまま使う（既存の apply_path /
        // list_current 挙動）。
        //
        // 共有リンク（/:f:/s/ 等）の正規 URL への解決だけは列挙後に行う。解決は
        // `sharing_url_cache` 参照だが、キャッシュを埋めるのは `list_directory` のため、
        // ここで解決すると生 URL にフォールバックしてしまう (#772)。初回バッチの
        // `NavCommit.path` は `StreamingSink::push_batch` で、完了時の `PreparedListing.path`
        // は列挙後にそれぞれ解決する（canonicalize / resolve_virtual_path は Physical /
        // GoogleDrive 専用でキャッシュ非依存のため従来どおり列挙前に済ませる）。
        //
        // `listing_path` に `resolve_virtual_path` を掛けないのは、GoogleDrive の親補完が
        // 列挙に渡すパスの形まで変えてしまうため。列挙へ持ち込むのは実表記の補正だけにする。
        let settles = matches!(req.kind, NavKind::Push | NavKind::Settle);
        let listing_path = if settles {
            canonical_physical(req.fs.as_ref(), req.path.clone())
        } else {
            req.path.clone()
        };
        let path = if settles {
            req.fs.resolve_virtual_path(listing_path.clone())
        } else {
            listing_path.clone()
        };
        let commit = NavCommit {
            path: path.clone(),
            fs: req.fs.clone(),
            kind: req.kind,
            target_name: req.target_name.clone(),
        };

        let mut sink = StreamingSink {
            items: Vec::new(),
            on_batch,
            commit: Some(commit),
            fs: &req.fs,
            // フォルダー別の設定は列挙するパスで引く（#2265）。補正前の入力表記で引くと、
            // 大文字小文字違いの入力でその 1 回の一覧だけフォルダー別の設定が外れる。
            visibility: req.visibility.resolve(&listing_path),
        };
        req.fs
            .list_directory(&listing_path.to_fs_path(), &mut sink, cancel)?;
        // 共有リンクを正規 URL へ解決する（`list_directory` がキャッシュを埋めた後）。
        // 非共有パスでは no-op。初回バッチ commit と同一 fs・同一キャッシュで解決するため
        // `begin_navigation` と `commit_navigation` で同一値になる (#772 / #557)。
        let path = SharingUrlResolver::resolve(path, &req.fs);
        let mut items = sink.items;
        // 表示順への整列を **ワーカースレッド側で** 済ませる（#540 Phase 2b / Design A）。従来は
        // UI スレッドの `apply_items_to_pane` で `sort_in_display_order` していたため、巨大ディレクトリ
        // （100万件規模）で確定ソートが UI を数百ミリ秒ブロックしていた。ここで整列して
        // `PreparedListing.items` をソート済みで返し、UI 側は再整列を省く（`presorted`）。
        // ストリーミング表示は到着順のライブ表示のままで、完了時にこのソート済み全件へ差し替わる。
        // 固定配置の合成リスティング（クラウドセクション cloud://, #656）は FS の並びを保つ。
        // 整列に使った自然順モード（#1357）を一緒に返す。UI 側はこれが受け取り時点の設定と
        // 一致するときだけ再整列を省く。
        let sorted_natural = (!req.fs.preserves_listing_order())
            .then(|| crate::application::item_model::sort_in_display_order(&mut items));

        Ok(PreparedListing {
            path,
            fs: req.fs.clone(),
            items,
            kind: req.kind,
            target_name: req.target_name.clone(),
            sorted_natural,
        })
    }

    /// navigator 状態（`current_fs` / `current_path` / 履歴）を確定する。
    ///
    /// ストリーミング初回バッチ到着時に UI スレッドから呼ばれ、列挙完了を待たずに
    /// `current_path` を遷移先へ進める (#557)。確定パスは列挙前に正規化済み
    /// （`list_for_request`）のため、完了時の `commit_navigation` と同一値になる。
    pub fn begin_navigation(&mut self, commit: NavCommit) {
        self.current_fs = commit.fs;
        self.current_path = commit.path.clone();
        match commit.kind {
            NavKind::Push => self.history.push(commit.path),
            NavKind::Back => self.history.commit_back(),
            NavKind::Forward => self.history.commit_forward(),
            NavKind::Jump(index) => self.history.commit_jump(index),
            NavKind::Replace => {}
            NavKind::Settle => self.history.replace_current(commit.path),
        }
    }

    /// 列挙成功後に UI スレッドで状態を確定し、描画用の items を返す。
    ///
    /// ストリーミングで既に `begin_navigation` 済みの場合、UI 側はこれを呼ばず
    /// `PreparedListing.items` を直接使う（二重の履歴 push を避けるため, #557）。
    pub fn commit_navigation(&mut self, prepared: PreparedListing) -> Vec<FileItem> {
        let PreparedListing {
            path,
            fs,
            items,
            kind,
            target_name,
            // 整列に使ったモード（#1357）は UI 側が `apply_items_to_pane` の `presorted` を
            // 決めるのに使うもので、navigator 状態のコミットには関係しない。
            sorted_natural: _,
        } = prepared;
        self.begin_navigation(NavCommit {
            path,
            fs,
            kind,
            target_name,
        });
        items
    }

    pub fn list_current(&self) -> Result<Vec<FileItem>, AppError> {
        collect_directory(self.current_fs.as_ref(), &self.current_path.to_fs_path())
    }

    /// 起動時の同期列挙（`apply_initial_listing`）用。`StreamingSink` と同じく規則を sink に
    /// 載せ、再帰する列挙の降下も絞る（#2338）。
    pub fn list_current_visible(
        &self,
        visibility: VisibilityFilter,
    ) -> Result<Vec<FileItem>, AppError> {
        let mut sink = VisibleSink {
            items: Vec::new(),
            visibility,
        };
        self.current_fs
            .list_directory(&self.current_path.to_fs_path(), &mut sink, None)?;
        Ok(sink.items)
    }

    pub fn go_up(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(parent) = self.current_path.parent() {
            self.set_path(parent)
        } else {
            Ok(self.list_current()?)
        }
    }

    /// この場所の表示名（タブのキャプション）を返す。
    ///
    /// **FS → ドメイン → アドレス欄表記**の 1 本道で、バリアントごとの分岐は持たない（#1791）。
    ///
    /// - FS が答えられるならそれが正。シェル（`ごみ箱` などの COM 由来の名前）・検索
    ///   （`検索: report type:image`）・タグ集約（定義表が持つタグ名）は、パスを見ても
    ///   分からない名前を FS だけが供給できる。実パスの既知フォルダー（`Downloads` →
    ///   「ダウンロード」）もローカル FS が答える（#2320）。
    /// - FS が `None` を返す＝**境界パスの綴りが表示名ではない**FS では、ドメインの
    ///   [`VirtualPath::file_name()`] が正。URL 系クラウドの復号済みセグメント、フラット ID
    ///   クラウド（Google Drive / Box）のセグメント表示名、接続型のサーバールート（ホスト名）
    ///   まで、全バリアント分の答えを既に持っている。
    ///
    /// 以前はここが「Google Drive なら」「Box なら」の早期 return と、末尾の
    /// 「SharePoint か OneDrive なら復号」という**許可リスト**でできていた。Dropbox は
    /// どちらにも載っていないので、アドレス欄・パンくずが `日本語` を出す横でタブだけが
    /// `%E6%97%A5%E6%9C%AC%E8%AA%9E` になっていた（#1791）。サービスを足すたびに同じ穴が
    /// 開くので、判定を持たない形へ寄せてある。
    pub fn get_display_name(&self) -> String {
        let path = self.current_path.to_fs_path();
        // 空文字列は「答えた」に数えない。名前の無いタブは場所を見失うので、次の供給元へ送る。
        let non_empty = |n: String| (!n.is_empty()).then_some(n);
        self.current_fs
            .get_display_name(&path)
            .and_then(non_empty)
            .or_else(|| self.current_path.file_name().and_then(non_empty))
            .unwrap_or_else(|| self.current_path.address_bar_path())
    }

    pub fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.router.local_fs().list_drives()
    }

    pub fn go_back(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(path) = self.history.back() {
            let path = path.clone();
            self.apply_path(path)
        } else {
            self.list_current()
        }
    }

    pub fn go_forward(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(path) = self.history.forward() {
            let path = path.clone();
            self.apply_path(path)
        } else {
            self.list_current()
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history.can_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.history.can_forward()
    }

    fn apply_path(&mut self, path: VirtualPath) -> Result<Vec<FileItem>, AppError> {
        self.current_fs = self
            .router
            .resolve(&path, &self.current_fs, &self.current_path)?;
        self.current_path = path;
        self.list_current()
    }

    /// パスに対応する `FileSystem` 実装を返す。
    /// ファイル操作（コピー・移動）の宛先 FS 解決などに presentation 層から使用される。
    pub fn resolve_fs(&mut self, path: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        self.router
            .resolve(path, &self.current_fs, &self.current_path)
    }

    /// ロケーションごとの解決口（#2138）。タグ掃除のように、UI スレッドを離れて付与キー
    /// ごとに FS を引く用途に使う。`Send + Sync` なので背景スレッドへ持ち出せる。
    pub fn location_resolver(&self) -> Arc<dyn LocationFileSystemResolver> {
        self.router.location_resolver()
    }

    /// `path` が指す項目が**実体としてアーカイブファイル**か（#1199）。
    ///
    /// argv / IPC のパスを [`VirtualPath::from_physical_resolving_archives`] で分解する
    /// presentation 層が、「この成分の先へアーカイブとして入ってよいか」を実体で確かめるために
    /// 渡す述語。判定そのものはルーター（スキームごとの provider）が持つ。
    pub fn is_archive_file(&self, path: &VirtualPath) -> bool {
        self.router.is_archive_file(path)
    }
}

#[cfg(test)]
impl Navigator {
    /// Consumer OneDrive の FS をモックへ差し替える（テスト専用）。
    ///
    /// presentation 層のテスト（合成一覧の per-item FS 解決, #1644）からも使うため
    /// `pub(crate)`。`https://onedrive.live.com/…` を「実在するクラウド」として解決させる
    /// 唯一の手段で、これが無いと「クラウドピンを転送できる」ことを単体では確かめられない。
    pub(crate) fn inject_onedrive_personal_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.router.inject_onedrive_personal_fs(fs);
    }

    fn inject_onedrive_business_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.router.inject_onedrive_business_fs(fs);
    }

    /// Dropbox の FS をモックへ差し替える（テスト専用）。「ログインした」と同じ状態を作る
    /// 唯一の手段で、未解決のまま復元されたタブが再列挙で復帰することを見るのに使う（#1802）。
    fn inject_dropbox_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.router.inject_dropbox_fs(fs);
    }

    pub fn set_current_path_for_test(&mut self, path: VirtualPath) {
        self.current_path = path;
    }

    /// 現在の FS を差し替える。ケイパビリティ（`as_watchable` 等）で分岐する UI の挙動を
    /// 「監視あり／なし」の両側で固定するためのテスト seam（#1306）。
    pub fn set_current_fs_for_test(&mut self, fs: Arc<dyn FileSystem>) {
        self.current_fs = fs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::tests::mocks::{MockArchiveProvider, MockFactory, MockFileSystem};

    fn make_navigator(
        fs: Arc<dyn FileSystem>,
        start_path: &str,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Navigator {
        Navigator::new(
            fs.clone(),
            fs,
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            providers,
            VirtualPath::from_physical(PathBuf::from(start_path)),
        )
    }

    /// ごみ箱の内部表現へは遷移しない（#1672）。**入口を問わずここで止まる**のが要点で、
    /// 一覧の活性化・ツリーの選択・アドレスバー直打ちは全てこの関数へ集まる。
    ///
    /// FS 解決の前に落ちるので、`MockFileSystem` に `$Recycle.Bin` を登録していなくても
    /// 結果は「解決できない」ではなく専用のエラーになる（＝生の I/O エラーが文言に出ない）。
    #[test]
    fn prepare_set_path_refuses_the_recycle_bin_internal_representation() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        // 一覧・ツリーが持つ子のパス（#1564 の実測形）。
        let err = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from(
                r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA",
            )))
            .err()
            .expect("ごみ箱の項目は開けない");
        assert!(
            matches!(err, AppError::RecycleBinItemNotOpenable),
            "専用のエラーで止める（得られたのは {err:?}）"
        );

        // `current.join(name)` が組み立てるシェル配下形（アドレス欄への相対名の直打ち）。
        let err = nav
            .prepare_set_path(VirtualPath::from_shell(format!(
                r"{}\DeletedFolder",
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME
            )))
            .err()
            .expect("配下の解析名も同じ扱い");
        assert!(
            matches!(err, AppError::RecycleBinItemNotOpenable),
            "シェル配下形も同じ結論へ合流する（得られたのは {err:?}）"
        );

        // 状態は変えない（要求を組み立てるだけの関数なので、拒否してもカレントは動かない）。
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::from_physical(PathBuf::from("C:\\dir"))
        );
    }

    /// **ごみ箱そのものは開ける。** ガードを「解析名に GUID を含むか」まで広げると、ごみ箱を
    /// 開く導線（ツリーのノード・`IDM_GO_RECYCLE_BIN`・ジャンプリスト）が丸ごと死ぬ。
    #[test]
    fn prepare_set_path_still_accepts_the_recycle_bin_itself() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        // Mock はシェル名前空間を列挙できないので Ok とは限らない。見るのは
        // 「**このガードでは**落ちないこと」——失敗するとしても別の理由でなければならない。
        let refused = nav
            .prepare_set_path(VirtualPath::from_shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ))
            .err();
        assert!(
            !matches!(refused, Some(AppError::RecycleBinItemNotOpenable)),
            "ごみ箱そのものをここで塞いではいけない（得られたのは {refused:?}）"
        );
    }

    /// **利用者が作った同名フォルダーは開ける**（PR#1685 レビュー P2）。ごみ箱の実体は
    /// ボリュームのルート直下にしか無く、`$Recycle.Bin` は一般のディレクトリ名として作れる。
    #[test]
    fn prepare_set_path_accepts_a_same_named_folder_that_is_not_at_a_volume_root() {
        let dir = r"C:\work\$Recycle.Bin";
        let fs = Arc::new(MockFileSystem::new(vec![dir]));
        let mut nav = make_navigator(fs, "C:\\work", vec![]);

        nav.prepare_set_path(VirtualPath::from_physical(PathBuf::from(dir)))
            .expect("ボリューム直下でなければ通常のフォルダー");
    }

    /// 実フォルダーへ解決する Shell の場所は `Physical` へ正規化される（#2299）。同期・比較・
    /// 書き込みが `ShellFileSystem`（読み書き不可）に阻まれないための遷移。
    #[test]
    fn prepare_set_path_normalizes_a_filesystem_shell_location_to_physical() {
        let fs = Arc::new(
            MockFileSystem::new(vec![
                "C:\\dir",
                "shell:Downloads",
                "C:\\Users\\u\\Downloads",
            ])
            .with_filesystem_location("shell:Downloads", "C:\\Users\\u\\Downloads"),
        );
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        let req = nav
            .prepare_set_path(VirtualPath::from_shell("shell:Downloads".to_string()))
            .expect("実フォルダーへ解決する Shell の場所は開ける");
        assert_eq!(
            req.path,
            VirtualPath::from_physical(PathBuf::from("C:\\Users\\u\\Downloads")),
            "Physical へ正規化されるはず（得られたのは {:?}）",
            req.path
        );
    }

    /// 実フォルダーへ解決しない Shell の場所（名前空間のルート等）は正規化しない（#2299）。
    #[test]
    fn prepare_set_path_keeps_a_shell_location_without_a_filesystem_path() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir", "shell:Desktop"]));
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        let req = nav
            .prepare_set_path(VirtualPath::from_shell("shell:Desktop".to_string()))
            .expect("登録が無ければ Shell のまま開ける");
        assert_eq!(
            req.path,
            VirtualPath::from_shell("shell:Desktop".to_string()),
            "登録の無い Shell の場所は正規化してはならない（得られたのは {:?}）",
            req.path
        );
    }

    /// `prepare_settle`（新規タブの初回列挙）と同期版 `set_path` も、`prepare_set_path` と同じ
    /// Physical への正規化を行う（#2299）。合流点が漏れているとここで落ちる。
    #[test]
    fn prepare_settle_and_set_path_normalize_the_same_way() {
        let expected = VirtualPath::from_physical(PathBuf::from("C:\\Users\\u\\Downloads"));

        let fs = Arc::new(
            MockFileSystem::new(vec!["shell:Downloads", "C:\\Users\\u\\Downloads"])
                .with_filesystem_location("shell:Downloads", "C:\\Users\\u\\Downloads"),
        );
        let mut settled = make_navigator(fs.clone(), "C:\\dir", vec![]);
        settled.set_current_path_for_test(VirtualPath::from_shell("shell:Downloads".to_string()));
        let req = settled
            .prepare_settle()
            .expect("実フォルダーへ解決する現在地は開ける");
        assert_eq!(
            req.path, expected,
            "prepare_settle も Physical へ正規化する"
        );

        let mut synced = make_navigator(fs, "C:\\dir", vec![]);
        synced
            .set_path(VirtualPath::from_shell("shell:Downloads".to_string()))
            .expect("同期版 set_path も開ける");
        assert_eq!(
            synced.get_current_path(),
            &expected,
            "同期版 set_path も Physical へ正規化する"
        );
    }

    /// 変換先がごみ箱の内部表現（ボリューム直下の `$Recycle.Bin\S-…`）なら、正規化した後でも
    /// 専用のエラーで止める（#2299）。
    #[test]
    fn prepare_set_path_refuses_a_filesystem_shell_location_resolving_into_the_recycle_bin() {
        let fs = Arc::new(
            MockFileSystem::new(vec!["C:\\dir", "shell:SomeContainer"]).with_filesystem_location(
                "shell:SomeContainer",
                r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA",
            ),
        );
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        let err = nav
            .prepare_set_path(VirtualPath::from_shell("shell:SomeContainer".to_string()))
            .err()
            .expect("ごみ箱の内部表現へ解決する場所は開けない");
        assert!(
            matches!(err, AppError::RecycleBinItemNotOpenable),
            "変換後の実パスでも専用のエラーで止める（得られたのは {err:?}）"
        );
    }

    /// 戻る（履歴を運ぶ経路）は正規化しない（#2299）。正規化すると `history[index]` と現在地が
    /// ずれ、タブ複製の `adopt_history` が採る「現在地＝履歴の現在位置」が崩れる。旧設定に
    /// 保存された `shell:` の履歴がこの形で残る。
    #[test]
    fn prepare_go_back_carries_a_shell_history_entry_as_is() {
        let fs = Arc::new(
            MockFileSystem::new(vec![
                "C:\\dir",
                "shell:Downloads",
                "C:\\Users\\u\\Downloads",
            ])
            .with_filesystem_location("shell:Downloads", "C:\\Users\\u\\Downloads"),
        );
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);
        let shell = VirtualPath::from_shell("shell:Downloads".to_string());
        assert!(nav.adopt_history(
            vec![
                shell.clone(),
                VirtualPath::from_physical(PathBuf::from("C:\\dir"))
            ],
            1
        ));

        let req = nav.prepare_go_back().expect("戻れる");
        assert_eq!(req.path, shell, "履歴の値をそのまま運ぶ");
    }

    /// ごみ箱の別名（`shell:RecycleBinFolder`）を開いた現在地を作るためのモック（#2416）。
    fn recycle_bin_alias_fs() -> Arc<MockFileSystem> {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        Arc::new(
            MockFileSystem::new(vec![
                "C:\\dir",
                "shell:RecycleBinFolder",
                RECYCLE_BIN_PARSING_NAME,
            ])
            .with_namespace_parsing_name("shell:RecycleBinFolder", RECYCLE_BIN_PARSING_NAME),
        )
    }

    /// 名前空間の場所の `shell:` 別名は正規の解析名へ揃える（#2416）。別名のまま開くと一覧は
    /// ごみ箱なのに `is_recycle_bin` が偽になり、復元・ごみ箱内の削除・基点検索が効かない。
    #[test]
    fn prepare_set_path_normalizes_a_namespace_alias_to_its_parsing_name() {
        let mut nav = make_navigator(recycle_bin_alias_fs(), "C:\\dir", vec![]);

        let req = nav
            .prepare_set_path(VirtualPath::from_shell(
                "shell:RecycleBinFolder".to_string(),
            ))
            .expect("ごみ箱の別名は開ける");
        assert_eq!(
            req.path,
            VirtualPath::from_shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()
            ),
            "正規の解析名へ揃うはず（得られたのは {:?}）",
            req.path
        );
        assert!(req.path.is_recycle_bin(), "ごみ箱の文脈として判定される");
    }

    /// `prepare_settle`（新規タブの初回列挙）と同期版 `set_path` も、別名を同じ解析名へ揃える
    /// （#2416）。`resolve_location` を通らない合流点があるとここで落ちる。
    #[test]
    fn prepare_settle_and_set_path_normalize_a_namespace_alias_the_same_way() {
        let expected = VirtualPath::from_shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        );

        let mut settled = make_navigator(recycle_bin_alias_fs(), "C:\\dir", vec![]);
        settled.set_current_path_for_test(VirtualPath::from_shell(
            "shell:RecycleBinFolder".to_string(),
        ));
        let req = settled.prepare_settle().expect("別名の現在地は開ける");
        assert_eq!(req.path, expected, "prepare_settle も解析名へ揃える");

        let mut synced = make_navigator(recycle_bin_alias_fs(), "C:\\dir", vec![]);
        synced
            .set_path(VirtualPath::from_shell(
                "shell:RecycleBinFolder".to_string(),
            ))
            .expect("同期版 set_path も開ける");
        assert_eq!(
            synced.get_current_path(),
            &expected,
            "同期版 set_path も解析名へ揃える"
        );
    }

    /// 戻る（履歴を運ぶ経路）は別名も正規化しない（#2416。#2299 と同じ `adopt_history` の
    /// 不変条件）。正規化を通らずに履歴へ残った別名（初回列挙に失敗したタブ等）はこの形で
    /// 運ばれる——既知の残存として固定する。
    #[test]
    fn prepare_go_back_carries_a_namespace_alias_history_entry_as_is() {
        let mut nav = make_navigator(recycle_bin_alias_fs(), "C:\\dir", vec![]);
        let alias = VirtualPath::from_shell("shell:RecycleBinFolder".to_string());
        assert!(nav.adopt_history(
            vec![
                alias.clone(),
                VirtualPath::from_physical(PathBuf::from("C:\\dir"))
            ],
            1
        ));

        let req = nav.prepare_go_back().expect("戻れる");
        assert_eq!(req.path, alias, "履歴の値をそのまま運ぶ");
    }

    #[test]
    fn test_navigator_new() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let nav = make_navigator(fs, "C:\\", vec![]);

        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\"))
        );
    }

    #[test]
    fn test_navigator_set_path_success() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\subdir"]));
        let mut nav = make_navigator(fs, "C:\\test", vec![]);

        let result = nav.set_path(VirtualPath::from_physical(PathBuf::from(
            "C:\\test\\subdir",
        )));
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test\\subdir"))
        );
    }

    #[test]
    fn test_navigator_set_path_nonexistent() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let mut nav = make_navigator(fs, "C:\\test", vec![]);

        let result = nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\nonexistent")));
        assert!(result.is_err());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_go_up() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\subdir", "C:\\test"]));
        let mut nav = make_navigator(fs, "C:\\test\\subdir", vec![]);

        let result = nav.go_up();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    /// #1489: 一般の UNC 共有ルート（`\\server\share`）の「上へ」はそのサーバー `\\server`
    /// （共有の一覧）へ行く通常の上移動（Push）で、元の共有の行にフォーカスを戻す。
    /// #2107 では親なしの再列挙だった。
    #[test]
    fn go_up_at_a_unc_share_root_goes_to_its_server() {
        let fs = Arc::new(MockFileSystem::new(vec![r"\\server\share"]));
        let mut nav = make_navigator(fs, r"\\server\share", vec![]);

        let req = nav.prepare_go_up().expect("上への移動は失敗しない");
        assert_eq!(
            req.path,
            VirtualPath::Physical(PathBuf::from(r"\\server")),
            "共有ルートの親はサーバー"
        );
        assert_eq!(req.kind, NavKind::Push, "通常の上移動（Replace ではない）");
        assert_eq!(
            req.target_name.as_deref(),
            Some("share"),
            "サーバーの一覧で元の共有の行にフォーカスする"
        );
    }

    #[test]
    fn test_navigator_list_drives() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let nav = make_navigator(fs, "C:\\", vec![]);

        let drives = nav.list_drives().expect("Failed to list drives");
        assert_eq!(drives, vec!["C:\\"]);
    }

    #[test]
    fn test_navigator_list_current() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let nav = make_navigator(fs, "C:\\test", vec![]);

        let items = nav.list_current().expect("Failed to list current");
        // MockFileSystem returns 1 dummy file "dummy.txt"
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "dummy.txt");
    }

    #[test]
    fn test_navigator_history_navigation() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\a", "C:\\b", "C:\\c", "C:\\d",
        ]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\c")))
            .unwrap();

        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\c")
        );
        assert!(nav.can_go_back());
        assert!(!nav.can_go_forward());

        // Go back to B
        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        assert!(nav.can_go_back());
        assert!(nav.can_go_forward());

        // Go back to A
        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\a")
        );
        assert!(!nav.can_go_back());
        assert!(nav.can_go_forward());

        // Go forward to B
        nav.go_forward().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );

        // New path from B should truncate forward history (C)
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\d")))
            .unwrap();
        assert!(!nav.can_go_forward());

        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        // C should be gone, next forward should be D
        nav.go_forward().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\d")
        );
    }

    // ─── ストリーミング初回バッチでの早期確定 (#557) ──────────────────────────

    /// `list_for_request` の初回バッチにのみ `NavCommit` が同梱され、`begin_navigation`
    /// による早期確定 → 完了時 `commit_navigation` 省略が二重 push にならないこと。
    #[test]
    fn test_streaming_first_batch_commit_no_double_push() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        let req = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();

        // 列挙し、初回バッチで渡る NavCommit を捕捉する。
        let captured: std::cell::RefCell<Vec<Option<NavCommit>>> =
            std::cell::RefCell::new(Vec::new());
        let on_batch =
            |_items: Vec<FileItem>, commit: Option<NavCommit>| captured.borrow_mut().push(commit);
        let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();

        // 初回バッチにのみ NavCommit が載る。
        let captured = captured.into_inner();
        assert!(!captured.is_empty());
        assert!(captured[0].is_some(), "初回バッチに NavCommit が無い");
        assert!(
            captured[1..].iter().all(Option::is_none),
            "後続バッチに NavCommit が載っている"
        );

        // 初回バッチ相当の早期確定。current_path が遷移先 B へ進む。
        nav.begin_navigation(captured.into_iter().next().unwrap().unwrap());
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        let (_, idx_after_begin) = nav.get_history();

        // 完了時は早期確定済みのため commit_navigation を呼ばない（UI 側の早期確定経路）。
        // 履歴 index が二重 push で進んでいないことを確認する。
        let _ = prepared; // items は描画用。ここでは履歴の整合のみ検証。
        let (history, idx) = nav.get_history();
        assert_eq!(idx, idx_after_begin);
        assert_eq!(
            history.last().unwrap().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        assert!(!nav.can_go_forward());
    }

    /// 早期確定（Back）後も履歴 index が正しく一手戻ること。
    #[test]
    fn test_streaming_first_batch_commit_back() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        assert!(nav.can_go_back());

        let req = nav.prepare_go_back().unwrap();
        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        nav.begin_navigation(NavCommit {
            path: prepared.path,
            fs: prepared.fs,
            kind: prepared.kind,
            target_name: prepared.target_name,
        });

        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\a")
        );
        assert!(!nav.can_go_back());
        assert!(nav.can_go_forward());
    }

    // ─── 履歴の任意位置へのジャンプ (#1389) ────────────────────────────────

    /// `prepare_go_history` は `Jump` を返し、確定しても `Push` と違って先の履歴を
    /// 切り捨てない（`can_go_forward` が立ったまま・stack 長も不変）。
    #[test]
    fn prepare_go_history_yields_jump_and_commit_keeps_forward_entries() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\a", "C:\\b", "C:\\c", "C:\\d",
        ]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\c")))
            .unwrap();
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\d")))
            .unwrap();

        let req = nav.prepare_go_history(0).unwrap();
        assert_eq!(req.kind, NavKind::Jump(0));

        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        nav.begin_navigation(NavCommit {
            path: prepared.path,
            fs: prepared.fs,
            kind: prepared.kind,
            target_name: prepared.target_name,
        });

        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\a")
        );
        assert!(!nav.can_go_back());
        assert!(nav.can_go_forward());
        assert_eq!(nav.get_history().0.len(), 4);
    }

    /// 現在位置と同じ index、または範囲外への `prepare_go_history` は `prepare_refresh`
    /// （`Replace`）へフォールバックする（`prepare_go_back` の `None` 分岐と同じ扱い）。
    #[test]
    fn prepare_go_history_to_current_or_out_of_range_falls_back_to_refresh() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();

        let req = nav.prepare_go_history(1).unwrap();
        assert_eq!(req.kind, NavKind::Replace);

        let req = nav.prepare_go_history(9).unwrap();
        assert_eq!(req.kind, NavKind::Replace);
    }

    // ─── 新規タブの初回列挙 (#2013) ────────────────────────────────────────

    /// 新規タブの初回列挙（`Settle`）は `Tab::new` が仮置きした 1 件を置き換え、「戻る」を
    /// 立てない。対照として同じ流れを `Push`（`prepare_set_path`）で流すと同じ場所が 2 件重なる
    /// ——これが #2013 の症状で、`Settle` を `Push` へ戻す退行はここで落ちる。
    #[test]
    fn settle_replaces_the_provisional_entry_instead_of_pushing() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let expected = VirtualPath::from_physical(PathBuf::from("C:\\a"));

        // 対照: Push だと [C:\a, C:\a] になって戻れてしまう。
        let mut pushed = make_navigator(fs.clone(), "C:\\a", vec![]);
        let req = pushed.prepare_set_path(expected.clone()).unwrap();
        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        pushed.commit_navigation(prepared);
        assert!(
            pushed.can_go_back(),
            "対照が成立していない（Push で同じ場所が重ならない）"
        );

        let mut nav = make_navigator(fs, "C:\\a", vec![]);
        let req = nav.prepare_settle().unwrap();
        assert_eq!(req.kind, NavKind::Settle);

        // 初回バッチの NavCommit で早期確定する（ストリーミングの本番経路）。
        let captured: std::cell::RefCell<Vec<Option<NavCommit>>> =
            std::cell::RefCell::new(Vec::new());
        let on_batch =
            |_items: Vec<FileItem>, commit: Option<NavCommit>| captured.borrow_mut().push(commit);
        let _ = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();
        let first_commit = captured
            .into_inner()
            .into_iter()
            .next()
            .flatten()
            .expect("初回バッチに NavCommit が無い");
        nav.begin_navigation(first_commit);

        assert_eq!(nav.get_current_path(), &expected);
        assert!(
            !nav.can_go_back(),
            "開いた直後の新規タブに戻れる場所があってはいけない"
        );
        assert!(!nav.can_go_forward());
        let (history, index) = nav.get_history();
        assert_eq!(history, &[expected]);
        assert_eq!(index, 0);
    }

    /// `Settle` は `Push` と同じくパスを正規化する（`Replace` は素通し）。IPC（argv）から届いた
    /// 綴りが現在地に残らないための条件で、`Settle` を `Replace` へ倒す退行はここで落ちる。
    #[test]
    fn settle_normalizes_the_path_like_push() {
        use std::path::Path;

        /// `canonicalize_path` が常に実表記（大文字）を返す FS。
        struct UpperCaseFs;
        impl FileSystem for UpperCaseFs {
            fn list_directory(
                &self,
                _path: &Path,
                sink: &mut dyn ListingSink,
                _cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                sink.push_batch(vec![]);
                Ok(())
            }
            fn canonicalize_path(&self, path: &Path) -> PathBuf {
                PathBuf::from(path.to_string_lossy().to_uppercase())
            }
            fn exists(&self, _: &Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        let fs: Arc<dyn FileSystem> = Arc::new(UpperCaseFs);
        let typed = VirtualPath::from_physical(PathBuf::from("c:\\home"));
        let canonical = VirtualPath::from_physical(PathBuf::from("C:\\HOME"));
        let request = |kind: NavKind| NavigationRequest {
            path: typed.clone(),
            fs: fs.clone(),
            kind,
            target_name: None,
            visibility: VisibilitySource::default(),
        };

        // 対照: Replace は正規化しない。
        let prepared = Navigator::list_for_request(&request(NavKind::Replace), None, None).unwrap();
        assert_eq!(
            prepared.path, typed,
            "対照が成立していない（Replace が正規化した）"
        );

        // Settle は完了時の PreparedListing.path も初回バッチの NavCommit.path も正規化後。
        let captured: std::cell::RefCell<Vec<Option<NavCommit>>> =
            std::cell::RefCell::new(Vec::new());
        let on_batch =
            |_items: Vec<FileItem>, commit: Option<NavCommit>| captured.borrow_mut().push(commit);
        let prepared =
            Navigator::list_for_request(&request(NavKind::Settle), None, Some(&on_batch)).unwrap();
        assert_eq!(prepared.path, canonical, "Settle が正規化を通っていない");
        let first_commit = captured
            .into_inner()
            .into_iter()
            .next()
            .flatten()
            .expect("初回バッチに NavCommit が無い");
        assert_eq!(
            first_commit.path, canonical,
            "初回バッチの確定パスが正規化前のまま"
        );
    }

    /// 実表記が `C:\tmp\Src` の 1 フォルダーだけを持つ FS（#2260）。`canonicalize_path` は
    /// 大文字小文字を問わずこのフォルダーを実表記へ直し、`list_directory` は**渡されたパスを
    /// 記録して**、実 FS と同じく `dir.join(name)` で項目のパスを組む。中身は通常の `a.txt` と
    /// 隠し属性の `h.txt`（#2265）。
    struct ActualCaseFs {
        listed: std::sync::Mutex<Vec<PathBuf>>,
    }
    impl ActualCaseFs {
        const ACTUAL: &'static str = r"C:\tmp\Src";
        /// `ACTUAL` の 8.3 短縮名。大小を畳んでも `ACTUAL` と一致しない表記（#2302 で
        /// 場所ごとの設定の照合が大小を畳むようになったため、補正の要否を見る対照に使う）。
        const SHORT: &'static str = r"C:\tmp\SRC~1";
        fn new() -> Self {
            Self {
                listed: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn listed(&self) -> Vec<PathBuf> {
            self.listed.lock().unwrap().clone()
        }
    }
    impl FileSystem for ActualCaseFs {
        fn list_directory(
            &self,
            path: &std::path::Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.listed.lock().unwrap().push(path.to_path_buf());
            let item = |name: &str, attrs: u32| {
                FileItem::new(
                    name.into(),
                    path.join(name),
                    crate::domain::file_system::FileType::File,
                    0,
                    None,
                    attrs,
                )
            };
            // 0x2 = FILE_ATTRIBUTE_HIDDEN
            sink.push_batch(vec![item("a.txt", 0), item("h.txt", 0x2)]);
            Ok(())
        }
        fn canonicalize_path(&self, path: &std::path::Path) -> PathBuf {
            let s = path.to_string_lossy();
            if s.eq_ignore_ascii_case(Self::ACTUAL) || s.eq_ignore_ascii_case(Self::SHORT) {
                PathBuf::from(Self::ACTUAL)
            } else {
                path.to_path_buf()
            }
        }
        fn exists(&self, _: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    /// Push / Settle は**実表記へ直したパスで列挙する**（#2260）。入力どおりの表記で列挙すると、
    /// その 1 回の一覧だけ項目のパスが現在パスと大文字小文字で食い違い、F5 のマーク復元が
    /// 全件外れる（実機で確認）。
    ///
    /// 落ちる条件: 列挙に `req.path`（入力どおり）を渡す退行。項目の親と確定パスが一致しない。
    #[test]
    fn push_and_settle_list_with_the_canonical_path() {
        let typed = VirtualPath::from_physical(PathBuf::from(r"C:\TMP\SRC"));
        let actual = PathBuf::from(ActualCaseFs::ACTUAL);
        for kind in [NavKind::Push, NavKind::Settle] {
            let fs = Arc::new(ActualCaseFs::new());
            let req = NavigationRequest {
                path: typed.clone(),
                fs: fs.clone(),
                kind,
                target_name: None,
                visibility: VisibilitySource::default(),
            };
            let captured: std::cell::RefCell<Vec<(Vec<FileItem>, Option<NavCommit>)>> =
                std::cell::RefCell::new(Vec::new());
            let on_batch = |items: Vec<FileItem>, commit: Option<NavCommit>| {
                captured.borrow_mut().push((items, commit))
            };
            let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();

            assert_eq!(
                fs.listed(),
                vec![actual.clone()],
                "{kind:?}: 列挙が入力どおりの表記"
            );
            assert_eq!(prepared.path, VirtualPath::Physical(actual.clone()));
            for item in &prepared.items {
                assert_eq!(
                    item.path.parent(),
                    Some(actual.as_path()),
                    "{kind:?}: 完了時の項目のパスが現在パスと食い違う"
                );
            }
            // 逐次表示の初回バッチも同じ表記（こちらが先に一覧へ出る）。
            let (first_items, first_commit) = captured.into_inner().into_iter().next().unwrap();
            assert_eq!(
                first_commit.expect("初回バッチに NavCommit が無い").path,
                VirtualPath::Physical(actual.clone())
            );
            assert_eq!(first_items[0].path, actual.join("a.txt"), "{kind:?}");
        }

        // 対照: Replace は現在パス（正規化済みが前提）をそのまま列挙する。
        let fs = Arc::new(ActualCaseFs::new());
        let req = NavigationRequest {
            path: typed.clone(),
            fs: fs.clone(),
            kind: NavKind::Replace,
            target_name: None,
            visibility: VisibilitySource::default(),
        };
        Navigator::list_for_request(&req, None, None).unwrap();
        assert_eq!(
            fs.listed(),
            vec![PathBuf::from(r"C:\TMP\SRC")],
            "対照が成立していない（Replace が正規化した）"
        );
    }

    /// 到達不能と判定された共有は列挙へ進まず `NetworkUnreachable` で即座に失敗する（#1376）。
    /// 判定できない（Unknown）ときは従来どおり列挙する。
    #[test]
    fn list_for_request_fails_fast_when_unreachable() {
        use crate::infrastructure::network_reachability::{Reachability, with_probe_override};
        let unc = r"\\10.255.255.1\share";
        for kind in [NavKind::Push, NavKind::Replace, NavKind::Settle] {
            let fs = Arc::new(MockFileSystem::new(vec![unc]));
            let req = NavigationRequest {
                path: VirtualPath::from_physical(PathBuf::from(unc)),
                fs: fs.clone(),
                kind,
                target_name: None,
                visibility: VisibilitySource::default(),
            };
            let err = with_probe_override(
                |_| Reachability::Unreachable,
                || Navigator::list_for_request(&req, None, None),
            )
            .err()
            .expect("到達不能なら失敗する");
            assert!(
                matches!(&err, AppError::NetworkUnreachable { server } if server == "10.255.255.1"),
                "{kind:?}: {err:?}"
            );
            assert!(
                fs.get_calls().is_empty(),
                "{kind:?}: 列挙へ進んではならない"
            );

            // 対照: Unknown は従来どおり列挙される。
            with_probe_override(
                |_| Reachability::Unknown,
                || Navigator::list_for_request(&req, None, None),
            )
            .unwrap();
            assert!(
                fs.get_calls()
                    .contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                        unc
                    ))),
                "{kind:?}: Unknown では列挙される"
            );
        }
    }

    /// `folder_views` の `show_hidden = true` を `url` のフォルダーにだけ持つ設定。
    fn config_showing_hidden_in(url: &str) -> Arc<crate::domain::config::AppConfig> {
        let mut config = crate::domain::config::AppConfig::default();
        config.set_folder_show_hidden(url.to_string(), true);
        Arc::new(config)
    }

    /// Push / Settle はフォルダー別の「隠しファイルを表示」を**実表記へ直したパスで**引く
    /// （#2265）。入力どおりの表記で引くと、表記は直って確定するのにその 1 回の一覧だけ設定が
    /// 外れる（実機で `C:\TMP\NFCS60` → 1 項目・F5 で 2 項目）。
    ///
    /// 入力は 8.3 短縮名にしてある。#2302 で `folder_views` の照合が大小を畳むようになり、
    /// 大小違いの入力ではこの退行が表に出なくなった。短縮名は畳んでも実表記と一致しない。
    ///
    /// 落ちる条件: フィルタを `req.path`（入力どおり）で確定する退行。最終 `items` と逐次
    /// バッチの両方を見る（逐次バッチが先に一覧へ出る）。
    #[test]
    fn push_and_settle_resolve_folder_show_hidden_with_the_canonical_path() {
        let typed = VirtualPath::from_physical(PathBuf::from(ActualCaseFs::SHORT));
        let actual_url =
            VirtualPath::from_physical(PathBuf::from(ActualCaseFs::ACTUAL)).to_canonical_url();
        assert!(
            !crate::domain::virtual_path::same_location(&typed.to_canonical_url(), &actual_url),
            "前提: 入力表記の URL では設定が引けない"
        );
        let source = VisibilitySource {
            config: Some(config_showing_hidden_in(&actual_url)),
            ..Default::default()
        };
        let names = |items: &[FileItem]| items.iter().map(|i| i.name.clone()).collect::<Vec<_>>();

        for kind in [NavKind::Push, NavKind::Settle] {
            let req = NavigationRequest {
                path: typed.clone(),
                fs: Arc::new(ActualCaseFs::new()),
                kind,
                target_name: None,
                visibility: source.clone(),
            };
            let streamed: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
            let on_batch = |items: Vec<FileItem>, _c: Option<NavCommit>| {
                streamed.borrow_mut().extend(names(&items));
            };
            let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();
            assert_eq!(
                names(&prepared.items),
                vec!["a.txt", "h.txt"],
                "{kind:?}: 完了時の一覧でフォルダー別の設定が外れた"
            );
            assert_eq!(
                streamed.into_inner(),
                vec!["a.txt", "h.txt"],
                "{kind:?}: 逐次バッチでフォルダー別の設定が外れた"
            );
        }

        // 対照: Replace は表記を直さないので、入力どおりの表記では設定が引けない。
        let req = NavigationRequest {
            path: typed.clone(),
            fs: Arc::new(ActualCaseFs::new()),
            kind: NavKind::Replace,
            target_name: None,
            visibility: source,
        };
        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        assert_eq!(
            names(&prepared.items),
            vec!["a.txt"],
            "対照が成立していない（Replace で設定が引けた）"
        );
    }

    /// 同期の `set_path` も実表記へ直したパスで列挙する（#2260）。落ちる条件は上と同じ。
    #[test]
    fn set_path_lists_with_the_canonical_path() {
        let fs = Arc::new(ActualCaseFs::new());
        let mut nav = make_navigator(fs.clone(), r"C:\tmp", vec![]);
        let actual = PathBuf::from(ActualCaseFs::ACTUAL);

        let items = nav
            .set_path(VirtualPath::from_physical(PathBuf::from(r"C:\TMP\SRC")))
            .unwrap();

        assert_eq!(fs.listed(), vec![actual.clone()], "列挙が入力どおりの表記");
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(actual.clone())
        );
        assert_eq!(items[0].path, actual.join("a.txt"));
    }

    /// 列挙スキャンの途中で `cancel` が立った場合、`list_for_request` は確定結果
    /// (`PreparedListing`) を生成せず `OperationCancelled` を返して中断すること (#557 / #533)。
    ///
    /// 初回バッチは `on_batch` へ届く（UI では逐次表示され得る）が、確定は返らない。その
    /// 「先に届いた初回バッチ」を旧ジョブの遅延到着として捨てるのが presentation 層の
    /// `job_id` ガード（`pane_controller` 側テスト参照）であり、本テストはその前段として
    /// 「ワーカーは部分状態を確定させない」ことを保証する。
    #[test]
    fn test_list_for_request_cancel_mid_listing_yields_no_prepared() {
        use crate::domain::file_system::FileType;
        use std::path::Path;
        use std::sync::atomic::Ordering;

        // 初回バッチを push した直後にキャンセル判定で中断する最小 FS。実 FS の
        // `list_directory` がバッチ境界でキャンセルを検出して `OperationCancelled` を
        // 返す挙動を模す（`MockFileSystem` は cancel を無視するため別途用意する）。
        struct CancelMidListingFs {
            first_batch: Vec<FileItem>,
        }
        impl FileSystem for CancelMidListingFs {
            fn list_directory(
                &self,
                _path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                // 初回バッチは到着させる（逐次表示相当）。
                sink.push_batch(self.first_batch.clone());
                // バッチ境界でキャンセルを検出 → 残りを列挙せず中断する。
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }
                Ok(())
            }
            fn exists(&self, _: &Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        let first_batch = vec![FileItem::new(
            "early.txt".into(),
            PathBuf::from("C:\\big\\early.txt"),
            FileType::File,
            0,
            None,
            0,
        )];
        let fs: Arc<dyn FileSystem> = Arc::new(CancelMidListingFs {
            first_batch: first_batch.clone(),
        });
        // Replace 種別なら Push の正規化経路を避け、`req.path` をそのまま列挙する。
        let req = NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from("C:\\big")),
            fs: fs.clone(),
            kind: NavKind::Replace,
            target_name: None,
            visibility: VisibilitySource::default(),
        };

        // 列挙開始前からキャンセル済み（新ナビゲーションで旧ジョブがキャンセルされた状況）。
        let cancel = AtomicBool::new(true);
        let captured: std::cell::RefCell<Vec<Vec<FileItem>>> = std::cell::RefCell::new(Vec::new());
        let on_batch =
            |items: Vec<FileItem>, _commit: Option<NavCommit>| captured.borrow_mut().push(items);

        let result = Navigator::list_for_request(&req, Some(&cancel), Some(&on_batch));

        // 確定結果は生成されない（部分状態を残さず中断）。
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "キャンセル時は OperationCancelled を返すべき"
        );
        // 初回バッチは on_batch へ届いていた（＝列挙途中で中断された）。
        let captured = captured.into_inner();
        assert_eq!(captured.len(), 1, "初回バッチのみ届くはず");
        let names: Vec<_> = captured[0].iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["early.txt"]);
    }

    /// `list_for_request` がワーカー側で `sort_in_display_order` 済みの items を返すこと（#540
    /// Phase 2b / Design A）。UI スレッドでの再整列を省くため、ここで整列が保証される必要がある。
    #[test]
    fn test_list_for_request_returns_sorted_items() {
        use crate::domain::file_system::FileType;
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        // FindFirstFileW 風の未整列（ディレクトリ・ファイル混在）な列挙結果を仕込む。
        let unsorted = vec![
            FileItem::new(
                "zebra.txt".into(),
                PathBuf::from("C:\\dir\\zebra.txt"),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "Apple.txt".into(),
                PathBuf::from("C:\\dir\\Apple.txt"),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "sub".into(),
                PathBuf::from("C:\\dir\\sub"),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ];
        fs.set_directory_listing(PathBuf::from("C:\\dir"), unsorted);

        let mut nav = make_navigator(fs, "C:\\dir", vec![]);
        let req = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
            .unwrap();
        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
        // ディレクトリ優先 → ファイル名 case-insensitive 昇順。
        assert_eq!(names, vec!["sub", "Apple.txt", "zebra.txt"]);
    }

    /// 整列に使った自然順モード（#1357）を `PreparedListing.sorted_natural` で持ち帰る。
    ///
    /// ワーカーがここで整列してから UI がモデルを作るまでの間に設定が切り替わり得るので、
    /// UI 側はこの値と受け取り時点の設定を突き合わせて再整列の要否を決める。値が
    /// 「整列に実際に使ったモード」でないと突き合わせが成立しない。
    #[test]
    fn test_list_for_request_reports_the_natural_sort_mode_it_used() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::domain::file_system::FileType;
        let mk = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                0,
            )
        };
        for natural in [false, true] {
            let _guard = NaturalSortGuard::set(natural);
            let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
            fs.set_directory_listing(
                PathBuf::from("C:\\dir"),
                vec![mk("img10.png"), mk("img2.png"), mk("img1.png")],
            );
            let mut nav = make_navigator(fs, "C:\\dir", vec![]);
            let req = nav
                .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
                .unwrap();
            let prepared = Navigator::list_for_request(&req, None, None).unwrap();
            assert_eq!(prepared.sorted_natural, Some(natural));
            let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
            let expected = if natural {
                vec!["img1.png", "img2.png", "img10.png"]
            } else {
                vec!["img1.png", "img10.png", "img2.png"]
            };
            assert_eq!(names, expected, "natural={natural}");
        }
    }

    /// `NavigationRequest.visibility` のフォルダー別 `show_hidden` を反映して `StreamingSink` が隠しファイル
    /// （`FILE_ATTRIBUTE_HIDDEN == 0x2`）を除外/表示すること（#835）。最終 `items` と
    /// ストリーミング逐次バッチの双方でフィルターが一致することも確認する。
    #[test]
    fn test_list_for_request_filters_hidden_by_show_hidden_flag() {
        use crate::domain::file_system::FileType;
        const HIDDEN: u32 = 0x2;
        let mk = |name: &str, attrs: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                attrs,
            )
        };
        let make_fs = || {
            let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
            fs.set_directory_listing(
                PathBuf::from("C:\\dir"),
                vec![mk("visible.txt", 0), mk("secret.txt", HIDDEN)],
            );
            fs
        };

        // 設定なし（show_hidden = false）: 隠し項目は最終 items からも逐次バッチからも落ちる。
        {
            let mut nav = make_navigator(make_fs(), "C:\\dir", vec![]);
            let req = nav
                .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
                .unwrap();
            let streamed: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
            let on_batch = |items: Vec<FileItem>, _c: Option<NavCommit>| {
                streamed
                    .borrow_mut()
                    .extend(items.into_iter().map(|i| i.name));
            };
            let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();
            let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
            assert!(names.contains(&"visible.txt".to_string()));
            assert!(
                !names.contains(&"secret.txt".to_string()),
                "非表示時は隠し項目を最終 items から除外する"
            );
            let streamed = streamed.into_inner();
            assert!(streamed.contains(&"visible.txt".to_string()));
            assert!(
                !streamed.contains(&"secret.txt".to_string()),
                "非表示時は隠し項目を逐次バッチからも除外する"
            );
        }

        // フォルダー別 show_hidden = true: 隠し項目も表示する。
        {
            let mut nav = make_navigator(make_fs(), "C:\\dir", vec![]);
            let mut req = nav
                .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
                .unwrap();
            let url = VirtualPath::from_physical(PathBuf::from("C:\\dir")).to_canonical_url();
            req.visibility.config = Some(config_showing_hidden_in(&url));
            let prepared = Navigator::list_for_request(&req, None, None).unwrap();
            let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
            assert!(names.contains(&"visible.txt".to_string()));
            assert!(
                names.contains(&"secret.txt".to_string()),
                "表示時は隠し項目も含める"
            );
        }
    }

    /// `NavigationRequest.visibility.hide`（#1457）が最終 `items` と逐次バッチの両方から
    /// 一致項目を落とすこと。`test_list_for_request_filters_hidden_by_show_hidden_flag`
    /// と同型で、隠し属性ではなく常時非表示パターンを検証する。
    #[test]
    fn test_list_for_request_hides_global_patterns_in_batches_and_final_items() {
        use crate::domain::file_system::FileType;
        use crate::domain::name_matcher::NameMatcher;
        let mk = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                0,
            )
        };
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        fs.set_directory_listing(
            PathBuf::from("C:\\dir"),
            vec![mk("visible.txt"), mk("Thumbs.db"), mk("desktop.ini")],
        );

        let mut nav = make_navigator(fs, "C:\\dir", vec![]);
        let mut req = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
            .unwrap();
        req.visibility.hide = Some(Arc::new(
            NameMatcher::parse_masks("thumbs.db;desktop.ini").unwrap(),
        ));
        let streamed: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
        let on_batch = |items: Vec<FileItem>, _c: Option<NavCommit>| {
            streamed
                .borrow_mut()
                .extend(items.into_iter().map(|i| i.name));
        };
        let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();
        let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
        assert_eq!(names, vec!["visible.txt".to_string()]);
        let streamed = streamed.into_inner();
        assert_eq!(streamed, vec!["visible.txt".to_string()]);
    }

    /// `sink.visibility()` を記録する FS。降下を絞る再帰列挙（検索・平坦化、#2338）が
    /// `list_directory` の中でこれを引けることを確かめるためのモック。
    struct VisibilityRecordingFs {
        recorded: std::sync::Mutex<Option<bool>>,
        items: Vec<FileItem>,
    }
    impl FileSystem for VisibilityRecordingFs {
        fn list_directory(
            &self,
            _path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            *self.recorded.lock().unwrap() = Some(sink.visibility().is_some());
            sink.push_batch(self.items.clone());
            Ok(())
        }
        fn exists(&self, _: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    /// `list_for_request` が組む `StreamingSink` は `sink.visibility()` で規則を返す。
    ///
    /// 落ちる条件: `StreamingSink::visibility` を実装し忘れて既定の `None` のままになる
    /// ——再帰する列挙（検索・平坦化、#2338）が降下を絞る規則を FS 側から取れなくなる。
    #[test]
    fn list_for_request_hands_the_visibility_to_the_sink() {
        use crate::domain::file_system::FileType;
        const HIDDEN: u32 = 0x2;
        let mk = |name: &str, attrs: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                attrs,
            )
        };
        let recording = Arc::new(VisibilityRecordingFs {
            recorded: std::sync::Mutex::new(None),
            items: vec![mk("visible.txt", 0), mk("secret.txt", HIDDEN)],
        });
        let fs: Arc<dyn FileSystem> = recording.clone();
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);
        let req = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
            .unwrap();

        let prepared = Navigator::list_for_request(&req, None, None).unwrap();

        assert_eq!(
            *recording.recorded.lock().unwrap(),
            Some(true),
            "sink.visibility() は None ではなく規則を返すはず"
        );
        let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
        assert!(names.contains(&"visible.txt".to_string()));
        assert!(
            !names.contains(&"secret.txt".to_string()),
            "既定の show_hidden=false で隠し項目は落ちる"
        );
    }

    /// `list_current_visible` も `list_for_request` と同じく規則を sink 経由で FS へ渡し、
    /// 結果からも隠し属性行を落とす。
    ///
    /// 落ちる条件: `list_current_visible` が規則を渡さない `VecSink` 相当のまま列挙する、
    /// または `admits` の retain を省いて隠し行が残る。
    #[test]
    fn list_current_visible_hands_the_visibility_and_filters_rows() {
        use crate::domain::file_system::FileType;
        const HIDDEN: u32 = 0x2;
        let mk = |name: &str, attrs: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                attrs,
            )
        };
        let recording = Arc::new(VisibilityRecordingFs {
            recorded: std::sync::Mutex::new(None),
            items: vec![mk("visible.txt", 0), mk("secret.txt", HIDDEN)],
        });
        let fs: Arc<dyn FileSystem> = recording.clone();
        let nav = make_navigator(fs, "C:\\dir", vec![]);

        let items = nav
            .list_current_visible(VisibilityFilter::default())
            .unwrap();

        assert_eq!(
            *recording.recorded.lock().unwrap(),
            Some(true),
            "sink.visibility() は None ではなく規則を返すはず"
        );
        let names: Vec<_> = items.iter().map(|i| i.name.clone()).collect();
        assert!(names.contains(&"visible.txt".to_string()));
        assert!(
            !names.contains(&"secret.txt".to_string()),
            "既定の show_hidden=false で隠し項目は落ちる"
        );
    }

    /// 共有リンク（/:f:/s/ 等）の Push で、`list_directory` がキャッシュを埋めた後に
    /// 正規 URL へ解決され、初回バッチ `NavCommit.path`（#557 早期確定経路）と
    /// `PreparedListing.path`（完了時 commit 経路）の両方が生 URL でなく正規 URL に
    /// なること (#772)。修正前は列挙前に解決していたためキャッシュ空 → 生 URL に
    /// フォールバックし、アドレスバー/タブに ID が表示されていた。
    #[test]
    fn test_list_for_request_sharing_url_resolved_after_listing() {
        use crate::domain::file_system::FileType;
        use std::path::Path;
        use std::sync::atomic::Ordering;

        const SHARING_URL: &str = "https://contoso.sharepoint.com/:f:/s/Team/abc123";
        const CANONICAL_URL: &str =
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports";

        // `resolve_canonical_path` が「`list_directory` 呼出し後にのみ」解決を返す FS。
        // 実 Graph FS が `list_sharing_url_async` でキャッシュを埋めてから push_batch する
        // 挙動を模す（`MockFileSystem` は共有リンク解決を持たないため別途用意する）。
        struct SharingUrlFs {
            listed: AtomicBool,
        }
        impl FileSystem for SharingUrlFs {
            fn list_directory(
                &self,
                _path: &Path,
                sink: &mut dyn ListingSink,
                _cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                // 列挙でキャッシュが埋まる → 以後 resolve_canonical_path が Some を返す。
                self.listed.store(true, Ordering::SeqCst);
                sink.push_batch(vec![FileItem::new(
                    "child".into(),
                    PathBuf::from(format!("{}/child", CANONICAL_URL)),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )]);
                Ok(())
            }
            fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
                if self.listed.load(Ordering::SeqCst) && path.to_string_lossy() == SHARING_URL {
                    Some(PathBuf::from(CANONICAL_URL))
                } else {
                    None
                }
            }
            fn exists(&self, _: &Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        let fs: Arc<dyn FileSystem> = Arc::new(SharingUrlFs {
            listed: AtomicBool::new(false),
        });
        let req = NavigationRequest {
            path: VirtualPath::SharePoint {
                url: SHARING_URL.to_string(),
            },
            fs: fs.clone(),
            kind: NavKind::Push,
            target_name: None,
            visibility: VisibilitySource::default(),
        };

        // 初回バッチの NavCommit を捕捉する。
        let captured: std::cell::RefCell<Vec<Option<NavCommit>>> =
            std::cell::RefCell::new(Vec::new());
        let on_batch =
            |_items: Vec<FileItem>, commit: Option<NavCommit>| captured.borrow_mut().push(commit);
        let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();

        let expected = VirtualPath::from_string(CANONICAL_URL);

        // 完了時 commit_navigation 経路（非ストリーミング）が正規 URL。
        assert_eq!(
            prepared.path, expected,
            "PreparedListing.path が生の共有 URL のまま（ID 表示バグ）"
        );

        // 初回バッチ NavCommit.path（#557 begin_navigation 早期確定経路）も正規 URL。
        let captured = captured.into_inner();
        let first_commit = captured
            .first()
            .and_then(|c| c.clone())
            .expect("初回バッチに NavCommit が無い");
        assert_eq!(
            first_commit.path, expected,
            "初回バッチ NavCommit.path が生の共有 URL のまま（ID 表示バグ）"
        );
    }

    // --- 追加のエッジケーステスト ---

    #[test]
    fn test_enter_archive_transitions() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\data.zip"]));
        let mut nav = make_navigator(
            fs,
            "C:\\test",
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );

        // 1. アーカイブ内に移動 (ルート)
        let archive_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::from(""),
        };

        let result = nav.set_path(archive_path.clone());
        assert!(result.is_ok());
        assert_eq!(nav.get_current_path(), &archive_path);

        // 2. アーカイブから物理親ディレクトリに戻る (go_up)
        // C:\test\data.zip (Archive Root) -> C:\test (Physical)
        let result = nav.go_up();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_history_navigation_edge_cases() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        // 初期状態で戻る/進む
        assert!(!nav.can_go_back());
        assert!(!nav.can_go_forward());

        let result = nav.go_back();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\a"))
        );

        let result = nav.go_forward();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\a"))
        );
    }

    #[test]
    fn test_set_path_nonexistent_archive_internal() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));
        let mut nav = make_navigator(
            fs,
            "C:\\test",
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );

        let archive_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::from("nonexistent_folder"),
        };

        let result = nav.set_path(archive_path);
        assert!(result.is_err());
        // パスが変更されていないことを確認
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    /// **同じエンドポイントへ接続し直したタブは、場所も履歴も動かさず新しいインスタンスを
    /// 掴む**（#2877）。
    ///
    /// ホルダーは再登録で旧インスタンスを retire するので、掴んだままだと再列挙のたびに
    /// `FileSystemRetired` になる。`relocate_without_listing` と違って履歴に積まない——積むと
    /// 「戻る」が同じ場所を 1 回余計に踏み、進む側の履歴も切り捨てる。
    #[test]
    fn test_rebind_current_fs_takes_the_current_instance_without_touching_history() {
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let sftp_connections = SftpConnections::for_test();
        let mut nav = Navigator::new(
            local_fs.clone(),
            local_fs.clone(),
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            sftp_connections.clone(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            Vec::new(),
            VirtualPath::Physical(PathBuf::from("C:\\")),
        );
        let place = VirtualPath::from_string("sftp://nas.local/home/alice");
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        nav.set_current_path_for_test(place.clone());
        nav.set_current_fs_for_test(retired.clone());
        let (history_before, index_before) = {
            let (stack, index) = nav.get_history();
            (stack.to_vec(), index)
        };
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        sftp_connections.inject_for_test("nas.local", 22, current.clone());

        assert!(
            nav.rebind_current_fs(),
            "別インスタンスが返ったら差し替える"
        );

        assert!(Arc::ptr_eq(&nav.get_current_fs(), &current));
        assert_eq!(nav.get_current_path(), &place, "場所は動かさない");
        let (stack, index) = nav.get_history();
        assert_eq!(
            (stack, index),
            (history_before.as_slice(), index_before),
            "履歴は動かさない"
        );
        assert!(
            !nav.rebind_current_fs(),
            "既に現行のインスタンスを掴んでいれば何もしない"
        );
    }

    /// 現在地と履歴を書き換えても、`FileSystem` と履歴の位置は動かない（#2886）。
    #[test]
    fn test_rewrite_paths_rewrites_current_and_history_without_touching_the_fs() {
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut nav = Navigator::new(
            local_fs.clone(),
            local_fs.clone(),
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            Vec::new(),
            VirtualPath::Physical(PathBuf::from("C:\\")),
        );
        let before = VirtualPath::from_string("sftp://alice@nas.local/home/alice");
        let earlier = VirtualPath::from_string("sftp://alice@nas.local/");
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        nav.set_current_path_for_test(before.clone());
        nav.set_current_fs_for_test(fs.clone());
        assert!(nav.adopt_history(vec![earlier, before], 1));

        assert!(nav.rewrite_paths(|p| p.with_connection_user("bob")));

        let expected = VirtualPath::from_string("sftp://bob@nas.local/home/alice");
        assert_eq!(nav.get_current_path(), &expected);
        let (stack, index) = nav.get_history();
        assert_eq!(index, 1);
        assert_eq!(stack.len(), 2);
        assert_eq!(&stack[index], nav.get_current_path());
        assert_eq!(stack[0], VirtualPath::from_string("sftp://bob@nas.local/"));
        assert!(Arc::ptr_eq(&nav.get_current_fs(), &fs), "FS は動かさない");
        assert!(
            !nav.rewrite_paths(|p| p.with_connection_user("bob")),
            "既に同じユーザーなら何も変わらない"
        );
    }

    /// **アーカイブを開始パスにして生成したタブは、最初からアーカイブ FS を持つ**（#1199）。
    ///
    /// 生成時の解決へ「開始パスそのもの」を現在地として渡していたため、アーカイブの FS
    /// 再利用条件がパスだけで成立し、`local_fs` がそのまま `current_fs` になっていた。
    /// そのタブは以後アーカイブ内をローカル FS で見に行き、続く `set_path`（新規タブは必ず
    /// 通る）も同じ再利用条件で `local_fs` を使い回して失敗する——argv からアーカイブ内部の
    /// パスを渡すと「アーカイブ内にパスが存在しません」になっていた実体。
    #[test]
    fn test_new_with_archive_start_path_resolves_archive_fs() {
        let local_fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));
        let start_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::new(),
        };
        let mut nav = Navigator::new(
            local_fs.clone(),
            local_fs.clone(),
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
            start_path.clone(),
        );

        assert!(
            !Arc::ptr_eq(&nav.get_current_fs(), &local_fs),
            "アーカイブ内をローカル FS で見に行ってはいけない"
        );
        // 新規タブは生成の直後に同じパスへ `set_path` する（`open_path_in_new_tab`）。
        // ここが失敗すると一覧が出ずエラーダイアログになる。
        assert!(
            nav.set_path(start_path).is_ok(),
            "生成直後の同一パスへの set_path も通るべき"
        );
    }

    #[test]
    fn test_enter_archive_no_provider() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\data.unknown"]));
        let mut nav = make_navigator(
            fs,
            "C:\\test",
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );

        let archive_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(
                "C:\\test\\data.unknown",
            ))),
            internal_path: PathBuf::from(""),
        };

        let result = nav.set_path(archive_path);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("No provider found")
        );
    }

    #[test]
    fn test_navigator_normalization() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\subdir"]));
        let mut nav = make_navigator(fs, "C:\\test", vec![]);

        // Use a path with ".."
        let p = VirtualPath::Physical(PathBuf::from("C:\\test\\subdir\\.."));
        let result = nav.set_path(p);
        assert!(result.is_ok());

        // The current path should be normalized to "C:\test"
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_root_relative_resolution() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test"]));
        let mut nav = make_navigator(fs, "C:\\test", vec![]);

        // Navigate using root-relative path "\"
        let p = VirtualPath::Physical(PathBuf::from("\\"));
        let result = nav.set_path(p);
        assert!(result.is_ok());

        // Should be resolved to "C:\"
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\"))
        );
    }

    /// 履歴だけを受け取り、**現在地は動かさない**（#1993）。前身の `restore_history` は
    /// 現在地を `history[index]` へ移したうえで同期列挙まで走らせていた。
    ///
    /// 据える履歴の現在位置は現在地と同じ（`C:\b`）にしてある——複製はその不変条件が成り立つ
    /// 側から呼ぶので、崩した形で固定すると規約のほうがテストに合わせて緩む。
    #[test]
    fn adopt_history_takes_the_stack_without_moving_the_current_path() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b", "C:\\c"]));
        let mut nav = make_navigator(fs, "C:\\b", vec![]);

        let history = vec![
            VirtualPath::from_physical(PathBuf::from("C:\\a")),
            VirtualPath::from_physical(PathBuf::from("C:\\b")),
            VirtualPath::from_physical(PathBuf::from("C:\\c")),
        ];
        assert!(nav.adopt_history(history, 1));

        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\b")),
            "現在地は据え置き"
        );
        let (hist, idx) = nav.get_history();
        assert_eq!(hist.len(), 3);
        assert_eq!(idx, 1);
        // 前進先（`C:\c`）が残っていることまで見る。`push` で潰れると戻る側しか壊れない。
        assert!(nav.can_go_back());
        assert!(nav.can_go_forward());
    }

    #[test]
    fn test_sharepoint_not_authenticated() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let mut nav = make_navigator(fs, "C:\\", vec![]);

        let result = nav.set_path(VirtualPath::SharePoint {
            url: "example|Documents|subfolder".to_string(),
        });
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::SharePointError(_)));
    }

    #[test]
    fn test_shell_path_not_found() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]));
        let shell_fs = Arc::new(MockFileSystem::new(vec![]));
        let mut nav = Navigator::new(
            local_fs,
            shell_fs,
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        let result = nav.set_path(VirtualPath::Shell("::{unknown-guid}".to_string()));
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::PathNotFound(_)));
    }

    #[test]
    fn test_shell_path_found() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]));
        let shell_guid = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        let shell_fs = Arc::new(MockFileSystem::new(vec![shell_guid]));
        let mut nav = Navigator::new(
            local_fs,
            shell_fs,
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        let result = nav.set_path(VirtualPath::Shell(shell_guid.to_string()));
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Shell(shell_guid.to_string())
        );
    }

    #[test]
    fn test_go_back_when_list_fails() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs.clone(), "C:\\a", vec![]);

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();

        fs.set_error(PathBuf::from("C:\\a"), "simulated list error".to_string());

        let result = nav.go_back();
        assert!(result.is_err());
    }

    #[test]
    fn test_go_forward_when_list_fails() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs.clone(), "C:\\a", vec![]);

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        nav.go_back().unwrap();

        fs.set_error(PathBuf::from("C:\\b"), "simulated list error".to_string());

        let result = nav.go_forward();
        assert!(result.is_err());
    }

    #[test]
    fn adopt_history_rejects_out_of_range_index() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        let initial_path = nav.get_current_path().clone();
        let (initial_hist, initial_idx) = nav.get_history();
        let initial_hist = initial_hist.to_vec();

        assert!(!nav.adopt_history(vec![VirtualPath::from_physical(PathBuf::from("C:\\b"))], 5));

        assert_eq!(nav.get_current_path(), &initial_path);
        let (hist, idx) = nav.get_history();
        assert_eq!(hist, initial_hist.as_slice());
        assert_eq!(idx, initial_idx);
    }

    /// 現在地と食い違う履歴は受け取らない（#1993）。
    ///
    /// 据えてしまうと以後の「戻る」が現在地と無関係な場所へ飛ぶが、症状は履歴の 2 手目以降に
    /// しか出ないので、複製直後の状態を見るテストでは捕まらない。ここで入口を閉じておく。
    #[test]
    fn adopt_history_rejects_a_stack_whose_position_is_not_the_current_path() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        let initial_path = nav.get_current_path().clone();
        let (initial_hist, initial_idx) = nav.get_history();
        let initial_hist = initial_hist.to_vec();

        // `index` は範囲内だが、その位置が指すのは現在地（`C:\a`）ではなく `C:\b`。
        assert!(!nav.adopt_history(
            vec![
                VirtualPath::from_physical(PathBuf::from("C:\\a")),
                VirtualPath::from_physical(PathBuf::from("C:\\b")),
            ],
            1,
        ));

        assert_eq!(nav.get_current_path(), &initial_path);
        let (hist, idx) = nav.get_history();
        assert_eq!(hist, initial_hist.as_slice());
        assert_eq!(idx, initial_idx);
    }

    #[test]
    fn adopt_history_rejects_empty_history() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        let initial_path = nav.get_current_path().clone();
        let (initial_hist, initial_idx) = nav.get_history();
        let initial_hist = initial_hist.to_vec();

        assert!(!nav.adopt_history(vec![], 0));

        assert_eq!(nav.get_current_path(), &initial_path);
        let (hist, idx) = nav.get_history();
        assert_eq!(hist, initial_hist.as_slice());
        assert_eq!(idx, initial_idx);
    }

    // ─── OneDrive ナビゲーションテスト（Issue #71）──────────────────────────

    fn make_onedrive_nav() -> Navigator {
        make_navigator(Arc::new(MockFileSystem::new(vec!["C:\\"])), "C:\\", vec![])
    }

    #[test]
    fn test_resolve_fs_onedrive_personal() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        let listing_path = PathBuf::from(personal_url);
        use crate::domain::file_system::{FileItem, FileType};
        personal_fs.set_directory_listing(
            listing_path,
            vec![FileItem::new(
                "doc.txt".to_string(),
                PathBuf::from(format!("{}/doc.txt", personal_url)),
                FileType::File,
                100,
                None,
                0,
            )],
        );

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        let path = VirtualPath::from_string(personal_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "Consumer OneDrive への遷移が成功するべき: {:?}",
            result
        );
        assert!(
            matches!(nav.get_current_path(), VirtualPath::OneDrive { .. }),
            "current_path が OneDrive であるべき"
        );
    }

    #[test]
    fn test_resolve_fs_onedrive_personal_1drv_ms() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let sharing_url = "https://1drv.ms/f/c/351b05e83ae50a44/IgBECuU66AUbIIA1mgAAAAAAAe9dUUUP2AT_UFnPFiUliZY?e=kOJj2V";

        personal_fs.set_directory_listing(PathBuf::from(sharing_url), vec![]);

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        let path = VirtualPath::from_string(sharing_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "1drv.ms 共有リンクは personal FS へルーティングされるべき: {:?}",
            result
        );
    }

    #[test]
    fn test_resolve_fs_onedrive_business() {
        let business_fs = Arc::new(MockFileSystem::new(vec![]));
        let business_url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents";

        let listing_path = PathBuf::from(business_url);
        use crate::domain::file_system::{FileItem, FileType};
        business_fs.set_directory_listing(
            listing_path,
            vec![FileItem::new(
                "report.xlsx".to_string(),
                PathBuf::from(format!("{}/report.xlsx", business_url)),
                FileType::File,
                200,
                None,
                0,
            )],
        );

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_business_fs(business_fs.clone());

        let path = VirtualPath::from_string(business_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "Business OneDrive への遷移が成功するべき: {:?}",
            result
        );
        assert!(
            matches!(nav.get_current_path(), VirtualPath::OneDrive { .. }),
            "current_path が OneDrive であるべき"
        );
    }

    #[test]
    fn test_set_path_onedrive_switches_fs() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        personal_fs.set_directory_listing(PathBuf::from(personal_url), vec![]);

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        nav.set_path(VirtualPath::from_string(personal_url))
            .unwrap();

        let current_fs = nav.get_current_fs();
        let personal_dyn: Arc<dyn FileSystem> = personal_fs.clone();
        assert!(
            Arc::ptr_eq(&current_fs, &personal_dyn),
            "set_path 後は注入した OneDrive FS インスタンスが current_fs になるべき"
        );
    }

    #[test]
    fn test_list_directory_onedrive() {
        use crate::domain::file_system::{FileItem, FileType};

        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        let expected_items = vec![
            FileItem::new(
                "photo.jpg".to_string(),
                PathBuf::from(format!("{}/photo.jpg", personal_url)),
                FileType::File,
                500,
                None,
                0,
            ),
            FileItem::new(
                "backup".to_string(),
                PathBuf::from(format!("{}/backup", personal_url)),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ];
        personal_fs.set_directory_listing(PathBuf::from(personal_url), expected_items.clone());

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs);

        nav.set_path(VirtualPath::from_string(personal_url))
            .unwrap();

        let items = nav.list_current().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "photo.jpg");
        assert_eq!(items[1].name, "backup");
    }

    // ─── タブ名（`Navigator::get_display_name`）— #1791 ──────────────────────────

    /// 表示名を答えない FS。URL / ID 系クラウドの基盤（`RestCloudFileSystem` /
    /// `GraphFileSystem`）と同じ立場で、境界パスの綴りは表示名ではないので `None` を返す。
    struct NamelessFs;
    impl FileSystem for NamelessFs {
        fn list_directory(
            &self,
            _: &std::path::Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
        fn get_display_name(&self, _: &std::path::Path) -> Option<String> {
            None
        }
    }

    /// 自分で表示名を答える FS。シェル（COM 由来の `ごみ箱`）・検索・タグ集約と同じ立場で、
    /// **パスを見ても分からない名前**を供給できる唯一の側。
    struct NamedFs(&'static str);
    impl FileSystem for NamedFs {
        fn list_directory(
            &self,
            _: &std::path::Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
        fn get_display_name(&self, _: &std::path::Path) -> Option<String> {
            Some(self.0.to_string())
        }
    }

    /// `fs` を現在の FS、`path` を現在地として据えた Navigator を作る。タブ名はこの 2 つだけで
    /// 決まるので、列挙を通さずに合成そのものを見る。
    fn navigator_showing(fs: Arc<dyn FileSystem>, path: VirtualPath) -> Navigator {
        let mut nav = make_navigator(Arc::new(MockFileSystem::new(vec!["C:\\"])), "C:\\", vec![]);
        nav.current_fs = fs;
        nav.current_path = path;
        nav
    }

    /// #1791 の本体。Dropbox の FS 境界パスはセグメントがパーセントエンコードされているため、
    /// そこから名前を取るとタブだけが `%E6%97%A5%E6%9C%AC%E8%AA%9E` になる。アドレス欄・
    /// パンくずと**同じ綴り**が出ることを確かめる。
    #[test]
    fn dropbox_tab_name_is_decoded_like_the_address_bar() {
        for (url, expected) in [
            (
                "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E",
                "日本語",
            ),
            ("https://www.dropbox.com/home/My%20Work", "My Work"),
            ("https://www.dropbox.com/home", "Dropbox"),
        ] {
            let path = VirtualPath::Dropbox {
                url: url.to_string(),
            };
            let nav = navigator_showing(Arc::new(NamelessFs), path);
            assert_eq!(nav.get_display_name(), expected, "url = {url}");
        }
    }

    /// モックではなく**実物の Dropbox FS**で同じ合成を見る（モックの方が優しいと通ってしまう）。
    /// `get_display_name` は API を叩かないのでネットワークもトークンも要らない。
    #[test]
    fn dropbox_tab_name_is_decoded_with_the_real_filesystem() {
        use crate::domain::auth::ServiceType;
        use crate::infrastructure::dropbox_filesystem::DropboxFileSystem;
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;

        let fs: Arc<dyn FileSystem> = Arc::new(DropboxFileSystem::new(auth_service_with_token(
            "dummy_token",
            ServiceType::Dropbox,
        )));
        let nav = navigator_showing(
            fs,
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E".to_string(),
            },
        );
        assert_eq!(nav.get_display_name(), "日本語");
    }

    /// バリアント別の許可リストを外した回帰。OneDrive / SharePoint はもともと復号されていた
    /// （そこだけ `match` に載っていた）ので、実物の Graph FS で綴りが変わらないことを見る。
    #[test]
    fn onedrive_tab_name_stays_decoded_with_the_real_filesystem() {
        use crate::domain::auth::ServiceType;
        use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;

        let fs: Arc<dyn FileSystem> = Arc::new(OneDriveFileSystem::new(
            auth_service_with_token("dummy_token", ServiceType::OneDrivePersonal),
            OneDriveType::Personal,
        ));
        let nav = navigator_showing(
            fs,
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/root/Shared%20Documents".to_string(),
            },
        );
        assert_eq!(nav.get_display_name(), "Shared Documents");
    }

    /// FS が名前を答えられるなら、そちらが正。シェルの `ごみ箱` はパスを見ても導けない。
    #[test]
    fn the_filesystem_answer_wins_over_the_path() {
        let nav = navigator_showing(
            Arc::new(NamedFs("ごみ箱")),
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()),
        );
        assert_eq!(nav.get_display_name(), "ごみ箱");
    }

    /// 空文字列は「答えた」に数えない（名前の無いタブは場所を見失う）。次の供給元へ送る。
    #[test]
    fn an_empty_filesystem_answer_falls_through_to_the_path() {
        let nav = navigator_showing(
            Arc::new(NamedFs("")),
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E".to_string(),
            },
        );
        assert_eq!(nav.get_display_name(), "日本語");
    }

    /// フラット ID のクラウドは `to_fs_path()` が裸の id しか返さないので、名前はセグメント側から。
    /// 以前は Navigator の先頭に置いた 2 つの早期 return がこれを担っていた（#1791 で削除）。
    #[test]
    fn flat_id_cloud_tab_names_come_from_the_segments() {
        for (url, expected) in [
            ("gdrive://root:Google%20Drive/abc123:写真", "写真"),
            ("gdrive://", "Google Drive"),
            ("box://0:Box/98765:資料", "資料"),
            ("box://", "Box"),
            ("pcloud://d0:pCloud/d98765:資料", "資料"),
            ("pcloud://", "pCloud"),
        ] {
            let nav = navigator_showing(Arc::new(NamelessFs), VirtualPath::from_string(url));
            assert_eq!(nav.get_display_name(), expected, "url = {url}");
        }
    }

    /// フラット ID クラウドも**実物の FS**で見る。以前は Navigator の早期 return が FS を
    /// 迂回していたので、FS が黙る（`None` を返す）ことに寄りかかる形になった分をここで縛る
    /// ——迂回をやめた今、FS が裸の id を返せばタブ名は `abc123` に化ける。
    #[test]
    fn google_drive_tab_name_comes_from_the_segments_with_the_real_filesystem() {
        use crate::domain::auth::ServiceType;
        use crate::infrastructure::google_drive_filesystem::GoogleDriveFileSystem;
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;

        let fs: Arc<dyn FileSystem> = Arc::new(GoogleDriveFileSystem::new(
            auth_service_with_token("dummy_token", ServiceType::GoogleDrive),
        ));
        let nav = navigator_showing(
            fs,
            VirtualPath::from_string("gdrive://root:Google%20Drive/abc123:写真"),
        );
        assert_eq!(nav.get_display_name(), "写真");
    }

    /// id チェーンを全部失った状態（`segments` が空）はルート扱い（`is_root()` と同じ）。
    /// `file_name()` はここで `None` を返すので、名前を出すのは最後のアドレス欄表記
    /// （`address_bar_path()` が空の連結をルートラベルへ畳む）。以前 Navigator の早期 return が
    /// 持っていた `unwrap_or_else("Google Drive")` と同じ結果になることを縛る。
    #[test]
    fn flat_id_cloud_root_label_survives_empty_segments() {
        let gd = navigator_showing(
            Arc::new(NamelessFs),
            VirtualPath::GoogleDrive {
                segments: Vec::new(),
            },
        );
        assert_eq!(gd.get_display_name(), "Google Drive");

        let bx = navigator_showing(
            Arc::new(NamelessFs),
            VirtualPath::Box {
                segments: Vec::new(),
            },
        );
        assert_eq!(bx.get_display_name(), "Box");
    }

    /// 書庫を開いたときのタブ名は書庫のファイル名（`data.zip`）。書庫 FS が受け取るのは
    /// **内部パス**で、ルートではそれが空なので名前を出せない（`Path::new("").file_name()` は
    /// `None`）。以前はそこからアドレス欄表記へ直行していたため、タブにフルパス
    /// `C:\test\data.zip` が出ていた。パンくずの末尾（`VirtualPath::file_name()`）と揃う。
    #[test]
    fn archive_root_tab_name_is_the_archive_file_name() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\data.zip"]));
        let mut nav = make_navigator(
            fs,
            "C:\\test",
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );

        nav.set_path(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::from(""),
        })
        .unwrap();

        assert_eq!(nav.get_display_name(), "data.zip");
    }

    /// 接続型のサーバールート（`/`）は `Path::file_name()` が `None` なので、以前は URL 全体が
    /// タブ名になっていた。ドメインへ落ちる形になった副産物でホスト名が出る（#1791）。
    #[test]
    fn connection_filesystem_server_root_shows_the_host() {
        let path = VirtualPath::from_string("sftp://alice@example.com:22/");
        assert!(matches!(path, VirtualPath::Sftp { .. }), "path = {path:?}");
        let nav = navigator_showing(Arc::new(NamelessFs), path);
        assert_eq!(nav.get_display_name(), "example.com");
    }

    /// FS もパスも名前を出せないときだけアドレス欄表記へ落ちる。タグ集約の名前は定義表を
    /// 見られる FS の役目で、パスが持つのは安定 id（`t1`）だけ。
    #[test]
    fn without_any_name_the_tab_falls_back_to_the_address_bar_spelling() {
        let path = VirtualPath::TagQuery { id: "t1".into() };
        let nav = navigator_showing(Arc::new(NamelessFs), path);
        assert_eq!(nav.get_display_name(), "tag://t1");
    }

    // ─── ログイン・接続の前に復元されたタブ — #1802 ──────────────────────────

    /// 前回終了時に開いていた場所を開始パスにしてタブを作る（`left_tabs` の復元と同じ形）。
    /// 認証も接続プロファイルも無い状態なので、クラウド／接続型はすべて解決に失敗する。
    fn restored_tab(start: VirtualPath, local_fs: Arc<dyn FileSystem>) -> Navigator {
        restored_tab_with(start, local_fs, vec![])
    }

    fn restored_tab_with(
        start: VirtualPath,
        local_fs: Arc<dyn FileSystem>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Navigator {
        Navigator::new(
            local_fs.clone(),
            local_fs,
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            providers,
            start,
        )
    }

    fn dropbox_japanese() -> VirtualPath {
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E".to_string(),
        }
    }

    /// #1802 の本体。**未ログインのクラウド・未接続の接続型は、ローカル FS を掴んだまま
    /// 復元されてはいけない。**
    ///
    /// 掴んでいたのが `local_fs` だと、そのタブだけが別の場所を見に行く——タブ名は境界パスの
    /// 綴り（`%E6%97%A5%E6%9C%AC%E8%AA%9E`）になり、列挙は URL をローカルパスとして受けて
    /// Win32 の禁止文字（`:`）で落ちる。**「ログインしていない」にも「入力が URL だった」にも
    /// 触れないエラー**になるのが実害なので、3 つを対で見る: FS が別物でないこと・名前が
    /// アドレス欄と同じ綴りであること・失敗の理由がそのスキームのものであること。
    ///
    /// クラウド（URL 系 / フラット ID 系）と接続型を並べるのは、**解決の失敗が 1 経路**
    /// （`SchemeProvider::resolve` の `Err`）だから。1 つだけ直しても他が取り残される形の
    /// 修正になっていないことを、種別をまたいで固定する。
    #[test]
    fn a_tab_restored_before_login_does_not_grab_the_local_filesystem() {
        struct Case {
            label: &'static str,
            start: VirtualPath,
            expected_name: &'static str,
            is_expected_cause: fn(&AppError) -> bool,
        }
        let cases = vec![
            Case {
                label: "url 系クラウド（Dropbox）",
                start: dropbox_japanese(),
                expected_name: "日本語",
                is_expected_cause: |e| matches!(e, AppError::DropboxError(_)),
            },
            Case {
                label: "フラット id 系クラウド（Google Drive）",
                start: VirtualPath::from_string("gdrive://root:Google%20Drive/abc123:写真"),
                expected_name: "写真",
                is_expected_cause: |e| matches!(e, AppError::GoogleDriveError(_)),
            },
            Case {
                label: "接続型（SFTP）",
                start: VirtualPath::Sftp {
                    host: "nas.local".to_string(),
                    port: 22,
                    user: "alice".to_string(),
                    path: "/home/alice/docs".to_string(),
                },
                expected_name: "docs",
                is_expected_cause: |e| matches!(e, AppError::ConnectionNotRegistered(_)),
            },
        ];

        for Case {
            label,
            start,
            expected_name,
            is_expected_cause,
        } in cases
        {
            let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
            let nav = restored_tab(start, local_fs.clone());

            assert!(
                !Arc::ptr_eq(&nav.get_current_fs(), &local_fs),
                "{label}: ローカル FS を掴んだまま復元されている"
            );
            assert!(
                nav.get_current_fs().unresolved_cause().is_some(),
                "{label}: 未解決であることが FS 自身から分からない"
            );
            assert_eq!(
                nav.get_display_name(),
                expected_name,
                "{label}: タブ名がアドレス欄・パンくずと違う綴りになっている"
            );

            let err = nav.list_current().expect_err("未解決の場所は列挙できない");
            assert!(
                matches!(err, AppError::Unresolved(_)),
                "{label}: 解決を経ていないことが型に出ていない: {err:?}"
            );
            assert!(
                is_expected_cause(err.root_cause()),
                "{label}: 利用者の次の一手へ繋がらない理由になっている: {:?}",
                err.root_cause()
            );
        }
    }

    /// **タブを切り替えれば引き直す。** `activate_tab` → `refresh_pane` → `navigate_refresh` は
    /// [`Navigator::prepare_refresh`] を通るので、ここで引き直さないと未解決のタブは永久に
    /// 未解決のまま——ログインを済ませても、そのタブは復帰しない。
    #[test]
    fn refreshing_reresolves_a_tab_that_was_restored_before_login() {
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut nav = restored_tab(dropbox_japanese(), local_fs.clone());

        // 未ログインのままなら、再列挙の要求もローカルではなく埋め草を運ぶ。
        let before = nav.prepare_refresh();
        assert!(
            before.fs.unresolved_cause().is_some(),
            "未解決のままの再列挙がローカル FS を運んでいる"
        );

        // ログイン相当（スロットへ FS が入る）。
        let dropbox: Arc<dyn FileSystem> = Arc::new(NamelessFs);
        nav.inject_dropbox_fs(dropbox.clone());

        let after = nav.prepare_refresh();
        assert!(
            Arc::ptr_eq(&after.fs, &dropbox),
            "ログイン後の再列挙が本物の FS を引き直していない"
        );
    }

    /// 引き直すのは**未解決のときだけ**。
    ///
    /// **アーカイブで見る。** ローカルは `LocalSchemeProvider` が同じ `Arc` を返すので、
    /// 毎回引き直しても同一性が保たれてしまい、この規則を測れない（門番として素通しする）。
    /// アーカイブは「現在地が同じアーカイブなら作り直さない」再利用条件を持つ一方、
    /// `resolve_initial` は現在地を渡さない（#1199）ので**必ず開き直しになる**——解決済みの
    /// FS まで引き直す実装だと、再列挙のたびに書庫を開き直すことになる。
    #[test]
    fn refreshing_keeps_a_resolved_filesystem_as_is() {
        let local_fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));
        let start = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::new(),
        };
        let nav = restored_tab_with(
            start,
            local_fs,
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );
        let held = nav.get_current_fs();
        assert!(
            held.unresolved_cause().is_none(),
            "前提: アーカイブは解決できている"
        );

        assert!(
            Arc::ptr_eq(&nav.prepare_refresh().fs, &held),
            "解決済みの FS が再列挙のたびに作り直されている"
        );
    }

    /// **鍵を尋ねた後の再試行は、埋め草ではなく実際の書庫 FS で列挙できる**
    /// （PR#1807 レビュー P2）。
    ///
    /// 鍵の要る書庫を開いていたタブは、`resolve` が `ArchivePasswordRequired` を返すので
    /// 埋め草を掴んだまま復元される。#1397 のプロンプトはそこから出せるが、入力後の再試行
    /// （`navigate_to_path` → `prepare_set_path` → `router.resolve`）は**現在地の FS を
    /// 渡す**ため、同じ書庫を指す再利用条件が成立して埋め草が返っていた。埋め草の
    /// `exists()` は常に偽なので `PathNotFound` になり、**正しいパスワードを入れても開き直せ
    /// ない**。プロンプトが出るところまでではなく、その先の要求が実 FS を掴んで列挙できる
    /// ところまでを固定する。
    #[test]
    fn retrying_from_an_unresolved_archive_tab_reaches_the_real_filesystem() {
        use crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem;

        let local_fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));
        let inside = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::new(),
        };
        let mut nav = restored_tab_with(
            inside.clone(),
            local_fs,
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );
        // 「鍵が要って解決できなかった」状態を現在地に据える。
        nav.set_current_fs_for_test(Arc::new(UnresolvedFileSystem::new(
            AppError::ArchivePasswordRequired("data.zip".to_string()),
        )));

        let req = nav
            .prepare_set_path(inside)
            .expect("鍵を預けた後の再試行は解決できるべき");

        assert!(
            req.fs.unresolved_cause().is_none(),
            "再試行が埋め草を掴んだまま（正しい鍵を入れても開けない）"
        );
        assert!(
            Navigator::list_for_request(&req, None, None).is_ok(),
            "実 FS を掴んでいるのに列挙できていない"
        );
    }

    /// 背面タブの退避（#1593）も同じ最後の砦を通る。行き先が解決できないときにローカルへ
    /// 倒すと、退避したはずのタブが `Navigator::new` と同じ状態になる。
    #[test]
    fn relocating_to_an_unresolvable_place_does_not_fall_back_to_the_local_filesystem() {
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut nav = make_navigator(local_fs.clone(), "C:\\", vec![]);

        nav.relocate_without_listing(dropbox_japanese());

        assert!(
            !Arc::ptr_eq(&nav.get_current_fs(), &local_fs),
            "退避先を解決できないときにローカル FS へ倒れている"
        );
        assert!(nav.get_current_fs().unresolved_cause().is_some());
        assert_eq!(nav.get_display_name(), "日本語");
    }
}
