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

/// テキストプレビューで読み取る先頭バイト数の上限（**選択が動くたびに払う既定値**）。
/// これを超えるファイルは先頭のみ読み、[`PreviewText::truncated`] を立てる。
///
/// **この値を上げてはいけない**（#2002）。本文は読み取り専用の EDIT へ `SetWindowTextW` で
/// 流し込むが（#1362）、その折り返しの前計算は **UI スレッドで約 93 ms/MiB の線形**である
/// （実測。256KiB で 32 ms、1MiB で 96 ms、4MiB で 382 ms、8MiB で 742 ms。器を RichEdit へ
/// 替えると超線形になり 16MiB で 204 秒と、桁違いに悪化する）。ここは一覧の選択を 1 つ動かす
/// たびに払う費用なので、上げたぶんだけ移動そのものが引っかかる。
///
/// 全文を読みたいときは利用者が明示的に頼み、[`TEXT_PREVIEW_FULL_LIMIT_BYTES`] で読み直す。
pub const TEXT_PREVIEW_LIMIT_BYTES: usize = 256 * 1024;

/// 「本文をすべて読み込む」（#2002）で読み取る先頭バイト数の上限。
///
/// [`TEXT_PREVIEW_LIMIT_BYTES`] と違い、こちらは**利用者が明示的に頼んだときだけ 1 回払う**
/// 費用なので、上の実測でいう 0.74 秒ぶんまで許す。これも超えるファイルは従来どおり打ち切り、
/// 全文は外部ビューアー（`V`, #1384）へ委ねる——ここをさらに上げても、EDIT の折り返しが
/// 線形に伸びて「押したら数秒固まる操作」になるだけである。
pub const TEXT_PREVIEW_FULL_LIMIT_BYTES: usize = 8 * 1024 * 1024;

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
    /// テキストとして読むときの先頭バイト数の上限（#2002）。
    ///
    /// 通常の投入は [`TEXT_PREVIEW_LIMIT_BYTES`]、「本文をすべて読み込む」は
    /// [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]。**定数ではなく要求ごとの値**にしてあるのは、
    /// 同じファイルを 2 つの上限で読み分けるのがこの機能そのものだからである。
    /// テキスト以外（画像・`IPreviewHandler`）は自分の上限を持つのでこの値を見ない。
    pub text_limit: usize,
}

impl std::fmt::Debug for PreviewRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewRequest")
            .field("path", &self.path)
            .field("display_name", &self.display_name)
            .field("file_type", &self.file_type)
            .field("size", &self.size)
            .field("is_virtual", &self.is_virtual)
            .field("text_limit", &self.text_limit)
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

/// テキストプレビューのエンコーディング。
///
/// 自動判別の結果と手動指定（#1361）の**両方**をこの 1 つの語彙で表す。表示自体は Unicode
/// 文字列で行うため、この値は復号器の選択と情報表示（詳細ストリップの「文字コード」行）にだけ使う。
///
/// ## 語彙と候補は別物
///
/// この列挙は「NextFiler が復号できる文字コード」の**語彙**で、Windows が ANSI コードページ
/// （`GetACP`）として取りうる値を**すべて**表せるだけの幅を持つ。いっぽう手動指定ポップアップに
/// 並べるのは [`MENU_CANDIDATES`](Self::MENU_CANDIDATES) だけで、こちらは「化けたときに人が
/// 選び直す先」に絞った短い一覧である。両者を 1 つにすると、ポップアップが 15 項目を超えて
/// 常用の Shift_JIS / UTF-8 が探しにくくなるか、逆に ACP を取りこぼして自動判別が壊れるかの
/// どちらかになる。候補に無い文字コードも「自動判別」の行から選べる（判別結果を併記している）。
///
/// かつてあった `Ansi`（「UTF-8/16 のどれでもない」を表す 1 つの値）は #1361 で廃した。
/// 実体は `from_utf8_lossy` で、日本語環境で最も多い Shift_JIS が**必ず**化けていたうえ、
/// 表示しても「ANSI」としか言えず利用者が次に何を選べばよいか分からなかった。今は
/// [`from_ansi_codepage`](Self::from_ansi_codepage) がシステムのコードページを具体的な
/// 値へ落とすため、判別結果は常に名前のある文字コードになる。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TextEncoding {
    /// UTF-8（BOM 有無いずれも含む）。ACP 65001。
    Utf8,
    /// UTF-16 リトルエンディアン。
    Utf16Le,
    /// UTF-16 ビッグエンディアン。
    Utf16Be,
    /// Shift_JIS（日本語 Windows の ANSI コードページ 932）。
    ShiftJis,
    /// EUC-JP。ACP にはならないが、日本語テキストの実ファイルでは普通に出会う。
    EucJp,
    /// ISO-2022-JP（いわゆる JIS コード）。EUC-JP と同じく ACP にはならない。
    Iso2022Jp,
    /// GBK（簡体字中国語 Windows の ACP 936）。
    Gbk,
    /// EUC-KR / UHC（韓国語 Windows の ACP 949）。
    EucKr,
    /// Big5（繁体字中国語 Windows の ACP 950）。
    Big5,
    /// Windows-874（タイ語。ACP 874）。
    Windows874,
    /// Windows-1250（中央欧州。ACP 1250）。
    Windows1250,
    /// Windows-1251（キリル。ACP 1251）。
    Windows1251,
    /// Windows-1252（西欧。いわゆる Latin-1。ACP 1252）。
    Windows1252,
    /// Windows-1253（ギリシャ。ACP 1253）。
    Windows1253,
    /// Windows-1254（トルコ。ACP 1254）。
    Windows1254,
    /// Windows-1255（ヘブライ。ACP 1255）。
    Windows1255,
    /// Windows-1256（アラビア。ACP 1256）。
    Windows1256,
    /// Windows-1257（バルト。ACP 1257）。
    Windows1257,
    /// Windows-1258（ベトナム。ACP 1258）。
    Windows1258,
}

impl TextEncoding {
    /// 手動指定ポップアップ（#1361）に並べる順の正典。
    ///
    /// Unicode 系 → 日本語系 → 他の CJK → キリル → 西欧の順。**この列挙の全要素ではない**
    /// （型ドキュメントの「語彙と候補は別物」を参照）。載せるのは「文字化けの原因になりやすく、
    /// 人が選び直す先として現実的なもの」で、各国語版 Windows の ACP を網羅する役目は
    /// [`from_ansi_codepage`](Self::from_ansi_codepage) が持つ。
    pub const MENU_CANDIDATES: &'static [TextEncoding] = &[
        Self::Utf8,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::ShiftJis,
        Self::EucJp,
        Self::Iso2022Jp,
        Self::Gbk,
        Self::EucKr,
        Self::Big5,
        Self::Windows1251,
        Self::Windows1252,
    ];

    /// メニュー・詳細ストリップに出す表示名。文字コード名は固有名詞なので i18n しない。
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::ShiftJis => "Shift_JIS",
            Self::EucJp => "EUC-JP",
            Self::Iso2022Jp => "ISO-2022-JP",
            Self::Gbk => "GBK",
            Self::EucKr => "EUC-KR",
            Self::Big5 => "Big5",
            Self::Windows874 => "Windows-874",
            Self::Windows1250 => "Windows-1250",
            Self::Windows1251 => "Windows-1251",
            Self::Windows1252 => "Windows-1252",
            Self::Windows1253 => "Windows-1253",
            Self::Windows1254 => "Windows-1254",
            Self::Windows1255 => "Windows-1255",
            Self::Windows1256 => "Windows-1256",
            Self::Windows1257 => "Windows-1257",
            Self::Windows1258 => "Windows-1258",
        }
    }

    /// システムの ANSI コードページ番号（`GetACP`）に対応する値（#1361）。
    ///
    /// BOM が無く UTF-8 としても妥当でないバイト列を、どの文字コードとして読むかの既定になる。
    /// 「ANSI」の本来の意味どおりの復号であって推測（ヒューリスティック）ではない——日本語
    /// Windows なら 932 → [`ShiftJis`](Self::ShiftJis) で、実際にそのコードページで保存された
    /// ファイルがそのまま読める。
    ///
    /// **Windows が ACP として取りうる値をすべて網羅する。** `GetACP` が返しうるのは DBCS 4 種
    /// （932 / 936 / 949 / 950）・タイ 874・Windows-125x の 9 種・UTF-8（65001）に限られ、
    /// ここはその全部を実際の codec へ写す。取りこぼすと、その言語版 Windows では「システムの
    /// ANSI コードページで読む」という約束が破れて通常の ANSI テキストが化ける（PR #1557 の
    /// レビュー指摘。以前は 932 以外の DBCS がすべて Windows-1252 に落ちていた）。
    ///
    /// `_` に落ちるのは ACP になりえない値だけ（呼び出し側の誤りか、将来の Windows の新値）。
    /// [`Windows1252`](Self::Windows1252) はどのバイト列でも復号に失敗しないので、
    /// 少なくとも ASCII 部分は読めるまま残る。
    pub fn from_ansi_codepage(codepage: u32) -> Self {
        match codepage {
            874 => Self::Windows874,
            932 => Self::ShiftJis,
            936 => Self::Gbk,
            949 => Self::EucKr,
            950 => Self::Big5,
            1250 => Self::Windows1250,
            1251 => Self::Windows1251,
            1252 => Self::Windows1252,
            1253 => Self::Windows1253,
            1254 => Self::Windows1254,
            1255 => Self::Windows1255,
            1256 => Self::Windows1256,
            1257 => Self::Windows1257,
            1258 => Self::Windows1258,
            65001 => Self::Utf8,
            _ => Self::Windows1252,
        }
    }

    /// BOM 無し・UTF-8 としても妥当でないテキストを読むときの既定（#1361）。
    ///
    /// システムの ANSI コードページ（`GetACP`）から導く——日本語 Windows なら 932 → Shift_JIS。
    /// コードページはプロセスの実行中に変わらないので 1 度だけ引いて憶える（テキストプレビューの
    /// たびに走る経路のため）。テキストプレビューとチェックサムファイル（#1391）が共有する。
    pub fn system_ansi() -> Self {
        static CACHED: std::sync::OnceLock<TextEncoding> = std::sync::OnceLock::new();
        *CACHED.get_or_init(|| {
            // SAFETY: 引数を取らず、プロセスの ANSI コードページ番号を返すだけの呼び出し。
            let codepage = unsafe { windows::Win32::Globalization::GetACP() };
            Self::from_ansi_codepage(codepage)
        })
    }

    /// 対応する復号器。
    fn codec(self) -> &'static encoding_rs::Encoding {
        match self {
            Self::Utf8 => encoding_rs::UTF_8,
            Self::Utf16Le => encoding_rs::UTF_16LE,
            Self::Utf16Be => encoding_rs::UTF_16BE,
            Self::ShiftJis => encoding_rs::SHIFT_JIS,
            Self::EucJp => encoding_rs::EUC_JP,
            Self::Iso2022Jp => encoding_rs::ISO_2022_JP,
            // WHATWG の GBK 復号器は GB18030 の面まで受けるので、CP936 の実データを取りこぼさない。
            Self::Gbk => encoding_rs::GBK,
            // WHATWG の EUC-KR 復号器は Windows の UHC（CP949）拡張込み。
            Self::EucKr => encoding_rs::EUC_KR,
            Self::Big5 => encoding_rs::BIG5,
            Self::Windows874 => encoding_rs::WINDOWS_874,
            Self::Windows1250 => encoding_rs::WINDOWS_1250,
            Self::Windows1251 => encoding_rs::WINDOWS_1251,
            Self::Windows1252 => encoding_rs::WINDOWS_1252,
            Self::Windows1253 => encoding_rs::WINDOWS_1253,
            Self::Windows1254 => encoding_rs::WINDOWS_1254,
            Self::Windows1255 => encoding_rs::WINDOWS_1255,
            Self::Windows1256 => encoding_rs::WINDOWS_1256,
            Self::Windows1257 => encoding_rs::WINDOWS_1257,
            Self::Windows1258 => encoding_rs::WINDOWS_1258,
        }
    }

    /// このエンコーディングの BOM（持たないものは `None`）。
    fn bom(self) -> Option<&'static [u8]> {
        match self {
            Self::Utf8 => Some(&[0xEF, 0xBB, 0xBF]),
            Self::Utf16Le => Some(&[0xFF, 0xFE]),
            Self::Utf16Be => Some(&[0xFE, 0xFF]),
            _ => None,
        }
    }
}

/// テキスト復号の指定（#1361）。
#[derive(Copy, Clone, Debug)]
pub struct DecodeOptions {
    /// 利用者が手で指定した文字コード。`None` なら自動判別する。
    pub forced: Option<TextEncoding>,
    /// 自動判別が「BOM 無し・UTF-8 としても妥当でない」と結論したときに使う既定。
    /// 実行環境の ANSI コードページ（`GetACP`）から
    /// [`TextEncoding::from_ansi_codepage`] で導く。
    pub ansi_default: TextEncoding,
}

impl DecodeOptions {
    /// 自動判別（手動指定なし）。
    pub fn auto(ansi_default: TextEncoding) -> Self {
        Self {
            forced: None,
            ansi_default,
        }
    }

    /// 手動指定（#1361）。指定があるかぎり自動判別は走らないので、ANSI 既定は参照されない
    /// （呼び出し側に「使われない値」を選ばせないためのコンストラクタ）。
    pub fn forced(encoding: TextEncoding) -> Self {
        Self {
            forced: Some(encoding),
            ansi_default: encoding,
        }
    }
}

impl Default for DecodeOptions {
    /// 既定は「自動判別・ANSI は Windows-1252」。ANSI コードページを引けるのは OS に触れる
    /// infrastructure 層だけなので、実行時の経路では
    /// [`auto`](Self::auto) に実測値を渡す（この既定はテストと非 Windows 経路のためのもの）。
    fn default() -> Self {
        Self::auto(TextEncoding::Windows1252)
    }
}

/// テキストプレビュー内容。等幅フォントで描画する。
#[derive(Clone)]
pub struct PreviewText {
    /// デコード済みのテキスト（先頭 [`PreviewRequest::text_limit`] まで）。
    pub text: String,
    /// 上限で切り詰めたか（末尾に省略がある旨を UI が示せる）。
    pub truncated: bool,
    /// 実際に復号に使ったエンコーディング（自動判別の結果、または手動指定の値）。
    pub encoding: TextEncoding,
    /// 復号元の生バイト列（先頭プレフィックス）。
    ///
    /// 手動指定（#1361）で**読み直さずに**復号し直すために持つ。上限は
    /// [`PreviewRequest::text_limit`] なので、復号済み `text` と同程度の大きさにしかならない
    /// （通常は 256KiB、全文読み込み後は最大 8MiB）。クラウド / 書庫の仮想ファイルでは
    /// 再読み取りがネットワーク往復や再展開になるため、「化けている → 別の文字コードを試す」を
    /// 何度も繰り返す操作で効いてくる。
    pub raw: Arc<[u8]>,
}

impl std::fmt::Debug for PreviewText {
    /// 本文と生バイト列は最大 8MiB あり、そのまま出すとログが埋まる。長さだけを見せる。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewText")
            .field("text_len", &self.text.len())
            .field("truncated", &self.truncated)
            .field("encoding", &self.encoding)
            .field("raw_len", &self.raw.len())
            .finish()
    }
}

/// メタ表示（フォールバック）へ落ちた理由。
///
/// provider は尋ねない規約（`archive_password.rs`）なので、プレビューは失敗の**理由**だけを
/// 見せ、鍵を入れる導線（表示メニュー「書庫のパスワードを入力」）を案内する
/// （[`ArchivePasswordRequired`](Self::ArchivePasswordRequired) /
/// [`ArchivePasswordIncorrect`](Self::ArchivePasswordIncorrect)、#2177）。
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum MetaReason {
    /// ネイティブ描画にも IPreviewHandler にも該当しない形式。
    Unsupported,
    /// サイズ上限を超過し内容取得を見送った。
    TooLarge,
    /// 読み取り/デコードに失敗した。
    DecodeFailed,
    /// 書庫が鍵を要求した（`AppError::ArchivePasswordRequired` の書庫名）。
    ArchivePasswordRequired { archive: String },
    /// 預かっている鍵が拒否された（`AppError::ArchivePasswordIncorrect` の書庫名）。
    ArchivePasswordIncorrect { archive: String },
    /// IPreviewHandler が締切までに応答しなかった（または前回応答せず隔離中、#1363）。
    /// 解決（resolver）は返さない。ホストが打ち切ったときに出す表示の理由。
    HandlerUnresponsive,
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
/// 未対応形式は OS の IPreviewHandler ホスティング（PDF 等、#849）で `Handler` を試し、ハンドラー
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
    /// プレビューハンドラーの CLSID（`GUID` を `u128` で表現）。
    pub clsid: u128,
    /// ハンドラーへ渡す実ファイルパス（ローカルは元パス、仮想は一時ファイル）。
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

/// 読み取ったバイト列（先頭プレフィックス）をテキストへデコードする。
///
/// `truncated` は呼び出し側が「上限で読み切った（末尾が途中かもしれない）」ことを示すフラグで、
/// そのまま [`PreviewText::truncated`] に反映するほか、復号の終端処理にも効く（[`decode_text_from`]）。
pub fn decode_text_prefix(bytes: &[u8], truncated: bool, options: DecodeOptions) -> PreviewText {
    decode_text_from(Arc::from(bytes), truncated, options)
}

/// 既に保持している生バイト列から復号する（#1361 の再表示経路）。
///
/// 判定の順は次のとおり:
///
/// - [`DecodeOptions::forced`] があれば**それだけ**を使う。BOM の有無で覆さない——利用者が
///   「この文字コードで読み直せ」と言っているのに BOM 由来の推測が勝つと、指定しても何も
///   変わらないように見える。
/// - 自動判別は UTF-8 / UTF-16 LE / UTF-16 BE の BOM を見て、無ければ UTF-8 妥当性で決める。
///   末尾が切り詰めで途中のマルチバイト列になっているだけ（`error_len()` が `None`）なら
///   UTF-8 とみなす。
/// - どれでもなければ [`DecodeOptions::ansi_default`]（システムの ANSI コードページ由来）。
///
/// 選んだエンコーディングの BOM が先頭にあれば取り除いてから復号し、末尾は `truncated` のとき
/// 「まだ続きがある」として閉じない。閉じてしまうと途中で切れたマルチバイト列が U+FFFD になり、
/// 末尾に化けが 1 文字出る。
pub fn decode_text_from(raw: Arc<[u8]>, truncated: bool, options: DecodeOptions) -> PreviewText {
    let encoding = options
        .forced
        .unwrap_or_else(|| detect_encoding(&raw, options.ansi_default));
    let body = match encoding.bom() {
        Some(bom) => raw.strip_prefix(bom).unwrap_or(&raw),
        None => &raw,
    };
    let text = decode_with(encoding.codec(), body, truncated);
    PreviewText {
        text,
        truncated,
        encoding,
        raw,
    }
}

/// BOM と UTF-8 妥当性からエンコーディングを推定する。どちらでもなければ `ansi_default`。
fn detect_encoding(bytes: &[u8], ansi_default: TextEncoding) -> TextEncoding {
    for candidate in [
        TextEncoding::Utf8,
        TextEncoding::Utf16Le,
        TextEncoding::Utf16Be,
    ] {
        if let Some(bom) = candidate.bom()
            && bytes.starts_with(bom)
        {
            return candidate;
        }
    }
    if is_utf8_prefix(bytes) {
        TextEncoding::Utf8
    } else {
        ansi_default
    }
}

/// 「不正バイト無しで UTF-8 とみなせるか」。末尾の切り詰めによる不完全マルチバイト列
/// （`error_len()` が `None`）は妥当扱いにする。
fn is_utf8_prefix(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

/// 復号器を回して文字列にする。`truncated` なら入力を閉じない（末尾の不完全な列を U+FFFD に
/// しない）。BOM 処理は呼び出し側で済ませてあるので、ここでは行わせない。
fn decode_with(codec: &'static encoding_rs::Encoding, bytes: &[u8], truncated: bool) -> String {
    let mut decoder = codec.new_decoder_without_bom_handling();
    let capacity = decoder
        .max_utf8_buffer_length(bytes.len())
        // 上限を見積もれない（オーバーフローする）ほど巨大な入力は来ない
        // （[`TEXT_PREVIEW_FULL_LIMIT_BYTES`] で頭打ち）が、来ても落とさない。
        .unwrap_or(bytes.len().saturating_mul(4));
    let mut out = String::with_capacity(capacity);
    let (_result, _read, _had_errors) = decoder.decode_to_string(bytes, &mut out, !truncated);
    out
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

    /// 自動判別・ANSI は Windows-1252（`DecodeOptions::default`）。
    fn auto() -> DecodeOptions {
        DecodeOptions::default()
    }

    /// 自動判別・ANSI は Shift_JIS（日本語 Windows 相当）。
    fn auto_sjis() -> DecodeOptions {
        DecodeOptions::auto(TextEncoding::ShiftJis)
    }

    /// 手動指定（#1361）。ANSI 既定は指定があるかぎり参照されない。
    fn forced(encoding: TextEncoding) -> DecodeOptions {
        DecodeOptions::forced(encoding)
    }

    #[test]
    fn decode_plain_ascii_is_utf8() {
        let t = decode_text_prefix(b"hello world\n", false, auto());
        assert_eq!(t.text, "hello world\n");
        assert_eq!(t.encoding, TextEncoding::Utf8);
        assert!(!t.truncated);
    }

    #[test]
    fn decode_utf8_bom_is_stripped() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("あ".as_bytes());
        let t = decode_text_prefix(&bytes, false, auto());
        assert_eq!(t.text, "あ");
        assert_eq!(t.encoding, TextEncoding::Utf8);
    }

    #[test]
    fn decode_utf16le_bom() {
        // "AB" を UTF-16LE + BOM で。
        let bytes = [0xFF, 0xFE, b'A', 0x00, b'B', 0x00];
        let t = decode_text_prefix(&bytes, false, auto());
        assert_eq!(t.text, "AB");
        assert_eq!(t.encoding, TextEncoding::Utf16Le);
    }

    #[test]
    fn decode_utf16be_bom() {
        let bytes = [0xFE, 0xFF, 0x00, b'A', 0x00, b'B'];
        let t = decode_text_prefix(&bytes, false, auto());
        assert_eq!(t.text, "AB");
        assert_eq!(t.encoding, TextEncoding::Utf16Be);
    }

    #[test]
    fn truncated_multibyte_tail_is_treated_as_utf8() {
        // "あ" (E3 81 82) の先頭 2 バイトだけ（末尾で切り詰められた状況）。
        let full = "xあ".as_bytes(); // 'x' + 3 バイト
        let cut = &full[..full.len() - 1]; // 最後の 1 バイトを落とす → 不完全な末尾
        let t = decode_text_prefix(cut, true, auto());
        // 妥当な先頭 "x" までが UTF-8 として採用され、不正バイト扱いにならない。
        assert_eq!(t.encoding, TextEncoding::Utf8);
        assert_eq!(t.text, "x");
        assert!(t.truncated);
    }

    // ===== ANSI コードページ既定（#1361）=====

    #[test]
    fn shift_jis_bytes_are_readable_on_a_japanese_ansi_codepage() {
        // 日本語 Windows（CP932）で保存された「日本語」。UTF-8 としては不正なので、かつては
        // from_utf8_lossy で必ず化けていた。
        let (bytes, _, had_errors) = encoding_rs::SHIFT_JIS.encode("日本語テキスト");
        assert!(!had_errors, "テスト入力は Shift_JIS で表現できること");
        let t = decode_text_prefix(&bytes, false, auto_sjis());
        assert_eq!(t.encoding, TextEncoding::ShiftJis);
        assert_eq!(t.text, "日本語テキスト");
        assert!(
            !t.text.contains('\u{FFFD}'),
            "ANSI コードページで読めば置換文字は出ない"
        );
    }

    #[test]
    fn ansi_default_only_applies_when_utf8_detection_fails() {
        // 妥当な UTF-8 は ANSI 既定が Shift_JIS でも UTF-8 のまま読む。
        let t = decode_text_prefix("日本語".as_bytes(), false, auto_sjis());
        assert_eq!(t.encoding, TextEncoding::Utf8);
        assert_eq!(t.text, "日本語");
    }

    #[test]
    fn ansi_codepage_maps_to_a_named_encoding() {
        // `GetACP` が返しうる値の**全部**が、その言語版 Windows の実際の文字コードへ写ること。
        // 1 つでも取りこぼすと、その言語版では「システムの ANSI コードページで読む」という約束が
        // 破れ、通常の ANSI テキストが Windows-1252 で復号されて化ける（PR #1557 のレビュー指摘）。
        // 表を書き足したら**ここへも 1 行足す**——網羅の根拠がこの表だけになるため。
        let table = [
            (874, TextEncoding::Windows874),
            (932, TextEncoding::ShiftJis),
            (936, TextEncoding::Gbk),
            (949, TextEncoding::EucKr),
            (950, TextEncoding::Big5),
            (1250, TextEncoding::Windows1250),
            (1251, TextEncoding::Windows1251),
            (1252, TextEncoding::Windows1252),
            (1253, TextEncoding::Windows1253),
            (1254, TextEncoding::Windows1254),
            (1255, TextEncoding::Windows1255),
            (1256, TextEncoding::Windows1256),
            (1257, TextEncoding::Windows1257),
            (1258, TextEncoding::Windows1258),
            (65001, TextEncoding::Utf8),
        ];
        for (codepage, expected) in table {
            assert_eq!(
                TextEncoding::from_ansi_codepage(codepage),
                expected,
                "ACP {codepage} は {} で読むこと",
                expected.label()
            );
        }
    }

    /// ACP になりえない値だけが Windows-1252 へ落ちること（どのバイト列でも復号に失敗しない値）。
    #[test]
    fn only_impossible_codepages_fall_back() {
        assert_eq!(
            TextEncoding::from_ansi_codepage(0),
            TextEncoding::Windows1252
        );
        assert_eq!(
            TextEncoding::from_ansi_codepage(20932),
            TextEncoding::Windows1252,
            "EUC-JP は ACP にならない（`GetACP` は返さない）"
        );
    }

    /// 各国語版 Windows の ACP で、その言語のテキストが化けずに読めること（PR #1557 の指摘）。
    ///
    /// 対応表の写し間違い（例: 936 → Big5）はコードページ番号の突き合わせだけでは落ちない。
    /// 実バイト列を往復させて初めて「その codec で読めている」と言える。
    #[test]
    fn text_saved_in_a_non_japanese_ansi_codepage_is_readable() {
        let cases = [
            (936, encoding_rs::GBK, "简体中文"),
            (949, encoding_rs::EUC_KR, "한국어"),
            (950, encoding_rs::BIG5, "繁體中文"),
            (1251, encoding_rs::WINDOWS_1251, "Кириллица"),
            (1253, encoding_rs::WINDOWS_1253, "Ελληνικά"),
        ];
        for (codepage, codec, sample) in cases {
            let (bytes, _, had_errors) = codec.encode(sample);
            assert!(!had_errors, "ACP {codepage} のテスト入力が表現できない");
            let options = DecodeOptions::auto(TextEncoding::from_ansi_codepage(codepage));
            let decoded = decode_text_prefix(&bytes, false, options);
            assert_eq!(decoded.text, sample, "ACP {codepage} の既定で読めること");
            assert!(
                !decoded.text.contains('\u{FFFD}'),
                "ACP {codepage} で置換文字が出ている"
            );
        }
    }

    // ===== 手動指定（#1361）=====

    #[test]
    fn forced_encoding_decodes_bytes_the_detector_would_have_misread() {
        let (bytes, _, _) = encoding_rs::EUC_JP.encode("漢字");
        // ANSI 既定が Windows-1252 の環境では自動判別が化ける。
        let auto_read = decode_text_prefix(&bytes, false, auto());
        assert_ne!(auto_read.text, "漢字");
        // 手で EUC-JP を指定すれば読める。
        let forced_read = decode_text_prefix(&bytes, false, forced(TextEncoding::EucJp));
        assert_eq!(forced_read.encoding, TextEncoding::EucJp);
        assert_eq!(forced_read.text, "漢字");
    }

    #[test]
    fn forced_encoding_wins_over_a_bom() {
        // UTF-8 BOM 付き。手で Shift_JIS を指定したら、BOM を理由に UTF-8 へ戻してはいけない
        // （指定しても何も変わらないように見えてしまう）。
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("abc".as_bytes());
        let t = decode_text_prefix(&bytes, false, forced(TextEncoding::ShiftJis));
        assert_eq!(t.encoding, TextEncoding::ShiftJis);
        assert!(t.text.ends_with("abc"));
    }

    #[test]
    fn forced_encoding_strips_its_own_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend_from_slice(&[b'A', 0x00]);
        let t = decode_text_prefix(&bytes, false, forced(TextEncoding::Utf16Le));
        assert_eq!(t.text, "A", "指定した文字コードの BOM は取り除く");
    }

    #[test]
    fn truncated_tail_does_not_produce_a_replacement_character() {
        // Shift_JIS の 2 バイト文字が途中で切れた状態（上限読みで起きる）。
        let (full, _, _) = encoding_rs::SHIFT_JIS.encode("あい");
        let cut = &full[..full.len() - 1];
        let t = decode_text_prefix(cut, true, forced(TextEncoding::ShiftJis));
        assert_eq!(t.text, "あ", "切れた末尾は捨てる（U+FFFD にしない）");
        assert!(!t.text.contains('\u{FFFD}'));
    }

    #[test]
    fn raw_bytes_are_kept_for_redecoding_without_rereading() {
        let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode("表示");
        let first = decode_text_prefix(&bytes, false, auto());
        assert_ne!(first.text, "表示", "Windows-1252 既定では化ける");
        // 保持した生バイト列だけで読み直せる（ファイルへは触らない）。
        let again = decode_text_from(first.raw.clone(), false, forced(TextEncoding::ShiftJis));
        assert_eq!(again.text, "表示");
        assert_eq!(&*again.raw, &*first.raw);
    }

    #[test]
    fn every_encoding_has_a_distinct_label() {
        let mut labels: Vec<&str> = TextEncoding::MENU_CANDIDATES
            .iter()
            .map(|e| e.label())
            .collect();
        let count = labels.len();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), count, "ポップアップの表示名は重複しないこと");
    }
}
