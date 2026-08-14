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
//! COM は `JobManager` の Concurrent レーンが各ワーカースレッド起動時に STA
//! (`COINIT_APARTMENTTHREADED`) で初期化済み（[`crate::infrastructure::com_scope::ComScope`]）
//! のため、本モジュールでは追加の COM 初期化を行わない。

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::sync_status::SyncStatus;
use std::path::Path;
use std::sync::OnceLock;
use windows::Win32::Foundation::PROPERTYKEY;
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

/// 実パス `path` のクラウド同期状態を返す。クラウド同期対象でない（プロパティを持たない）
/// 項目や、取得に失敗した場合は `None`。
///
/// 1 アイテムごとにシェルのプロパティストアを開くため I/O を伴う。UI スレッドから直接呼ばず、
/// ロール解決ジョブ（Concurrent レーン）から呼ぶこと。
pub fn get_sync_status(path: &Path) -> Option<SyncStatus> {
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
