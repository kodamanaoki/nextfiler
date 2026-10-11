//! サムネイル生成バックエンド（`IShellItemImageFactory::GetImage`）。
//!
//! 可視範囲ロール解決層（[`crate::application::roles_updater`]）の `RoleKind::Thumbnail` を
//! 解決する [`RoleResolver`] 実装。`SHCreateItemFromParsingName` でシェル項目を作り
//! `IShellItemImageFactory::GetImage` で `HBITMAP` を生成する。UI 部品は持たず OS 機能への
//! 接続のみを担うため presentation ではなく infrastructure に置く（既定アイコンリゾルバ
//! [`crate::infrastructure::system_icon::DefaultRoleResolver`] と同じ方針）。
//!
//! COM は `JobManager` の Concurrent レーンが各ワーカースレッド起動時に STA
//! (`COINIT_APARTMENTTHREADED`) で初期化済み（[`crate::infrastructure::com_scope::ComScope`]）
//! のため、本モジュールでは追加の COM 初期化を行わない。

use crate::application::icon_tuning::IconTuning;
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue, ThumbBitmap};
use crate::domain::error::AppError;
use crate::infrastructure::system_icon::resolve_icon;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
};
use windows::core::{Interface, PCWSTR};

/// 既定のサムネイル要求サイズ（正方・ピクセル）。`GetImage` にはこのサイズを渡す。
/// 実際の返却ビットマップはこれ以上になり得る（`SIIGBF_BIGGERSIZEOK`）。
pub const DEFAULT_THUMBNAIL_SIZE: i32 = 96;

/// `IShellItemImageFactory::GetImage` が返した `HBITMAP` を所有し、Drop で `DeleteObject` する。
///
/// ワーカースレッド → UI スレッドへ move で渡すため `Send`。ハンドル所有権は一意（Clone 不可）で、
/// この値が落ちる全経路（ジョブのキャンセル後破棄・ビュー側 LRU 退避/クリア）で解放されるため
/// リークしない（#534）。
#[derive(Debug)]
struct GdiThumbBitmap(HBITMAP);

// SAFETY: `HBITMAP` は GDI のプロセスグローバルなハンドルで、生成スレッドに束縛されない。
// 所有権は本ラッパで一意化されており（Clone 不可・move のみ）、別スレッドでの `DeleteObject`
// も安全。ワーカースレッドで生成し UI スレッドの LRU キャッシュへ move するために `Send` にする。
//
// 要求元: `ThumbBitmap: Send`（`src/application/roles_updater.rs`）。`HBITMAP` は `*mut c_void`
// を包むので自動では `Send` にならない。許可リストは `tests/unsafe_send_sync_test.rs`。
unsafe impl Send for GdiThumbBitmap {}

impl ThumbBitmap for GdiThumbBitmap {
    fn hbitmap(&self) -> isize {
        self.0.0 as isize
    }
}

impl Drop for GdiThumbBitmap {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// サムネイル解決バックエンド（`IShellItemImageFactory`）。`RoleKind::Thumbnail` の投入時に
/// submitter（`RolesController::submit_role_jobs`）が kind で選び分けて使う（#534）。生成に
/// 失敗した場合や仮想パス（クラウド/アーカイブ）の場合はアイコン索引へフォールバックする。
pub struct ThumbnailResolver {
    /// 既定の要求サイズ（正方・ピクセル）。1 件ごとの
    /// [`RoleItem::thumb_size`](crate::application::roles_updater::RoleItem::thumb_size) が
    /// 未指定（`0` 以下）のときに使うフォールバック。
    size: i32,
    /// アイコンへフォールバックするときに使うチューニング（#1374）。
    tuning: IconTuning,
}

impl ThumbnailResolver {
    pub fn new() -> Self {
        Self::with_tuning(IconTuning::default())
    }

    /// アイコン取得のチューニングを与えて作る（#1374）。
    pub fn with_tuning(tuning: IconTuning) -> Self {
        Self {
            size: DEFAULT_THUMBNAIL_SIZE,
            tuning,
        }
    }

    /// 実ファイルのサムネイルを生成する。`size` は要求サイズ（正方・実ピクセル）。失敗時は `Err`
    /// を返し、呼び出し側でアイコンへフォールバックする。
    ///
    /// セッションを跨ぐ永続キャッシュはこの `GetImage` が OS のサムネイルキャッシュ
    /// （thumbcache）に作るため、アプリ側では持たない（#1399。別プロセスからのヒット・
    /// サイズ段・更新日時での失効を実測済み。`docs/dev/specs/ui/listview.md`「サムネイル解決」）。
    /// `SIIGBF_BIGGERSIZEOK` 以外のフラグ（`SIIGBF_ICONONLY` / `SIIGBF_MEMORYONLY` /
    /// `SIIGBF_INCACHEONLY` 等）を足すときはこの前提を測り直すこと。
    fn generate(
        &self,
        path: &std::path::Path,
        size: i32,
    ) -> Result<Box<dyn ThumbBitmap>, AppError> {
        let path_str = path.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `path_wide` は null 終端 UTF-16。COM はワーカースレッドで STA 初期化済み。
        // 生成した `HBITMAP` は即座に所有ラッパ `GdiThumbBitmap` へ格納し RAII 管理する。
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None)
                .map_err(|e| AppError::Io(e.into()))?;
            let factory: IShellItemImageFactory =
                item.cast().map_err(|e| AppError::Io(e.into()))?;
            let size = SIZE { cx: size, cy: size };
            let hbitmap = factory
                .GetImage(size, SIIGBF_BIGGERSIZEOK)
                .map_err(|e| AppError::Io(e.into()))?;
            Ok(Box::new(GdiThumbBitmap(hbitmap)))
        }
    }

    /// この 1 件の要求サイズ（正方・実ピクセル, #883）。
    ///
    /// ビューのアイコンサイズ段が [`RoleItem::thumb_size`] に載っていればそれを、載っていない
    /// （`0` 以下）ならこのリゾルバの既定サイズを使う。ツリーのアイコン解決のように段を持たない
    /// 呼び出し元が `0` を渡すため、単純な `max` ではなく「未指定なら既定」の分岐にしている。
    fn requested_size(&self, item: &RoleItem) -> i32 {
        if item.thumb_size > 0 {
            item.thumb_size
        } else {
            self.size
        }
    }

    /// アイコン索引へのフォールバック値を返す。判定と取得は
    /// [`resolve_icon`] に委ねる（#1374。サムネイル生成に失敗したときのフォールバックでも
    /// アイコン取得のチューニングは効く）。
    fn icon_fallback(&self, item: &RoleItem) -> RoleValue {
        RoleValue::Icon(resolve_icon(
            &item.path,
            item.file_type,
            &item.name,
            item.is_virtual,
            &self.tuning,
        ))
    }
}

impl Default for ThumbnailResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl RoleResolver for ThumbnailResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        match kind {
            RoleKind::Thumbnail => {
                // 仮想パス（クラウド/アーカイブ）はまず対象外。実ファイルのみサムネイル生成する。
                if item.is_virtual {
                    return Ok(self.icon_fallback(item));
                }
                match self.generate(&item.path, self.requested_size(item)) {
                    Ok(thumb) => Ok(RoleValue::Thumbnail(thumb)),
                    // 生成失敗（未対応拡張子・アクセス不可等）はアイコンへフォールバック。
                    Err(_) => Ok(self.icon_fallback(item)),
                }
            }
            // 選択配線上ここへ Icon は来ないが、防御的にアイコンへフォールバックする。
            RoleKind::Icon => Ok(self.icon_fallback(item)),
            // クラウド同期状態（#1105）は `SyncStatusResolver` の担当。ここへ来たら「状態なし」。
            RoleKind::SyncStatus => Ok(RoleValue::SyncStatus(None)),
            // Zone.Identifier のゾーン（#1373）は `ZoneIdResolver` の担当。ここへ来たら「状態なし」。
            RoleKind::ZoneId => Ok(RoleValue::ZoneId(None)),
            // メタデータ（#1385）は `MetadataResolver` の担当。ここへ来たら「値なし」。
            RoleKind::Metadata => Ok(RoleValue::Metadata(None)),
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::io::Write;

    fn make_role_item(path: std::path::PathBuf) -> RoleItem {
        make_role_item_sized(path, 0)
    }

    /// 要求サイズ（#883）を明示した `RoleItem`。`0` はリゾルバの既定サイズを使う指示。
    fn make_role_item_sized(path: std::path::PathBuf, thumb_size: i32) -> RoleItem {
        RoleItem {
            index: 0,
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            file_type: FileType::File,
            is_virtual: false,
            thumb_size,
        }
    }

    /// 幅・高さ `n` の単色 24bpp BMP を手組みする（外部エンコーダ不要で実画像を用意する）。
    fn make_bmp(n: i32) -> Vec<u8> {
        let (width, height) = (n, n);
        let row_bytes = (((width * 3) + 3) / 4) * 4; // 4 バイト境界へパディング
        let pixel_bytes = (row_bytes * height) as usize;
        let file_size = 54 + pixel_bytes;
        let mut buf = Vec::with_capacity(file_size);
        // BITMAPFILEHEADER (14 バイト)
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&(file_size as u32).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved1
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved2
        buf.extend_from_slice(&54u32.to_le_bytes()); // offBits
        // BITMAPINFOHEADER (40 バイト)
        buf.extend_from_slice(&40u32.to_le_bytes());
        buf.extend_from_slice(&width.to_le_bytes());
        buf.extend_from_slice(&height.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // planes
        buf.extend_from_slice(&24u16.to_le_bytes()); // bitCount
        buf.extend_from_slice(&0u32.to_le_bytes()); // compression = BI_RGB
        buf.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // sizeImage
        buf.extend_from_slice(&2835i32.to_le_bytes()); // xPelsPerMeter (~72dpi)
        buf.extend_from_slice(&2835i32.to_le_bytes()); // yPelsPerMeter
        buf.extend_from_slice(&0u32.to_le_bytes()); // clrUsed
        buf.extend_from_slice(&0u32.to_le_bytes()); // clrImportant
        // ピクセル（青で塗る。BGR 順）
        for _ in 0..height {
            let mut written = 0;
            for _ in 0..width {
                buf.extend_from_slice(&[0xFF, 0x00, 0x00]); // B, G, R
                written += 3;
            }
            while written < row_bytes {
                buf.push(0);
                written += 1;
            }
        }
        buf
    }

    /// 実画像ファイル（tempfile の BMP）に対し `IShellItemImageFactory::GetImage` が有効な
    /// `HBITMAP` を返すことを確認する（#534 Phase 2）。Win32 シェル API 必須のため
    /// `windows-latest` CI でのみ実行される。
    #[test]
    fn get_image_returns_valid_hbitmap_for_real_image() {
        // ワーカースレッド相当の COM 初期化（本番は JobManager の Concurrent レーンが行う）。
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thumb_test.bmp");
        std::fs::File::create(&path)
            .unwrap()
            .write_all(&make_bmp(8))
            .unwrap();

        let resolver = ThumbnailResolver::new();
        let item = make_role_item(path);
        let value = resolver
            .resolve(&item, RoleKind::Thumbnail)
            .expect("resolve should succeed");
        match value {
            RoleValue::Thumbnail(thumb) => {
                assert_ne!(
                    thumb.hbitmap(),
                    0,
                    "generated HBITMAP handle must be non-null"
                );
                // Drop で DeleteObject が呼ばれる（リーク検証は Phase 3 のキャッシュ側で行う）。
            }
            other => {
                panic!("expected a thumbnail HBITMAP for a real BMP, got {other:?}")
            }
        }
    }

    /// 1 件ごとの要求サイズ（#883）が `GetImage` へ渡る値を決め、未指定（`0` 以下）だけが既定へ
    /// 落ちる。
    ///
    /// 実際に返る `HBITMAP` の画素数は検証しない。`SIIGBF_BIGGERSIZEOK` で「要求以上」の
    /// キャッシュ済みサイズが返り得るため、シェルの都合で寸法が変わる値を固定するとテストが
    /// 環境依存で落ちる。ここで守りたいのは「ビューの段が要求へ届いているか」＝この分岐だけ。
    #[test]
    fn requested_size_prefers_the_per_item_value() {
        let resolver = ThumbnailResolver::new();
        let path = std::path::PathBuf::from("dummy.bmp");
        for requested in [1, 96, 144, 192, 4096] {
            assert_eq!(
                resolver.requested_size(&make_role_item_sized(path.clone(), requested)),
                requested,
                "要求サイズ {requested} がそのまま使われること"
            );
        }
        // 未指定（段を持たないツリー等）と不正値は既定へ落ちる。
        for unset in [0, -1] {
            assert_eq!(
                resolver.requested_size(&make_role_item_sized(path.clone(), unset)),
                DEFAULT_THUMBNAIL_SIZE,
                "{unset}"
            );
        }
    }

    /// 仮想パス（クラウド/アーカイブ）はサムネイル生成対象外で、アイコンへフォールバックする。
    #[test]
    fn virtual_item_falls_back_to_icon() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let resolver = ThumbnailResolver::new();
        let item = RoleItem {
            index: 0,
            path: "gdrive://some/file_id".into(),
            file_type: FileType::File,
            name: "photo.jpg".into(),
            is_virtual: true,
            thumb_size: 0,
        };
        let value = resolver.resolve(&item, RoleKind::Thumbnail).unwrap();
        assert!(
            matches!(value, RoleValue::Icon(_)),
            "virtual items must fall back to an icon"
        );
    }
}
