//! プレビュー描画基盤の抽象層（#795）。
//!
//! 「選択された 1 ファイル → ホスト HWND 上への描画」を支えるための、windows crate 非依存の
//! 型と純粋ロジックを提供する。実際のデコード（WIC）・IPreviewHandler ホスティングといった
//! OS 機能への接続は infrastructure / presentation 層が担い、本モジュールはそれらが受け渡す
//! 入力（[`PreviewRequest`]）・出力（[`PreviewResult`]）と、生成バックエンドの trait
//! （[`PreviewResolver`]）を定義する。サムネイル基盤（#534）の
//! [`crate::application::roles_updater`] と同じ設計方針で、生の GDI/COM ハンドルは trait 越しに
//! `isize` として運び application 層を windows 非依存に保つ。
//!
//! 生成は [`crate::application::job_manager`] の Concurrent レーンに `PreviewJob` として乗り、
//! 選択が高速に移動しても UI をブロックしない。遅れて届いた結果は [`PreviewTarget`] の世代
//! 比較で破棄する。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, FileType};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// テキストプレビューで読み取る先頭バイト数の上限。これを超えるファイルは先頭のみ読み、
/// [`PreviewText::truncated`] を立てる。等幅表示で数百行に十分な量。
pub const TEXT_PREVIEW_LIMIT_BYTES: usize = 256 * 1024;

/// ネイティブ画像デコードを許可する最大バイト数。これを超える画像は復号を試みず
/// [`PreviewResult::Meta`]（[`MetaReason::TooLarge`]）へ落とす。巨大画像で UI ワーカーが
/// 長時間ブロックするのを防ぐガード。
pub const MAX_IMAGE_BYTES: u64 = 48 * 1024 * 1024;

/// IPreviewHandler ホスティング（#849）でクラウド/アーカイブの仮想ファイルを一時ファイルへ
/// 書き出す際のサイズ上限。ローカル実ファイルは元パスを直接渡すため対象外。これを超える仮想
/// ファイルは spill を諦め [`PreviewResult::Meta`]（[`MetaReason::TooLarge`]）へ落とす（巨大な
/// クラウドファイルのダウンロードで UI ワーカーが長時間ブロックするのを防ぐ）。
pub const MAX_HANDLER_SPILL_BYTES: u64 = 64 * 1024 * 1024;

/// プレビュー要求の世代識別子。UI 側が選択変更のたびに単調増加で発行し、遅延到着した結果を
/// 破棄するために使う（`Tab.in_flight_listing` の世代比較と同じ考え方）。
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct PreviewTarget(pub u64);

/// プレビュー生成の入力。UI 側が選択項目から組み立て、`PreviewJob` を通じて
/// [`PreviewResolver`] に渡す。
///
/// `path` は解決済み [`FileSystem`] にそのまま渡せる内部パス（`open_read`/`get_item` の引数）。
/// `fs` は対象項目の所属ファイルシステム（ローカル/クラウド/アーカイブ）で、`open_read` により
/// バイト列をストリーム取得する。
#[derive(Clone)]
pub struct PreviewRequest {
    /// 対象項目の所属ファイルシステム。
    pub fs: Arc<dyn FileSystem>,
    /// `fs` に渡す内部パス（仮想パスを文字列化した `PathBuf`）。
    pub path: PathBuf,
    /// 表示名（メタ表示・拡張子判定に使う）。
    pub display_name: String,
    /// アイテム種別。
    pub file_type: FileType,
    /// バイトサイズ（`get_item` 由来）。上限ガード判定に使う。
    pub size: u64,
    /// 仮想パス（クラウド/アーカイブ等）かどうか。
    pub is_virtual: bool,
}

impl std::fmt::Debug for PreviewRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewRequest")
            .field("path", &self.path)
            .field("display_name", &self.display_name)
            .field("file_type", &self.file_type)
            .field("size", &self.size)
            .field("is_virtual", &self.is_virtual)
            .finish_non_exhaustive()
    }
}

/// 生成済みプレビュー画像 1 枚を表す所有ハンドル（DIB `HBITMAP`）の抽象。
///
/// [`crate::application::roles_updater::ThumbBitmap`] と同型で、生の `HBITMAP` は
/// [`hbitmap`](PreviewBitmap::hbitmap) で `isize` として取り出し、presentation 層で `HBITMAP`
/// へ復元して描画する。この Box が落ちる全経路（キャンセル後破棄・差し替え）で自動解放される。
pub trait PreviewBitmap: Send + std::fmt::Debug {
    /// 生の `HBITMAP` ハンドル値（`isize`）。
    fn hbitmap(&self) -> isize;
    /// 画像の幅（ピクセル）。アスペクト維持描画に使う。
    fn width(&self) -> i32;
    /// 画像の高さ（ピクセル）。
    fn height(&self) -> i32;
}

/// テキストプレビューの推定エンコーディング。表示自体は Unicode 文字列で行うため、これは
/// 情報表示・判定経路の記録用。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TextEncoding {
    /// UTF-8（BOM 有無いずれも含む）。
    Utf8,
    /// UTF-16 リトルエンディアン（BOM 検出）。
    Utf16Le,
    /// UTF-16 ビッグエンディアン（BOM 検出）。
    Utf16Be,
    /// UTF-8/16 として妥当でない場合のフォールバック（既定の ANSI/未知エンコーディング）。
    Ansi,
}

/// テキストプレビュー内容。等幅フォントで描画する。
#[derive(Clone, Debug)]
pub struct PreviewText {
    /// デコード済みのテキスト（先頭 [`TEXT_PREVIEW_LIMIT_BYTES`] まで）。
    pub text: String,
    /// 上限で切り詰めたか（末尾に省略がある旨を UI が示せる）。
    pub truncated: bool,
    /// 推定エンコーディング。
    pub encoding: TextEncoding,
}

/// メタ表示（フォールバック）へ落ちた理由。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum MetaReason {
    /// ネイティブ描画にも IPreviewHandler にも該当しない形式。
    Unsupported,
    /// サイズ上限を超過し内容取得を見送った。
    TooLarge,
    /// 読み取り/デコードに失敗した。
    DecodeFailed,
}

/// フォールバックのメタデータ表示内容（アイコン＋情報）。
#[derive(Clone, Debug)]
pub struct PreviewMeta {
    /// 対象パス（presentation 側でシステムアイコン取得に使う。実ファイルのみ有効）。
    pub path: PathBuf,
    pub display_name: String,
    pub size: u64,
    pub file_type: FileType,
    /// 仮想パス（クラウド/アーカイブ）か。真ならアイコンはシステム API で引けない。
    pub is_virtual: bool,
    pub reason: MetaReason,
}

/// プレビュー解決結果。`PreviewJob` が [`crate::application::job_manager::PreviewReadyPayload`]
/// に載せて UI スレッドへ運ぶ。すべて `Send`（画像は所有ハンドル、他は値）。
///
/// 未対応形式は OS の IPreviewHandler ホスティング（PDF 等、#849）で `Handler` を試し、ハンドラ
/// 未登録なら `Meta` フォールバックへ落ちる。
#[derive(Debug)]
pub enum PreviewResult {
    /// ネイティブデコード済み画像（所有 DIB）。
    Image(Box<dyn PreviewBitmap>),
    /// テキスト/コード。
    Text(PreviewText),
    /// OS の IPreviewHandler でホストする（PDF 等）。実ホスティング（COM 生成・`DoPreview`）は
    /// STA 束縛のため UI スレッド（presentation 層）で行う。ここではその材料だけを運ぶ。
    Handler(PreviewHandler),
    /// フォールバック（アイコン＋メタデータ）。
    Meta(PreviewMeta),
}

/// IPreviewHandler ホスティングの材料（#849）。ワーカースレッドで CLSID を解決し実ファイルを
/// 用意するところまで担い、実際の COM 生成・`DoPreview` は UI スレッドが行う。
///
/// windows crate 非依存を保つため CLSID は [`u128`] で運ぶ（presentation 層で
/// `GUID::from_u128` へ復元）。仮想ファイル（クラウド/アーカイブ）は一時ファイルへ書き出すため、
/// その一時ディレクトリ guard をホスティングが解放されるまで生かす（`_tempdir`）。
#[derive(Debug)]
pub struct PreviewHandler {
    /// プレビューハンドラの CLSID（`GUID` を `u128` で表現）。
    pub clsid: u128,
    /// ハンドラへ渡す実ファイルパス（ローカルは元パス、仮想は一時ファイル）。
    pub file_path: PathBuf,
    /// 仮想ファイルを書き出した一時ディレクトリの guard。ローカル実ファイルでは `None`。
    /// ホスティング（結果保持）が生きている間 drop されないよう UI 側まで運ぶ。
    pub _tempdir: Option<tempfile::TempDir>,
    /// UI スレッドでのホスティングに失敗した場合に表示するメタ情報（フォールバック）。
    pub fallback_meta: PreviewMeta,
}

/// プレビュー解決バックエンド。`PreviewJob`（Concurrent レーン）から呼ばれる。
///
/// 既定の Win32 バックエンド実装
/// [`NativePreviewResolver`](crate::infrastructure::preview_resolver::NativePreviewResolver) は
/// infrastructure 層に置く（WIC デコード等 OS 機能への接続のため）。UI スレッドへの通知は別経路
/// （[`crate::application::job_manager::PreviewReadyNotifier`]）が担う。
pub trait PreviewResolver: Send + Sync {
    fn resolve(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError>;
}

/// 拡張子から判定したプレビューの大分類。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PreviewCategory {
    /// WIC でネイティブデコードする画像形式。
    Image,
    /// 等幅で表示するテキスト/コード形式。
    Text,
    /// 上記いずれでもない。IPreviewHandler かメタ表示へ回す。
    Other,
}

/// WIC が標準コーデックで扱える代表的な画像拡張子（小文字・ドットなし）。webp/heic 等は
/// 導入済みコーデックに依存するため含めるが、失敗時はメタ表示へ落ちる。
const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "dib", "tif", "tiff", "ico", "webp", "heic",
    "heif", "jxr", "wdp",
];

/// 等幅表示するテキスト/コード拡張子（小文字・ドットなし）。網羅ではなく代表例。拡張子なしや
/// 未収載でも、内容が UTF-8/16 として妥当なら resolver 側でテキスト扱いにできる余地を残す。
const TEXT_EXTENSIONS: &[&str] = &[
    "txt",
    "md",
    "markdown",
    "rs",
    "toml",
    "json",
    "yaml",
    "yml",
    "xml",
    "html",
    "htm",
    "css",
    "js",
    "ts",
    "jsx",
    "tsx",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "cs",
    "java",
    "py",
    "rb",
    "go",
    "php",
    "sh",
    "bat",
    "ps1",
    "ini",
    "cfg",
    "conf",
    "log",
    "csv",
    "tsv",
    "sql",
    "lua",
    "kt",
    "swift",
    "gitignore",
    "env",
];

/// パスの拡張子から大分類を返す。判定は小文字化した拡張子の集合照合のみ（内容は見ない）。
pub fn classify(path: &Path) -> PreviewCategory {
    classify_ext(path.extension().and_then(|e| e.to_str()))
}

/// 拡張子（ドット無し、大小どちらでも可）から大分類を返す。クラウド/アーカイブの opaque-ID path
/// （`gdrive://<id>` 等）では path から拡張子を取れないため、論理ファイル名由来の拡張子を直接渡せる
/// 経路として [`classify`] と共有する。`None` は拡張子なし扱い（[`PreviewCategory::Other`]）。
pub fn classify_ext(ext: Option<&str>) -> PreviewCategory {
    match ext.map(|e| e.to_ascii_lowercase()) {
        Some(e) if IMAGE_EXTENSIONS.contains(&e.as_str()) => PreviewCategory::Image,
        Some(e) if TEXT_EXTENSIONS.contains(&e.as_str()) => PreviewCategory::Text,
        _ => PreviewCategory::Other,
    }
}

/// 読み取ったバイト列（先頭プレフィックス）を、BOM と UTF-8 妥当性からテキストへデコードする。
///
/// - UTF-8 BOM（EF BB BF）/ UTF-16 LE/BE BOM を検出したらそれぞれのエンコーディングで復号する。
/// - BOM 無しは UTF-8 を優先。末尾が切り詰めで途中のマルチバイト列になっている場合
///   （`truncated == true` 相当で `error_len()` が `None`）は、妥当な先頭までを UTF-8 として扱う。
/// - それ以外（不正バイトを含む）は ANSI 相当とみなし、`from_utf8_lossy` で最善復号する
///   （コードページ変換は presentation/OS 依存のため基盤段階では lossy。将来 follow-up）。
///
/// `truncated` は呼び出し側が「上限で読み切った（末尾が途中かもしれない）」ことを示すフラグで、
/// そのまま [`PreviewText::truncated`] に反映する。
pub fn decode_text_prefix(bytes: &[u8], truncated: bool) -> PreviewText {
    // UTF-8 BOM
    if let Some(body) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let (text, _) = decode_utf8_best_effort(body);
        return PreviewText {
            text,
            truncated,
            encoding: TextEncoding::Utf8,
        };
    }
    // UTF-16 LE BOM
    if let Some(body) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return PreviewText {
            text: decode_utf16(body, false),
            truncated,
            encoding: TextEncoding::Utf16Le,
        };
    }
    // UTF-16 BE BOM
    if let Some(body) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return PreviewText {
            text: decode_utf16(body, true),
            truncated,
            encoding: TextEncoding::Utf16Be,
        };
    }
    // BOM 無し: UTF-8 妥当性で判定
    let (text, valid_utf8) = decode_utf8_best_effort(bytes);
    PreviewText {
        text,
        truncated,
        encoding: if valid_utf8 {
            TextEncoding::Utf8
        } else {
            TextEncoding::Ansi
        },
    }
}

/// UTF-8 として最善復号する。戻り値の 2 要素目は「不正バイト無しで UTF-8 とみなせたか」。
/// 末尾の切り詰めによる不完全マルチバイト列（`error_len()` が `None`）は妥当扱いにする。
fn decode_utf8_best_effort(bytes: &[u8]) -> (String, bool) {
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), true),
        Err(e) if e.error_len().is_none() => {
            // 末尾が不完全なマルチバイト列（プレフィックス読みで途中が切れた）。妥当な先頭までを採用。
            let valid = &bytes[..e.valid_up_to()];
            // valid_up_to までは必ず妥当なので unwrap は安全。
            (
                std::str::from_utf8(valid).unwrap_or_default().to_string(),
                true,
            )
        }
        Err(_) => (String::from_utf8_lossy(bytes).into_owned(), false),
    }
}

/// UTF-16 バイト列を復号する。奇数バイトの余りは切り詰めとみなし捨てる。
fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if big_endian {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_by_extension_case_insensitive() {
        assert_eq!(classify(Path::new("a/b/Photo.JPG")), PreviewCategory::Image);
        assert_eq!(classify(Path::new("x.png")), PreviewCategory::Image);
        assert_eq!(classify(Path::new("main.RS")), PreviewCategory::Text);
        assert_eq!(classify(Path::new("notes.md")), PreviewCategory::Text);
        assert_eq!(classify(Path::new("archive.zip")), PreviewCategory::Other);
        assert_eq!(classify(Path::new("noext")), PreviewCategory::Other);
        assert_eq!(classify(Path::new("doc.pdf")), PreviewCategory::Other);
    }

    #[test]
    fn classify_ext_matches_sets_case_insensitively() {
        assert_eq!(classify_ext(Some("JPG")), PreviewCategory::Image);
        assert_eq!(classify_ext(Some("rs")), PreviewCategory::Text);
        assert_eq!(classify_ext(Some("pdf")), PreviewCategory::Other);
        assert_eq!(classify_ext(None), PreviewCategory::Other);
    }

    #[test]
    fn decode_plain_ascii_is_utf8() {
        let t = decode_text_prefix(b"hello world\n", false);
        assert_eq!(t.text, "hello world\n");
        assert_eq!(t.encoding, TextEncoding::Utf8);
        assert!(!t.truncated);
    }

    #[test]
    fn decode_utf8_bom_is_stripped() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("あ".as_bytes());
        let t = decode_text_prefix(&bytes, false);
        assert_eq!(t.text, "あ");
        assert_eq!(t.encoding, TextEncoding::Utf8);
    }

    #[test]
    fn decode_utf16le_bom() {
        // "AB" を UTF-16LE + BOM で。
        let bytes = [0xFF, 0xFE, b'A', 0x00, b'B', 0x00];
        let t = decode_text_prefix(&bytes, false);
        assert_eq!(t.text, "AB");
        assert_eq!(t.encoding, TextEncoding::Utf16Le);
    }

    #[test]
    fn decode_utf16be_bom() {
        let bytes = [0xFE, 0xFF, 0x00, b'A', 0x00, b'B'];
        let t = decode_text_prefix(&bytes, false);
        assert_eq!(t.text, "AB");
        assert_eq!(t.encoding, TextEncoding::Utf16Be);
    }

    #[test]
    fn truncated_multibyte_tail_is_treated_as_utf8() {
        // "あ" (E3 81 82) の先頭 2 バイトだけ（末尾で切り詰められた状況）。
        let full = "xあ".as_bytes(); // 'x' + 3 バイト
        let cut = &full[..full.len() - 1]; // 最後の 1 バイトを落とす → 不完全な末尾
        let t = decode_text_prefix(cut, true);
        // 妥当な先頭 "x" までが UTF-8 として採用され、不正バイト扱いにならない。
        assert_eq!(t.encoding, TextEncoding::Utf8);
        assert_eq!(t.text, "x");
        assert!(t.truncated);
    }

    #[test]
    fn invalid_bytes_fall_back_to_ansi_lossy() {
        // 0xFF 単体は UTF-8 として不正（error_len は Some）。
        let bytes = [b'a', 0xFF, b'b'];
        let t = decode_text_prefix(&bytes, false);
        assert_eq!(t.encoding, TextEncoding::Ansi);
        // lossy 復号で U+FFFD を含む。
        assert!(t.text.contains('a') && t.text.contains('b'));
    }
}
