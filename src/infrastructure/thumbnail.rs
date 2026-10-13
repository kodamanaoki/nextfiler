//! サムネイル生成バックエンド（`IShellItemImageFactory::GetImage`）。
//!
//! 可視範囲ロール解決層（[`crate::application::roles_updater`]）の `RoleKind::Thumbnail` を
//! 解決する [`RoleResolver`] 実装。`SHCreateItemFromParsingName` でシェル項目を作り
//! `IShellItemImageFactory::GetImage` で `HBITMAP` を生成する。UI 部品は持たず OS 機能への
//! 接続のみを担うため presentation ではなく infrastructure に置く（既定アイコンリゾルバ
//! [`crate::infrastructure::system_icon::DefaultRoleResolver`] と同じ方針）。
//!
//! クラウド等の仮想パスはアイコンへ落とすが、書庫内の画像は `RoleItem::entry_fs` 越しに中身を
//! 読んで WIC でデコードし、サムネイルを生成する（#1445）。
//!
//! COM は `JobManager` の Concurrent レーンが各ワーカースレッド起動時に STA
//! (`COINIT_APARTMENTTHREADED`) で初期化済み（[`crate::infrastructure::com_scope::ComScope`]）
//! のため、本モジュールでは追加の COM 初期化を行わない。

use crate::application::icon_tuning::IconTuning;
use crate::application::preview::{MAX_IMAGE_BYTES, PreviewCategory, classify_ext};
use crate::application::roles_updater::{
    RoleEntryFs, RoleItem, RoleKind, RoleResolver, RoleValue, ThumbBitmap,
};
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::system_icon::resolve_icon;
use crate::infrastructure::wic_image;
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

/// 書庫の読み出しをプロセス全体で 1 本に直列化するゲート。可視範囲の全件が 1 ジョブ 1 スレッドで
/// 同時に来るため、ソリッド 7z の重複展開や RAR のロック待ちを CPU コア数ぶん並べないための直列化。
/// デコード（WIC）はゲートの外で行う。
static ARCHIVE_READ_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// サムネイル解決バックエンド（`IShellItemImageFactory`）。`RoleKind::Thumbnail` の投入時に
/// submitter（`RolesController::submit_role_jobs`）が kind で選び分けて使う（#534）。生成に
/// 失敗した場合やクラウド等の仮想パスの場合はアイコン索引へフォールバックする。書庫内の画像は
/// 中身を読んで生成する（#1445）。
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

    /// 書庫内の画像エントリを読んでサムネイルを生成する（#1445）。`size` は要求サイズ（正方・実
    /// ピクセル）で、長辺がそれを超えるときだけ縮小デコードする。失敗時は `Err`（呼び出し側が
    /// アイコンへフォールバックする）。
    ///
    /// OS の thumbcache は書庫内を扱わないのでディスクキャッシュは無い（ビュー側 LRU のみ）。
    /// 鍵を尋ねない入口（`open_read_bounded`）なので、暗号化で鍵が無ければ `Err`＝アイコン。
    /// 読み出しコストは形式次第: ソリッド 7z は先行エントリを全展開し、RAR はプロセス全体の
    /// unrar ロックで直列化される。
    fn generate_from_entry(
        &self,
        fs: &dyn FileSystem,
        path: &std::path::Path,
        size: i32,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Box<dyn ThumbBitmap>, AppError> {
        use std::io::Read;
        let bytes = {
            let _gate = ARCHIVE_READ_GATE.lock().unwrap_or_else(|e| e.into_inner());
            // ゲートを待っている間に取り消されたジョブは読まない。
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "archive thumbnail job was cancelled",
                )));
            }
            let mut reader = fs.open_read_bounded(path, MAX_IMAGE_BYTES + 1, Some(cancel))?;
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).map_err(AppError::Io)?;
            bytes
        };
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "archive image entry exceeds the size cap",
            )));
        }
        let dib =
            wic_image::decode_image_to_dib(&bytes, Some(size.max(1) as u32)).map_err(|_| {
                AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "archive image entry could not be decoded",
                ))
            })?;
        Ok(Box::new(dib))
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

/// 名前（無ければパス）の拡張子が画像か。
fn is_image_name(name: &str, path: &std::path::Path) -> bool {
    let ext = std::path::Path::new(name)
        .extension()
        .or_else(|| path.extension())
        .and_then(|e| e.to_str());
    classify_ext(ext) == PreviewCategory::Image
}

impl Default for ThumbnailResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl RoleResolver for ThumbnailResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        self.resolve_cancellable(item, kind, &std::sync::atomic::AtomicBool::new(false))
    }

    fn resolve_cancellable(
        &self,
        item: &RoleItem,
        kind: RoleKind,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<RoleValue, AppError> {
        match kind {
            RoleKind::Thumbnail => {
                // クラウド等の仮想パスは対象外（アイコン）。ただし書庫内の画像（`entry_fs` あり）は
                // 中身を読んで生成する（#1445）。画像でない項目は読まずにアイコンへ落とす。
                if item.is_virtual {
                    if let Some(RoleEntryFs(fs)) = item.entry_fs.as_ref()
                        && is_image_name(&item.name, &item.path)
                        && let Ok(thumb) = self.generate_from_entry(
                            fs.as_ref(),
                            &item.path,
                            self.requested_size(item),
                            cancel,
                        )
                    {
                        return Ok(RoleValue::Thumbnail(thumb));
                    }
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
            entry_fs: None,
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

    /// クラウド等の仮想パス（`entry_fs` なし）はサムネイル生成対象外で、アイコンへフォールバックする。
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
            entry_fs: None,
        };
        let value = resolver.resolve(&item, RoleKind::Thumbnail).unwrap();
        assert!(
            matches!(value, RoleValue::Icon(_)),
            "virtual items must fall back to an icon"
        );
    }

    // ---- 書庫内エントリ（#1445） ----

    use crate::application::roles_updater::RoleEntryFs as EntryFs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn archive_item(name: &str, fs: Arc<dyn FileSystem>) -> RoleItem {
        RoleItem {
            index: 0,
            path: name.into(),
            file_type: FileType::File,
            name: name.rsplit('/').next().unwrap().to_string(),
            is_virtual: true,
            thumb_size: 96,
            entry_fs: Some(EntryFs(fs)),
        }
    }

    /// `open_read_bounded` の呼び出し回数を数え、`reader` の結果を返すテスト用 FS。
    struct CountingFs {
        calls: AtomicUsize,
        /// `open_read_bounded` が `cancel` を `Some` で受け取ったか。
        saw_cancel: std::sync::atomic::AtomicBool,
        make: Box<dyn Fn() -> Result<Box<dyn std::io::Read + Send>, AppError> + Send + Sync>,
    }

    impl FileSystem for CountingFs {
        fn list_directory(
            &self,
            _path: &std::path::Path,
            _sink: &mut dyn crate::domain::file_system::ListingSink,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _path: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, path: &std::path::Path) -> Result<crate::domain::FileItem, AppError> {
            Err(AppError::PathNotFound(path.display().to_string()))
        }
        fn open_read(
            &self,
            _path: &std::path::Path,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            (self.make)()
        }
        fn open_read_bounded(
            &self,
            _path: &std::path::Path,
            limit: u64,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.saw_cancel.store(cancel.is_some(), Ordering::Relaxed);
            Ok(Box::new(std::io::Read::take((self.make)()?, limit)))
        }
    }

    fn counting_fs(
        make: impl Fn() -> Result<Box<dyn std::io::Read + Send>, AppError> + Send + Sync + 'static,
    ) -> Arc<CountingFs> {
        Arc::new(CountingFs {
            calls: AtomicUsize::new(0),
            saw_cancel: std::sync::atomic::AtomicBool::new(false),
            make: Box::new(make),
        })
    }

    /// 書庫内の画像エントリは中身を読んでサムネイルになる。`is_virtual` で即アイコンに
    /// 打ち切る実装が残っていると落ちる。
    #[test]
    fn archive_image_entry_yields_thumbnail() {
        use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("pics.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::<()>::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("pics/photo.bmp", options).unwrap();
        zip.write_all(&make_bmp(32)).unwrap();
        zip.finish().unwrap();
        let fs: Arc<dyn FileSystem> = Arc::new(ArchiveFileSystem::new(
            zip_path,
            Arc::new(ZipArchiveProvider::default()),
        ));

        let value = ThumbnailResolver::new()
            .resolve(&archive_item("pics/photo.bmp", fs), RoleKind::Thumbnail)
            .unwrap();
        match value {
            RoleValue::Thumbnail(thumb) => assert_ne!(thumb.hbitmap(), 0),
            other => panic!("expected a thumbnail for an archive image, got {other:?}"),
        }
    }

    /// 画像でない書庫内エントリは読まずにアイコンへ落ちる（`open_read_bounded` 0 回）。
    #[test]
    fn archive_non_image_entry_is_not_read() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(b"hello".to_vec()))));
        let item = archive_item("readme.txt", fs.clone());
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 0);
    }

    /// 上限（`MAX_IMAGE_BYTES`）を超える書庫内画像はデコードせずアイコンへ落ちる。
    ///
    /// 先頭は有効な BMP で、後ろをゼロで上限 + 1 まで埋める。WIC は BMP の後ろの余りを無視して
    /// デコードできるので、上限の判定を外すとサムネイルが返って落ちる（ゼロだけの中身では
    /// デコード失敗でもアイコンになり、上限を守っているかを区別できない）。
    #[test]
    fn archive_entry_over_cap_falls_back() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| {
            let bmp = make_bmp(8);
            let pad = MAX_IMAGE_BYTES + 1 - bmp.len() as u64;
            Ok(Box::new(std::io::Read::chain(
                std::io::Cursor::new(bmp),
                std::io::Read::take(std::io::repeat(0), pad),
            )))
        });
        let item = archive_item("big.bmp", fs.clone());
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 1);
    }

    /// 鍵が無い暗号化エントリ（`ArchivePasswordRequired`）はエラーにせずアイコンへ落ちる。
    #[test]
    fn archive_password_required_falls_back() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Err(AppError::ArchivePasswordRequired("a.zip".into())));
        let item = archive_item("secret.png", fs);
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .expect("password-less encrypted entry must not error");
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
    }

    /// ジョブの取り消しフラグが provider の読み出しへ `Some` で届く。`None` を渡していると落ちる。
    #[test]
    fn archive_read_receives_the_job_cancel_flag() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(make_bmp(8)))));
        let item = archive_item("a.bmp", fs.clone());
        let cancel = std::sync::atomic::AtomicBool::new(false);
        ThumbnailResolver::new()
            .resolve_cancellable(&item, RoleKind::Thumbnail, &cancel)
            .unwrap();
        assert_eq!(fs.calls.load(Ordering::Relaxed), 1);
        assert!(fs.saw_cancel.load(Ordering::Relaxed));
    }

    /// 取り消し済みのジョブは書庫を読まずアイコンへ落ちる。ゲート取得後の取り消し確認が無いと落ちる。
    #[test]
    fn cancelled_archive_job_does_not_read() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(make_bmp(8)))));
        let item = archive_item("a.bmp", fs.clone());
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let value = ThumbnailResolver::new()
            .resolve_cancellable(&item, RoleKind::Thumbnail, &cancel)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 0);
    }
}
