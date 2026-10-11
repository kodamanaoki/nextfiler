//! システムイメージリストのアイコン索引を Win32 シェル API から解決する。
//!
//! `SHGetFileInfoW` / `SHParseDisplayName` を用いてファイル・仮想パスの `iIcon`
//! （システムイメージリストのインデックス）を返す。UI 部品は持たず OS 機能への
//! 接続のみを担うため presentation ではなく infrastructure に置く。可視範囲ロール
//! 解決の具体実装 [`DefaultRoleResolver`] も、application の [`RoleResolver`] trait を
//! 実装する Win32 バックエンドとして同居させる。

use crate::application::icon_tuning::IconTuning;
use crate::application::item_model::IconRef;
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::UI::Shell::{
    Common::ITEMIDLIST, SHFILEINFOW, SHGFI_ICON, SHGFI_OVERLAYINDEX, SHGFI_PIDL, SHGFI_SMALLICON,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHParseDisplayName,
};
use windows::core::PCWSTR;

/// `SHGFI_OVERLAYINDEX` を付けたときに `SHFILEINFOW::iIcon` を分解する（#898）。
///
/// シェルは 1 つの `iIcon` に「本体アイコン索引（下位 24bit）」と「オーバーレイ索引
/// （上位 8bit）」を詰めて返す。ビュー側の `CUSTOM_ICON_BASE`（`1 << 24`）が上位側と
/// 重なるため、ここで必ず分解してから持ち回る。
fn split_overlay(raw: i32) -> IconRef {
    IconRef {
        index: raw & 0x00FF_FFFF,
        overlay: ((raw >> 24) & 0xFF) as u8,
    }
}

/// 索引とオーバーレイの両方を得るための `SHGetFileInfoW` フラグ（#898）。
///
/// **`SHGFI_OVERLAYINDEX` は `SHGFI_ICON` と併用しないと効かない。** 実測（2026-07-29,
/// `.lnk` に対して）で、`SHGFI_SYSICONINDEX | SHGFI_OVERLAYINDEX` だけだと `iIcon` は
/// `0x00000032`（オーバーレイ 0）だが、`SHGFI_ICON` を足すと `0x02000032`（オーバーレイ 2
/// ＝リンクの矢印）になった。MSDN の「requires that SHGFI_ICON be set as well」は正しい。
///
/// 代償として実 `HICON` も生成されるため、呼び出し側は必ず `DestroyIcon` する
/// （[`icon_ref_from`] が担当）。この取得はロール解決ジョブ＝背景スレッドで走る。
const ICON_QUERY_FLAGS: windows::Win32::UI::Shell::SHGFI_FLAGS =
    windows::Win32::UI::Shell::SHGFI_FLAGS(
        SHGFI_SYSICONINDEX.0 | SHGFI_SMALLICON.0 | SHGFI_OVERLAYINDEX.0 | SHGFI_ICON.0,
    );

/// [`ICON_QUERY_FLAGS`] で埋めた `SHFILEINFOW` から [`IconRef`] を作り、副産物の `HICON` を
/// 解放する。`hIcon` を捨てないとロール解決のたびにアイコンハンドルがリークする。
unsafe fn icon_ref_from(shfi: &SHFILEINFOW) -> IconRef {
    if !shfi.hIcon.is_invalid() {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(shfi.hIcon);
        }
    }
    split_overlay(shfi.iIcon)
}

/// クラウド FS (SharePoint/OneDrive) など実ファイルが存在しない場合のアイコン取得。
///
/// `SHGFI_USEFILEATTRIBUTES` フラグにより、ファイルシステムへのアクセスなしに
/// ファイル名の拡張子とファイル属性だけからシステムイメージリストのインデックスを返す。
/// 実体を見ないためシェルのオーバーレイ（#898）は付き得ず、`SHGFI_OVERLAYINDEX` も付けない。
pub fn get_file_icon_index_virtual(file_type: &FileType, name: &str) -> i32 {
    unsafe {
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES;

        let (path_hstring, attr) = if file_type.is_dir() {
            (
                windows::core::HSTRING::from("folder"),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_DIRECTORY.0),
            )
        } else {
            (
                windows::core::HSTRING::from(name),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_NORMAL.0),
            )
        };

        SHGetFileInfoW(
            PCWSTR(path_hstring.as_ptr()),
            attr,
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );

        shfi.iIcon
    }
}

/// 列挙直後の仮アイコン（フォルダー/ファイル）。可視範囲ロール解決完了までの
/// プレースホルダとして `pane_controller` / `tree_controller` から使う。
/// 起動時に 1 回だけ `SHGetFileInfoW(SHGFI_USEFILEATTRIBUTES)` を呼んで保持する。
pub fn placeholder_icon_index(file_type: &FileType) -> i32 {
    use std::sync::OnceLock;
    static FOLDER: OnceLock<i32> = OnceLock::new();
    static FILE: OnceLock<i32> = OnceLock::new();
    if file_type.is_dir() {
        *FOLDER.get_or_init(|| get_file_icon_index_virtual(&FileType::Directory, ""))
    } else {
        *FILE.get_or_init(|| get_file_icon_index_virtual(&FileType::File, ""))
    }
}

/// 実在パスのアイコン参照を取得する。`SHGFI_OVERLAYINDEX` を併せて指定し、シェルが付ける
/// オーバーレイ（ショートカットの矢印・同期状態バッジ等）の索引も取り出す（#898）。
///
/// **モジュール外へは出さない（#1374）。** 実パスをシェルへ渡す＝ネットワーク越しなら秒級に
/// なりうる唯一の入口なので、外からは必ずチューニング判定を通る [`resolve_icon`] を呼ばせる。
/// `pub` に戻すと、取得経路を 1 つ足すたびに「簡易モードが効かない経路」が静かに増える
/// （入口ごとのガードは入口を足すと再発する, #1274）。
fn get_file_icon(path: &Path) -> IconRef {
    unsafe {
        let path_str = path.to_string_lossy().to_string();
        let path_hstring = windows::core::HSTRING::from(&path_str);

        if VirtualPath::is_shell_parsing_name(&path_str) {
            // シェルパーシング名（::{GUID}）はファイルシステム上に存在しないため、
            // SHParseDisplayName で PIDL を取得してから SHGFI_PIDL 経由でアイコンを取得する
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(path_hstring.as_ptr()), None, &mut pidl, 0, None).is_ok()
                && !pidl.is_null()
            {
                let mut shfi: SHFILEINFOW = std::mem::zeroed();
                SHGetFileInfoW(
                    PCWSTR(pidl as *const u16),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut shfi),
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_PIDL | ICON_QUERY_FLAGS,
                );
                windows::Win32::System::Com::CoTaskMemFree(Some(pidl as *const _));
                return icon_ref_from(&shfi);
            }
            return IconRef::default();
        }

        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        SHGetFileInfoW(
            PCWSTR(path_hstring.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            ICON_QUERY_FLAGS,
        );

        icon_ref_from(&shfi)
    }
}

/// アイコン 1 件を解決する。**アプリ内のアイコン取得はすべてここを通る**（#1374）。
///
/// `is_virtual` はパスの性質からくる「実パスをシェルへ渡せない／渡してはいけない」
/// （クラウド URL・WSL 共有ルート・アーカイブ内。[`resolves_as_virtual`] が決める）で、
/// `tuning` は利用者の設定からくる「渡さないほうが速い」。前者は真なら無条件、後者は
/// [`IconTuning::simplifies`] が決める。どちらでも同じ簡易アイコン
/// （[`get_file_icon_index_virtual`]）へ落ちる。
///
/// 通常取得に掛かった時間はここで [`IconTuning::note_elapsed`] へ渡す。**UI スレッドからの
/// 呼び出しでも渡す**——その 1 件は既に待ってしまっているが、同じボリュームの**次の 1 件**を
/// 止められる（背景ワーカーが学習するまで待たない）。
///
/// [`resolves_as_virtual`]: crate::presentation::windows::window_state::roles_controller::resolves_as_virtual
pub fn resolve_icon(
    path: &Path,
    file_type: FileType,
    name: &str,
    is_virtual: bool,
    tuning: &IconTuning,
) -> IconRef {
    if is_virtual || tuning.simplifies(path, file_type, name) {
        return IconRef::plain(get_file_icon_index_virtual(&file_type, name));
    }
    let started = std::time::Instant::now();
    let icon = get_file_icon(path);
    tuning.note_elapsed(path, started.elapsed());
    icon
}

/// 既定の [`RoleResolver`]。`SHGetFileInfoW` を用いてアイコン索引を解決する Win32
/// バックエンド。`RoleResolveJob` から呼び出され、UI スレッドへの通知は別経路
/// (`RoleResolvedNotifier`) を介して行う。将来 `RoleKind::Thumbnail` などを追加する際も
/// Win32/シェル API への接続として本モジュールで実装する（#534 サムネイル基盤と整合）。
///
/// アイコン取得のチューニング（#1374）は解決器が保持する。ビュー単位の設定（アイコンサイズ段
/// #883）と違ってアプリ全体で 1 つなので、1 件ごとの [`RoleItem`] ではなくここに載せてよい。
#[derive(Default)]
pub struct DefaultRoleResolver {
    tuning: IconTuning,
}

impl DefaultRoleResolver {
    pub fn new(tuning: IconTuning) -> Self {
        Self { tuning }
    }
}

impl RoleResolver for DefaultRoleResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        let icon = resolve_icon(
            &item.path,
            item.file_type,
            &item.name,
            item.is_virtual,
            &self.tuning,
        );
        match kind {
            RoleKind::Icon => Ok(RoleValue::Icon(icon)),
            // 既定リゾルバはアイコン索引専用。サムネイル生成は Phase 2 の `ThumbnailResolver`
            // (`IShellItemImageFactory`) が担当し、投入は kind で resolver を選び分ける（#534）。
            // #534 のサムネイルゲートは既定 OFF のため通常ここへ Thumbnail は来ないが、万一
            // 到達した場合はアイコンへフォールバックする。
            RoleKind::Thumbnail => Ok(RoleValue::Icon(icon)),
            // クラウド同期状態（#1105）は `SyncStatusResolver` の担当。選択配線上ここへは来ないが、
            // 万一届いたらアイコンではなく「状態なし」で返す（列に無関係な値を載せない）。
            RoleKind::SyncStatus => Ok(RoleValue::SyncStatus(None)),
            // Zone.Identifier のゾーン（#1373）は `ZoneIdResolver` の担当。選択配線上ここへは
            // 来ないが、万一届いたら「状態なし」で返す。
            RoleKind::ZoneId => Ok(RoleValue::ZoneId(None)),
            // メタデータ（#1385）は `MetadataResolver` の担当。ここへ来たら「値なし」。
            RoleKind::Metadata => Ok(RoleValue::Metadata(None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ビューがカスタム（SVG）イメージリストの目印に使う値。生の `iIcon` を分解せずに
    /// 持ち回ると、この値とオーバーレイ索引 1 が区別できなくなる（#898）。
    const CUSTOM_ICON_BASE: i32 = 1 << 24;

    #[test]
    fn split_overlay_keeps_plain_index_untouched() {
        // オーバーレイが無い（上位 8bit が 0）なら索引はそのまま、overlay は 0。
        assert_eq!(split_overlay(0), IconRef::plain(0));
        assert_eq!(split_overlay(12), IconRef::plain(12));
        assert_eq!(split_overlay(0x00FF_FFFF), IconRef::plain(0x00FF_FFFF));
    }

    #[test]
    fn split_overlay_extracts_upper_eight_bits() {
        // ショートカットの矢印のようなオーバーレイは上位 8bit に載って返る。
        assert_eq!(
            split_overlay(12 | (2 << 24)),
            IconRef {
                index: 12,
                overlay: 2
            }
        );
        // オーバーレイ索引は 1..=15 だが、上位 8bit 全体を受けても壊れない。
        assert_eq!(
            split_overlay(7 | (15 << 24)),
            IconRef {
                index: 7,
                overlay: 15
            }
        );
    }

    #[test]
    fn split_overlay_disambiguates_custom_icon_base() {
        // 生の `iIcon` のままだと「オーバーレイ索引 1」がカスタムアイコンの目印
        // （`CUSTOM_ICON_BASE`）と同じ値になり、描画時に別のイメージリストを引いてしまう。
        // 分解して初めて両者を区別できる。
        let raw = CUSTOM_ICON_BASE; // = 0 | (1 << 24)
        assert_eq!(
            split_overlay(raw),
            IconRef {
                index: 0,
                overlay: 1
            }
        );
        assert!(split_overlay(raw).index < CUSTOM_ICON_BASE);
    }
}
