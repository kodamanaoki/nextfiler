//! 統合スキームレジストリ（#777, 親 #743 P1）。
//!
//! セクション疑似ルート（`home://` / `pinned://` / `tag://` / `drives://` / `cloud://` /
//! `sync://` / `wsl://` / `devices://`）とクラウドサービス
//! （SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud）の記述子を **単一のテーブル**
//! [`scheme_descriptors`] に集約する。以前は `SectionSpec`（application）と
//! `CloudServiceSpec`（infrastructure）に二重管理され、「クラウドか」「セクションか」の
//! 判定や表示名・アイコン・有効判定・ルート VirtualPath がこの 2 定義と各所の手書き
//! `matches!` に散在していた（定義が食い違い、Dropbox/Box の取りこぼしを生んでいた）。
//!
//! 本テーブルを単一ソースとし、既存の [`SectionSpec`] / [`CloudServiceSpec`] は
//! **このテーブルからの射影ビュー**に降格する（公開シグネチャ・フィールド名は不変で、
//! 呼び出し側は無変更）。ケイパビリティ列（`is_cloud` / `is_section` / `id_based` /
//! `requires_login`）は後続 P2〜P4（#743）で消費側を寄せるための枠。
//!
//! 層配置: FS 構築（`make_fs`）と i18n を含むため pure domain には置けず、`section_spec`
//! と同じ application 層に置く。`VirtualPath` 側は domain の純粋判別子
//! （`is_cloud` / `service_type` / `is_id_based`, #777）を持つ二層構成。

use super::CloudFileSystems;
use crate::domain::FileSystem;
use crate::domain::auth::ServiceType;
use crate::domain::config::{AppConfig, ConfigStore};
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
use crate::infrastructure::devices_root_filesystem::{DEVICES_ROOT_PATH, build_devices_children};
use crate::infrastructure::drives_root_filesystem::{DRIVES_ROOT_PATH, build_drives_children};
use crate::infrastructure::home_root_filesystem::{HOME_ROOT_PATH, build_home_children};
use crate::infrastructure::pinned_root_filesystem::{PINNED_ROOT_PATH, build_pinned_children};
use crate::infrastructure::section_root_filesystem::SectionRootFileSystem;
use crate::infrastructure::synced_folders_filesystem::{SYNCED_ROOT_PATH, build_synced_children};
use crate::infrastructure::tag_aggregate_filesystem::{TAG_ROOT_PATH, build_tag_children};
use crate::infrastructure::wsl_root_filesystem::{WSL_ROOT_PATH, build_wsl_children};
use std::path::PathBuf;
use std::sync::Arc;

/// ローカル FS とクラウド FS 保管庫から、セクションの読み取り専用疑似 FS を構築する
/// ファクトリ。ルート解決（`FileSystemRouter`）とツリー展開（`tree_controller`）が
/// 同じ依存から呼ぶ。
pub type MakeSectionFs = fn(&Arc<dyn FileSystem>, &Arc<CloudFileSystems>) -> Arc<dyn FileSystem>;

/// スキーム記述子の種別。セクション見出し（疑似ルート）かクラウドサービスか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemeKind {
    /// セクション見出し（`drives://` / `cloud://` / `pinned://` 等、全 8 種は
    /// [`scheme_descriptors`]）。実 FS を持たない合成ビュー。
    Section,
    /// クラウドサービスのルート（SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud）。
    Cloud,
}

/// スキーム（セクション／クラウド）1 件の統合記述子。単一ソース [`scheme_descriptors`] の要素。
///
/// セクション固有列（`make_fs`）とクラウド固有列（`svg_res_id` / `root_vpath` / `enabled`）は
/// 該当しない種別では `None`。ケイパビリティ列は消費側集約（P2〜P4）のための枠。
pub struct SchemeDescriptor {
    /// 自ルートの照合キー（`"drives://"` / `"gdrive://root"` 等）。判定・生成の単一キー。
    pub root_path: &'static str,
    /// 見出し／サービスのローカライズ表示名（ツリー見出し・タブ名・履歴表示の単一ソース）。
    pub display_name: fn() -> String,
    /// 種別（セクション／クラウド）。
    pub kind: SchemeKind,
    /// クラウドの認証サービス種別（セクション・種別非依存は `None`）。
    /// OneDrive ルートは personal/business を含む合成ルートのため `None`（実 personal/business の
    /// 判別は個々の `VirtualPath::service_type()` が URL で行う, #777）。
    pub service_type: Option<ServiceType>,
    /// ツリー/一覧アイコンの SVG リソース ID（クラウドのみ、resources.rc）。
    pub svg_res_id: Option<u16>,
    /// ルート VirtualPath（クラウドのみ。表示名付きセグメント等、`from_string` に頼らない正規形）。
    pub root_vpath: Option<fn() -> VirtualPath>,
    /// 設定上有効か（クラウドのみ。#639、未設定は無効）。
    pub enabled: Option<fn(&AppConfig) -> bool>,
    /// 疑似 FS を構築するファクトリ（セクションのみ）。構成は随時変わるため解決のたび構築する。
    pub make_fs: Option<MakeSectionFs>,

    // ─── ケイパビリティ枠（#777、P2〜P4 で消費側を寄せる）────────────────────
    /// クラウドストレージか（`VirtualPath::is_cloud()` と対応）。
    pub is_cloud: bool,
    /// セクション見出し（疑似ルート）か。
    pub is_section: bool,
    /// 不透明 ID ベース（Google Drive / Box / pCloud。`VirtualPath::is_id_based()` と対応）。
    pub id_based: bool,
    /// 表示に対話的ログインを要するか（クラウドは全て要ログイン）。
    pub requires_login: bool,
}

/// セクション見出し（表示順: ホーム→ピン留め→タグ→ドライブ→クラウドドライブ→同期フォルダー→WSL→
/// デバイス）＋クラウドサービス（SharePoint→OneDrive→Google Drive→Dropbox→Box→pCloud）の統合定義列。**唯一の記述子ソース**。
///
/// スキーム／サービスの追加・変更はここ 1 箇所で完結する（ルート解決・ツリー展開・見出し名・
/// アイコン・有効判定・ルート VirtualPath・ケイパビリティが揃う）。
pub fn scheme_descriptors() -> Vec<SchemeDescriptor> {
    vec![
        // ─── セクション見出し（疑似ルート）───────────────────────────────
        SchemeDescriptor {
            root_path: HOME_ROOT_PATH,
            display_name: || crate::fl!("tree-home"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            // ホームの中身はカードビューが描くため、列挙側は常に空（#681）。依存も要らない。
            make_fs: Some(|_local_fs, _cloud_fs| {
                Arc::new(SectionRootFileSystem::new(
                    HOME_ROOT_PATH,
                    || crate::fl!("tree-home"),
                    Box::new(build_home_children),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        SchemeDescriptor {
            root_path: PINNED_ROOT_PATH,
            display_name: || crate::fl!("tree-section-pinned"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, cloud_fs| {
                let manager = cloud_fs.pinned_folder_manager();
                Arc::new(SectionRootFileSystem::new(
                    PINNED_ROOT_PATH,
                    || crate::fl!("tree-section-pinned"),
                    Box::new(move || build_pinned_children(&manager)),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        // タグ（#1318）。ピン留めの直後＝「場所に依らない整理軸」を上に、実在の入れ物
        // （ドライブ・クラウド・WSL）を下に置く並び。子は登録済みタグで、行き先は
        // `tag://{id}`（そこから先は `TagAggregateFileSystem` が受ける）。
        //
        // **タグが 0 件でも見出しは出す**（`build_tag_children` が空を返すだけ）。ピン留めと
        // 同じ扱いで、`cloud://` / `wsl://` が空のとき消えるのとは意味が違う——あちらは
        // 「使える構成が無い」、こちらは「まだ使っていない」。設定 `[tags] enabled = false`
        // での非表示は presentation 層（ツリー構築）が判断する。
        SchemeDescriptor {
            root_path: TAG_ROOT_PATH,
            display_name: || crate::fl!("tree-section-tags"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, cloud_fs| {
                let store = cloud_fs.tag_manager();
                Arc::new(SectionRootFileSystem::new(
                    TAG_ROOT_PATH,
                    || crate::fl!("tree-section-tags"),
                    Box::new(move || build_tag_children(&store)),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        SchemeDescriptor {
            root_path: DRIVES_ROOT_PATH,
            display_name: || crate::fl!("tree-section-drives"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|local_fs, _cloud_fs| {
                let local_fs = local_fs.clone();
                Arc::new(SectionRootFileSystem::new(
                    DRIVES_ROOT_PATH,
                    || crate::fl!("tree-section-drives"),
                    Box::new(move || build_drives_children(&local_fs)),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        SchemeDescriptor {
            root_path: CLOUD_ROOT_PATH,
            display_name: || crate::fl!("tree-section-cloud"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, cloud_fs| {
                let config_store = cloud_fs.config_store();
                Arc::new(SectionRootFileSystem::new(
                    CLOUD_ROOT_PATH,
                    || crate::fl!("tree-section-cloud"),
                    Box::new(move || build_cloud_children(&config_store)),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        // 同期フォルダー（#1508）。cloud（API 直結）とは別節: cloud はサービス有効トグルに
        // 連動する API 接続、こちらはローカルの実パス（OneDrive 等の同期クライアントが
        // 作ったフォルダー）。0 件なら見出しごと出さない（WSL と同じ）。
        SchemeDescriptor {
            root_path: SYNCED_ROOT_PATH,
            display_name: || crate::fl!("tree-section-synced"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, _cloud_fs| {
                Arc::new(SectionRootFileSystem::new(
                    SYNCED_ROOT_PATH,
                    || crate::fl!("tree-section-synced"),
                    Box::new(build_synced_children),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        SchemeDescriptor {
            root_path: WSL_ROOT_PATH,
            display_name: || crate::fl!("tree-section-wsl"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            // 子はレジストリの登録内容だけで決まり、ローカル FS もクラウド FS も要らない。
            make_fs: Some(|_local_fs, _cloud_fs| {
                Arc::new(SectionRootFileSystem::new(
                    WSL_ROOT_PATH,
                    || crate::fl!("tree-section-wsl"),
                    Box::new(build_wsl_children),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        // デバイス（#1401）。つながっている WPD（MTP/PTP）デバイスの一覧で、行き先は
        // `wpd://<名前>/`。WSL と違い 0 台でも見出しは出す（デバイスは起動後に抜き差しされ、
        // 見出しが入口になる）。子の列挙は OS の PnP 一覧を読むだけでデバイスとは通信しない。
        SchemeDescriptor {
            root_path: DEVICES_ROOT_PATH,
            display_name: || crate::fl!("tree-section-devices"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, _cloud_fs| {
                Arc::new(SectionRootFileSystem::new(
                    DEVICES_ROOT_PATH,
                    || crate::fl!("tree-section-devices"),
                    Box::new(build_devices_children),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        // ─── クラウドサービス ───────────────────────────────────────────
        SchemeDescriptor {
            root_path: crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH,
            display_name: || crate::fl!("tree-sharepoint"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::SharePoint),
            svg_res_id: Some(107),
            root_vpath: Some(|| {
                VirtualPath::Physical(PathBuf::from(
                    crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH,
                ))
            }),
            enabled: Some(AppConfig::sharepoint_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: false,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
            display_name: || crate::fl!("tree-onedrive"),
            kind: SchemeKind::Cloud,
            // OneDrive ルートは personal/business 双方の入口を含む合成ルートのため単一種別に
            // 定まらない（実 personal/business は VirtualPath::service_type() が URL で判別）。
            service_type: None,
            svg_res_id: Some(108),
            root_vpath: Some(|| {
                VirtualPath::Physical(PathBuf::from(
                    crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
                ))
            }),
            enabled: Some(AppConfig::onedrive_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: false,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: "gdrive://root",
            display_name: || crate::fl!("tree-google-drive"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::GoogleDrive),
            svg_res_id: Some(109),
            root_vpath: Some(|| VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            }),
            enabled: Some(AppConfig::google_drive_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: true,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: "https://www.dropbox.com/home",
            display_name: || crate::fl!("tree-dropbox"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::Dropbox),
            svg_res_id: Some(111),
            root_vpath: Some(|| VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            }),
            enabled: Some(AppConfig::dropbox_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: false,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: "box://0",
            display_name: || crate::fl!("tree-box"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::Box),
            svg_res_id: Some(112),
            root_vpath: Some(|| VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            }),
            enabled: Some(AppConfig::box_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: true,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: "pcloud://d0",
            display_name: || crate::fl!("tree-pcloud"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::PCloud),
            svg_res_id: Some(118),
            root_vpath: Some(|| VirtualPath::PCloud {
                segments: vec![("d0".into(), "pCloud".into())],
            }),
            enabled: Some(AppConfig::pcloud_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: true,
            requires_login: true,
        },
    ]
}

/// パス文字列に対応する統合記述子を返す（該当なしは `None`）。
pub fn descriptor_for(path: &str) -> Option<SchemeDescriptor> {
    scheme_descriptors()
        .into_iter()
        .find(|d| d.root_path == path)
}

/// `VirtualPath` に対応する統合記述子を返す（該当なしは `None`）。
///
/// **パスを文字列へ落としてから [`descriptor_for`] を引いてはいけない。** ID ベース
/// （Google Drive / Box）はどちらの文字列化も登録キーと一致しない:
///
/// - `to_path_buf()` は**末尾 ID だけ**に潰れる（`root` / `0`）。
/// - `to_canonical_url()` は**表示名を含む**（`gdrive://root:Google%20Drive`）。
///
/// 登録キーは `gdrive://root` / `box://0` / `pcloud://d0` なので、どちらで照合しても ID ベースの
/// サービスだけ静かに引けない（PR#1684 レビュー指摘）。ここでは記述子側の正規ルート
/// （`root_vpath`）と**値で**突き合わせる——ツリーやタブが持つクラウドルートの
/// `VirtualPath` は同じ `root_vpath` から作られるため、型ごとの文字列表現に依存せず一致する。
///
/// セクション見出し（`root_vpath` を持たない疑似ルート）は `Physical` のパス文字列で引く。
pub fn descriptor_for_vpath(vpath: &VirtualPath) -> Option<SchemeDescriptor> {
    scheme_descriptors()
        .into_iter()
        .find(|d| match d.root_vpath {
            Some(make) => make() == *vpath,
            None => {
                matches!(vpath, VirtualPath::Physical(p) if p.to_string_lossy() == d.root_path)
            }
        })
}

/// ルートパス文字列に対応する正規ルート VirtualPath を返す（クラウドのみ、該当なしは `None`）。
///
/// ログイン成功後のルートナビゲーション（`app_messages`）が、`GoogleDrive { segments: ... }`
/// 等を手書き再構築せずここから引くための単一ソース（二重管理の解消, #777）。
pub fn root_vpath_for(path: &str) -> Option<VirtualPath> {
    descriptor_for(path).and_then(|d| d.root_vpath).map(|f| f())
}

/// クラウド認証サービス種別に対応する統合記述子を返す（非クラウド・未登録は `None`）。
///
/// OneDrive ルートは personal/business を含む合成ルートで `service_type: None` のため、
/// `OneDrivePersonal` / `OneDriveBusiness` を渡しても引けない点に注意（表示ラベルが要る場合は
/// [`service_display_label`] を使う）。ログイン成功後処理（`app_messages`）が `service_type`
/// からルート VirtualPath や `id_based` を引くための入口（#779）。
pub fn descriptor_for_service(service: ServiceType) -> Option<SchemeDescriptor> {
    scheme_descriptors()
        .into_iter()
        .find(|d| d.service_type == Some(service))
}

/// クラウド認証サービス種別に対応する統合記述子を、OneDrive Personal/Business を
/// 合成 OneDrive ルート記述子へ**畳み込んで**返す（非クラウド・未登録は `None`）。
///
/// [`descriptor_for_service`] は畳み込まない（OneDrivePersonal/Business は `None`）のに対し、
/// 表示ラベル・ルート VirtualPath・アイコンは合成 OneDrive ルートへ集約したい。これら
/// 「サービス種別で引く」ヘルパー（[`service_display_label`] / [`root_vpath_for_service`] /
/// [`svg_res_id_for_service`]）は本畳み込み版を共有する（#780）。
fn descriptor_for_service_folded(service: ServiceType) -> Option<SchemeDescriptor> {
    // OneDrive の 2 種別は合成ルート記述子へ正規化する（記述子側は service_type=None のため
    // service_type 一致では引けない）。ルートパスで対応付ける。
    let onedrive_root = matches!(
        service,
        ServiceType::OneDrivePersonal | ServiceType::OneDriveBusiness
    )
    .then_some(crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH);
    scheme_descriptors().into_iter().find(|d| {
        d.is_cloud
            && (d.service_type == Some(service) || onedrive_root.is_some_and(|r| d.root_path == r))
    })
}

/// クラウド認証サービス種別が設定上有効か（#639。未登録の非クラウドは `false`）。
///
/// OneDrive Personal/Business は合成 OneDrive ルート記述子の `onedrive_enabled` へ畳み込む
/// （設定項目が OneDrive でひとまとめのため）。`build_cloud_children` が持っていた
/// 「記述子の `enabled` を引く」判定を、`ServiceType` 起点でも使えるようにした入口（#1055）。
pub fn service_enabled(service: ServiceType, config: &AppConfig) -> bool {
    descriptor_for_service_folded(service)
        .and_then(|d| d.enabled)
        .is_some_and(|f| f(config))
}

/// クラウド認証サービス種別に対応する表示ラベル（統合テーブルの `display_name`）を返す。
///
/// OneDrive Personal/Business は合成 OneDrive ルート記述子のラベルへ集約する。非クラウドは `None`。
/// クラウド接続ダイアログの `service_name`（旧・バリアント個別 match）の単一置換先（#779）。
pub fn service_display_label(service: ServiceType) -> Option<String> {
    descriptor_for_service_folded(service).map(|d| (d.display_name)())
}

/// クラウド認証サービス種別に対応する正規ルート VirtualPath を返す（非クラウドは `None`）。
///
/// OneDrive Personal/Business は合成 OneDrive ルート（`Physical(ONEDRIVE_ROOT_PATH)`）へ
/// 畳み込む。ツリーの祖先疑似ルート展開（`tree_controller`）が各バリアント個別の手書き
/// 再構築をやめてここから引くための単一ソース（#780）。
pub fn root_vpath_for_service(service: ServiceType) -> Option<VirtualPath> {
    descriptor_for_service_folded(service)
        .and_then(|d| d.root_vpath)
        .map(|f| f())
}

/// クラウド認証サービス種別に対応するツリー/タブアイコンの SVG リソース ID を返す
/// （非クラウドは `None`）。
///
/// OneDrive Personal/Business は合成 OneDrive ルートのアイコンへ畳み込む。
/// `icon_helper::get_tab_icon` のクラウド別ハードコード（107/108/109/111/112）の置換先（#780）。
pub fn svg_res_id_for_service(service: ServiceType) -> Option<u16> {
    descriptor_for_service_folded(service).and_then(|d| d.svg_res_id)
}

// ─── セクション射影ビュー（旧 `SectionSpec`。呼び出し側無変更）────────────────

/// セクション疑似ルート 1 件の定義（統合テーブルからの射影ビュー）。
pub struct SectionSpec {
    /// 自ルートの疑似パス（"drives://" 等）。判定・生成の照合キー。
    pub root_path: &'static str,
    /// 見出しのローカライズ表示名（ツリー見出し・タブ名・履歴表示の単一ソース）。
    pub display_name: fn() -> String,
    /// 疑似 FS を構築する。構成（ドライブ/有効サービス/ピン）は随時変わり得るため、
    /// 解決のたびに毎回構築する。
    pub make_fs: MakeSectionFs,
}

impl SectionSpec {
    fn from_descriptor(d: &SchemeDescriptor) -> Option<Self> {
        if d.kind != SchemeKind::Section {
            return None;
        }
        Some(Self {
            root_path: d.root_path,
            display_name: d.display_name,
            make_fs: d.make_fs.expect("section descriptor always has make_fs"),
        })
    }
}

/// セクション見出しの定義列（統合テーブルの Section エントリを表示順のまま射影）。
pub fn section_specs() -> Vec<SectionSpec> {
    scheme_descriptors()
        .iter()
        .filter_map(SectionSpec::from_descriptor)
        .collect()
}

/// パス文字列に対応するセクション定義を返す（該当なしは `None`）。
pub fn section_spec_for(path: &str) -> Option<SectionSpec> {
    scheme_descriptors()
        .iter()
        .filter(|d| d.root_path == path)
        .find_map(SectionSpec::from_descriptor)
}

/// パス文字列がいずれかのセクション見出しか。
pub fn is_section_root(path: &str) -> bool {
    scheme_descriptors()
        .iter()
        .any(|d| d.is_section && d.root_path == path)
}

/// 見出しやシェル名前空間ではない「実体のある場所」か。
///
/// ツリーの**セクション見出し**（`pinned://` / `drives://` / `cloud://` / `wsl://` 等）は、それ自体が
/// 表示のための合成ノードで、覚えておく価値のある置き場所ではない。シェル名前空間
/// （ごみ箱等）はパスとして持ち回れない。この 2 種を除いた場所かを判定する。
///
/// ピン留めの可否（#657）とジャンプリスト掲載の可否（#799）は**同じ集合**でなければならない。
/// ピン留めできた場所がジャンプリストに出ない（あるいはその逆）と説明が付かないため、判定を
/// ここへ 1 本化する。セクションの判定は統合テーブル（[`is_section_root`]）に委ねるので、
/// セクションが増えてもここは変更不要（#658 では個別列挙のままだった `wsl://` が実際にすり抜けた）。
///
/// 除外対象は**見出しそのもの**だけで、その配下の実体（ドライブ `C:\`・WSL の
/// `\\wsl.localhost\Ubuntu` 等）は通常どおり対象になる。
pub fn is_real_location(vpath: &crate::domain::virtual_path::VirtualPath) -> bool {
    use crate::domain::virtual_path::VirtualPath;
    if vpath.is_shell() {
        return false;
    }
    !matches!(vpath, VirtualPath::Physical(p) if is_section_root(&p.to_string_lossy()))
}

// ─── クラウド射影ビュー（旧 `CloudServiceSpec`。呼び出し側無変更）──────────────

/// クラウドサービス 1 件の定義（統合テーブルからの射影ビュー、#656）。
///
/// ツリーのクラウドセクション子（`build_tree_roots`）・`cloud://` の合成リスティング・
/// 一覧アイコン適用が、ラベル/ルートパス/SVG/有効判定/ルート VirtualPath を
/// この単一ソースから引く（サービス追加・変更は統合テーブル 1 箇所で完結する）。
pub struct CloudServiceSpec {
    /// ローカライズ済み表示ラベル。
    pub label: fn() -> String,
    /// ルートロケーション文字列（`FileItem.path` に載せる形）。
    pub root_path: &'static str,
    /// ツリー/一覧アイコンの SVG リソース ID（resources.rc）。
    pub svg_res_id: u16,
    /// ルート VirtualPath（表示名付きセグメント等、`from_string` に頼らない正規形）。
    pub root_vpath: fn() -> VirtualPath,
    /// 設定上有効か（#639。未設定は無効）。
    pub enabled: fn(&AppConfig) -> bool,
}

impl CloudServiceSpec {
    fn from_descriptor(d: &SchemeDescriptor) -> Option<Self> {
        if d.kind != SchemeKind::Cloud {
            return None;
        }
        Some(Self {
            label: d.display_name,
            root_path: d.root_path,
            svg_res_id: d
                .svg_res_id
                .expect("cloud descriptor always has svg_res_id"),
            root_vpath: d
                .root_vpath
                .expect("cloud descriptor always has root_vpath"),
            enabled: d.enabled.expect("cloud descriptor always has enabled"),
        })
    }
}

/// 表示順（SharePoint→OneDrive→Google Drive→Dropbox→Box）のクラウド定義列
/// （統合テーブルの Cloud エントリを射影）。
pub fn cloud_services() -> Vec<CloudServiceSpec> {
    scheme_descriptors()
        .iter()
        .filter_map(CloudServiceSpec::from_descriptor)
        .collect()
}

/// `cloud://` 一覧の項目パス → サービス SVG リソース ID（該当なしは `None`）。
/// これらのルートパスは `cloud://` の合成リスティングにのみ項目として現れる。
pub fn service_svg_id(path: &str) -> Option<u16> {
    cloud_services()
        .iter()
        .find(|s| s.root_path == path)
        .map(|s| s.svg_res_id)
}

/// 「クラウドドライブ」セクション（`cloud://`）直下の項目を構築する（#656 / #664）。
///
/// 設定で有効なクラウドサービスのルートを [`cloud_services`] の定義順（#639、
/// 未設定は無効扱い）で列挙する。統合疑似 FS
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) へ
/// クロージャで注入される。
pub fn build_cloud_children(config_store: &Option<Arc<dyn ConfigStore>>) -> Vec<FileItem> {
    let config = config_store
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();

    cloud_services()
        .iter()
        .filter(|svc| (svc.enabled)(&config))
        .map(|svc| {
            FileItem::new(
                (svc.label)(),
                PathBuf::from(svc.root_path),
                FileType::Directory,
                0,
                None,
                0,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{BoxConfig, OneDriveConfig, PCloudConfig, SharePointConfig};

    /// `VirtualPath` からの引き当ては**全サービスで**成立すること（#1675 / PR#1684 レビュー）。
    ///
    /// ID ベース（Google Drive / Box）を**パス文字列へ落として引くと外れる**ことも同時に
    /// 固定する。外れ方が「その 2 つだけ静かに引けない」なので、URL 形のサービスだけで
    /// 測っていると通り抜ける——実際 #1675 の初版がその形で、クラウド見出しのうち
    /// Google Drive と Box だけロケール切替に追随しなかった。
    #[test]
    fn descriptor_for_vpath_matches_every_root_including_id_based_ones() {
        for d in scheme_descriptors() {
            let Some(make) = d.root_vpath else {
                // セクション見出しは疑似ルートのパスそのもの。
                let vpath = VirtualPath::Physical(PathBuf::from(d.root_path));
                assert_eq!(
                    descriptor_for_vpath(&vpath).map(|f| f.root_path),
                    Some(d.root_path),
                    "セクション見出し {} を引けない",
                    d.root_path
                );
                continue;
            };
            let vpath = make();
            assert_eq!(
                descriptor_for_vpath(&vpath).map(|f| f.root_path),
                Some(d.root_path),
                "{} を正規ルートから引けない",
                d.root_path
            );
            if d.id_based {
                assert_ne!(
                    vpath.to_path_buf().to_string_lossy(),
                    d.root_path,
                    "{} は to_path_buf() では末尾 ID に潰れるはず（前提が変わったらこの関数の存在意義を見直す）",
                    d.root_path
                );
                assert_ne!(
                    vpath.to_canonical_url(),
                    d.root_path,
                    "{} は to_canonical_url() では表示名を含むはず（同上）",
                    d.root_path
                );
            }
        }
    }

    /// レジストリに載っていないパスは `None`（見出しでないノードを訳し直さないため）。
    #[test]
    fn descriptor_for_vpath_ignores_ordinary_locations() {
        assert!(descriptor_for_vpath(&VirtualPath::from_string(r"C:\Users")).is_none());
        assert!(
            descriptor_for_vpath(&VirtualPath::Shell(
                "::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()
            ))
            .is_none()
        );
    }

    // ─── セクション射影 ─────────────────────────────────────────────────

    #[test]
    fn test_lookup_matches_known_section_roots() {
        assert!(is_section_root("home://"));
        assert!(is_section_root("pinned://"));
        assert!(is_section_root("drives://"));
        assert!(is_section_root("cloud://"));
        assert!(is_section_root("wsl://"));
        assert!(is_section_root("devices://"));
        assert!(is_section_root("sync://"));
        assert!(!is_section_root("C:\\"));
        assert!(!is_section_root("gdrive://root"));
        // WSL の実体は UNC パスで、セクション見出しではない。
        assert!(!is_section_root("\\\\wsl.localhost\\Ubuntu"));
    }

    #[test]
    fn test_section_spec_for_returns_matching_display_name() {
        let spec = section_spec_for("drives://").expect("drives is a section root");
        assert_eq!(spec.root_path, "drives://");
        assert!(!(spec.display_name)().is_empty());
        assert!(section_spec_for("C:\\").is_none());
    }

    /// セクション見出しは表示順（ピン留め→タグ→ドライブ→クラウドドライブ→同期フォルダー→WSL→デバイス）で射影される。
    /// 件数だけを見ていると、追加したセクションが末尾以外へ紛れ込んでも気づけない。
    #[test]
    fn test_section_specs_are_in_display_order() {
        let roots: Vec<_> = section_specs().iter().map(|s| s.root_path).collect();
        assert_eq!(
            roots,
            vec![
                "home://",
                "pinned://",
                "tag://",
                "drives://",
                "cloud://",
                "sync://",
                "wsl://",
                "devices://"
            ]
        );
    }

    // ─── クラウド射影 ───────────────────────────────────────────────────

    #[test]
    fn test_cloud_services_are_six_in_order() {
        let roots: Vec<_> = cloud_services().iter().map(|s| s.root_path).collect();
        assert_eq!(
            roots,
            vec![
                "sharepoint-root://",
                "onedrive-root://",
                "gdrive://root",
                "https://www.dropbox.com/home",
                "box://0",
                "pcloud://d0",
            ]
        );
    }

    #[test]
    fn test_service_svg_id_lookup() {
        assert_eq!(service_svg_id("gdrive://root"), Some(109));
        assert_eq!(service_svg_id("box://0"), Some(112));
        assert_eq!(service_svg_id("pcloud://d0"), Some(118));
        assert_eq!(service_svg_id("C:\\"), None);
        // セクションルートはクラウドサービスではないため None。
        assert_eq!(service_svg_id("cloud://"), None);
    }

    struct FixedConfigStore(AppConfig);

    impl ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    fn paths(items: &[FileItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn test_build_cloud_children_no_store_lists_nothing() {
        assert!(build_cloud_children(&None).is_empty());
    }

    #[test]
    fn test_build_cloud_children_lists_only_enabled_services() {
        let config = AppConfig {
            sharepoint: Some(SharePointConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let store: Option<Arc<dyn ConfigStore>> = Some(Arc::new(FixedConfigStore(config)));
        let items = build_cloud_children(&store);
        assert_eq!(paths(&items), vec!["sharepoint-root://", "box://0"]);
    }

    /// `[pcloud] enabled = true` にすると、クラウドセクションの末尾（定義順）に並ぶ。
    #[test]
    fn test_build_cloud_children_lists_pcloud_when_enabled() {
        let config = AppConfig {
            box_storage: Some(BoxConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            pcloud: Some(PCloudConfig {
                enabled: Some(true),
            }),
            ..Default::default()
        };
        let store: Option<Arc<dyn ConfigStore>> = Some(Arc::new(FixedConfigStore(config)));
        assert_eq!(
            paths(&build_cloud_children(&store)),
            vec!["box://0", "pcloud://d0"]
        );
        assert!(service_enabled(
            ServiceType::PCloud,
            &AppConfig {
                pcloud: Some(PCloudConfig {
                    enabled: Some(true)
                }),
                ..Default::default()
            }
        ));
        assert!(!service_enabled(ServiceType::PCloud, &AppConfig::default()));
    }

    #[test]
    fn test_build_cloud_children_all_disabled_is_empty() {
        let store: Option<Arc<dyn ConfigStore>> =
            Some(Arc::new(FixedConfigStore(AppConfig::default())));
        assert!(build_cloud_children(&store).is_empty());
    }

    /// `ServiceType` 起点の有効判定（#1055）。未設定は無効、非クラウドは常に無効。
    #[test]
    fn test_service_enabled_reads_descriptor_flag() {
        let config = AppConfig {
            sharepoint: Some(SharePointConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(service_enabled(ServiceType::SharePoint, &config));
        assert!(!service_enabled(ServiceType::Dropbox, &config));
        // 未設定（既定）は無効扱い。
        assert!(!service_enabled(
            ServiceType::SharePoint,
            &AppConfig::default()
        ));
    }

    /// OneDrive Personal/Business は合成 OneDrive ルートの `onedrive_enabled` へ畳み込む。
    /// 記述子側は `service_type: None` なので、畳み込まないと常に無効になってしまう。
    #[test]
    fn test_service_enabled_folds_onedrive_variants() {
        let config = AppConfig {
            onedrive: Some(OneDriveConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(service_enabled(ServiceType::OneDrivePersonal, &config));
        assert!(service_enabled(ServiceType::OneDriveBusiness, &config));
        assert!(!service_enabled(
            ServiceType::OneDrivePersonal,
            &AppConfig::default()
        ));
    }

    // ─── 統合テーブル・ケイパビリティ ───────────────────────────────────

    #[test]
    fn test_descriptor_capabilities_are_consistent() {
        for d in scheme_descriptors() {
            // kind とケイパビリティフラグが整合する。
            assert_eq!(
                d.is_section,
                d.kind == SchemeKind::Section,
                "{}",
                d.root_path
            );
            assert_eq!(d.is_cloud, d.kind == SchemeKind::Cloud, "{}", d.root_path);
            match d.kind {
                SchemeKind::Section => {
                    assert!(d.make_fs.is_some(), "{}", d.root_path);
                    assert!(d.svg_res_id.is_none(), "{}", d.root_path);
                    assert!(!d.requires_login, "{}", d.root_path);
                }
                SchemeKind::Cloud => {
                    assert!(d.make_fs.is_none(), "{}", d.root_path);
                    assert!(d.svg_res_id.is_some(), "{}", d.root_path);
                    assert!(d.root_vpath.is_some(), "{}", d.root_path);
                    assert!(d.enabled.is_some(), "{}", d.root_path);
                    assert!(d.requires_login, "{}", d.root_path);
                }
            }
        }
    }

    #[test]
    fn test_descriptor_for_service_maps_single_service_clouds() {
        // service_type を持つ 5 サービスは 1:1 で記述子へ引ける。
        assert_eq!(
            descriptor_for_service(ServiceType::GoogleDrive)
                .expect("gdrive registered")
                .root_path,
            "gdrive://root"
        );
        assert_eq!(
            descriptor_for_service(ServiceType::Box)
                .expect("box registered")
                .root_path,
            "box://0"
        );
        assert_eq!(
            descriptor_for_service(ServiceType::PCloud)
                .expect("pcloud registered")
                .root_path,
            "pcloud://d0"
        );
        assert_eq!(
            descriptor_for_service(ServiceType::Dropbox)
                .expect("dropbox registered")
                .root_path,
            "https://www.dropbox.com/home"
        );
        assert_eq!(
            descriptor_for_service(ServiceType::SharePoint)
                .expect("sharepoint registered")
                .root_path,
            "sharepoint-root://"
        );
        // OneDrive ルートは合成（service_type=None）のため service_type からは引けない。
        assert!(descriptor_for_service(ServiceType::OneDrivePersonal).is_none());
        assert!(descriptor_for_service(ServiceType::OneDriveBusiness).is_none());
    }

    /// 表示名の単一ソースが `tree-*` ラベルであること。OneDrive personal/business は合成
    /// OneDrive 記述子のラベルへ集約する。
    ///
    /// どのキーから来ているかは [`i18n::resolved_like`] で見る（#1663）。`i18n::LOADER` は
    /// プロセス全体で 1 つなので、キーを直書きしても `fl!` で期待値を作っても、実値と期待値を
    /// 1 回ずつ引く形は `i18n::init` が完了する瞬間を跨いで稀に落ちる。`resolved_like` は
    /// 期待値を産出の前後 2 回引くので、切り替えが挟まっても成立する。
    #[test]
    fn test_service_display_label_folds_onedrive() {
        for (service, key) in [
            (ServiceType::GoogleDrive, "tree-google-drive"),
            (ServiceType::Box, "tree-box"),
            (ServiceType::PCloud, "tree-pcloud"),
            (ServiceType::OneDrivePersonal, "tree-onedrive"),
            (ServiceType::OneDriveBusiness, "tree-onedrive"),
        ] {
            crate::infrastructure::i18n::resolved_like(key, || {
                service_display_label(service).expect("表示名が引けること")
            })
            .unwrap_or_else(|e| panic!("{service:?} の表示名: {e}"));
        }
    }

    /// 認証待機ダイアログのタイトル・説明はこのラベルで組み立てる（#1515）。`None` を返す
    /// バリアントがあるとロケール非依存の `brand_name` フォールバックへ落ちるので、全
    /// `ServiceType` が引けることを担保する。
    #[test]
    fn test_service_display_label_covers_all_service_types() {
        let all = [
            ServiceType::SharePoint,
            ServiceType::OneDriveBusiness,
            ServiceType::OneDrivePersonal,
            ServiceType::GoogleDrive,
            ServiceType::Dropbox,
            ServiceType::Box,
            ServiceType::PCloud,
        ];
        for service in all {
            // バリアントを追加するとこの match が非網羅になりコンパイルが落ちる（`all` の
            // 更新漏れを緑のまま通さないための番人）。
            match service {
                ServiceType::SharePoint
                | ServiceType::OneDriveBusiness
                | ServiceType::OneDrivePersonal
                | ServiceType::GoogleDrive
                | ServiceType::Dropbox
                | ServiceType::Box
                | ServiceType::PCloud => {}
            }
            let label = service_display_label(service);
            assert!(
                label.as_deref().is_some_and(|l| !l.is_empty()),
                "{service:?}: 表示ラベルを引けない: {label:?}"
            );
        }
    }

    #[test]
    fn test_id_based_only_gdrive_box_and_pcloud() {
        let id_based: Vec<_> = scheme_descriptors()
            .into_iter()
            .filter(|d| d.id_based)
            .map(|d| d.root_path)
            .collect();
        assert_eq!(id_based, vec!["gdrive://root", "box://0", "pcloud://d0"]);
    }

    #[test]
    fn test_root_vpath_for_service_folds_onedrive() {
        use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
        // service_type を持つクラウドは 1:1 でルート VirtualPath を引ける。
        assert_eq!(
            root_vpath_for_service(ServiceType::GoogleDrive),
            Some(VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            })
        );
        assert_eq!(
            root_vpath_for_service(ServiceType::Box),
            Some(VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            })
        );
        assert_eq!(
            root_vpath_for_service(ServiceType::PCloud),
            Some(VirtualPath::PCloud {
                segments: vec![("d0".into(), "pCloud".into())],
            })
        );
        // OneDrive Personal/Business は合成 OneDrive ルート（Physical）へ畳み込む。
        let onedrive_root = Some(VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH)));
        assert_eq!(
            root_vpath_for_service(ServiceType::OneDrivePersonal),
            onedrive_root
        );
        assert_eq!(
            root_vpath_for_service(ServiceType::OneDriveBusiness),
            onedrive_root
        );
    }

    #[test]
    fn test_svg_res_id_for_service_folds_onedrive() {
        assert_eq!(svg_res_id_for_service(ServiceType::SharePoint), Some(107));
        assert_eq!(svg_res_id_for_service(ServiceType::GoogleDrive), Some(109));
        assert_eq!(svg_res_id_for_service(ServiceType::Box), Some(112));
        assert_eq!(svg_res_id_for_service(ServiceType::PCloud), Some(118));
        // OneDrive Personal/Business は合成 OneDrive ルートのアイコン（108）へ畳み込む。
        assert_eq!(
            svg_res_id_for_service(ServiceType::OneDrivePersonal),
            Some(108)
        );
        assert_eq!(
            svg_res_id_for_service(ServiceType::OneDriveBusiness),
            Some(108)
        );
    }

    /// **登録済みの全セクション見出し**が「実体のある場所」から外れること。個別列挙のままだと
    /// セクション追加時に取りこぼす（#658 で `wsl://` を足したときに実際にすり抜けた）。
    #[test]
    fn section_roots_are_not_real_locations() {
        use crate::domain::virtual_path::VirtualPath;
        use std::path::PathBuf;

        let sections = section_specs();
        assert!(!sections.is_empty(), "セクションが 1 つも登録されていない");
        for spec in sections {
            assert!(
                !is_real_location(&VirtualPath::Physical(PathBuf::from(spec.root_path))),
                "section root={}",
                spec.root_path
            );
        }
        // シェル名前空間（ごみ箱等）も対象外。
        assert!(!is_real_location(&VirtualPath::Shell(
            "::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()
        )));
    }

    /// **レジストリが実際に構築する**セクション疑似 FS が、自ルート以外を弾くこと（#660 / #708）。
    ///
    /// ガード本体（`SectionRootFileSystem`）側のテストは `root_path` を自前で渡して組み立てる
    /// ため、ここ（`make_fs`）で別セクションの定数を渡す取り違えが起きても捕まらない。管轄が
    /// 記述子の `root_path` と一致していることは、配線ごと組み立てて初めて検査できる。
    #[test]
    fn test_section_make_fs_guards_non_root_paths() {
        use crate::domain::file_system::collect_directory;
        use crate::tests::mocks::MockFileSystem;
        use std::path::Path;

        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let cloud_fs = Arc::new(CloudFileSystems::new());

        let sections: Vec<_> = scheme_descriptors()
            .into_iter()
            .filter(|d| d.kind == SchemeKind::Section)
            .collect();
        assert_eq!(sections.len(), 8, "セクションの増減時はガード対象も見直す");

        for d in &sections {
            let make_fs = d.make_fs.expect("セクションは make_fs を持つ");
            let fs = make_fs(&local_fs, &cloud_fs);
            let root = d.root_path;

            // 自ルートは本 FS の管轄（子の中身は依存の投入状況次第なので件数は問わない）。
            assert!(
                collect_directory(fs.as_ref(), Path::new(root)).is_ok(),
                "root={root}"
            );
            assert!(fs.exists(Path::new(root)), "root={root}");
            assert!(fs.get_item(Path::new(root)).is_ok(), "root={root}");

            // 実体パス・自ルートの接頭辞つき・他セクションの見出しは、列挙／存在判定／
            // get_item のいずれも弾く（辿らせると無限再帰になる）。
            let mut non_roots = vec![
                "C:\\".to_string(),
                r"\\wsl.localhost\Ubuntu".to_string(),
                "gdrive://root".to_string(),
                // 「デバイス」見出しの配下は `wpd://` という別の接続型 FS（#1401）。
                "wpd://dev/".to_string(),
                format!("{root}sub"),
            ];
            // 「タグ」見出しの配下は `tag://{id}` という**別の合成ビュー**（#1318）。見出しの
            // 疑似 FS がこれを引き受けると、集約の中身を見出しの一覧として返してしまう。
            // 他の見出しにとっても管轄外なので、全セクションで同じ検査を回す。
            non_roots.push(format!("{TAG_ROOT_PATH}t1"));
            non_roots.extend(
                sections
                    .iter()
                    .map(|other| other.root_path)
                    .filter(|other| *other != root)
                    .map(|other| other.to_string()),
            );

            for p in non_roots {
                let path = Path::new(&p);
                assert!(
                    collect_directory(fs.as_ref(), path).is_err(),
                    "root={root} path={p:?}"
                );
                assert!(!fs.exists(path), "root={root} path={p:?}");
                assert!(fs.get_item(path).is_err(), "root={root} path={p:?}");
            }
        }
    }

    /// 見出し配下の**実体**は対象になる（除外はセクション見出しそのものに限る）。
    #[test]
    fn real_locations_under_sections_are_real_locations() {
        use crate::domain::virtual_path::VirtualPath;
        use std::path::PathBuf;

        for p in [r"C:\", r"C:\Users\foo", r"\\wsl.localhost\Ubuntu"] {
            assert!(
                is_real_location(&VirtualPath::Physical(PathBuf::from(p))),
                "{p}"
            );
        }
        assert!(is_real_location(&VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        }));
    }
}
