//! クラウド同期状態の解決バックエンド（シェルプロパティ `System.StorageProviderState`, #1105）。
//!
//! 可視範囲ロール解決層（[`crate::application::roles_updater`]）の `RoleKind::SyncStatus` を
//! 解決する [`RoleResolver`] 実装。`SHGetPropertyStoreFromParsingName` でアイテムの
//! プロパティストアを開き、`IPropertyStore::GetValue` で値を読む。UI 部品は持たず OS 機能への
//! 接続のみを担うため presentation ではなく infrastructure に置く（[`super::thumbnail`] と同方針）。
//!
//! **なぜシェルのアイコンオーバーレイではないのか**: Windows 11 では OneDrive の同期状態は
//! オーバーレイとして提供されない。#898 の実測で、オーバーレイハンドラーの `IsMemberOf` は S_OK を
//! 返すのに `SHGetFileInfoW`（`SHGFI_OVERLAYINDEX`）も `IShellIconOverlay::GetOverlayIndex` も
//! overlay 0 を返し、Explorer 自身も状態をアイコンではなく「状態」列に描いていることが確認された。
//!
//! **プロパティが空の Cloud Files プロバイダー（#2092）**: iCloud for Windows の sync root では
//! 利用者ファイルとフォルダーで `System.StorageProviderState` が `VT_EMPTY` になる（同じ sync root
//! でも `.localized` / `desktop.ini` は値を持つ）。プロパティ経路が値を返さなかった項目は
//! `FindFirstFileW` で属性ビットと reparse tag（`dwReserved0`）を読み、
//! [`SyncStatus::from_cloud_file_attributes`] で導く。非クラウド項目は REPARSE_POINT が無いので
//! ここでも `None` のまま。追加コストはディレクトリ照会 1 回で、プロパティストアを開く
//! コストに比べれば無視できる。
//!
//! **プレースホルダーは既定で偽装されている**（実測 2026-09-14）: cldflt はプロセスの
//! 互換モードが `PHCM_DISGUISE_PLACEHOLDER`（本アプリの既定。`RtlQueryProcessPlaceholderCompatibilityMode`
//! が 1 を返した）だと `FILE_ATTRIBUTE_REPARSE_POINT` と reparse tag を隠し、ハイドレート済みの
//! iCloud ファイルは `0x20`（通常ファイルと区別不能）、フォルダーは `0x10` に見える
//! （`PINNED` / `UNPINNED` / `RECALL_ON_DATA_ACCESS` は隠されない）。pwsh から `0x420` /
//! `0x9000601A` が見えたのは pwsh が expose モードだったため。そこで属性の照会だけ
//! **スレッド単位**で `PHCM_EXPOSE_PLACEHOLDERS` にして戻す（[`ExposePlaceholders`]）。
//! プロセス全体を expose にすると OneDrive / iCloud の全項目に reparse 属性が立ち、
//! `is_reparse_point()` でフォルダーへ降りるかを決める走査（エクスポート・検索など）が
//! OneDrive のフォルダーへ降りなくなるので、範囲はこの 1 呼び出しに限る。
//! （cloud tag のファイルは #2402 以降 `FileType::File` 型になるので、`Symlink` 扱いにはならない。）
//!
//! COM は `JobManager` の Concurrent レーンが各ワーカースレッド起動時に STA
//! (`COINIT_APARTMENTTHREADED`) で初期化済み（[`crate::infrastructure::com_scope::ComScope`]）
//! のため、本モジュールでは追加の COM 初期化を行わない。

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::sync_status::SyncStatus;
use crate::infrastructure::win32_path;
use std::path::Path;
use std::sync::OnceLock;
use windows::Wdk::Storage::FileSystem::RtlSetThreadPlaceholderCompatibilityMode;
use windows::Win32::Foundation::{INVALID_HANDLE_VALUE, PROPERTYKEY};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FindClose, FindFirstFileW, WIN32_FIND_DATAW,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_DEFAULT, IPropertyStore, PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
};
use windows::core::{HSTRING, PCWSTR};

/// 同期状態を表すシェルプロパティの正規名。
///
/// GUID + PID をハードコードせず `PSGetPropertyKeyFromName` で引く。プロパティスキーマは
/// シェルが持っているので、名前で引けば SDK ヘッダーの写し間違いが起きない。
const STORAGE_PROVIDER_STATE: &str = "System.StorageProviderState";

/// `System.StorageProviderState` の `PROPERTYKEY`。解決は 1 プロセス 1 回でよいのでキャッシュする
/// （ロール解決は可視アイテムごとに走るため、毎回 propsys を叩かない）。解決失敗（環境に
/// プロパティスキーマが無い）は `None` として記憶し、以後は常に「状態なし」を返す。
fn storage_provider_state_key() -> Option<&'static PROPERTYKEY> {
    static KEY: OnceLock<Option<PROPERTYKEY>> = OnceLock::new();
    KEY.get_or_init(|| {
        let name = HSTRING::from(STORAGE_PROVIDER_STATE);
        let mut key = PROPERTYKEY::default();
        // SAFETY: `name` は null 終端 UTF-16 として生存し、`key` は書き込み先として有効。
        let hr = unsafe { PSGetPropertyKeyFromName(PCWSTR(name.as_ptr()), &mut key) };
        hr.ok().map(|_| key)
    })
    .as_ref()
}

/// 実パス `path` のクラウド同期状態を返す。クラウド同期対象でない（プロパティも Cloud Files の
/// reparse point も持たない）項目や、取得に失敗した場合は `None`。
///
/// `System.StorageProviderState` が値を返せばそれを優先し（OneDrive）、返さなければ Cloud Files
/// プレースホルダーの属性ビットへフォールバックする（iCloud for Windows, #2092）。
///
/// 1 アイテムごとにシェルのプロパティストアを開くため I/O を伴う。UI スレッドから直接呼ばず、
/// ロール解決ジョブ（Concurrent レーン）から呼ぶこと。
pub fn get_sync_status(path: &Path) -> Option<SyncStatus> {
    storage_provider_state(path).or_else(|| {
        let (attributes, reparse_tag) = cloud_file_attributes(path)?;
        SyncStatus::from_cloud_file_attributes(attributes, reparse_tag)
    })
}

/// `System.StorageProviderState` から読んだ同期状態。プロパティが無い（`VT_EMPTY`）か取得に
/// 失敗したら `None`。
fn storage_provider_state(path: &Path) -> Option<SyncStatus> {
    let key = storage_provider_state_key()?;
    let path_hstring = HSTRING::from(path.as_os_str());
    // SAFETY: `path_hstring` は null 終端 UTF-16 として呼び出し中は生存する。COM はワーカー
    // スレッドで STA 初期化済み。取得した `IPropertyStore` / `PROPVARIANT` は RAII で解放される。
    unsafe {
        let store: IPropertyStore =
            SHGetPropertyStoreFromParsingName(PCWSTR(path_hstring.as_ptr()), None, GPS_DEFAULT)
                .ok()?;
        let value = store.GetValue(key).ok()?;
        // 非クラウド項目ではプロパティ自体が無く VT_EMPTY が返る。これは「取得失敗」ではなく
        // 「同期状態を持たない」なので、呼び出し側では空セルになる。
        if value.is_empty() {
            return None;
        }
        let raw = u32::try_from(&value).ok()?;
        Some(SyncStatus::from_storage_provider_state(raw))
    }
}

/// `PLACEHOLDER_COMPATIBILITY_MODE` の `PHCM_EXPOSE_PLACEHOLDERS`（ntifs.h。windows-rs には
/// 関数だけあって定数が無い）。プレースホルダーの reparse point 属性と tag をそのまま見せる。
const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;

/// 呼び出しスレッドのプレースホルダー互換モードを expose にし、drop で元へ戻す RAII。
///
/// スレッド単位のモードはプロセス既定（`PHCM_APPLICATION_DEFAULT` = 0 で継承）より優先される。
/// `RtlSetThreadPlaceholderCompatibilityMode` は直前のスレッドモードを返すので、それをそのまま
/// 戻す。失敗（負値）を返したときは 0（プロセス既定へ戻す）を入れる。
struct ExposePlaceholders {
    previous: i8,
}

impl ExposePlaceholders {
    fn new() -> Self {
        // SAFETY: 呼び出しスレッドの状態を変えるだけで、引数もポインタも持たない。
        let previous =
            unsafe { RtlSetThreadPlaceholderCompatibilityMode(PHCM_EXPOSE_PLACEHOLDERS) };
        Self {
            previous: previous.max(0),
        }
    }
}

impl Drop for ExposePlaceholders {
    fn drop(&mut self) {
        // SAFETY: `new` と同じ。
        unsafe {
            RtlSetThreadPlaceholderCompatibilityMode(self.previous);
        }
    }
}

/// `path` の属性ビットと reparse tag（`WIN32_FIND_DATAW.dwReserved0`）。不在や照会失敗は `None`。
///
/// tag は REPARSE_POINT が立っている項目でだけ意味を持つ（それ以外は予約値）ので、無ければ 0 を
/// 返す。異常名（末尾ピリオド / スペース, #1706）は `get_item` と同じ入口
/// （[`win32_path::existing_item_wide`]）で名前そのものを指す形にする。
///
/// 照会の間だけ [`ExposePlaceholders`] で偽装を外す。外さないと cldflt が REPARSE_POINT と
/// tag を隠し、ハイドレート済みの項目は通常ファイルと区別できない（モジュール doc）。
fn cloud_file_attributes(path: &Path) -> Option<(u32, u32)> {
    let wide = win32_path::existing_item_wide(path);
    let mut find_data = WIN32_FIND_DATAW::default();
    let _expose = ExposePlaceholders::new();
    // SAFETY: `wide` は null 終端 UTF-16 として呼び出し中は生存し、`find_data` は書き込み先として
    // 有効。得たハンドルは列挙を続けずに即 `FindClose` する。
    unsafe {
        let handle = FindFirstFileW(PCWSTR(wide.as_ptr()), &mut find_data).ok()?;
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let _ = FindClose(handle);
    }
    let attributes = find_data.dwFileAttributes;
    let reparse_tag = if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        find_data.dwReserved0
    } else {
        0
    };
    Some((attributes, reparse_tag))
}

/// クラウド同期状態の解決バックエンド（#1105）。`RoleKind::SyncStatus` の投入時に submitter
/// （`RolesController::submit_role_jobs`）が kind で選び分けて使う。
pub struct SyncStatusResolver;

impl RoleResolver for SyncStatusResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        // 選択配線上、本リゾルバへ来るのは SyncStatus のみ。他の kind は状態なしとして返す
        // （アイコン等を返すと呼び出し側の kind/value 整合チェックで破棄されるだけなので、
        // ここでは意味のある「状態なし」に倒す）。
        if kind != RoleKind::SyncStatus {
            return Ok(RoleValue::SyncStatus(None));
        }
        Ok(RoleValue::SyncStatus(sync_status_for(item)))
    }
}

/// 1 アイテム分の同期状態。シェルへ実パスを渡してよい項目だけを対象にする。
///
/// - 仮想パス（クラウド URL/ID・アーカイブ内・WSL 共有ルート）は実体がローカルに無いか、
///   触ると副作用がある（#658）ため対象外。
/// - `..`（[`FileType::ParentDir`]）は親フォルダー自身を指すので、その状態を自分の行に
///   出すと誤解を招く。Explorer にも `..` 行は無い。
fn sync_status_for(item: &RoleItem) -> Option<SyncStatus> {
    if item.is_virtual || item.file_type == FileType::ParentDir {
        return None;
    }
    get_sync_status(&item.path)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::application::roles_updater::RoleValue;

    fn role_item(path: std::path::PathBuf, file_type: FileType, is_virtual: bool) -> RoleItem {
        RoleItem {
            index: 0,
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path,
            file_type,
            is_virtual,
            thumb_size: 0,
            entry_fs: None,
        }
    }

    /// プロパティ名からキーを引けること。ここが失敗すると全項目が「状態なし」になる。
    #[test]
    fn storage_provider_state_key_resolves() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        assert!(
            storage_provider_state_key().is_some(),
            "System.StorageProviderState の PROPERTYKEY を解決できること"
        );
    }

    /// クラウド同期対象でないローカルファイルはプロパティを持たず `None`（＝空セル）になる。
    /// 実測（2026-07-31）でも非 OneDrive 配下は値が空だった。
    #[test]
    fn non_cloud_local_file_has_no_sync_status() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(get_sync_status(&path), None);
    }

    /// domain のローカル定数（`cloud_file_bits`）が windows-rs の SDK 定数と一致すること。
    /// ここが崩れると属性フォールバックが別のビットを見る。
    #[test]
    fn attribute_constants_match_windows_sdk() {
        use crate::domain::sync_status::cloud_file_bits;
        use windows::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_UNPINNED,
        };
        use windows::Win32::System::SystemServices::{
            IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD_MASK,
        };
        assert_eq!(
            cloud_file_bits::REPARSE_POINT,
            FILE_ATTRIBUTE_REPARSE_POINT.0
        );
        assert_eq!(cloud_file_bits::PINNED, FILE_ATTRIBUTE_PINNED.0);
        assert_eq!(cloud_file_bits::UNPINNED, FILE_ATTRIBUTE_UNPINNED.0);
        assert_eq!(
            cloud_file_bits::RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        );
        assert_eq!(cloud_file_bits::IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD);
        assert_eq!(
            cloud_file_bits::IO_REPARSE_TAG_CLOUD_MASK,
            IO_REPARSE_TAG_CLOUD_MASK
        );
    }

    /// 属性の照会が終わったらスレッドの互換モードが元へ戻っていること。戻らないと、同じ
    /// ワーカースレッドで後から走る列挙が OneDrive / iCloud の全ファイルを reparse point として
    /// 見てしまう。
    #[test]
    fn placeholder_exposure_is_restored_after_the_query() {
        use windows::Wdk::Storage::FileSystem::RtlQueryThreadPlaceholderCompatibilityMode;
        let before = unsafe { RtlQueryThreadPlaceholderCompatibilityMode() };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"x").unwrap();
        {
            let _expose = ExposePlaceholders::new();
            assert_eq!(
                unsafe { RtlQueryThreadPlaceholderCompatibilityMode() },
                PHCM_EXPOSE_PLACEHOLDERS
            );
        }
        assert_eq!(
            unsafe { RtlQueryThreadPlaceholderCompatibilityMode() },
            before
        );
        assert!(cloud_file_attributes(&path).is_some());
        assert_eq!(
            unsafe { RtlQueryThreadPlaceholderCompatibilityMode() },
            before
        );
    }

    /// junction は reparse point だが Cloud Files ではないので、tag を読んだうえで `None` になる。
    /// `dwReserved0` 以外を tag として読んでいたり、tag を見ずに REPARSE だけで判定していると落ちる。
    #[test]
    fn junction_is_read_as_non_cloud_reparse_point() {
        use crate::domain::link::LinkKind;
        use windows::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
        // `get_sync_status` はプロパティ経路を先に通る。COM 未初期化で `PSGetPropertyKeyFromName`
        // が失敗すると `OnceLock` に `None` が残り、同プロセスの他テストが巻き添えになる。
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = crate::infrastructure::local_filesystem::link::create_link(
            dir.path(),
            "junction",
            &target,
            LinkKind::Junction,
        )
        .unwrap();
        let (attributes, tag) = cloud_file_attributes(&link).expect("junction の属性を読めること");
        assert_ne!(attributes & FILE_ATTRIBUTE_REPARSE_POINT.0, 0);
        assert_eq!(tag, IO_REPARSE_TAG_MOUNT_POINT);
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(attributes, tag),
            None
        );
        assert_eq!(get_sync_status(&link), None);
        // 通常ファイルは REPARSE_POINT が無く tag は 0。
        let plain = dir.path().join("plain.txt");
        std::fs::write(&plain, b"x").unwrap();
        let (attributes, tag) = cloud_file_attributes(&plain).unwrap();
        assert_eq!(attributes & FILE_ATTRIBUTE_REPARSE_POINT.0, 0);
        assert_eq!(tag, 0);
    }

    /// 開発機の iCloud for Windows 同期フォルダーで、プロパティが空の利用者ファイルとフォルダーが
    /// 属性フォールバックで「このデバイスで使用可能」になること（#2092 の実機観測点。アプリと
    /// 同じ API を同一環境で直接叩く）。フォルダーが無い環境では何も検証せずに通る。
    #[test]
    #[ignore = "開発機の iCloud for Windows 同期フォルダー（%USERPROFILE%\\iCloudDrive）を要する"]
    fn icloud_drive_items_resolve_via_attribute_fallback() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let Some(profile) = std::env::var_os("USERPROFILE") else {
            return;
        };
        let root = std::path::PathBuf::from(profile).join("iCloudDrive");
        if !root.is_dir() {
            eprintln!("skip: {} が無い", root.display());
            return;
        }
        let mut checked = 0;
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let path = entry.path();
            let is_pdf = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            let is_desktop = path.file_name().is_some_and(|n| n == "Desktop");
            if !(is_pdf || is_desktop) {
                continue;
            }
            assert_eq!(
                storage_provider_state(&path),
                None,
                "{}: 前提（プロパティが空）が変わった",
                path.display()
            );
            let probe = cloud_file_attributes(&path);
            assert_eq!(
                get_sync_status(&path),
                Some(SyncStatus::AvailableOnDevice),
                "{} attrs/tag = {:X?}",
                path.display(),
                probe
            );
            checked += 1;
        }
        assert!(checked > 0, "iCloudDrive 直下に *.pdf も Desktop も無い");
        eprintln!("checked {checked} items");
    }

    /// 存在しないパスはエラーになるが panic せず `None` を返す。
    #[test]
    fn missing_path_returns_none() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(get_sync_status(&dir.path().join("no_such_file")), None);
    }

    /// 仮想パスはシェルへ渡さない（クラウド URL/ID・アーカイブ内・WSL 共有ルート）。
    /// ここが漏れると `wsl://` 一覧を開くだけでディストリビューションが起動する（#658）。
    #[test]
    fn virtual_items_are_not_resolved() {
        let item = role_item("gdrive://abc123".into(), FileType::File, true);
        assert_eq!(sync_status_for(&item), None);
    }

    /// `..` は親フォルダー自身を指すため対象外（親の状態を自分の行に出さない）。
    #[test]
    fn parent_dir_row_is_not_resolved() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let item = role_item(dir.path().to_path_buf(), FileType::ParentDir, false);
        assert_eq!(sync_status_for(&item), None);
    }

    /// リゾルバは `SyncStatus` 以外の kind でも panic せず「状態なし」を返す。
    #[test]
    fn resolver_returns_sync_status_value() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let item = role_item("gdrive://abc123".into(), FileType::File, true);
        for kind in [RoleKind::SyncStatus, RoleKind::Icon] {
            let value = SyncStatusResolver.resolve(&item, kind).unwrap();
            assert!(matches!(value, RoleValue::SyncStatus(None)), "{kind:?}");
        }
    }
}
