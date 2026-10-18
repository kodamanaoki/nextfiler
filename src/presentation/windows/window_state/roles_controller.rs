use super::DirectoryListingController;
use super::WindowState;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;

/// ロール解決（アイコン／サムネイル）で **実パスをシェル API に渡さない** 項目か
/// （[`RoleItem::is_virtual`](crate::application::roles_updater::RoleItem::is_virtual)）。
///
/// 真なら `get_file_icon_index_virtual`（種別＋名前ベース）で解決し、`SHGetFileInfoW` /
/// `IShellItemImageFactory` は呼ばない。対象は 4 種:
///
/// - クラウドの URL / ID アドレス（`https://` / `gdrive://`）— そもそもローカル実体が無い
/// - **WSL のディストリビューション共有ルート**（`\\wsl.localhost\Ubuntu`）— 絶対パスだが
///   シェル解決すると 9P マウントが起きてディストリビューションが起動する（#658）。可視項目
///   ごとに走るため、`wsl://` 一覧を開くだけで `docker-desktop` まで立ち上がってしまう。
///   共有ルート**ちょうど**だけが対象で、配下（`…\Ubuntu\home`）は列挙時点で既にマウント
///   済みなので通常どおり実アイコンを解決する
/// - 相対パス（アーカイブ内など）— シェルパースネーム（`::{GUID}`）は実解決できるので除く
/// - **異常名を含むパス**（末尾ピリオド / スペース・裸の予約デバイス名。#1706 / #1719）—
///   シェルはこの名前を指せないので `SHGetFileInfoW` は失敗する。戻り値を見ずにゼロ値の
///   `SHFILEINFOW` を使うと**索引 0 のアイコンが一律に並ぶ**（`AUX` フォルダーの中身で
///   実際にそうなっていた）。種別＋拡張子ベースへ落とせば普通のアイコンが出る。
///   末尾スペースの祖先を持つ項目だけは実アイコンも引けるが、**判定を 2 通り持たない**
///   （同じ一覧の中で行によって経路が変わるのを避ける）。
///
/// `seed_roles_updater_for_pane` から切り出した純粋関数。判定漏れがそのまま
/// 「意図せず実パスへ触る」バグになるため、ここを直接テストする。
pub(crate) fn resolves_as_virtual(path: &Path) -> bool {
    let path_str = path.to_string_lossy();
    path_str.starts_with("https://")
        || path_str.starts_with("gdrive://")
        || crate::domain::virtual_path::is_wsl_distro_root(path)
        || (path.is_relative() && !VirtualPath::is_shell_parsing_name(&path_str))
        || crate::infrastructure::win32_path::has_shell_unaddressable_component(path)
}

/// 1 項目のメタデータ（#1385）を、6 列すべてのセルテキスト側テーブルへ配る。値の無い列は空文字で、
/// エントリを作らない扱いの空セルになる。
///
/// 可視範囲の解決結果（[`RolesController::handle_role_resolved`]）と全件走査の結果
/// （`MetadataSortController::handle_scanned`）が**同じ関数を通る**ための共有点。
pub(crate) fn apply_metadata_cells(
    lv: &dyn crate::presentation::components::specs::ListViewOperation,
    stable_id: usize,
    metadata: Option<&crate::domain::item_metadata::ItemMetadata>,
) {
    for (column, field) in crate::presentation::itemviews::columns::METADATA_COLUMNS {
        lv.apply_resolved_cell_text(stable_id, column, metadata_cell_text(field, metadata));
    }
}

/// ビューの 1 行から、解決層へ登録する [`RoleItem`](crate::application::roles_updater::RoleItem)
/// を作る。セクション見出しの一覧（クラウド `cloud://` #656 / タグ `tag://` #1318）の行は
/// SVG アイコン適用済みなので `None`（解決対象外。フォルダーアイコンで上書きされるのを防ぐ）。
/// 対象の判定は表示側と同じ
/// [`section_listing_svg_id`](crate::presentation::utils::section_listing_svg_id)。
///
/// 列挙完了時の全件 seed（[`RolesController::seed_role_items_for_pane`]）とストリーミング後続
/// バッチの追記（[`RolesController::append_role_items_for_pane`]）が**同じ規則で登録する**ための
/// 共有点。ここが分かれると、同じ一覧の中で行によって `is_virtual` の判定が変わり、一部の行だけ
/// 実パスをシェル API へ渡してしまう。
///
/// `thumb_size` はこのビューのサムネイル要求サイズ（実 px, #883）。同じ一覧の中でサイズが混ざると
/// 行ごとに解像度が変わるため、`is_virtual` と同じくここを唯一の決定点にする。
///
/// `fs` は現在地の FS。`RoleItem::entry_fs` は「`current` が `VirtualPath::Archive`・`item` が
/// ファイル・`fs` が `Some`」のときだけここで載せる（書庫内の画像を読んでサムネイルにするため,
/// #1445）。それ以外は `None`——`entry_fs` を `Some` にするのはこの関数だけ。
pub(crate) fn build_role_item(
    stable_id: usize,
    item: &crate::domain::FileItem,
    current: &crate::domain::virtual_path::VirtualPath,
    thumb_size: i32,
    fs: Option<&std::sync::Arc<dyn crate::domain::file_system::FileSystem>>,
) -> Option<crate::application::roles_updater::RoleItem> {
    let path_str = item.path.to_string_lossy();
    if crate::presentation::utils::section_listing_svg_id(current, &path_str).is_some() {
        return None;
    }
    let is_virtual = resolves_as_virtual(&item.path);
    let entry_fs = match fs {
        Some(fs)
            if matches!(current, VirtualPath::Archive { .. })
                && item.file_type == crate::domain::file_system::FileType::File =>
        {
            Some(crate::application::roles_updater::RoleEntryFs(fs.clone()))
        }
        _ => None,
    };
    Some(crate::application::roles_updater::RoleItem {
        index: stable_id,
        path: item.path.clone(),
        file_type: item.file_type,
        name: item.name.clone(),
        is_virtual,
        thumb_size,
        entry_fs,
    })
}

/// 投入中のインフォチップ用サムネイル生成（#1435）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TipThumbJob {
    pub job_id: crate::application::job_manager::JobId,
    pub view_id: crate::application::roles_updater::ViewId,
    /// 生成している項目の安定 ID。
    pub source_id: usize,
}

/// インフォチップ用サムネイルの要求をどう扱うか（#1435）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TipThumbAction {
    /// 同じ項目のジョブが走っている。止まり直すたびに投入し直さない。
    AlreadyRunning,
    /// 投入する。`cancel` は取り消す前のジョブ（別の項目のもの）。
    Submit {
        cancel: Option<crate::application::job_manager::JobId>,
    },
}

/// 走っているジョブ `current` に対し、`view_id` の安定 ID `source_id` の要求をどう扱うか。
pub(crate) fn tip_thumb_action(
    current: Option<TipThumbJob>,
    view_id: crate::application::roles_updater::ViewId,
    source_id: usize,
) -> TipThumbAction {
    match current {
        Some(job) if job.view_id == view_id && job.source_id == source_id => {
            TipThumbAction::AlreadyRunning
        }
        other => TipThumbAction::Submit {
            cancel: other.map(|job| job.job_id),
        },
    }
}

/// ペインのアクティブタブが今サムネイルを要求すべきサイズ（正方・**実ピクセル**, #883）。
///
/// ビューのアイコンサイズ段を DPI 換算した値。ビューが無い（テスト等）ときは既定サイズ。
/// グリッド以外でも値としては返す（詳細表示ではサムネイル自体が投入されないため影響しない）。
pub(crate) fn thumb_size_for_pane(state: &WindowState, pane_index: usize) -> i32 {
    let lv = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .and_then(|p| p.active_tab().list_view.as_ref());
    let Some(lv) = lv else {
        return crate::infrastructure::thumbnail::DEFAULT_THUMBNAIL_SIZE;
    };
    let size = lv.icon_size().unwrap_or_default();
    let dpi = lv.dpi().unwrap_or(96);
    (size.thumb_px() * dpi as i32 / 96).max(1)
}

/// 投入する `RoleKind` ごとの解決バックエンドの束（#534/#1105）。
///
/// submitter クロージャは `state` を再借用できない（`roles_updater` の可変借用と衝突する）ため、
/// 投入前に `state.services` から必要な `Arc` をまとめて取り出しておく。種別が増えるたびに
/// クロージャへ渡す引数が増えないよう、選択も [`Self::for_kind`] に閉じ込める。
struct RoleResolvers {
    icon: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
    thumbnail: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
    sync_status: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
    zone_id: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
    metadata: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
}

impl RoleResolvers {
    fn from_state(state: &WindowState) -> Self {
        Self {
            icon: state.services.role_resolver.clone(),
            thumbnail: state.services.thumbnail_resolver.clone(),
            sync_status: state.services.sync_status_resolver.clone(),
            zone_id: state.services.zone_id_resolver.clone(),
            metadata: state.services.metadata_resolver.clone(),
        }
    }

    fn for_kind(
        &self,
        kind: crate::application::roles_updater::RoleKind,
    ) -> std::sync::Arc<dyn crate::application::roles_updater::RoleResolver> {
        use crate::application::roles_updater::RoleKind;
        match kind {
            RoleKind::Icon => self.icon.clone(),
            RoleKind::Thumbnail => self.thumbnail.clone(),
            RoleKind::SyncStatus => self.sync_status.clone(),
            RoleKind::ZoneId => self.zone_id.clone(),
            RoleKind::Metadata => self.metadata.clone(),
        }
    }
}

/// 可視列（`ColumnDef.resolved_role`）が要求する解決ロールの集合（#1105 / #1373）。
///
/// 列を持つのは詳細（List）モードだけなので、可視集合に非同期解決列が入っていてもグリッド/
/// ツリーでは投入しない。列を出していないフォルダーで 1 アイテムごとのシェル I/O を走らせない
/// ためのゲートで、ここが甘いと「見えない列のために全項目のプロパティストアを開く」状態になる。
/// 表示モードと可視集合だけから決まる純粋関数にして、ビュー無しで直接テストできるようにしている。
pub(crate) fn column_roles_wanted(
    mode: crate::presentation::itemviews::item_list_view::ViewMode,
    visible_columns: &[crate::presentation::itemviews::columns::ColumnId],
) -> Vec<crate::application::roles_updater::RoleKind> {
    use crate::presentation::itemviews::item_list_view::ViewMode;
    if mode != ViewMode::List {
        return Vec::new();
    }
    // 6 つのメタデータ列（#1385）は同じ `RoleKind::Metadata` を要求する。重複したまま渡すと
    // 同じ種別が何度も並ぶので、最初の出現の順を保ったまま除く。
    let mut wanted = Vec::new();
    for kind in visible_columns
        .iter()
        .filter_map(|c| crate::presentation::itemviews::columns::resolved_role(*c))
    {
        if !wanted.contains(&kind) {
            wanted.push(kind);
        }
    }
    wanted
}

/// 解決済みの同期状態を「状態」列のセルテキストへ整形する（#1105）。
///
/// 未知の状態値・同期状態を持たない項目（非クラウド・仮想パス・`..`）は空文字＝空セル。誤った
/// ラベルを出すより無表示にする。ラベルは列ヘッダーと同じく動的キー解決（`fl!` はリテラル専用）。
pub(crate) fn sync_status_cell_text(
    status: Option<crate::domain::sync_status::SyncStatus>,
) -> String {
    status
        .and_then(|s| s.label_key())
        .map(crate::infrastructure::i18n::tr)
        .unwrap_or_default()
}

/// 解決済みのゾーンを「ゾーン」列のセルテキストへ整形する（#1373）。
///
/// `None`（ストリームを持たない項目）は空文字＝空セル。ラベルは列ヘッダーと同じく動的キー解決
/// （`fl!` はリテラル専用）。
pub(crate) fn zone_cell_text(zone: Option<crate::domain::zone_identifier::ZoneId>) -> String {
    zone.map(|z| crate::infrastructure::i18n::tr(z.label_key()))
        .unwrap_or_default()
}

/// 解決済みのメタデータを、メタデータ列 `field` のセルテキストへ整形する（#1385）。
///
/// 値の無いフィールド（`None` やフィールドが空）は空文字＝空セル。日時は更新日時列と同じ書式
/// （`%Y/%m/%d %H:%M`）のローカル時刻。画像サイズは幅と高さが**両方**あるときだけ
/// `{w} × {h}`（U+00D7）、アーティストは複数値を `"; "` で連ねる。
pub(crate) fn metadata_cell_text(
    field: crate::domain::item_metadata::MetadataField,
    m: Option<&crate::domain::item_metadata::ItemMetadata>,
) -> String {
    use crate::domain::item_metadata::MetadataField;
    let Some(m) = m else {
        return String::new();
    };
    match field {
        MetadataField::DateTaken => m
            .date_taken
            .map(|t| {
                let dt: chrono::DateTime<chrono::Local> = t.into();
                dt.format("%Y/%m/%d %H:%M").to_string()
            })
            .unwrap_or_default(),
        MetadataField::Dimensions => match (m.width, m.height) {
            (Some(w), Some(h)) => format!("{w} \u{00D7} {h}"),
            _ => String::new(),
        },
        MetadataField::Title => m.title.clone().unwrap_or_default(),
        MetadataField::Artist => m.artists.join("; "),
        MetadataField::Album => m.album.clone().unwrap_or_default(),
        MetadataField::PageCount => m.page_count.map(|n| n.to_string()).unwrap_or_default(),
    }
}

pub struct RolesController;

impl RolesController {
    /// 当該ペインのアクティブタブの items を `roles_updater` に登録し、
    /// ListView の現在の可視範囲を反映してロール解決ジョブを投入する。
    pub(crate) fn seed_roles_updater_for_pane(state: &mut WindowState, pane_index: usize) {
        // #535/#836: このフォルダーの保存済み表示モード（詳細/グリッド）と可視カラムを解決する。
        // config 解決には state 不変借用が要るため、下の `pane` 借用より前に済ませる。表示モードは
        // 保存が無ければ詳細（List）へ、可視カラムは無ければ全列。検索結果（search://）や config
        // 未設定は表示モード None ＝ 詳細・可視カラム既定＝全列になる。
        // #834: 保存済み列幅も同じく pane 借用前に解決する（無ければ None＝ハードコード既定）。
        // #883: アイコンサイズ段も同じく事前に解決する（無ければ既定＝中）。
        let (target_mode, target_columns, saved_widths, target_icon_size) = {
            let path = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .map(|p| p.active_tab().navigator.get_current_path().clone());
            let mode = path
                .as_ref()
                .and_then(|p| DirectoryListingController::resolve_saved_view_mode(state, p))
                .unwrap_or(crate::presentation::itemviews::item_list_view::ViewMode::List);
            let columns = path
                .as_ref()
                .map(|p| DirectoryListingController::resolve_saved_visible_columns(state, p));
            let icon_size = path
                .as_ref()
                .and_then(|p| DirectoryListingController::resolve_saved_icon_size(state, p))
                .unwrap_or_default();
            let widths = path
                .and_then(|p| DirectoryListingController::resolve_saved_column_widths(state, &p));
            (mode, columns, widths, icon_size)
        };

        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        // #1105 / #1373: 可視列が要求する解決ロール。列適用後のビューの実効集合から採る
        // （保存値は正規化前で、Name 必須化や既定へのフォールバックを経ていないため）。
        let mut column_roles = Vec::new();
        if let Some(lv) = pane.active_tab().list_view.as_ref() {
            // #535: このフォルダーの保存済みモードをビューへ適用する（詳細⇄グリッド）。以降の
            // viewport_range はグリッドなら多列基準になるため、role 投入範囲の算出前に適用する。
            // 同一モードなら set_view_mode は no-op（スクロール・選択は保持）。
            lv.set_view_mode(target_mode);
            // #883: 保存済みのアイコンサイズ段を適用する（グリッドならセル幾何へ即反映）。
            // 破棄されたサムネイルの安定 ID は、この直後の `seed_role_items_for_pane` が
            // `set_items` で解決状態ごと作り直すため個別に戻す必要がない。
            let _ = lv.set_icon_size(target_icon_size);
            // #836: 保存済みの可視カラムを適用する（詳細モードのみ列構成へ反映・Grid/Tree は記憶のみ）。
            // 解決値は正準順・Name 必須へビュー側で正規化される。検索結果の場所列（#653）は別軸で維持。
            if let Some(columns) = target_columns {
                lv.set_visible_columns(Some(columns));
            }
            // #834: 保存済み列幅を適用する（可視カラム確定後・set_view_mode で列が作り直されうるため後に）。
            // 上書きはビュー側 ViewState に保持され、以降の mode 切替・DPI 変更・列トグルでも維持される。
            // None は空マップ扱いで全列ハードコード既定へ戻す（別フォルダーの幅が残らない）。
            lv.apply_saved_column_widths(
                saved_widths
                    .as_ref()
                    .unwrap_or(&std::collections::BTreeMap::new()),
            );
            column_roles = column_roles_wanted(target_mode, &lv.visible_columns());
        }
        // #535: グリッド表示のフォルダーだけサムネイル生成ゲートを ON にする。以降の
        // submit_role_jobs / update_viewport が可視範囲へ Thumbnail を投入する（詳細は Icon のみ）。
        let want_thumbnails =
            target_mode == crate::presentation::itemviews::item_list_view::ViewMode::Grid;
        state
            .ui
            .roles_updater
            .set_thumbnails_enabled(view_id, want_thumbnails);
        // #1105 / #1373: 可視列が要求する解決ロールだけをゲートに置く。列が無いのに投入すると、
        // 可視アイテムごとにシェルのプロパティストアを開く I/O が無駄に走る。
        state
            .ui
            .roles_updater
            .set_column_roles(view_id, column_roles);
        RolesController::seed_role_items_for_pane(state, pane_index);
    }

    /// 当該ペインのアクティブタブの一覧を表示順に走査して `roles_updater` へ**全件登録し直し**、
    /// 現在の可視範囲へ解決ジョブを投入する。`set_items` 経由なので、遷移元フォルダーの in-flight
    /// ジョブはキャンセルされ `resolved` もクリアされる。
    ///
    /// 保存済み表示設定（表示モード／可視カラム／列幅）の適用とサムネイルゲートは**含まない**。
    /// 列挙完了経路は [`Self::seed_roles_updater_for_pane`] がそれらを適用したうえでここを呼び、
    /// ストリーミング初回バッチ（`handle_list_dir_partial`）は `ensure_visible` より前に自分で
    /// 適用済みなのでここだけを呼ぶ（#1121）。どちらも投入範囲はこの時点の `viewport_range()`
    /// ＝プログラム的スクロール後の可視範囲になる。
    pub(crate) fn seed_role_items_for_pane(state: &mut WindowState, pane_index: usize) {
        let Some((view_id, role_items, viewport)) = Self::collect_role_items(state, pane_index)
        else {
            return;
        };
        RolesController::submit_role_jobs(state, view_id, Some(role_items), viewport);
    }

    /// グループ表示（#880）で**可視集合と表示順だけ**が変わったときに `roles_updater` を追従させる。
    ///
    /// `entry.items` の位置がそのまま可視 index として解決対象の選択に使われるため、グループ基準の
    /// 変更や見出しの折りたたみで表示順が変わったのにここを更新しないと、画面上の行と
    /// Icon / Thumbnail / SyncStatus の解決対象がずれる（新しく可視になった行は未解決のまま残り、
    /// 画面外の旧位置へジョブが飛ぶ）。ソート経路が `roles_updater.reorder` を通すのと同じ役割。
    ///
    /// `seed_role_items_for_pane` ではなく [`set_visible_items`] を使うのは、解決済み状態を捨てない
    /// ため。畳んで開くたびに全件が未解決へ戻ると、アイコンとサムネイルが毎回仮画像へ落ちる。
    ///
    /// [`set_visible_items`]: crate::application::roles_updater::ViewportRolesUpdater::set_visible_items
    pub(crate) fn resync_role_items_for_pane(state: &mut WindowState, pane_index: usize) {
        let Some((view_id, role_items, viewport)) = Self::collect_role_items(state, pane_index)
        else {
            return;
        };
        state
            .ui
            .roles_updater
            .set_visible_items(view_id, role_items);
        RolesController::submit_role_jobs(state, view_id, None, viewport);
    }

    /// アクティブタブのモデルを表示順に走査して `RoleItem` 列と現在の可視範囲を組む。
    ///
    /// `entry.items` は表示順で保持し、各 `RoleItem.index` は安定 ID（source index）にする。
    /// 解決結果の `apply_resolved_icon` / icon_overrides も同じ安定 ID で引く (#548)。新規列挙時は
    /// モデルの order が恒等（表示 index == source index）。列ヘッダー再ソート（#540 Phase 2）や
    /// グループ表示（#880）の後は安定 ID が表示順とは別物（source index）になるため、表示順は
    /// 走査順 i、安定キーは `for_each_item` が渡す stable_id を使う。
    ///
    /// 単一ソース化 (#625): items はモデルから表示順に走査する。`for_each_item` は安定 ID を
    /// 引数で渡すため、クロージャ内で `lv.stable_id` を呼ばずに済む（二重借用回避）。
    fn collect_role_items(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(
        crate::application::roles_updater::ViewId,
        Vec<crate::application::roles_updater::RoleItem>,
        crate::application::roles_updater::ViewportRange,
    )> {
        // 全行に載せるサムネイル要求サイズ（#883）。pane 借用より前に解決する。
        let thumb_size = thumb_size_for_pane(state, pane_index);
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let tab = pane.active_tab();
        let view_id = tab.view_id;
        let current = tab.navigator.get_current_path().clone();
        let fs = tab.navigator.get_current_fs();
        let mut role_items: Vec<crate::application::roles_updater::RoleItem> = Vec::new();
        let mut viewport = crate::application::roles_updater::ViewportRange::default();
        if let Some(lv) = tab.list_view.as_ref() {
            lv.for_each_item(&mut |_i, stable_id, item| {
                if let Some(role) =
                    build_role_item(stable_id, item, &current, thumb_size, Some(&fs))
                {
                    role_items.push(role);
                }
            });
            viewport = lv.viewport_range();
        }
        Some((view_id, role_items, viewport))
    }

    /// ストリーミング列挙（#533）の後続バッチで**末尾へ追記された行**（表示位置
    /// `from_display_index` 以降）を解決層へ登録し、現在の可視範囲へ投入する（#1121）。
    ///
    /// 再 seed（`set_items`）ではなく追記なのは、初回バッチ以降に解決済み／投入済みになった行を
    /// 保つため。毎バッチ全件 seed し直すと、解決済みの行まで取り消して投入し直すことになる
    /// （ローカル FS は 256 件ごとに 1 バッチ）。
    ///
    /// `FlatItemModel::append_items` は即時フィルター（#642）が有効でも可視ビューの末尾へ足すため、
    /// 追記分は必ず `from_display_index` 以降に並ぶ。
    pub(crate) fn append_role_items_for_pane(
        state: &mut WindowState,
        pane_index: usize,
        from_display_index: usize,
    ) {
        // 追記分にも既存行と同じ要求サイズを載せる（#883）。混ざると行ごとに解像度が変わる。
        let thumb_size = thumb_size_for_pane(state, pane_index);
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let tab = pane.active_tab();
        let view_id = tab.view_id;
        let current = tab.navigator.get_current_path().clone();
        let fs = tab.navigator.get_current_fs();
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        // `lv` の借用（＝`state` の不変借用）を抱えたまま `roles_updater` を可変借用できないため、
        // 追記分を `(表示位置, RoleItem)` で先に集めてから登録する。
        let count = lv.get_item_count().max(0) as usize;
        let mut appended: Vec<(usize, crate::application::roles_updater::RoleItem)> = Vec::new();
        for i in from_display_index..count {
            let Some(item) = lv.item_at(i) else {
                continue;
            };
            let stable_id = lv.stable_id(i).unwrap_or(i);
            if let Some(role) = build_role_item(stable_id, &item, &current, thumb_size, Some(&fs)) {
                appended.push((i, role));
            }
        }
        let viewport = lv.viewport_range();
        for (pos, role) in appended {
            state.ui.roles_updater.insert_role_item(view_id, pos, role);
        }
        RolesController::submit_role_jobs(state, view_id, None, viewport);
    }

    /// 列ヘッダーソートを **同期で** 適用する（#540 Phase 2b 経路B）。小さい一覧と、背景ソートが
    /// 陳腐化した場合の同期フォールバックで使う。モデルの order を並べ替え、`roles_updater` を
    /// 新表示順で再 seed する。
    pub(crate) fn apply_sort_sync(
        state: &mut WindowState,
        pane_index: usize,
        spec: crate::application::item_model::SortSpec,
    ) {
        if let Some(lv) = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.set_sort(spec);
        }
        RolesController::seed_roles_updater_for_pane(state, pane_index);
        // #478: 確定したソートをこのフォルダーへ即保存する（同期経路・stale フォールバック共通）。
        DirectoryListingController::persist_sort_for_pane(state, pane_index, spec);
    }

    /// 背景ソートジョブ完了（`AppMessage::SortDone`、#540 Phase 2b 経路B）。算出された新しい表示順を
    /// 適用する。`view_id` でアクティブタブを照合し、`in_flight_sort == job_id` かつ世代一致のときだけ
    /// `order` を適用する。世代不一致（ソート中にファイル監視差分等でモデルが変化）なら破棄して
    /// 同期で再ソートする。古い/上書き済み（job_id 不一致）・タブ非アクティブ化は破棄（後者は
    /// そのタブに残る要求も捨てる、[`Self::forget_discarded_sort`]）。
    pub fn handle_sort_done(
        state: &mut WindowState,
        completion: crate::application::job_manager::SortDoneCompletion,
    ) {
        let crate::application::job_manager::SortDoneCompletion {
            job_id,
            view_id,
            generation,
            spec,
            order,
        } = completion;

        // view_id が一致する「アクティブな」タブを探す。非アクティブ化していれば破棄
        // （ユーザーが他タブ/他フォルダーへ移った）。
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| (pane.active_tab().view_id == view_id).then_some(pi));
        let Some(pane_idx) = target else {
            Self::forget_discarded_sort(state, view_id, job_id);
            return;
        };

        let tab = state.ui.pane_manager.panes[pane_idx].active_tab_mut();
        // 上書き済み/キャンセル済み（再クリックで in_flight_sort が別 job_id）なら破棄。
        if tab.in_flight_sort != Some(job_id) {
            return;
        }
        tab.in_flight_sort = None;
        let stale = tab.sort_generation != generation;

        if stale {
            // ソート中にモデルが変化（差分/再列挙）。陳腐化した order は使えないので同期で再ソートする。
            RolesController::apply_sort_sync(state, pane_idx, spec);
            return;
        }

        // 世代一致＝モデル不変。算出された order をそのまま適用（O(1)）。`roles_updater` は
        // 新表示順へ並べ替え（全件再構築せず move のみ）、可視範囲を再投入する。
        state.ui.roles_updater.reorder(view_id, &order);
        if let Some(lv) = state.ui.pane_manager.panes[pane_idx]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.apply_sorted_order(spec, order);
        }
        RolesController::update_roles_viewport_for_active_tab(state, pane_idx);
        // #478: 背景ソート（世代一致）で確定したソートをこのフォルダーへ即保存する。
        // stale 経路は apply_sort_sync 側で保存されるため、ここは世代一致経路のみ担う。
        DirectoryListingController::persist_sort_for_pane(state, pane_idx, spec);
    }

    /// 非アクティブになったタブ宛ての背景ソートの結果を捨てるとき、そのタブに残る要求も捨てる
    /// （#1480）。要求だけが残ると、タブへ戻ったときにメニュー / パレットのチェック（要求値を
    /// 読む）が古い並びのままの一覧と食い違い、ヘッダーのトグル基準もずれる。`in_flight_sort` が
    /// この `job_id` でない（上書き済み）なら、残っている要求は後続ジョブのものなので触らない。
    /// panic で完了が届かなかった背景ソート（#2646）の後始末にも使う。
    pub(super) fn forget_discarded_sort(
        state: &mut WindowState,
        view_id: crate::application::roles_updater::ViewId,
        job_id: crate::application::job_manager::JobId,
    ) {
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .flat_map(|pane| pane.tabs.iter_mut())
            .find(|tab| tab.view_id == view_id)
        else {
            return;
        };
        if tab.in_flight_sort != Some(job_id) {
            return;
        }
        tab.in_flight_sort = None;
        if let Some(lv) = tab.list_view.as_ref() {
            lv.forget_requested_sort();
        }
    }

    /// `roles_updater` への登録と viewport 投入を 1 か所にまとめる。
    /// `items` が `Some` なら `set_items` を呼んで in-flight をリセットする。
    /// `None` ならスクロール時の `update_viewport` だけを行う。
    pub(crate) fn submit_role_jobs(
        state: &mut WindowState,
        view_id: crate::application::roles_updater::ViewId,
        items: Option<Vec<crate::application::roles_updater::RoleItem>>,
        viewport: crate::application::roles_updater::ViewportRange,
    ) {
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        // kind ごとに解決バックエンドを選ぶ（#534/#1105）: Icon は既定リゾルバ、Thumbnail は生成器、
        // SyncStatus はシェルプロパティ読み。クロージャ内で state.services を再借用できないため
        // 先にまとめて取り出す。
        let resolvers = RoleResolvers::from_state(state);
        // JobManager は `&self` メソッドなので参照だけ借りる。
        if let Some(items) = items {
            state
                .ui
                .roles_updater
                .set_items(view_id, items, |id| jm.request_cancel(id));
        }
        state.ui.roles_updater.update_viewport(
            view_id,
            viewport,
            |item, kind| {
                jm.request_role_resolve(view_id, item.clone(), kind, resolvers.for_kind(kind))
            },
            |id| jm.request_cancel(id),
        );
    }

    /// アイコン取得のチューニング（#1374）を設定から取り込み直す。**引き直しが要るなら `true`**。
    ///
    /// 解決済みのアイコンは引き直さない限り古い方針のまま残る（自動更新の監視を張り直すのと
    /// 同じ理由, #1375）。取り込み先は 3 つ——UI スレッド側の `ui.icons` と、背景の
    /// `role_resolver` / `thumbnail_resolver`。**3 つとも入れ替える**のがこの関数の責務で、
    /// 片方だけ差し替えると「一覧は簡易なのにツリーは実解決」のような食い違いが残る。
    ///
    /// タイムアウト由来の簡易化（学習結果）は新しいチューニングでは白紙に戻る。設定を変えた
    /// 利用者は「今の設定で測り直した結果」を見たいはずで、前の設定で落ちた共有を引きずらない。
    pub fn apply_icon_tuning(
        state: &mut WindowState,
        config: &crate::domain::config::AppConfig,
    ) -> bool {
        let next = crate::application::icon_tuning::IconTuning::from_config(
            config,
            std::sync::Arc::new(crate::infrastructure::network_path::Win32NetworkPathProbe),
        );
        if next == state.ui.icons {
            return false;
        }
        state.ui.icons = next.clone();
        state.services.role_resolver = std::sync::Arc::new(
            crate::infrastructure::system_icon::DefaultRoleResolver::new(next.clone()),
        );
        state.services.thumbnail_resolver = std::sync::Arc::new(
            crate::infrastructure::thumbnail::ThumbnailResolver::with_tuning(next),
        );
        true
    }

    /// インフォチップ用のサムネイル生成を投入する（`ILVN_TIP_THUMBNAIL_WANTED`、#1435）。
    ///
    /// 対象は通知元ペインのアクティブタブがチップに出している項目。要求は一覧の行と同じ
    /// [`build_role_item`] で組む（`is_virtual` と書庫内の `entry_fs` の判定を行ごとに変えない）。
    /// サイズはチップの枠（[`TIP_THUMB_PX`]）の実 px。リゾルバは本物のサムネイルだけを返す派生で、
    /// 作れない項目はアイコンへ落ち、それを「絵なし」と読む。
    ///
    /// 結果は [`Self::handle_role_resolved`] がジョブ ID で振り分ける。`roles_updater` には登録
    /// しない——可視範囲の解決とは別物で、スクロールで取り消されたり、グリッドの同じ安定 ID の
    /// サムネイルと解決済みの印を食い合ったりしないようにするため。
    ///
    /// [`TIP_THUMB_PX`]: crate::presentation::components::info_tip::TIP_THUMB_PX
    pub(crate) fn request_tip_thumbnail(state: &mut WindowState, pane_index: usize) {
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab())
        else {
            return;
        };
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        let Some((index, source_id)) = lv.take_pending_tip_thumbnail() else {
            return;
        };
        // 通知は同期なので行がずれていることは無いはずだが、別の項目を生成しないよう確かめる。
        if lv.stable_id(index) != Some(source_id) {
            return;
        }
        let Some(item) = lv.item_at(index) else {
            return;
        };
        let dpi = lv.dpi().unwrap_or(96);
        let size =
            (crate::presentation::components::info_tip::TIP_THUMB_PX * dpi as i32 / 96).max(1);
        let current = tab.navigator.get_current_path().clone();
        let fs = tab.navigator.get_current_fs();
        let view_id = tab.view_id;
        let Some(role) = build_role_item(source_id, &item, &current, size, Some(&fs)) else {
            return;
        };
        let cancel = match tip_thumb_action(state.ui.tip_thumb_job, view_id, source_id) {
            TipThumbAction::AlreadyRunning => return,
            TipThumbAction::Submit { cancel } => cancel,
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        if let Some(old) = cancel {
            jm.request_cancel(old);
        }
        let resolver = std::sync::Arc::new(
            crate::infrastructure::thumbnail::ThumbnailResolver::thumbnail_only(
                state.ui.icons.clone(),
            ),
        );
        let job_id = jm.request_role_resolve(
            view_id,
            role,
            crate::application::roles_updater::RoleKind::Thumbnail,
            resolver,
        );
        state.ui.tip_thumb_job = Some(TipThumbJob {
            job_id,
            view_id,
            source_id,
        });
    }

    /// インフォチップ用のジョブ（#1435）の結果なら、そのビューへ渡して `true`。
    ///
    /// ジョブ ID だけで照合する。`(view_id, index, kind)` で見ると、グリッドで同じ項目の
    /// サムネイル（可視範囲の解決）が同時に走っていたときに取り違える（#883 と同じ型）。
    /// 取り消し済みのジョブの遅れた結果は ID が合わず、従来どおり `mark_resolved` で捨てられる。
    fn route_tip_thumbnail(
        state: &mut WindowState,
        job_id: crate::application::job_manager::JobId,
        value: &mut Option<crate::application::roles_updater::RoleValue>,
    ) -> bool {
        let Some(job) = state.ui.tip_thumb_job.filter(|j| j.job_id == job_id) else {
            return false;
        };
        state.ui.tip_thumb_job = None;
        let thumb = match value.take() {
            Some(crate::application::roles_updater::RoleValue::Thumbnail(thumb)) => Some(thumb),
            // アイコンへのフォールバックは「作れなかった」。
            _ => None,
        };
        let lv = state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|p| p.tabs.iter())
            .find(|t| t.view_id == job.view_id)
            .and_then(|t| t.list_view.as_ref());
        if let Some(lv) = lv {
            lv.apply_tip_thumbnail(job.source_id, thumb);
        }
        true
    }

    /// `AppMessage::RoleResolved` を受けて 1 アイテムのアイコンを更新する。
    pub fn handle_role_resolved(
        state: &mut WindowState,
        payload: crate::application::job_manager::RoleResolvedPayload,
    ) {
        let crate::application::job_manager::RoleResolvedPayload {
            job_id,
            view_id,
            index,
            kind,
            value,
        } = payload;

        let mut value = Some(value);
        if Self::route_tip_thumbnail(state, job_id, &mut value) {
            return;
        }
        let Some(value) = value else {
            return;
        };

        // TreeView 用は roles_updater を介さず直接 spawn しているため、TREE_VIEW_ID なら
        // そのまま HTREEITEM のアイコン差し替えに転送する。LV 用は roles_updater 経由で
        // in-flight 管理されているので `mark_resolved` で stale 判定する。
        if view_id == crate::application::roles_updater::TREE_VIEW_ID {
            // ツリーはアイコンのみ解決対象（サムネイルは投入しない）。Thumbnail が届いた場合は
            // ここで value が drop され自動解放される（#534）。
            if let (
                crate::application::roles_updater::RoleKind::Icon,
                crate::application::roles_updater::RoleValue::Icon(icon),
            ) = (kind, value)
            {
                crate::presentation::windows::window_state::tree_controller::TreeController::apply_resolved_icon_to_tree(state, index, icon);
            }
            return;
        }

        // `mark_resolved` が false（既にキャンセル/上書き済み、または別ジョブの結果）なら UI 更新
        // せず破棄する。`job_id` の照合で、取り消し済みジョブの遅れた通知が同じキーの新ジョブを
        // 食い潰すのを防ぐ（#883）。
        if !state
            .ui
            .roles_updater
            .mark_resolved(view_id, index, kind, job_id)
        {
            return;
        }

        // view_id から (pane, tab) を逆引きする。LV 用 ViewId は Tab.view_id と一致する。
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.view_id == view_id)
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };
        let active_tab_idx = state.ui.pane_manager.panes[pane_idx].active_tab_index();
        if tab_idx != active_tab_idx {
            // 非アクティブタブ: 描画は次回 active 時に列挙→再投入されるためここでは破棄。
            return;
        }
        // lv の借用（state 不変借用）を閉じてから roles_updater を可変借用するため、退避キーは
        // ブロックの戻り値で受け取る。
        let evicted_thumbs: Vec<usize> = {
            let Some(lv) = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].list_view else {
                return;
            };
            match (kind, value) {
                (
                    crate::application::roles_updater::RoleKind::Icon,
                    crate::application::roles_updater::RoleValue::Icon(icon),
                ) => {
                    lv.apply_resolved_icon(index, icon);
                    Vec::new()
                }
                // 生成済みサムネイルをビュー側 LRU スロットへ格納する（#534 Phase 3）。実描画は
                // グリッド（#535）だけで、ビュー側が可視ならそのセルを部分再描画する（#1661）。
                // 容量超過で退避されたキーを受け取る。
                (
                    crate::application::roles_updater::RoleKind::Thumbnail,
                    crate::application::roles_updater::RoleValue::Thumbnail(thumb),
                ) => lv.apply_resolved_thumbnail(index, thumb),
                // クラウド同期状態（#1105）をビュー側のセルテキスト側テーブルへ格納する。
                // 「状態」列が可視ならその行だけ部分再描画され、不可視なら値だけ保持される。
                (
                    crate::application::roles_updater::RoleKind::SyncStatus,
                    crate::application::roles_updater::RoleValue::SyncStatus(status),
                ) => {
                    lv.apply_resolved_cell_text(
                        index,
                        crate::presentation::itemviews::columns::STATUS,
                        sync_status_cell_text(status),
                    );
                    Vec::new()
                }
                // Zone.Identifier のゾーン（#1373）をビュー側のセルテキスト側テーブルへ格納する。
                (
                    crate::application::roles_updater::RoleKind::ZoneId,
                    crate::application::roles_updater::RoleValue::ZoneId(zone),
                ) => {
                    lv.apply_resolved_cell_text(
                        index,
                        crate::presentation::itemviews::columns::ZONE,
                        zone_cell_text(zone),
                    );
                    Vec::new()
                }
                // 項目メタデータ（#1385）。1 回の読み取り結果を 6 列すべてのセルテキスト側テーブルへ
                // 配る。値の無い列は空文字で、エントリを作らない扱いの空セルになる。
                (
                    crate::application::roles_updater::RoleKind::Metadata,
                    crate::application::roles_updater::RoleValue::Metadata(metadata),
                ) => {
                    apply_metadata_cells(lv.as_ref(), index, metadata.as_deref());
                    Vec::new()
                }
                // kind と value の不整合（フォールバック等）は破棄。
                _ => Vec::new(),
            }
        };
        // LRU から退避されたサムネイルは解決層でも未解決へ戻す。これをしないと再可視化時に
        // 「解決済み」として再投入が抑止され、キャッシュ miss のまま二度と復元できない（#534）。
        for evicted_id in evicted_thumbs {
            state.ui.roles_updater.mark_unresolved(
                view_id,
                evicted_id,
                crate::application::roles_updater::RoleKind::Thumbnail,
            );
        }
    }

    /// 指定 `view_id`（LV 用 Tab.view_id）に紐づくロール解決状態と in-flight ジョブを破棄する。
    /// タブ/ペイン削除前に呼び、解決状態の蓄積と背景ジョブの取りこぼしを防ぐ (#477 PR レビュー指摘 2)。
    pub fn cleanup_roles_for_view(
        state: &mut WindowState,
        view_id: crate::application::roles_updater::ViewId,
    ) {
        // メタデータ全件走査（#1385）も同じタブの後始末。タブが既に取り除かれた経路では呼び出し側が
        // 取り除く前に `cancel_for_view` を呼ぶ。
        super::MetadataSortController::cancel_for_view(state, view_id);
        // インフォチップ用のサムネイル（#1435）も、このタブのものなら取り消す。
        let tip_job = state.ui.tip_thumb_job.take_if(|job| job.view_id == view_id);
        let Some(jm) = state.services.job_manager.as_ref() else {
            state.ui.roles_updater.clear(view_id, |_| {});
            return;
        };
        if let Some(job) = tip_job {
            jm.request_cancel(job.job_id);
        }
        state
            .ui
            .roles_updater
            .clear(view_id, |id| jm.request_cancel(id));
    }

    /// ListView 可視範囲変化（スクロール中・リサイズ）: 現在の可視範囲で `update_viewport` する。
    /// `ILVN_VIEWPORT_CHANGED` を受けて呼ぶ。
    pub fn update_roles_viewport_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        let viewport = pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        RolesController::submit_role_jobs(state, view_id, None, viewport);
    }

    /// ListView スクロール開始: 新規ロール解決投入を止める。
    pub fn pause_roles_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        state.ui.roles_updater.pause(view_id);
    }

    /// ListView スクロール停止: 現在の可視範囲で再投入する。
    pub fn resume_roles_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        let viewport = pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let resolvers = RoleResolvers::from_state(state);
        // resume は viewport も渡して内部で update_viewport を呼ぶ。
        state.ui.roles_updater.resume(
            view_id,
            |item, kind| {
                jm.request_role_resolve(view_id, item.clone(), kind, resolvers.for_kind(kind))
            },
            |id| jm.request_cancel(id),
        );
        // resume 内部の sync は最後に保存された viewport を使うが、スクロール中に viewport が
        // 変わっている可能性があるため最新値で明示的に update する。
        state.ui.roles_updater.update_viewport(
            view_id,
            viewport,
            |item, kind| {
                jm.request_role_resolve(view_id, item.clone(), kind, resolvers.for_kind(kind))
            },
            |id| jm.request_cancel(id),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::itemviews::columns;
    use crate::presentation::itemviews::item_list_view::ViewMode;
    use std::path::PathBuf;

    // ---- インフォチップのサムネイル（#1435）----

    #[derive(Debug)]
    struct StubThumb(isize);

    impl crate::application::roles_updater::ThumbBitmap for StubThumb {
        fn hbitmap(&self) -> isize {
            self.0
        }
    }

    /// 一覧へ `items` を載せ、チップの要求口と受け口の観測ハンドルを返す。
    #[allow(clippy::type_complexity)]
    fn seed_tip_list(
        state: &mut WindowState,
        items: Vec<crate::domain::FileItem>,
    ) -> (
        std::sync::Arc<std::sync::Mutex<Option<(usize, usize)>>>,
        std::sync::Arc<std::sync::Mutex<Vec<(usize, Option<isize>)>>>,
    ) {
        use crate::presentation::windows::window_state::pane_test_support::enable_role_resolve_jobs;
        let mock = crate::tests::mocks::ui_mock::MockListView::new();
        mock.set_viewport(0, 5);
        let handles = (
            mock.pending_tip_thumbnail.clone(),
            mock.tip_thumbnails.clone(),
        );
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        enable_role_resolve_jobs(state);
        super::super::DirectoryListingController::apply_items_to_pane(state, 0, items, None, true)
            .expect("apply_items_to_pane should succeed");
        handles
    }

    fn images(n: usize) -> Vec<crate::domain::FileItem> {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        (0..n).map(|i| mk_item(&format!("p{i}.png"))).collect()
    }

    #[test]
    fn tip_thumb_action_dedups_the_same_item_and_replaces_others() {
        use crate::application::job_manager::JobId;
        use crate::application::roles_updater::ViewId;
        let running = TipThumbJob {
            job_id: JobId::from_raw(7),
            view_id: ViewId(3),
            source_id: 5,
        };
        assert_eq!(
            tip_thumb_action(None, ViewId(3), 5),
            TipThumbAction::Submit { cancel: None }
        );
        assert_eq!(
            tip_thumb_action(Some(running), ViewId(3), 5),
            TipThumbAction::AlreadyRunning
        );
        // 別の項目・別のビューなら前のジョブを取り消して投入し直す。
        for (view, sid) in [(ViewId(3), 6), (ViewId(4), 5)] {
            assert_eq!(
                tip_thumb_action(Some(running), view, sid),
                TipThumbAction::Submit {
                    cancel: Some(JobId::from_raw(7))
                },
                "{view:?} {sid}"
            );
        }
    }

    /// チップの要求は 1 項目 1 本で、可視範囲の解決（`roles_updater`）には載らない。
    #[test]
    fn tip_thumbnail_request_runs_one_job_outside_the_roles_updater() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, thumbnail_role_submitted,
        };
        let mut state = create_test_state();
        let (pending, _) = seed_tip_list(&mut state, images(5));
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;

        *pending.lock().unwrap() = Some((2, 2));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let first = state.ui.tip_thumb_job.expect("投入される");
        assert_eq!((first.view_id, first.source_id), (view_id, 2));
        assert!(pending.lock().unwrap().is_none(), "要求は取り出される");
        assert!(
            !thumbnail_role_submitted(&state, 2),
            "詳細表示の可視範囲の解決にサムネイルは載らない（チップは別口）"
        );

        // 同じ項目に止まり直しても投入し直さない。
        *pending.lock().unwrap() = Some((2, 2));
        RolesController::request_tip_thumbnail(&mut state, 0);
        assert_eq!(state.ui.tip_thumb_job, Some(first));

        // 別の項目なら置き換わる。
        *pending.lock().unwrap() = Some((3, 3));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let second = state.ui.tip_thumb_job.expect("置き換わる");
        assert_eq!(second.source_id, 3);
        assert_ne!(second.job_id, first.job_id);
    }

    /// 結果はジョブ ID で振り分けてビューの `apply_tip_thumbnail` へ届け、取り消し済み（置き換え
    /// 済み）のジョブの遅れた結果は届けない。アイコンへのフォールバックは「作れなかった」。
    #[test]
    fn tip_thumbnail_result_routes_by_job_id() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut state = create_test_state();
        let (pending, tips) = seed_tip_list(&mut state, images(5));
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let payload = |job_id, index, value| RoleResolvedPayload {
            job_id,
            view_id,
            index,
            kind: RoleKind::Thumbnail,
            value,
        };

        *pending.lock().unwrap() = Some((1, 1));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let stale = state.ui.tip_thumb_job.unwrap().job_id;
        *pending.lock().unwrap() = Some((2, 2));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let live = state.ui.tip_thumb_job.unwrap().job_id;

        RolesController::handle_role_resolved(
            &mut state,
            payload(stale, 1, RoleValue::Thumbnail(Box::new(StubThumb(11)))),
        );
        assert!(tips.lock().unwrap().is_empty(), "置き換え済みの結果は届かない");

        RolesController::handle_role_resolved(
            &mut state,
            payload(live, 2, RoleValue::Thumbnail(Box::new(StubThumb(22)))),
        );
        assert_eq!(*tips.lock().unwrap(), vec![(2, Some(22))]);
        assert_eq!(state.ui.tip_thumb_job, None, "届いたら待ちを外す");

        *pending.lock().unwrap() = Some((3, 3));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let icon_job = state.ui.tip_thumb_job.unwrap().job_id;
        RolesController::handle_role_resolved(
            &mut state,
            payload(icon_job, 3, RoleValue::Icon(Default::default())),
        );
        assert_eq!(tips.lock().unwrap().last(), Some(&(3, None)));
    }

    /// タブの後始末で、そのタブのチップ用ジョブも外す（届け先が無くなるため）。
    #[test]
    fn cleanup_drops_the_tip_job_of_the_view() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut state = create_test_state();
        let (pending, _) = seed_tip_list(&mut state, images(3));
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        *pending.lock().unwrap() = Some((1, 1));
        RolesController::request_tip_thumbnail(&mut state, 0);
        assert!(state.ui.tip_thumb_job.is_some());
        RolesController::cleanup_roles_for_view(&mut state, view_id);
        assert_eq!(state.ui.tip_thumb_job, None);
    }

    /// 列の解決ゲートは **詳細（List）モードで列が可視のとき** だけ立つ（#1105 / #1373）。
    /// グリッド／ツリーには列そのものが無いので、可視集合に残っていても投入しない。
    #[test]
    fn column_roles_are_wanted_only_for_the_list_mode_with_the_status_column() {
        use crate::application::roles_updater::RoleKind;
        let with_status = [columns::NAME, columns::STATUS];
        let without = [columns::NAME, columns::SIZE];
        assert_eq!(
            column_roles_wanted(ViewMode::List, &with_status),
            vec![RoleKind::SyncStatus]
        );
        assert_eq!(column_roles_wanted(ViewMode::List, &without), Vec::new());
        for mode in [ViewMode::Grid, ViewMode::Tree] {
            assert_eq!(
                column_roles_wanted(mode, &with_status),
                Vec::new(),
                "{mode:?}"
            );
        }
        // 複数の非同期解決列が可視なら、可視順にすべて要求される（#1373）。
        let with_status_and_zone = [columns::NAME, columns::STATUS, columns::ZONE];
        assert_eq!(
            column_roles_wanted(ViewMode::List, &with_status_and_zone),
            vec![RoleKind::SyncStatus, RoleKind::ZoneId]
        );
    }

    /// 既知の状態はラベルへ、未知値・状態なしは空セルへ落ちる（#1105）。未知値にラベルを当てると、
    /// 実測していない状態を断定して表示することになる。
    #[test]
    fn sync_status_cell_text_maps_known_states_and_blanks_the_rest() {
        use crate::domain::sync_status::SyncStatus;
        for s in [
            SyncStatus::OnlineOnly,
            SyncStatus::AvailableOnDevice,
            SyncStatus::AlwaysAvailable,
            SyncStatus::SyncPending,
            SyncStatus::Excluded,
        ] {
            assert!(
                !sync_status_cell_text(Some(s)).is_empty(),
                "{s:?} にはラベルが要る"
            );
        }
        assert_eq!(sync_status_cell_text(Some(SyncStatus::Unknown(7))), "");
        assert_eq!(sync_status_cell_text(None), "");
    }

    /// 全ゾーン値（`ZoneId::Unknown` を含む）はラベルへ、ストリームを持たない項目（`None`）は
    /// 空セルへ落ちる（#1373）。`SyncStatus` と違い `ZoneId::Unknown` にも「不明なゾーン」の
    /// ラベルがあるので、空セルになるのは `None` だけ。
    #[test]
    fn zone_cell_text_maps_every_zone_and_blanks_none() {
        use crate::domain::zone_identifier::ZoneId;
        for z in ZoneId::ALL {
            assert!(
                !zone_cell_text(Some(*z)).is_empty(),
                "{z:?} にはラベルが要る"
            );
        }
        assert_eq!(zone_cell_text(None), "");
    }

    /// 「状態」列のラベルキーが en/ja 双方の ftl に定義されていること（#1105）。
    ///
    /// 列ラベルも状態値も動的キー解決（[`crate::infrastructure::i18n::tr`]）なので、キーが無くても
    /// **ビルドは通り、実行時に ID 文字列がそのまま画面へ出る**（`columns.rs` が明記しているのと
    /// 同じトレードオフ）。i18n ローダーはテストで未初期化＝`tr` が常に ID を返すため、解決結果では
    /// 検出できない。ftl の中身を直接見る。
    #[test]
    fn status_column_labels_exist_in_both_catalogs() {
        use crate::domain::sync_status::SyncStatus;
        const EN: &str = include_str!("../../../../assets/i18n/en/nextfiler.ftl");
        const JA: &str = include_str!("../../../../assets/i18n/ja/nextfiler.ftl");
        let mut keys: Vec<&str> = vec![
            columns::column_def(columns::STATUS)
                .expect("状態列がレジストリに在ること")
                .label_key,
        ];
        keys.extend(
            [
                SyncStatus::OnlineOnly,
                SyncStatus::AvailableOnDevice,
                SyncStatus::AlwaysAvailable,
                SyncStatus::SyncPending,
                SyncStatus::Excluded,
            ]
            .iter()
            .filter_map(|s| s.label_key()),
        );
        for (lang, catalog) in [("en", EN), ("ja", JA)] {
            for key in &keys {
                assert!(
                    catalog
                        .lines()
                        .any(|l| l.trim_start().starts_with(&format!("{key} ="))),
                    "{lang} の ftl に `{key}` が無い"
                );
            }
        }
    }

    /// 「ゾーン」列のラベルキーと全ゾーン値のラベルキーが en/ja 双方の ftl に定義されていること
    /// （#1373）。理由は `status_column_labels_exist_in_both_catalogs` と同じ
    /// （動的キー解決なのでビルドは通ってしまう）。
    #[test]
    fn every_zone_label_key_exists_in_both_catalogs() {
        use crate::domain::zone_identifier::ZoneId;
        const EN: &str = include_str!("../../../../assets/i18n/en/nextfiler.ftl");
        const JA: &str = include_str!("../../../../assets/i18n/ja/nextfiler.ftl");
        let mut keys: Vec<&str> = vec![
            columns::column_def(columns::ZONE)
                .expect("ゾーン列がレジストリに在ること")
                .label_key,
        ];
        keys.extend(ZoneId::ALL.iter().map(|z| z.label_key()));
        for (lang, catalog) in [("en", EN), ("ja", JA)] {
            for key in &keys {
                assert!(
                    catalog
                        .lines()
                        .any(|l| l.trim_start().starts_with(&format!("{key} ="))),
                    "{lang} の ftl に `{key}` が無い"
                );
            }
        }
    }

    /// `AppMessage::RoleResolved` の同期状態が、**安定 ID と「状態」列**をキーにビューへ届く
    /// （#1105）。表示 index をキーにすると、ソート後や差分適用後に別の行へ値が載る（#548 の型）。
    #[test]
    fn resolved_sync_status_reaches_the_view_keyed_by_stable_id_and_column() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::domain::sync_status::SyncStatus;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 3, RoleKind::SyncStatus);

        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 3,
                kind: RoleKind::SyncStatus,
                value: RoleValue::SyncStatus(Some(SyncStatus::OnlineOnly)),
            },
        );

        let cells = cells.lock().unwrap();
        assert_eq!(
            cells.get(&(3, columns::STATUS)).map(String::as_str),
            Some(sync_status_cell_text(Some(SyncStatus::OnlineOnly)).as_str()),
            "安定 ID 3 の「状態」列へローカライズ済みラベルが載ること"
        );
        assert_eq!(cells.len(), 1, "他の行・他の列へは載らないこと");
    }

    /// 状態を持たない項目（非クラウド等）は空セル＝エントリを作らない（#1105）。
    /// 空文字で埋めるとサイドテーブルが全項目分に膨らむ。
    #[test]
    fn resolved_sync_status_of_none_leaves_the_cell_empty() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 2, RoleKind::SyncStatus);

        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 2,
                kind: RoleKind::SyncStatus,
                value: RoleValue::SyncStatus(None),
            },
        );
        assert!(cells.lock().unwrap().is_empty());
    }

    /// メタデータ列を複数出していても、要求されるロール種別は 1 つだけ（#1385）。6 列が同じ
    /// `RoleKind::Metadata` を要求するため、重複を除かないと同じ種別が列の数だけ並ぶ。他の
    /// 非同期解決列との並びは可視順（最初の出現）を保つ。
    #[test]
    fn column_roles_wanted_dedups_metadata_kind() {
        use crate::application::roles_updater::RoleKind;
        let cols = [
            columns::NAME,
            columns::TITLE,
            columns::ARTIST,
            columns::STATUS,
            columns::PAGES,
        ];
        assert_eq!(
            column_roles_wanted(ViewMode::List, &cols),
            vec![RoleKind::Metadata, RoleKind::SyncStatus]
        );
        assert_eq!(
            column_roles_wanted(ViewMode::Grid, &cols),
            Vec::new(),
            "グリッドには列が無い"
        );
    }

    /// 各フィールドの整形（#1385）。日時は更新日時列と同じ `%Y/%m/%d %H:%M` のローカル時刻、
    /// 画像サイズは両方そろったときだけ `16 × 8`、アーティストは `; ` 連結、値なしは空文字。
    #[test]
    fn metadata_cell_text_formats_each_field() {
        use crate::domain::item_metadata::{ItemMetadata, MetadataField};
        use chrono::TimeZone;
        let taken: std::time::SystemTime = chrono::Local
            .with_ymd_and_hms(2021, 5, 6, 7, 8, 9)
            .single()
            .expect("unambiguous local time")
            .into();
        let m = ItemMetadata {
            date_taken: Some(taken),
            width: Some(16),
            height: Some(8),
            title: Some("曲タイトル".into()),
            artists: vec!["歌手A".into(), "歌手B".into()],
            album: Some("アルバムX".into()),
            page_count: Some(7),
        };
        let text = |f| metadata_cell_text(f, Some(&m));
        assert_eq!(text(MetadataField::DateTaken), "2021/05/06 07:08");
        assert_eq!(text(MetadataField::Dimensions), "16 \u{00D7} 8");
        assert_eq!(text(MetadataField::Title), "曲タイトル");
        assert_eq!(text(MetadataField::Artist), "歌手A; 歌手B");
        assert_eq!(text(MetadataField::Album), "アルバムX");
        assert_eq!(text(MetadataField::PageCount), "7");

        // 幅だけでは画像サイズを出さない。値なし・メタデータなしはすべて空文字。
        let width_only = ItemMetadata {
            width: Some(16),
            ..Default::default()
        };
        assert_eq!(
            metadata_cell_text(MetadataField::Dimensions, Some(&width_only)),
            ""
        );
        for f in MetadataField::ALL {
            assert_eq!(
                metadata_cell_text(f, Some(&ItemMetadata::default())),
                "",
                "{f:?}"
            );
            assert_eq!(metadata_cell_text(f, None), "", "{f:?}");
        }
    }

    /// `AppMessage::RoleResolved` のメタデータが、**安定 ID と 6 つのメタデータ列**をキーにビューへ
    /// 届く（#1385）。値を持つフィールドの列だけにエントリができ、他の行・列へは載らない。
    #[test]
    fn resolved_metadata_reaches_all_six_columns_keyed_by_stable_id() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::domain::item_metadata::ItemMetadata;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::TITLE);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 3, RoleKind::Metadata);

        let m = ItemMetadata {
            date_taken: Some(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(86_400 * 365),
            ),
            width: Some(16),
            height: Some(8),
            title: Some("題".into()),
            artists: vec!["甲".into(), "乙".into()],
            album: Some("盤".into()),
            page_count: Some(7),
        };
        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 3,
                kind: RoleKind::Metadata,
                value: RoleValue::Metadata(Some(std::sync::Arc::new(m.clone()))),
            },
        );

        let cells = cells.lock().unwrap();
        for (column, field) in columns::METADATA_COLUMNS {
            assert_eq!(
                cells.get(&(3, column)).map(String::as_str),
                Some(metadata_cell_text(field, Some(&m)).as_str()),
                "{column:?}"
            );
        }
        assert_eq!(cells.len(), 6, "他の行・他の列へは載らないこと");
    }

    /// 値を持たない項目（`None`）は 6 列とも空セル＝エントリを作らない（#1385）。
    #[test]
    fn resolved_metadata_of_none_leaves_every_cell_empty() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::TITLE);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 2, RoleKind::Metadata);

        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 2,
                kind: RoleKind::Metadata,
                value: RoleValue::Metadata(None),
            },
        );
        assert!(cells.lock().unwrap().is_empty());
    }

    /// `AppMessage::RoleResolved` のゾーンが、**安定 ID と「ゾーン」列**をキーにビューへ届く
    /// （#1373）。`resolved_sync_status_reaches_the_view_keyed_by_stable_id_and_column` と同形。
    #[test]
    fn resolved_zone_id_reaches_the_view_keyed_by_stable_id_and_column() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::domain::zone_identifier::ZoneId;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::ZONE);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 3, RoleKind::ZoneId);

        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 3,
                kind: RoleKind::ZoneId,
                value: RoleValue::ZoneId(Some(ZoneId::Internet)),
            },
        );

        let cells = cells.lock().unwrap();
        assert_eq!(
            cells.get(&(3, columns::ZONE)).map(String::as_str),
            Some(zone_cell_text(Some(ZoneId::Internet)).as_str()),
            "安定 ID 3 の「ゾーン」列へローカライズ済みラベルが載ること"
        );
        assert_eq!(cells.len(), 1, "他の行・他の列へは載らないこと");
    }

    /// WSL のディストリビューション共有ルートは virtual 扱い＝シェル API に渡さない
    /// （#658 レビュー P1）。`wsl://` セクション一覧とピン留め一覧の両方がこの判定を通る。
    #[test]
    fn wsl_distribution_share_root_resolves_as_virtual() {
        for p in [
            r"\\wsl.localhost\Ubuntu",
            r"\\wsl.localhost\Ubuntu-24.04",
            r"\\wsl.localhost\docker-desktop",
            r"\\wsl$\Ubuntu",
        ] {
            assert!(resolves_as_virtual(&PathBuf::from(p)), "{p}");
        }
    }

    /// 共有ルート**配下**は実アイコンを解決する。ここまで virtual にすると WSL 内の
    /// ファイルが全部同じ汎用アイコンになってしまう（既に列挙でマウント済みなので
    /// シェル解決の追加コストも無い）。
    #[test]
    fn paths_inside_a_distribution_resolve_for_real() {
        for p in [
            r"\\wsl.localhost\Ubuntu\home",
            r"\\wsl.localhost\Ubuntu\etc\hosts",
        ] {
            assert!(!resolves_as_virtual(&PathBuf::from(p)), "{p}");
        }
    }

    /// 異常名を含むパスは virtual 扱い＝シェル API に渡さない（#1719）。
    ///
    /// `SHGetFileInfoW` はこの名前で失敗し、戻り値を見ない `get_file_icon` はゼロ値の
    /// `SHFILEINFOW` から**索引 0 のアイコン**を作る。判定に入れておけば種別＋拡張子ベースの
    /// 普通のアイコンが出る。**葉だけでなく祖先も見る**——`dotdir.` の中身は全部シェルで
    /// 指せない。
    #[test]
    fn paths_with_abnormal_names_resolve_as_virtual() {
        for p in [
            r"C:\dir\dot.",
            "C:\\dir\\space ",
            r"C:\dir\CON",
            // 祖先が異常名なら配下も指せない
            r"C:\dotdir.\child.txt",
            r"C:\AUX\sub\deep.txt",
        ] {
            assert!(resolves_as_virtual(&PathBuf::from(p)), "{p}");
        }
        // 予約名 + 拡張子は普通のファイル（#1706 の粒度をここでも崩さない）。
        for p in [r"C:\dir\CON.txt", r"C:\dir\a.b", "C:\\dir\\a b"] {
            assert!(!resolves_as_virtual(&PathBuf::from(p)), "{p}");
        }
    }

    /// 既存の判定（クラウド URL / ID・相対パス・シェルパースネーム・ローカル実パス）を
    /// 変えていないこと。
    #[test]
    fn existing_classification_is_unchanged() {
        for virtual_path in [
            "https://contoso.sharepoint.com/sites/Team",
            "gdrive://abc123",
            r"folder\file.txt", // アーカイブ内などの相対パス
        ] {
            assert!(
                resolves_as_virtual(&PathBuf::from(virtual_path)),
                "{virtual_path}"
            );
        }
        for real_path in [
            r"C:\Users\foo",
            r"C:\",
            r"\\server\share", // WSL 以外の UNC は従来どおり実解決
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", // シェルパースネーム
        ] {
            assert!(
                !resolves_as_virtual(&PathBuf::from(real_path)),
                "{real_path}"
            );
        }
    }

    /// `entry_fs` が載るのは「書庫の現在地・ファイル行・FS あり」のときだけ（#1445）。
    /// 実パス、ディレクトリ、FS なしのどれかで載ると、書庫外の項目を読みに行く／中身のない行を
    /// 読むことになる。
    #[test]
    fn build_role_item_attaches_entry_fs_only_inside_archive() {
        use crate::domain::FileItem;
        use crate::domain::file_system::{FileSystem, FileType};
        use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use std::sync::Arc;

        let fs: Arc<dyn FileSystem> = Arc::new(ArchiveFileSystem::new(
            PathBuf::from("no-such.zip"),
            Arc::new(ZipArchiveProvider::default()),
        ));
        let archive = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\work\\a.zip"))),
            internal_path: PathBuf::new(),
        };
        let physical = VirtualPath::Physical(PathBuf::from("C:\\work"));
        let file = FileItem::new(
            "a.jpg".to_string(),
            PathBuf::from("pics/a.jpg"),
            FileType::File,
            1,
            None,
            0,
        );
        let dir = FileItem::new(
            "pics".to_string(),
            PathBuf::from("pics"),
            FileType::Directory,
            0,
            None,
            0,
        );
        let entry_fs = |item: &FileItem, cur: &VirtualPath, fs: Option<&Arc<dyn FileSystem>>| {
            build_role_item(0, item, cur, 96, fs)
                .expect("role item")
                .entry_fs
        };
        assert!(entry_fs(&file, &archive, Some(&fs)).is_some());
        assert!(entry_fs(&dir, &archive, Some(&fs)).is_none());
        assert!(entry_fs(&file, &physical, Some(&fs)).is_none());
        assert!(entry_fs(&file, &archive, None).is_none());
    }
}
