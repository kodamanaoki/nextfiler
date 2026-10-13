//! ネイティブプレビュー解決バックエンド（#795 / #849）。
//!
//! [`crate::application::preview::PreviewResolver`] の既定実装。拡張子で分類し、画像は WIC で
//! 32bpp DIB へデコード、テキストは先頭プレフィックスを読んでエンコーディング判定する。いずれにも
//! 該当しない形式は OS の IPreviewHandler（PDF 等）を試し、CLSID をレジストリから解決して
//! [`PreviewResult::Handler`] を返す（#849）。ハンドラー未登録ならメタ表示へ落とす。
//!
//! ハンドラーの実ホスティング（COM 生成・`DoPreview`）は STA 束縛のため UI スレッド（presentation
//! 層）が担い、本モジュールは「CLSID 解決」と「実ファイルの用意（仮想ファイルは一時ファイルへ
//! spill）」までを担う。CLSID は `u128` で運び application 層を windows 非依存に保つ。
//!
//! COM は `JobManager` の Concurrent レーンが各ワーカースレッド起動時に STA 初期化済み
//! （[`crate::infrastructure::com_scope::ComScope`]）のため、本モジュールでは追加の COM 初期化を
//! 行わない。WIC ファクトリはフリースレッドだが、STA 初期化済みスレッドからの生成で問題ない。
//! UI 部品を持たず OS 機能への接続のみを担うため presentation ではなく infrastructure に置く
//! （サムネイル [`crate::infrastructure::thumbnail`] と同方針）。

use crate::application::preview::{
    self, MAX_HANDLER_SPILL_BYTES, MAX_IMAGE_BYTES, MetaReason, PreviewBitmap, PreviewCategory,
    PreviewHandler, PreviewMeta, PreviewRequest, PreviewResolver, PreviewResult, PreviewText,
};
use crate::domain::error::AppError;
use crate::infrastructure::registry::RegKey;
use crate::infrastructure::temp_spill::spill_to_temp;
use std::io::Read;

/// WIC でデコードした 32bpp DIB（`HBITMAP`）を所有し、Drop で `DeleteObject` する。
///
/// [`crate::infrastructure::thumbnail::GdiThumbBitmap`] と同型。ワーカースレッド → UI スレッドへ
/// move で渡すため `Send`。所有権は一意（Clone 不可）で、落ちる全経路（キャンセル後破棄・差し替え）
/// で解放されるためリークしない。
#[derive(Debug)]
struct WicPreviewBitmap {
    hbitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    width: i32,
    height: i32,
}

// SAFETY: `HBITMAP` は GDI のプロセスグローバルなハンドルで生成スレッドに束縛されない。所有権は
// 本ラッパで一意化されており（Clone 不可・move のみ）、別スレッドでの `DeleteObject` も安全。
//
// 要求元: `PreviewBitmap: Send`（`src/application/preview.rs`）。`HBITMAP` は `*mut c_void` を
// 包むので自動では `Send` にならない。許可リストは `tests/unsafe_send_sync_test.rs`。
unsafe impl Send for WicPreviewBitmap {}

impl PreviewBitmap for WicPreviewBitmap {
    fn hbitmap(&self) -> isize {
        self.hbitmap.0 as isize
    }
    fn width(&self) -> i32 {
        self.width
    }
    fn height(&self) -> i32 {
        self.height
    }
}

impl Drop for WicPreviewBitmap {
    fn drop(&mut self) {
        if !self.hbitmap.0.is_null() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                    windows::Win32::Graphics::Gdi::HGDIOBJ(self.hbitmap.0),
                );
            }
        }
    }
}

/// ネイティブプレビュー解決バックエンド。画像（WIC）とテキストをデコードする。
pub struct NativePreviewResolver;

impl NativePreviewResolver {
    pub fn new() -> Self {
        Self
    }

    /// 画像を WIC で 32bpp PBGRA の DIB へデコードする。サイズ上限超過はメタ（TooLarge）、
    /// 読み取り/デコード失敗はメタ（DecodeFailed）へ落とす。
    fn resolve_image(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        // サイズ既知で上限超過なら復号を試みない。
        if request.size > MAX_IMAGE_BYTES {
            return Ok(meta(request, MetaReason::TooLarge));
        }
        // 上限 + 1 まで読む。上限を超えて読めた場合は TooLarge 扱い（サイズ未知の FS に備える）。
        let (bytes, more) = read_bounded(request, MAX_IMAGE_BYTES as usize)?;
        if more {
            return Ok(meta(request, MetaReason::TooLarge));
        }
        match decode_image_to_dib(&bytes) {
            Ok(bitmap) => Ok(PreviewResult::Image(Box::new(bitmap))),
            // デコード後のピクセル数が上限超過（小さな圧縮入力でも巨大展開になり得る）。
            Err(ImageDecodeError::TooLarge) => Ok(meta(request, MetaReason::TooLarge)),
            Err(ImageDecodeError::Failed) => Ok(meta(request, MetaReason::DecodeFailed)),
        }
    }

    /// テキストの先頭プレフィックスを読み、BOM/UTF-8 判定でデコードする。判定が付かない
    /// バイト列はシステムの ANSI コードページで読む（[`ansi_default`]、#1361）。
    ///
    /// 読む量は**定数ではなく要求が持つ** [`PreviewRequest::text_limit`]（#2002）。同じ
    /// ファイルを既定の 256KiB と全文の 8MiB で読み分けるのが「本文をすべて読み込む」の実体で、
    /// ここで定数を見てしまうと再要求が同じ長さで返る。
    fn resolve_text(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        let (bytes, more) = read_bounded(request, request.text_limit)?;
        let options = preview::DecodeOptions::auto(ansi_default());
        let text: PreviewText = preview::decode_text_prefix(&bytes, more, options);
        Ok(PreviewResult::Text(text))
    }

    /// 未対応形式を OS の IPreviewHandler でホストするための材料を用意する（#849）。
    ///
    /// 拡張子からプレビューハンドラーの CLSID をレジストリで引き、見つからなければ `Meta(Unsupported)`。
    /// 実ファイルは、ローカル実ファイルなら元パスをそのまま、仮想（クラウド/アーカイブ）なら
    /// 一時ファイルへ書き出して渡す（上限超過は `Meta(TooLarge)`）。実際の COM 生成・`DoPreview`
    /// は UI スレッド（presentation 層）が行う。
    fn resolve_handler(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        // 拡張子（ドット無し・小文字）。無ければハンドラーは引けない。
        let Some(ext_bare) = logical_extension(request) else {
            return Ok(meta(request, MetaReason::Unsupported));
        };

        // CLSID をレジストリから解決。未登録ならメタ表示へ。
        let Some(clsid) = resolve_preview_handler_clsid(&format!(".{ext_bare}")) else {
            return Ok(meta(request, MetaReason::Unsupported));
        };

        // ハンドラーへ渡す実ファイルを用意する。
        let (file_path, tempdir) = if request.is_virtual {
            // 仮想ファイルは実体が無いため一時ファイルへ spill（上限ガード）。
            if request.size > MAX_HANDLER_SPILL_BYTES {
                return Ok(meta(request, MetaReason::TooLarge));
            }
            let (bytes, more) = read_bounded(request, MAX_HANDLER_SPILL_BYTES as usize)?;
            if more {
                return Ok(meta(request, MetaReason::TooLarge));
            }
            match spill_to_temp(&bytes, "preview", &ext_bare) {
                Ok((dir, path)) => (path, Some(dir)),
                // spill 失敗はメタ表示へ落とす（クラッシュしない）。
                Err(_) => return Ok(meta(request, MetaReason::DecodeFailed)),
            }
        } else {
            // ローカル実ファイルは元パスを直接渡す（spill 不要）。
            (request.path.clone(), None)
        };

        Ok(PreviewResult::Handler(PreviewHandler {
            clsid,
            file_path,
            _tempdir: tempdir,
            // UI 側ホスティング失敗時のフォールバック（ハンドラーは登録済みなので DecodeFailed）。
            fallback_meta: meta_of(request, MetaReason::DecodeFailed),
        }))
    }
}

impl Default for NativePreviewResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewResolver for NativePreviewResolver {
    fn resolve(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        // 分類は論理ファイル名（display_name）由来の拡張子で行う。クラウド/アーカイブの opaque-ID
        // path（`gdrive://<id>` 等）では path から拡張子を取れないため。
        match preview::classify_ext(logical_extension(request).as_deref()) {
            PreviewCategory::Image => self.resolve_image(request),
            PreviewCategory::Text => self.resolve_text(request),
            // 未対応形式は OS の IPreviewHandler を試し、未登録ならメタ表示へ落とす（#849）。
            PreviewCategory::Other => self.resolve_handler(request),
        }
    }
}

/// BOM 無し・UTF-8 としても妥当でないテキストを読むときの既定エンコーディング（#1361）。
///
/// システムの ANSI コードページ（`GetACP`）から導く——日本語 Windows なら 932 → Shift_JIS で、
/// 従来 `from_utf8_lossy` で必ず化けていたファイルがそのまま読める。コードページはプロセスの
/// 実行中に変わらないので 1 度だけ引いて憶える（テキストプレビューのたびに走る経路のため）。
///
/// チェックサムファイルで検証（#1391）も同じ既定で読む。ジョブ（application）は Win32 に
/// 触れないので、投入する UI 側がここで引いた値をジョブへ渡す。
pub(crate) fn ansi_default() -> preview::TextEncoding {
    static CACHED: std::sync::OnceLock<preview::TextEncoding> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        // SAFETY: 引数を取らず、プロセスの ANSI コードページ番号を返すだけの呼び出し。
        let codepage = unsafe { windows::Win32::Globalization::GetACP() };
        preview::TextEncoding::from_ansi_codepage(codepage)
    })
}

/// 分類・handler 解決に使う拡張子（ドット無し・小文字）。クラウド/アーカイブの opaque-ID path
/// （`gdrive://<id>` 等）は path から拡張子を取れないため、論理ファイル名（`display_name`）を優先し、
/// 無ければ path へフォールバックする。拡張子が無ければ `None`。
fn logical_extension(request: &PreviewRequest) -> Option<String> {
    std::path::Path::new(&request.display_name)
        .extension()
        .or_else(|| request.path.extension())
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
}

/// メタ情報（フォールバック表示の中身）を組み立てる。
fn meta_of(request: &PreviewRequest, reason: MetaReason) -> PreviewMeta {
    PreviewMeta {
        path: request.path.clone(),
        display_name: request.display_name.clone(),
        size: request.size,
        file_type: request.file_type,
        is_virtual: request.is_virtual,
        reason,
    }
}

/// メタ表示（フォールバック）結果を組み立てる。
fn meta(request: &PreviewRequest, reason: MetaReason) -> PreviewResult {
    PreviewResult::Meta(meta_of(request, reason))
}

/// `request.fs.open_read_bounded` で先頭最大 `limit` バイトを読む。戻り値の 2 要素目は「上限を
/// 超えてまだデータがあったか」（`limit + 1` バイト目が読めたか）。
///
/// 上限は**読み側の `take()` ではなく FS 側の入口**に渡す（#1091）。クラウド/接続型では
/// `open_read()` のストリームを途中で drop すれば転送は止まるが、アーカイブの `open_read()` は
/// エントリ全体を `Vec<u8>` へ展開してから `Cursor` を返すため、戻ってきた時点で手遅れになる。
/// `request.size`（`get_item()` 由来）による事前ガードも、申告サイズが実際より小さい場合
/// （zip の嘘ヘッダー・`.gz` の ISIZE の剰余）には効かない。
fn read_bounded(request: &PreviewRequest, limit: usize) -> Result<(Vec<u8>, bool), AppError> {
    // limit + 1 まで読み、超過を検出する。
    // プレビューは世代識別子で破棄するだけでトークンを持たない（#2108）。
    let mut reader = request
        .fs
        .open_read_bounded(&request.path, limit as u64 + 1, None)?;
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).map_err(AppError::Io)?;
    let more = buf.len() > limit;
    if more {
        buf.truncate(limit);
    }
    Ok((buf, more))
}

/// 拡張子（先頭ドット付き・小文字、例 `".pdf"`）に対応するプレビューハンドラーの CLSID を
/// レジストリから解決する。見つからなければ `None`。CLSID は `u128` で返す（application 層を
/// windows 非依存に保つ）。
///
/// 探索順（`IPreviewHandler` の shellex カテゴリ GUID `{8895b1c6-...}` の既定値を読む）:
/// 1. `HKCR\.ext\shellex\{...}`（拡張子直下に登録するハンドラー）
/// 2. `HKCR\.ext`（既定値 = ProgID）→ `HKCR\<ProgID>\shellex\{...}`
/// 3. `HKCR\SystemFileAssociations\.ext\shellex\{...}`（システム関連付け）
fn resolve_preview_handler_clsid(ext_with_dot: &str) -> Option<u128> {
    use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;

    /// プレビューハンドラー shellex カテゴリの GUID（`IPreviewHandler` の IID）。
    const PREVIEW_SHELLEX: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

    // 1. 拡張子直下の shellex。
    if let Some(clsid) = read_reg_default(
        HKEY_CLASSES_ROOT,
        &format!("{ext_with_dot}\\shellex\\{PREVIEW_SHELLEX}"),
    )
    .and_then(|s| parse_clsid_string(&s))
    {
        return Some(clsid);
    }

    // 2. 拡張子 → ProgID → shellex。
    if let Some(progid) = read_reg_default(HKEY_CLASSES_ROOT, ext_with_dot)
        && let Some(clsid) = read_reg_default(
            HKEY_CLASSES_ROOT,
            &format!("{progid}\\shellex\\{PREVIEW_SHELLEX}"),
        )
        .and_then(|s| parse_clsid_string(&s))
    {
        return Some(clsid);
    }

    // 3. SystemFileAssociations。
    read_reg_default(
        HKEY_CLASSES_ROOT,
        &format!("SystemFileAssociations\\{ext_with_dot}\\shellex\\{PREVIEW_SHELLEX}"),
    )
    .and_then(|s| parse_clsid_string(&s))
}

/// レジストリキーの既定値（`REG_SZ`）を文字列として読む。存在しない/読めない場合は `None`。
///
/// [`RegKey::read_string`] は名前が空文字のときキーの既定値を読む。
fn read_reg_default(root: windows::Win32::System::Registry::HKEY, subkey: &str) -> Option<String> {
    RegKey::open(root, subkey).and_then(|k| k.read_string(""))
}

/// GUID 文字列（`"{8895B1C6-...}"` / ハイフン有無・大小問わず）を `u128` へ変換する。
///
/// 波括弧とハイフンを除いた 32 桁の 16 進を big-endian の `u128` として解釈する。これは
/// `windows::core::GUID::from_u128` の並び（`data1` を上位に置く）と一致するため、presentation 層で
/// `GUID::from_u128` へ復元すれば元の CLSID に戻る。桁数不正・非 16 進は `None`。
fn parse_clsid_string(s: &str) -> Option<u128> {
    let hex: String = s
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>();
    if hex.len() != 32 {
        return None;
    }
    u128::from_str_radix(&hex, 16).ok()
}

/// バイト列を WIC でデコードし、32bpp PBGRA のトップダウン DIB（`HBITMAP`）を生成する。
///
/// デコード後のピクセル総数の上限（幅 × 高さ）。入力バイト数（[`MAX_IMAGE_BYTES`]）だけでは
/// 圧縮画像の**展開後**サイズを縛れないため、この上限で `CreateDIBSection` の確保量（× 4 バイト）を
/// 抑える。40M ピクセル ≒ 160MB の DIB。超過はデコードせず [`ImageDecodeError::TooLarge`] とする。
const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// 画像デコードの失敗理由。`TooLarge`（展開後サイズ上限超過）と一般失敗を区別し、前者は
/// メタ表示の `TooLarge`、後者は `DecodeFailed` へマップする。
enum ImageDecodeError {
    TooLarge,
    Failed,
}

/// PBGRA（乗算済みアルファ）で持つことで、描画側は `AlphaBlend`（`AC_SRC_ALPHA`）でホスト背景へ
/// 合成できる（透過 PNG 等が正しく重なる）。COM は呼び出しスレッドで STA 初期化済みが前提。
fn decode_image_to_dib(bytes: &[u8]) -> Result<WicPreviewBitmap, ImageDecodeError> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, HBITMAP, RGBQUAD,
    };
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::SHCreateMemStream;

    // SAFETY: すべて COM 呼び出し。COM はワーカースレッドで STA 初期化済み。生成した各 COM
    // オブジェクトは RAII（Drop で Release）され、`HBITMAP` は所有ラッパ `WicPreviewBitmap` へ
    // 即格納して RAII 管理する。ピクセルコピー先は `CreateDIBSection` が確保した DIB メモリで、
    // 幅 × 高さ × 4 バイトちょうどのスライスに対してのみ書き込む。
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| ImageDecodeError::Failed)?;
        let stream = SHCreateMemStream(Some(bytes)).ok_or(ImageDecodeError::Failed)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|_| ImageDecodeError::Failed)?;
        let frame = decoder.GetFrame(0).map_err(|_| ImageDecodeError::Failed)?;

        // 32bpp PBGRA へフォーマット変換する（元がパレット/グレースケール/CMYK 等でも一律 BGRA に）。
        let converter = factory
            .CreateFormatConverter()
            .map_err(|_| ImageDecodeError::Failed)?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|_| ImageDecodeError::Failed)?;

        let (mut w, mut h) = (0u32, 0u32);
        converter
            .GetSize(&mut w, &mut h)
            .map_err(|_| ImageDecodeError::Failed)?;
        if w == 0 || h == 0 {
            return Err(ImageDecodeError::Failed);
        }
        // 展開後ピクセル数の実上限。小さな圧縮入力でも巨大な w × h を宣言でき、直後の
        // `CreateDIBSection` が数 GB を確保してメモリ枯渇し得るため、ここで確定的に弾く。
        if (w as u64) * (h as u64) > MAX_IMAGE_PIXELS {
            return Err(ImageDecodeError::TooLarge);
        }
        // 過大な確保を防ぐガード（w*h*4 が usize/ i32 を溢れさせないこと）。上の上限を通っていれば
        // 通常は溢れないが、防御的に確認する。
        let (w_i32, h_i32) = (
            i32::try_from(w).map_err(|_| ImageDecodeError::Failed)?,
            i32::try_from(h).map_err(|_| ImageDecodeError::Failed)?,
        );
        let stride = (w as usize)
            .checked_mul(4)
            .ok_or(ImageDecodeError::Failed)?;
        let buf_size = stride
            .checked_mul(h as usize)
            .ok_or(ImageDecodeError::Failed)?;

        // トップダウン（biHeight を負に）32bpp DIB を作る。CreateDIBSection が確保したメモリへ
        // WIC が直接ピクセルを書き込む。
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w_i32,
                biHeight: -h_i32, // 負 = トップダウン
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD::default(); 1],
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbitmap: HBITMAP = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|_| ImageDecodeError::Failed)?;
        if bits.is_null() {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                windows::Win32::Graphics::Gdi::HGDIOBJ(hbitmap.0),
            );
            return Err(ImageDecodeError::Failed);
        }

        // DIB メモリへ直接コピー。失敗時は作成済み HBITMAP を破棄してから返す。
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, buf_size);
        if converter
            .CopyPixels(std::ptr::null(), stride as u32, dst)
            .is_err()
        {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                windows::Win32::Graphics::Gdi::HGDIOBJ(hbitmap.0),
            );
            return Err(ImageDecodeError::Failed);
        }

        Ok(WicPreviewBitmap {
            hbitmap,
            width: w_i32,
            height: h_i32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::preview::{
        PreviewRequest, TEXT_PREVIEW_FULL_LIMIT_BYTES, TEXT_PREVIEW_LIMIT_BYTES, TextEncoding,
    };
    use crate::domain::file_system::FileType;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn request_for(path: &str, name: &str, bytes: Vec<u8>) -> PreviewRequest {
        let size = bytes.len() as u64;
        let mock = MockFileSystem::new(vec![path]);
        mock.set_read_data(PathBuf::from(path), bytes);
        PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from(path),
            display_name: name.to_string(),
            file_type: FileType::File,
            size,
            is_virtual: false,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        }
    }

    #[test]
    fn text_file_resolves_to_text() {
        let resolver = NativePreviewResolver::new();
        let req = request_for("/x/note.txt", "note.txt", b"hello\nworld".to_vec());
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert_eq!(t.text, "hello\nworld");
                assert_eq!(t.encoding, TextEncoding::Utf8);
                assert!(!t.truncated);
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn text_over_limit_is_truncated() {
        let resolver = NativePreviewResolver::new();
        let big = vec![b'a'; TEXT_PREVIEW_LIMIT_BYTES + 100];
        let req = request_for("/x/big.txt", "big.txt", big);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert!(
                    t.truncated,
                    "text exceeding the limit must be flagged truncated"
                );
                assert_eq!(t.text.len(), TEXT_PREVIEW_LIMIT_BYTES);
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// 全文の上限（#2002）を積んだ要求は、既定の上限で切られずにそこまで読める。
    ///
    /// **打ち切りの有無だけでなく実際の長さも見る**——`resolve_text` が定数を読んだままだと、
    /// 「本文をすべて読み込む」が同じ 256KiB を返し、しかも `truncated` は正しく立つので
    /// 注記の見た目だけでは気付けない。
    #[test]
    fn a_request_carrying_the_full_limit_reads_past_the_default_one() {
        let resolver = NativePreviewResolver::new();
        let len = TEXT_PREVIEW_LIMIT_BYTES * 3;
        let mut req = request_for("/x/big.txt", "big.txt", vec![b'a'; len]);
        req.text_limit = TEXT_PREVIEW_FULL_LIMIT_BYTES;
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert_eq!(t.text.len(), len, "全文の上限までは切らずに読むこと");
                assert!(!t.truncated, "上限に届いていないので打ち切りではない");
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// 全文の上限も超えるファイルはそこで打ち切る（外部ビューアーへ委ねる, #1384）。
    #[test]
    fn text_over_the_full_limit_is_still_truncated() {
        let resolver = NativePreviewResolver::new();
        let mut req = request_for(
            "/x/huge.log",
            "huge.log",
            vec![b'a'; TEXT_PREVIEW_FULL_LIMIT_BYTES + 100],
        );
        req.text_limit = TEXT_PREVIEW_FULL_LIMIT_BYTES;
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert!(t.truncated);
                assert_eq!(t.text.len(), TEXT_PREVIEW_FULL_LIMIT_BYTES);
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// 読み取りは **`open_read_bounded()` に上限を渡して**行う（#1091）。
    ///
    /// `open_read()` してから読み側で `take()` する形では、アーカイブがエントリ全体を展開して
    /// から `Cursor` を返すため手遅れになる（`request.size` による事前ガードも、申告サイズが
    /// 実際より小さい入力には効かない）。バイト数の比較では両者を区別できないので、呼び出し
    /// そのものを固定する。
    #[test]
    fn text_preview_reads_through_bounded_entry_point() {
        let resolver = NativePreviewResolver::new();
        let mock = Arc::new(MockFileSystem::new(vec!["/x/big.txt"]));
        mock.set_read_data(
            PathBuf::from("/x/big.txt"),
            vec![b'a'; TEXT_PREVIEW_LIMIT_BYTES + 100],
        );
        let req = PreviewRequest {
            fs: mock.clone(),
            path: PathBuf::from("/x/big.txt"),
            display_name: "big.txt".to_string(),
            file_type: FileType::File,
            size: (TEXT_PREVIEW_LIMIT_BYTES + 100) as u64,
            is_virtual: false,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };

        resolver.resolve(&req).unwrap();

        use crate::tests::mocks::file_system_mock::CallLog;
        assert!(
            mock.get_calls().iter().any(|c| matches!(
                c,
                CallLog::OpenReadBounded(_, limit) if *limit == TEXT_PREVIEW_LIMIT_BYTES as u64 + 1
            )),
            "上限 + 1 を FS 側の入口へ渡すべき: {:?}",
            mock.get_calls()
        );
        assert!(
            !mock
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenRead(_))),
            "上限なしの open_read() を使ってはならない: {:?}",
            mock.get_calls()
        );
    }

    #[test]
    fn parse_clsid_string_roundtrips_with_guid_from_u128() {
        // 波括弧・ハイフン付きの標準表記。
        let clsid =
            parse_clsid_string("{8895B1C6-B41F-4C1C-A562-0D564250836F}").expect("valid guid");
        assert_eq!(clsid, 0x8895b1c6_b41f_4c1c_a562_0d564250836f);
        // GUID::from_u128 で復元すると元の GUID になる（presentation 側の復元経路と一致）。
        let guid = windows::core::GUID::from_u128(clsid);
        assert_eq!(guid.data1, 0x8895b1c6);
        assert_eq!(guid.data2, 0xb41f);
        assert_eq!(guid.data3, 0x4c1c);
        assert_eq!(guid.data4, [0xa5, 0x62, 0x0d, 0x56, 0x42, 0x50, 0x83, 0x6f]);
    }

    #[test]
    fn parse_clsid_string_rejects_malformed() {
        assert!(parse_clsid_string("").is_none());
        assert!(parse_clsid_string("not-a-guid").is_none());
        // 桁数不足。
        assert!(parse_clsid_string("{8895B1C6}").is_none());
        // 32 桁だが非 16 進を含む（G）。
        assert!(parse_clsid_string("GGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGG").is_none());
    }

    #[test]
    fn unsupported_extension_falls_back_to_meta() {
        let resolver = NativePreviewResolver::new();
        let req = request_for("/x/data.bin", "data.bin", vec![0u8; 16]);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Meta(m) => {
                assert_eq!(m.reason, MetaReason::Unsupported);
                assert_eq!(m.display_name, "data.bin");
            }
            other => panic!("expected Meta, got {other:?}"),
        }
    }

    #[test]
    fn logical_extension_prefers_display_name_over_opaque_path() {
        // クラウド opaque-ID path（拡張子なし）でも display_name から拡張子を得る。
        let mock = MockFileSystem::new(vec!["gdrive://abc123"]);
        let req = PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from("gdrive://abc123"),
            display_name: "report.PDF".to_string(),
            file_type: FileType::File,
            size: 0,
            is_virtual: true,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };
        assert_eq!(logical_extension(&req).as_deref(), Some("pdf"));

        // display_name に拡張子が無ければ path へフォールバック。
        let mock2 = MockFileSystem::new(vec!["/x/a.txt"]);
        let req2 = PreviewRequest {
            fs: Arc::new(mock2),
            path: PathBuf::from("/x/a.txt"),
            display_name: "noext".to_string(),
            file_type: FileType::File,
            size: 0,
            is_virtual: false,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };
        assert_eq!(logical_extension(&req2).as_deref(), Some("txt"));
    }

    #[test]
    fn opaque_cloud_path_classifies_by_display_name() {
        // path が opaque-ID（gdrive://<id>）でも、display_name の拡張子で分類され Text 経路に乗る。
        // （修正前は path.extension() が None のため Other→handler で常に Unsupported に落ちていた。）
        let resolver = NativePreviewResolver::new();
        let mock = MockFileSystem::new(vec!["gdrive://xyz"]);
        mock.set_read_data(PathBuf::from("gdrive://xyz"), b"cloud text".to_vec());
        let req = PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from("gdrive://xyz"),
            display_name: "note.txt".to_string(),
            file_type: FileType::File,
            size: 10,
            is_virtual: true,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => assert_eq!(t.text, "cloud text"),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn oversized_image_falls_back_to_meta_too_large() {
        let resolver = NativePreviewResolver::new();
        // 実バイトは小さいがサイズを上限超過に偽装（get_item 由来 size のガードを検証）。
        let mock = MockFileSystem::new(vec!["/x/huge.png"]);
        mock.set_read_data(PathBuf::from("/x/huge.png"), vec![0u8; 8]);
        let req = PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from("/x/huge.png"),
            display_name: "huge.png".to_string(),
            file_type: FileType::File,
            size: MAX_IMAGE_BYTES + 1,
            is_virtual: false,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Meta(m) => assert_eq!(m.reason, MetaReason::TooLarge),
            other => panic!("expected Meta(TooLarge), got {other:?}"),
        }
    }

    /// 実画像（手組み BMP）が WIC で DIB へデコードされることを確認する（Win32 WIC 必須のため
    /// `windows-latest` CI でのみ実行）。
    #[cfg(windows)]
    #[test]
    fn real_bmp_decodes_to_image() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let resolver = NativePreviewResolver::new();
        let bmp = make_bmp(8);
        let req = request_for("/x/pic.bmp", "pic.bmp", bmp);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Image(img) => {
                assert_eq!(img.width(), 8);
                assert_eq!(img.height(), 8);
                assert_ne!(img.hbitmap(), 0);
            }
            other => panic!("expected Image, got {other:?}"),
        }
    }

    /// 幅・高さ `n` の単色 24bpp BMP を手組みする（外部エンコーダ不要）。
    #[cfg(windows)]
    fn make_bmp(n: i32) -> Vec<u8> {
        let (width, height) = (n, n);
        let row_bytes = (((width * 3) + 3) / 4) * 4;
        let pixel_bytes = (row_bytes * height) as usize;
        let file_size = 54 + pixel_bytes;
        let mut buf = Vec::with_capacity(file_size);
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&(file_size as u32).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&54u32.to_le_bytes());
        buf.extend_from_slice(&40u32.to_le_bytes());
        buf.extend_from_slice(&width.to_le_bytes());
        buf.extend_from_slice(&height.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&24u16.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
        buf.extend_from_slice(&2835i32.to_le_bytes());
        buf.extend_from_slice(&2835i32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        for _ in 0..height {
            let mut written = 0;
            for _ in 0..width {
                buf.extend_from_slice(&[0xFF, 0x00, 0x00]);
                written += 3;
            }
            while written < row_bytes {
                buf.push(0);
                written += 1;
            }
        }
        buf
    }
}
