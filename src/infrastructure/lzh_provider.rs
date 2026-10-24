use crate::application::archive_encoding::ArchiveEncoding;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::code_page::CodePageDecoder;
use crate::infrastructure::dos_time;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io,
};
use crate::infrastructure::transfer_utils::check_cancellation;
use delharc::{LhaDecodeReader, LhaError};
use std::cell::Cell;
use std::collections::HashSet;
use std::io::{self, Read};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

// delharc extra header type identifiers
const EXT_HEADER_FILENAME: u8 = 0x01;
const EXT_HEADER_PATH: u8 = 0x02;

/// 上書きが無いときに LZH のエントリ名を読むコードページ（#1633）。
///
/// **設定 `zip_filename_encoding`（＝閲覧者の ACP）へ落とさない。** LZH ヘッダーは ZIP の
/// UTF-8 フラグに相当するものを持たず、実在する書庫はほぼ日本語圏の道具で作られた CP932。
/// 閲覧者の環境が 1252 でも既定は CP932 が正しい（[`ArchiveProvider::filename_code_page_default`]
/// の doc を参照）。ほかの文字コードで作られた書庫は書庫ごとの指定（#1502）で読み替える。
pub const LZH_DEFAULT_CODE_PAGE: u32 = 932;

pub struct LzhArchiveProvider {
    /// エントリ名の復号に使うコードページの決定点（#1502 / #1633）。
    ///
    /// **1 つの値ではなく解決器を持つ**。書庫ごとの上書きがあるため、コードページは
    /// 「どの書庫を開いているか」で決まる。アプリで唯一の [`ArchiveEncoding`] を受け取る。
    encoding: Arc<ArchiveEncoding>,
    /// 上書きが無いときの値。本番は [`LZH_DEFAULT_CODE_PAGE`]。
    default_code_page: u32,
}

impl LzhArchiveProvider {
    pub fn new(encoding: Arc<ArchiveEncoding>) -> Self {
        Self {
            encoding,
            default_code_page: LZH_DEFAULT_CODE_PAGE,
        }
    }

    /// 上書きの無い書庫を固定のコードページで読む provider（テスト用の近道）。
    ///
    /// 申告（[`ArchiveProvider::filename_code_page_default`]）も同じ値を返すので、復号と
    /// 「既定」の表示は本番と同じく一致する。
    pub fn with_code_page(code_page: u32) -> Self {
        Self {
            encoding: Arc::new(ArchiveEncoding::default()),
            default_code_page: code_page,
        }
    }

    /// `archive_path` のエントリ名を復号する復号器。
    ///
    /// **呼び出しごとに 1 度だけ作る**（エントリごとではない）。先行バイト範囲の取得も
    /// 上書き表の引き当ても、1 回の列挙で 1 度で足りる。
    ///
    /// 形式の既定は**申告と同じ式**（[`ArchiveProvider::filename_code_page_default`]）から取る。
    /// フィールドを直に読むと、申告だけ書き換えたときに**「既定 (1252)」と表示しながら CP932 で
    /// 読む**状態が作れてしまう（実機の対照ビルドで実際に再現した）。ここを通しておけば、
    /// 表示と復号は構造として割れない。
    fn decoder_for(&self, archive_path: &Path) -> CodePageDecoder {
        CodePageDecoder::new(
            self.encoding
                .code_page_for_format(archive_path, self.filename_code_page_default()),
        )
    }
}

impl Default for LzhArchiveProvider {
    /// 設定なしで構築されるテスト・後方互換用フォールバック。既定は [`LZH_DEFAULT_CODE_PAGE`]。
    fn default() -> Self {
        Self::new(Arc::new(ArchiveEncoding::default()))
    }
}

/// コードページを考慮してパス区切りで各コンポーネントに分割し、デコードして `/` 結合する。
///
/// 区切り文字: `\` (0x5C)、`/` (0x2F)、`\xFF`。
/// **先行バイトの直後の 1 バイトは区切り文字と見なさない**（CP932 の「表」= `0x95 0x5C`)。
/// どのバイトが先行バイトかは `decoder` が持つ——コードページを差し替えたら分割規則も一緒に
/// 動かないと、2 バイト目が `0x5C` / `0x2F` の文字を含む名前でパスが誤分割される（#1633）。
/// `.` / `..` コンポーネントはパストラバーサル防止のため除外する。
fn decode_path_bytes(data: &[u8], decoder: &CodePageDecoder) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut i = 0;

    while i < data.len() {
        let b = data[i];
        if decoder.is_lead_byte(b) {
            // 先行バイト: 後続バイトと合わせて 1 文字として扱う（後続バイトを区切りと見なさない）
            current.push(b);
            if i + 1 < data.len() {
                current.push(data[i + 1]);
                i += 2;
            } else {
                i += 1;
            }
        } else if b == b'/' || b == b'\\' || b == 0xFF {
            let component = std::mem::take(&mut current);
            if !component.is_empty()
                && component.as_slice() != b"."
                && component.as_slice() != b".."
            {
                parts.push(decoder.decode(&component));
            }
            i += 1;
        } else if b == 0x00 {
            // NUL 終端: 以降を無視
            break;
        } else {
            current.push(b);
            i += 1;
        }
    }

    if !current.is_empty() && current.as_slice() != b"." && current.as_slice() != b".." {
        parts.push(decoder.decode(&current));
    }

    parts.join("/")
}

/// コードページを考慮して単一ファイル名コンポーネントをデコードする。
///
/// `EXT_HEADER_FILENAME` はパスではなくファイル名単体を格納するため、
/// パス区切り文字 (`\`, `/`, `\xFF`) は `_` に置換してコンポーネントの
/// 分割・パストラバーサルを防ぐ。
fn decode_filename_single(data: &[u8], decoder: &CodePageDecoder) -> String {
    let mut sanitized: Vec<u8> = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if decoder.is_lead_byte(b) {
            sanitized.push(b);
            if i + 1 < data.len() {
                sanitized.push(data[i + 1]);
                i += 2;
            } else {
                i += 1;
            }
        } else if b == b'/' || b == b'\\' || b == 0xFF {
            sanitized.push(b'_');
            i += 1;
        } else if b == 0x00 {
            break;
        } else {
            sanitized.push(b);
            i += 1;
        }
    }
    decoder.decode(&sanitized)
}

/// ヘッダーからアーカイブ内パスを、指定のコードページでデコードする。
///
/// Level 0/1: `header.filename` に生バイトのフルパスが格納されている。
/// Level 2/3: extra headers の `EXT_HEADER_PATH` (0x02) にディレクトリ、
///            `EXT_HEADER_FILENAME` (0x01) にファイル名が格納される。
fn decode_lzh_path(header: &delharc::LhaHeader, decoder: &CodePageDecoder) -> String {
    let mut ext_filename: Option<Vec<u8>> = None;
    let mut ext_path: Option<Vec<u8>> = None;

    for extra in header.iter_extra() {
        match extra {
            [EXT_HEADER_FILENAME, data @ ..] => {
                ext_filename = Some(data.to_vec());
            }
            [EXT_HEADER_PATH, data @ ..] => {
                ext_path = Some(data.to_vec());
            }
            _ => {}
        }
    }

    if let Some(filename_bytes) = ext_filename {
        // Level 2/3: extra header からファイル名を取得
        // NUL 終端まで取得してから単一コンポーネントとしてデコード
        let fname = if let Some(nul) = filename_bytes.iter().position(|&b| b == 0) {
            &filename_bytes[..nul]
        } else {
            &filename_bytes[..]
        };

        let mut path = if let Some(ref dir_bytes) = ext_path {
            decode_path_bytes(dir_bytes, decoder)
        } else {
            String::new()
        };

        if !fname.is_empty() && fname != b"." && fname != b".." {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(&decode_filename_single(fname, decoder));
        }

        path
    } else {
        // Level 0/1: header.filename にフルパスが格納されている
        decode_path_bytes(&header.filename, decoder)
    }
}

/// アーカイブ内パスを正規化する（バックスラッシュをスラッシュに変換し末尾スラッシュを除去）。
fn normalize_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_string()
}

/// エントリがディレクトリか。**圧縮法 `-lhd-` だけで決める**（delharc 0.7 までの
/// `LhaHeader::is_directory` と同じ）。
///
/// delharc 0.8 の `is_directory` は、無圧縮 `-lh0-` でサイズ 0 のエントリについて level 0/1 の
/// 名前の**生バイト末尾**が区切り文字（`\` = 0x5C）ならディレクトリと見なす。CP932 では「表」
/// （`0x95 0x5C`）や「ソ」（`0x83 0x5C`）の 2 バイト目が 0x5C なので、それで終わる空ファイルが
/// フォルダーに化ける（ZIP の #1283 と同じ型）。名前の復号はコードページを知る
/// [`decode_lzh_path`] の領分で、生バイトを見る判定には寄せない。
fn is_directory_entry(header: &delharc::LhaHeader) -> bool {
    header
        .compression_method()
        .is_ok_and(|method| method.is_directory())
}

/// `TimestampResult` を `Option<SystemTime>` に変換する。
///
/// level 0/1 の MS-DOS 時刻は `Naive`（タイムゾーン情報を持たない現地時刻）として返るため、
/// 現地時刻として解釈する。level 2/3 の Unix 時刻や拡張ヘッダーの Windows FILETIME は
/// `Utc` として返るのでそのまま使う。`to_utc()` は両者を潰して `Naive` も UTC 扱いにして
/// しまうので使わない（#1154）。
fn ts_to_system_time(ts: delharc::TimestampResult) -> Option<SystemTime> {
    match ts {
        delharc::TimestampResult::Naive(naive) => dos_time::dos_local_to_system_time(naive),
        delharc::TimestampResult::Utc(dt) => Some(SystemTime::from(dt)),
        delharc::TimestampResult::None => None,
    }
}

/// 読み口が渡したバイト数の観測口（[`Counted`] の外側ハンドル、[`SourceFailure`] と同じ形）。
///
/// `LhaDecodeReader` は内側の読み口への参照を出さない（`into_inner` / `take_inner` だけ）ので、
/// 走査の途中で「どこまで読んだか」を知るには読み口の外に複製ハンドルを置くしかない。
#[derive(Clone, Default)]
struct Consumed(Rc<Cell<u64>>);

impl Consumed {
    fn get(&self) -> u64 {
        self.0.get()
    }

    fn add(&self, n: u64) {
        self.0.set(self.0.get() + n);
    }
}

/// `read` が返したバイト数を数えるだけの読み口（#2159）。
///
/// 数えるのは**実際に渡した**バイトだけ。`ArchiveSource` の再開は `read` の中で完結して
/// 同じ位置から続きを返すので、瞬断で読み直した分は二重に数えない。
struct Counted<R> {
    inner: R,
    consumed: Consumed,
}

impl<R> Counted<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            consumed: Consumed::default(),
        }
    }

    /// 復号器へ渡す前に取る複製ハンドル。
    fn consumed(&self) -> Consumed {
        self.consumed.clone()
    }
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.consumed.add(n as u64);
        Ok(n)
    }
}

/// 開いた書庫の走査に要る 4 点。走査ループ（[`entries_in`] / [`exists_in`] / [`read_entry_in`]）はこれを
/// 値で受け取って読み口を消費する。
///
/// `consumed` は `reader` の内側の読み口と同じものを指すハンドルであること（`open_lzh_with` が
/// 組む。テストで `Counted` 以外の読み口を使うときは、その読み口が持つハンドルを渡す）。
struct OpenedLzh<R: Read> {
    /// `has_header` が偽のときは読み口を持たない `LhaDecodeReader::default()`（走査ループが
    /// 一度も回らないので触られない）。
    reader: LhaDecodeReader<R>,
    /// 読み口の失敗の記録（`Io` と `ArchiveError` の分類に使う）。
    failure: SourceFailure,
    /// 読み口が渡した累計バイト数（本文の途中で切れた書庫の検出に使う）。
    consumed: Consumed,
    /// 先頭のヘッダーが読めたか。`false` は**空の書庫**（終端バイト `0x00` だけ、または
    /// 0 バイト。#2161）で、走査ループは一度も回さない。終端マーカーの後ろに何かある形は
    /// `open_lzh_with` が `ArchiveError` にするので、ここまで来ない。
    has_header: bool,
}

/// 書庫を開いて先頭のヘッダーまで読む。読み口は `ArchiveSource`、失敗の記録
/// （[`SourceFailure`]）も呼び出し元へ返す（tar の `open_tar` と同形、#2149）。
///
/// `delharc::parse_file` は `File::open` → [`LhaDecodeReader::new`] の便利関数にすぎず、
/// `LhaDecodeReader::new` 自体は任意の `Read` を受け取るので、読み口を `ArchiveSource` に
/// 載せられる（NAS の瞬断の再開・キャンセルトークン・失敗の出所の記録が他形式と同じに乗る）。
/// ここでは `new` でなく同じ読み方の [`LhaDecodeReader::begin_new`] を使う（下の `open_lzh_with`）。
fn open_lzh<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<OpenedLzh<Counted<ArchiveSource<'a>>>, AppError> {
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_lzh_with(source)
}

/// 読み口を受け取る側。テストは失敗を差し込んだ読み口（`testing::Script`）をここへ渡す。
///
/// 先頭のヘッダーは `LhaDecodeReader::begin_new` がここで読むので、開く失敗も走査と同じ規則
/// （[`lzh_failure_or_io`]）で分類する。復号器へ渡す前に `failure()` / `consumed()` の
/// 複製ハンドルを取る。
///
/// **`LhaDecodeReader::new` でなく `default()` + `begin_new` で開く（#2161）。** 両者は同じ
/// `LhaHeader::read` + 復号器の構築だが、先頭にヘッダーが無い（先頭バイトが終端マーカー
/// `0x00`、または EOF）とき `new` は `HeaderParse("a header is missing")` を返し、`begin_new` は
/// `Ok(false)` を返す。LHA for UNIX の `lha a`（`lhadd.c` の `cmd_add`）は入力を 1 件も
/// 読めなくても終端バイトだけの書庫を書き出すので、終端バイトのみの lzh は実在する
/// 「エントリ 0 件の書庫」であり、zip の空書庫と同じく `list_entries` が `Ok(vec![])`、
/// `exists(子)` が `Ok(false)` で答える（同 `cmd_delete` は 1 バイト以下を「空」として書庫ごと
/// 消す＝ 0 バイトも 1 バイトも空の書庫）。エラー文字列の照合で判定しないのは、公開 API の
/// 戻り値（`Ok(false)` = 「ヘッダーが無い」）が仕様として文書化されているのに対し、
/// メッセージの文面は版で変わりうるため。
///
/// **「空」と言えるのは、終端マーカー（または EOF）の後ろに何も無いときだけ。** `begin_new` は
/// 先頭バイトが `0x00` なら後続が何バイトあっても `Ok(false)` を返すので、そのまま空と答えると
/// ゼロ埋めされたコピー途中の `.lzh`（`CopyFile` は宛先の長さを先に確保し、未書き込み領域は
/// 0 で読める）が「確かに空」＝ `exists(子)` の `Ok(false)`（タグ掃除 #2138 / Undo #2140 の
/// 「確かに無い」の根拠）になる。#2139 / #2162 で潰した「判別できないときは不在に倒す」の同型
/// なので、ヘッダーが無かったときは読み口を 1 バイトだけ探り（[`ensure_nothing_follows`]）、
/// 何か返れば `ArchiveError`（セルフレビュー medium）。`lha a` が作る空の書庫は 1 バイト
/// ちょうど、0 バイトは EOF なので、正規の 2 形はこの関門を通る。
fn open_lzh_with<'a, O: SourceOpener + 'a>(
    source: ArchiveSource<'a, O>,
) -> Result<OpenedLzh<Counted<ArchiveSource<'a, O>>>, AppError> {
    let failure = source.failure();
    let counted = Counted::new(source);
    let consumed = counted.consumed();
    let mut reader = LhaDecodeReader::default();
    let has_header = reader
        .begin_new(counted)
        .map_err(|e| lzh_failure_or_io(&failure, LhaError::from(e)))?;
    let reader = if has_header {
        reader
    } else {
        // `Ok(false)` の後の復号器は `UnsupportedDecoder(rd.take(0))` なので `into_inner` は
        // panic せずに読み口を返す（`delharc::decode.rs` の `begin_new` / `into_inner`）。
        ensure_nothing_follows(reader.into_inner(), &failure)?;
        LhaDecodeReader::default()
    };
    Ok(OpenedLzh {
        reader,
        failure,
        consumed,
        has_header,
    })
}

/// 空の書庫の関門（[`open_lzh_with`] の doc）。終端マーカー（または EOF）の直後に置かれた
/// 読み口から 1 バイト読み、返れば「ヘッダーが無いのに続きがある」として `ArchiveError`。
/// 読み口自体の失敗は走査と同じ規則（読み口の記録を先に見る）で `Io` に分類する。
fn ensure_nothing_follows<R: Read>(mut rest: R, failure: &SourceFailure) -> Result<(), AppError> {
    let mut probe = [0u8; 1];
    let n = rest
        .read(&mut probe)
        .map_err(|e| failure_or_io(failure, e, AppError::Io))?;
    if n != 0 {
        return Err(AppError::ArchiveError(
            "archive has no header but data follows the end-of-archive marker".into(),
        ));
    }
    Ok(())
}

/// `delharc` の失敗を、**読み口の記録を先に見てから** `ArchiveError` へ落とす（#2149）。
///
/// 読み口が再開を使い切ると `delharc` はその `io::Error` を `LhaError::Io` に包んで返すが、
/// `to_string()` で `raw_os_error` が落ちるため、NAS の瞬断が「書庫が壊れている」として出る。
/// 本体は形式非依存の [`failure_or_io`]（`tar_failure_or_io` と同じ委譲）。
///
/// **variant では分類しない。** `LhaError::Io` は読み口の失敗だけでなく、書庫が途中で切れて
/// いるときに `delharc` 自身が合成する `UnexpectedEof`（`bitstream.rs` / `stub_io.rs::read_exact`）
/// でも立つ。読み口の記録が無い `Io` は書庫側なので、`HeaderParse` / `Decompress` / `Checksum` と
/// 同じく `ArchiveError`。
fn lzh_failure_or_io(failure: &SourceFailure, e: LhaError<io::Error>) -> AppError {
    failure_or_io(failure, e, |e| AppError::ArchiveError(e.to_string().into()))
}

/// 本文読み（`read_prefix`）の失敗に同じ規則を掛ける。`std::io::Read for LhaDecodeReader` は
/// `LhaError` を `io::Error` へ畳んで返す（`Decompress` / `Checksum` は `InvalidData`）ので、
/// `read_prefix` の `AppError::Io` は読み口の記録が無ければ書庫側——`ArchiveError` に直す。
fn lzh_read_failure_or_io(failure: &SourceFailure, e: AppError) -> AppError {
    failure_or_io(failure, e, |e| match e {
        AppError::Io(io) => AppError::ArchiveError(io.to_string().into()),
        other => other,
    })
}

/// 今のヘッダーの本文が終わる位置（読み口の累計バイト数で）。**ヘッダーを読んだ直後に呼ぶ。**
///
/// `LhaHeader::read` は `Parser` が要求量ちょうど `read_exact` する（先読み無し。level 2 の
/// パディング 1 バイトも、level 1 の拡張ヘッダーもこの中で読み切る）ので、戻った時点の累計が
/// 本文の先頭。`delharc` はそこから `header.compressed_size`（level 1 は拡張ヘッダー分を引いた
/// 後の値）の `Take` を復号器に渡す。復号器の `new` は先読みしない（`BitStream::new` は
/// バッファを空で作る）ので、`next_file` / `LhaDecodeReader::begin_new` が戻った直後なら、
/// どの level・圧縮法でも「累計 + `compressed_size`」が本文の終端に一致する。
fn body_end_of<R: Read>(reader: &LhaDecodeReader<R>, consumed: &Consumed) -> u64 {
    consumed
        .get()
        .saturating_add(reader.header().compressed_size)
}

/// 走査の終端（`next_file` が `Ok(false)` を返した直後）で呼ぶ。否定側の答え（一覧の完了・
/// `exists` の `Ok(false)`・`read_entry` の「見つからない」）の**直前**に置く唯一の合流点（#2159）。
///
/// 1. 最終本文の読み飛ばし中に立ったトークン（`next_file` が `Ok(false)` を返すのでループ本体
///    では見えない。tar の PR#2110 レビュー P2 と同じ穴）。
/// 2. **本文の途中で切れた書庫**。`delharc` の `next_file` は前の本文を `discard_to_end` で
///    EOF まで読むだけで `Take` の残量を見ず、続く `LhaHeader::read` は EOF を `Ok(None)`＝正常な
///    終端と読む。そのままだと切断位置までの部分一覧が `Ok`、`exists` が切断以降を `Ok(false)`
///    （「確かに無い」＝タグ掃除 #2138 / Undo #2140 の根拠）になる（rar #2150 と同形）。
///    正常終端なら累計は「本文の終端」（終端バイト無しの EOF）か「本文の終端 + 1」（終端バイト
///    `0x00`）なので、届いていなければ切断。追加 I/O は無い。
///
/// 見つかった側（`exists_in` の `Ok(true)`・`read_entry_in` の本文読み）は通さない——一致した
/// ヘッダーが読めたことが前の本文が揃っていた証拠（#2160。切れた書庫でも切断より前のエントリの
/// `exists` は `Ok(true)`）。
/// **検出できない限界**: 本文の終端ちょうどで切れた（終端バイトだけ欠けた）書庫は、終端マーカーを
/// 書かない正常な書庫と区別できない（`delharc` も EOF を終端と読む）。
fn end_of_walk(
    consumed: &Consumed,
    body_end: u64,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    check_cancellation(cancel)?;
    let consumed = consumed.get();
    if consumed < body_end {
        return Err(AppError::ArchiveError(
            format!(
                "archive is truncated: the body of the last entry extends to {body_end} \
                 but the stream ends at {consumed} bytes"
            )
            .into(),
        ));
    }
    Ok(())
}

/// LZH アーカイブの全エントリを列挙して返す。
///
/// `next_file` は前のエントリの本文を読み飛ばしてから次のヘッダーを読む逐次形式なので、
/// 一覧だけでもストリーム全体を読み切る。読み口のトークンは再開待ちにしか効かないため、
/// **エントリ境界で自分でもキャンセルを見る**（tar と同じ、#2109）。
fn entries_in<R: Read>(
    opened: OpenedLzh<R>,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let OpenedLzh {
        mut reader,
        failure,
        consumed,
        mut has_header,
    } = opened;
    let failure = &failure;
    let mut entries = Vec::new();
    // ループ先頭で毎回控え、`Ok(false)` で抜けた後に読む（最後のヘッダーの本文の終端）。
    // ヘッダーが 1 件も無い空の書庫（#2161）は本文も無いので 0 のまま。
    let mut body_end = 0;

    while has_header {
        check_cancellation(cancel)?;
        body_end = body_end_of(&reader, &consumed);
        let path_str = normalize_path(&decode_lzh_path(reader.header(), decoder));

        if !path_str.is_empty() {
            let is_dir = is_directory_entry(reader.header());
            let size = reader.header().original_size;
            let compressed_size = reader.header().compressed_size;
            let last_modified = ts_to_system_time(reader.header().parse_last_modified());

            entries.push(ArchiveEntry {
                name: path_str.clone(),
                path: path_str,
                is_dir,
                size,
                compressed_size,
                last_modified,
            });
        }

        has_header = reader
            .next_file()
            .map_err(|e| lzh_failure_or_io(failure, LhaError::from(e)))?;
    }
    // 一覧の完了は否定側の答え（「これで全部」）なので、取り消しと切断を先に見る。
    // 空の書庫もここを通る（`Ok(vec![])` も否定側の答え）。
    end_of_walk(&consumed, body_end, cancel)?;

    Ok(entries)
}

// この provider の読み口は `ArchiveSource`（`open_lzh`）。`cancel` は読み口の再開待ちと、
// 走査のエントリ境界（`entries_in` / `exists_in` / `read_entry_in`）で見る（#2149）。
impl ArchiveProvider for LzhArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["lzh", "lha"]
    }

    /// LZH ヘッダーは ZIP の UTF-8 フラグに相当するものを持たないので、エントリ名の文字コードは
    /// 外から与えるしかない。書庫ごとの指定（#1502）が効く 2 つ目の形式（#1633）。
    fn uses_filename_code_page(&self) -> bool {
        true
    }

    /// 上書きが無いときは [`LZH_DEFAULT_CODE_PAGE`]（設定 `zip_filename_encoding` ではない）。
    fn filename_code_page_default(&self) -> Option<u32> {
        Some(self.default_code_page)
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        list_all_entries(archive_path, &self.decoder_for(archive_path), cancel)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let target_dir = normalize_path(&internal_path.to_string_lossy().replace('\\', "/"));
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let all_entries = list_all_entries(archive_path, &self.decoder_for(archive_path), cancel)?;
        let mut seen = HashSet::new();
        let mut entries: Vec<ArchiveEntry> = all_entries
            .into_iter()
            .filter_map(|entry| {
                let full = &entry.path;
                if !target_prefix.is_empty() && !full.starts_with(&target_prefix) {
                    return None;
                }

                let relative = &full[target_prefix.len()..];
                if relative.is_empty() {
                    return None;
                }

                if let Some(slash_pos) = relative.find('/') {
                    let dir_name = &relative[..slash_pos];
                    if dir_name.is_empty() {
                        return None;
                    }
                    Some(ArchiveEntry {
                        name: dir_name.to_string(),
                        path: format!("{}{}", target_prefix, dir_name),
                        is_dir: true,
                        size: 0,
                        compressed_size: 0,
                        last_modified: None,
                    })
                } else {
                    Some(ArchiveEntry {
                        name: relative.to_string(),
                        path: full.clone(),
                        is_dir: entry.is_dir,
                        size: entry.size,
                        compressed_size: entry.compressed_size,
                        last_modified: entry.last_modified,
                    })
                }
            })
            .filter(|e| seen.insert(e.name.clone()))
            .collect();

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        // ルートは書庫を開かずに「在る」と答える（`ArchiveProvider::exists` の契約。tar / zip と
        // 同じ順序）。開いてから答えると、読み口の失敗が `Err` になり `archive.lzh!/` の解決で
        // 一覧に辿り着けない——理由の分類は列挙の仕事。
        if normalize_path(&entry_path.to_string_lossy().replace('\\', "/")).is_empty() {
            return Ok(true);
        }
        let opened = open_lzh(archive_path, cancel)?;
        exists_in(opened, entry_path, &self.decoder_for(archive_path), cancel)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(
            archive_path,
            entry_path,
            u64::MAX,
            &self.decoder_for(archive_path),
            cancel,
        )
    }

    /// ヘッダーの申告サイズは見ずに、展開するバイト数そのものを `limit` で抑える（#1091）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(
            archive_path,
            entry_path,
            limit,
            &self.decoder_for(archive_path),
            cancel,
        )
    }
}

/// エントリ内容を先頭 `limit` バイトまで読む。`read_entry` / `read_entry_bounded` の実体。
///
/// 探すのは**列挙に出たのと同じ復号結果**なので、`decoder` は列挙側と同じものを渡す。
/// 別のコードページで引くと、一覧に見えている名前で開けない。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: u64,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let opened = open_lzh(archive_path, cancel)?;
    read_entry_in(opened, entry_path, limit, decoder, cancel)
}

/// 書庫を開いて全エントリを列挙する。`list_entries` / `list_directory` の実体。
fn list_all_entries(
    archive_path: &Path,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let opened = open_lzh(archive_path, cancel)?;
    entries_in(opened, decoder, cancel)
}

/// `exists` の走査側（tar の `exists_in` と同形、#2160）。**一致した時点で `Ok(true)` を返し、
/// 末尾まで読まない。** `next_file` は前の本文を読み飛ばすので、全列挙してから探すと 1 件目で
/// 一致しても書庫全体を読む（NAS 上の大きな lzh でタブ復元・タグ掃除・Undo の存在確認が
/// 一覧と同じコストになっていた）。
///
/// 一致は「ファイル一致」または「ディレクトリ接頭辞一致」。暗黙ディレクトリ（`subdir/inner.txt`
/// だけがあって `subdir` エントリが無い）も `starts_with("subdir/")` で走査中に決まるので、
/// 全列挙は要らない。ルート（空の `target`）は tar と同じく走査せずに `Ok(true)`——`exists` は
/// 書庫を開く前に答えるのでここへは来ないが、`dir_prefix` が `"/"` になって非空の書庫のルートを
/// `Ok(false)`（「確かに無い」）と答える形を関数の中でも塞ぐ。
///
/// 見つかった側は [`end_of_walk`] を**通さない**（一致したヘッダーが読めたことが、その前の本文が
/// 揃っていた証拠。一致したエントリ自身の本文が切れていても「在る」——`read_entry` が同じ
/// エントリを読んで初めて `ArchiveError`）。見つからない側は `entries_in` / `read_entry_in` と
/// 同じく否定側の答えなので、`Ok(false)` の直前で `end_of_walk`（取り消しと切断）を通す。
fn exists_in<R: Read>(
    opened: OpenedLzh<R>,
    entry_path: &Path,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<bool, AppError> {
    let OpenedLzh {
        mut reader,
        failure,
        consumed,
        mut has_header,
    } = opened;
    let failure = &failure;
    let target = normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));
    if target.is_empty() {
        return Ok(true);
    }
    let dir_prefix = format!("{}/", target);
    // ループ先頭で毎回控え、`Ok(false)` で抜けた後に読む（最後のヘッダーの本文の終端）。
    // ヘッダーが 1 件も無い空の書庫（#2161）は本文も無いので 0 のまま。
    let mut body_end = 0;

    while has_header {
        check_cancellation(cancel)?;
        body_end = body_end_of(&reader, &consumed);
        let path_str = normalize_path(&decode_lzh_path(reader.header(), decoder));

        if path_str == target || path_str.starts_with(&dir_prefix) {
            return Ok(true);
        }

        has_header = reader
            .next_file()
            .map_err(|e| lzh_failure_or_io(failure, LhaError::from(e)))?;
    }
    // 「無い」は否定側の答え（タグ掃除 #2138 / Undo #2140 の「確かに無い」の根拠）——
    // 取り消しと切断を先に見る。
    end_of_walk(&consumed, body_end, cancel)?;

    Ok(false)
}

/// [`read_entry_limited`] の走査側。目的のエントリまで前の本文を読み飛ばすので、
/// [`entries_in`] と同じくエントリ境界でキャンセルを見る。
fn read_entry_in<R: Read>(
    opened: OpenedLzh<R>,
    entry_path: &Path,
    limit: u64,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let OpenedLzh {
        mut reader,
        failure,
        consumed,
        mut has_header,
    } = opened;
    let failure = &failure;
    let target = normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));
    // ループ先頭で毎回控え、`Ok(false)` で抜けた後に読む（最後のヘッダーの本文の終端）。
    // ヘッダーが 1 件も無い空の書庫（#2161）は本文も無いので 0 のまま。
    let mut body_end = 0;

    while has_header {
        check_cancellation(cancel)?;
        body_end = body_end_of(&reader, &consumed);
        let path_str = normalize_path(&decode_lzh_path(reader.header(), decoder));

        if path_str == target {
            return read_prefix(reader, limit).map_err(|e| lzh_read_failure_or_io(failure, e));
        }

        has_header = reader
            .next_file()
            .map_err(|e| lzh_failure_or_io(failure, LhaError::from(e)))?;
    }
    // 「見つからない」も否定側の答え——`entries_in` と同じ終端の判定を先に通す
    // （切れた書庫で "Entry not found" と言わない）。
    end_of_walk(&consumed, body_end, cancel)?;

    Err(AppError::ArchiveError(
        format!("Entry not found: {target}").into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::error::ErrorDetail;
    use crate::infrastructure::archive_entry_test_support::summarize;
    use crate::infrastructure::code_page::CP_UTF8;

    fn fixture_path() -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures/test.lzh");
        path
    }

    // --- `tests/fixtures/test.lzh` の中身（静的にコミット済みなので期待値は固定できる） ---
    //
    // level 0 ヘッダーが 2 件。ディレクトリエントリは持たず、`subdir` は
    // `subdir/inner.txt` のパスから暗黙に導かれる（`test_lzh_implicit_directories`）。
    // 圧縮方式は無圧縮の `-lh0-` なので `compressed_size` は `size` と同値。

    const ROOT_FILE: &str = "hello.txt";
    const ROOT_FILE_CONTENT: &[u8] = b"Hello LZH World\n";
    const SUBDIR: &str = "subdir";
    const INNER_FILE: &str = "inner.txt";
    const INNER_PATH: &str = "subdir/inner.txt";
    const INNER_CONTENT: &[u8] = b"Inner file content\n";

    /// フィクスチャに存在しない名前。否定側の検証に使う。
    const MISSING: &str = "NONEXISTENT_XYZ.TXT";

    fn root_file_size() -> u64 {
        ROOT_FILE_CONTENT.len() as u64
    }

    fn inner_file_size() -> u64 {
        INNER_CONTENT.len() as u64
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ展開する（#1091）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let archive_path = fixture_path();
        let provider = LzhArchiveProvider::default();
        let entry = provider
            .list_entries(&archive_path, None)
            .expect("list_entries")
            .into_iter()
            .find(|e| !e.is_dir && e.size > 2)
            .expect("fixture should contain a file entry");

        let whole = provider
            .read_entry(&archive_path, Path::new(&entry.path), None)
            .expect("read_entry");
        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new(&entry.path), 2, None)
            .expect("read_entry_bounded");

        assert_eq!(prefix, whole[..2]);
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new(&entry.path), 1 << 20, None)
                .expect("read_entry_bounded"),
            whole
        );
    }

    /// LZH level 0/1 の MS-DOS 日時は現地時刻として解釈する（#1154）。
    ///
    /// `tests/fixtures/test.lzh` は MS-DOS 時刻フィールドが `00 00 00 00` で
    /// `parse_last_modified()` が `None` を返すため、そのままでは日時の回帰を検出できない。
    /// ここでは先頭エントリの日時フィールドだけを書き換え、level 0 ヘッダーのチェックサムを
    /// 再計算した一時ファイルを作って検証する。
    ///
    /// CI は単一タイムゾーンでしか回らないため「UTC で何時か」ではなく、表示側と同じ
    /// `DateTime<Local>` へ戻したときに**入力と同じ壁時計**になることを検証する。
    #[test]
    fn list_entries_reads_dos_timestamp_as_local_wall_clock() {
        // MS-DOS 形式の 2026-07-30 18:45:00（秒フィールドは 2 秒単位なので 0）
        const DOS_TIME: u16 = (18 << 11) | (45 << 5);
        const DOS_DATE: u16 = ((2026 - 1980) << 9) | (7 << 5) | 30;

        // level 0 ヘッダー: [0]=ヘッダーサイズ [1]=チェックサム [15..17]=時刻 [17..19]=日付。
        // チェックサムは [2, 2+ヘッダーサイズ) のバイト和の下位 8 bit。
        let mut raw = std::fs::read(fixture_path()).expect("fixture");
        raw[15..17].copy_from_slice(&DOS_TIME.to_le_bytes());
        raw[17..19].copy_from_slice(&DOS_DATE.to_le_bytes());
        let header_size = raw[0] as usize;
        raw[1] = raw[2..2 + header_size]
            .iter()
            .fold(0u8, |acc, b| acc.wrapping_add(*b));

        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("stamped.lzh");
        std::fs::write(&archive_path, &raw).unwrap();

        let entry = LzhArchiveProvider::default()
            .list_entries(&archive_path, None)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "hello.txt")
            .expect("エントリが見つからない");

        let local: chrono::DateTime<chrono::Local> =
            entry.last_modified.expect("更新日時が無い").into();
        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-07-30 18:45:00"
        );
    }

    // --- decode_path_bytes のユニットテスト ---

    /// 既定（CP932）の復号器。書庫ごとの指定が無いときに provider が使うのと同じ値。
    fn cp932() -> CodePageDecoder {
        CodePageDecoder::new(LZH_DEFAULT_CODE_PAGE)
    }

    /// CP932 の「表」（`0x95 0x5C`）。**2 バイト目がパス区切りと同じ値**の材料。
    const SJIS_HYOU: &[u8] = &[0x95, 0x5C];

    #[test]
    fn test_decode_path_bytes_ascii() {
        assert_eq!(decode_path_bytes(b"hello.txt", &cp932()), "hello.txt");
    }

    #[test]
    fn test_decode_path_bytes_backslash_separator() {
        assert_eq!(
            decode_path_bytes(b"subdir\\hello.txt", &cp932()),
            "subdir/hello.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_slash_separator() {
        assert_eq!(
            decode_path_bytes(b"subdir/hello.txt", &cp932()),
            "subdir/hello.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_0xff_separator() {
        assert_eq!(
            decode_path_bytes(b"dir\xFFfile.txt", &cp932()),
            "dir/file.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_cp932_0x5c_trail() {
        // CP932 の「表」= 0x95 0x5C: 後続バイト 0x5C をパス区切りと誤認してはいけない
        let bytes: &[u8] = &[0x95, 0x5C, 0x2E, 0x74, 0x78, 0x74]; // 表.txt
        assert_eq!(decode_path_bytes(bytes, &cp932()), "表.txt");
    }

    #[test]
    fn test_decode_path_bytes_cp932_dir_with_0x5c() {
        // CP932 の「表\hello.txt」: ディレクトリ「表」とファイル「hello.txt」に分かれる
        // 「表」= 0x95 0x5C, 「\」= 0x5C（パス区切り）
        // ただし先行バイト 0x95 の後の 0x5C は後続バイトなので区切らない
        // 次の 0x5C は単独の ASCII バックスラッシュなので区切り
        let bytes: &[u8] = &[
            0x95, 0x5C, // 表 (CP932)
            0x5C, // \ (ASCII パス区切り)
            b'h', b'e', b'l', b'l', b'o', b'.', b't', b'x', b't',
        ];
        assert_eq!(decode_path_bytes(bytes, &cp932()), "表/hello.txt");
    }

    /// **分割規則は選ばれたコードページに追随する**（#1633 の非自明点）。
    ///
    /// `0xA8` は CP932 では単独の半角カナ、GBK（936）では先行バイト。同じ `0xA8 0x5C` が
    /// 前者では「`¨` + 区切り」で 2 コンポーネントに割れ、後者では 1 文字になる。
    /// 復号器だけ差し替えて先行バイト範囲を CP932 に固定したままだと、GBK の書庫で
    /// **2 バイト目が `0x5C` の文字を含む名前がパスとして誤分割される**（ZIP が #1283 で
    /// 踏んだのと同じ形）。
    #[test]
    fn test_decode_path_bytes_split_follows_the_code_page() {
        let bytes: &[u8] = &[0xA8, 0x5C, b'a', b'.', b't', b'x', b't'];

        let via_cp932 = decode_path_bytes(bytes, &cp932());
        assert!(
            via_cp932.contains('/'),
            "CP932 では 0xA8 は先行バイトではないので 0x5C が区切りになる: {via_cp932}"
        );

        let via_gbk = decode_path_bytes(bytes, &CodePageDecoder::new(936));
        assert!(
            !via_gbk.contains('/'),
            "GBK では 0xA8 0x5C で 1 文字なので区切ってはいけない: {via_gbk}"
        );
    }

    /// 単一バイトのコードページでは、CP932 の 2 バイト文字も 2 つの文字として読まれ、
    /// 2 バイト目が `0x5C` ならそこで割れる。「表.txt」が別物になるのは正しい挙動で、
    /// 利用者はそれを見て別の候補を選ぶ。
    #[test]
    fn test_decode_path_bytes_single_byte_code_page_splits_at_0x5c() {
        let mut bytes = SJIS_HYOU.to_vec();
        bytes.extend_from_slice(b".txt");

        assert_eq!(decode_path_bytes(&bytes, &cp932()), "表.txt");
        assert_eq!(
            decode_path_bytes(&bytes, &CodePageDecoder::new(1252)),
            "•/.txt",
            "CP1252 では 0x95 が 1 文字・0x5C が区切りになる"
        );
    }

    /// **偶発的に妥当な UTF-8 でも、設定されたコードページで読む**（#1633）。
    ///
    /// 旧実装は「まず UTF-8 として読めたらそれを使う」だったため、CP932 の書庫でも
    /// UTF-8 として妥当なバイト列だけ別の読みになっていた。LZH には ZIP の UTF-8 フラグに
    /// 相当するものが無く、「読めた」は根拠にならない（#1283 が ZIP で出した結論）。
    #[test]
    fn test_decode_path_bytes_prefers_the_code_page_over_valid_utf8() {
        // CP932 の「あ」= 0x82 0xA0。UTF-8 としても妥当な 2 バイト列ではないので、
        // UTF-8 として妥当かつ CP932 でも読めるものを使う: 0xC2 0xA9（UTF-8 なら ©）。
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "前提: raw は偶発的に妥当な UTF-8"
        );

        assert_eq!(
            decode_path_bytes(raw, &cp932()),
            "ﾂｩ.txt",
            "CP932 指定なら 0xC2 0xA9 は半角カナ 2 文字として読む"
        );
        assert_eq!(
            decode_path_bytes(raw, &CodePageDecoder::new(CP_UTF8)),
            "©.txt",
            "UTF-8 を選んだときだけ UTF-8 として読む"
        );
    }

    #[test]
    fn test_decode_path_bytes_percent_literal() {
        // ファイル名に % が含まれる場合: そのまま通過すること（percent decode しない）
        assert_eq!(decode_path_bytes(b"a%2Fb.txt", &cp932()), "a%2Fb.txt");
    }

    #[test]
    fn test_decode_path_bytes_dotdot_stripped() {
        // .. コンポーネントはパストラバーサル防止のため除外
        assert_eq!(decode_path_bytes(b"../etc/passwd", &cp932()), "etc/passwd");
    }

    #[test]
    fn test_decode_path_bytes_dot_stripped() {
        assert_eq!(decode_path_bytes(b"./hello.txt", &cp932()), "hello.txt");
    }

    // --- decode_filename_single のユニットテスト ---

    #[test]
    fn test_decode_filename_single_plain() {
        assert_eq!(decode_filename_single(b"hello.txt", &cp932()), "hello.txt");
    }

    #[test]
    fn test_decode_filename_single_separator_replaced() {
        // パス区切りを含む場合は _ に置換（パストラバーサル防止）
        assert_eq!(decode_filename_single(b"a/b.txt", &cp932()), "a_b.txt");
        assert_eq!(decode_filename_single(b"a\\b.txt", &cp932()), "a_b.txt");
        assert_eq!(decode_filename_single(b"a\xFFb.txt", &cp932()), "a_b.txt");
    }

    #[test]
    fn test_decode_filename_single_cp932_0x5c_preserved() {
        // CP932「表」(0x95 0x5C) の後続バイト 0x5C は _ に置換されてはいけない
        let bytes: &[u8] = &[0x95, 0x5C, 0x2E, 0x74, 0x78, 0x74]; // 表.txt
        assert_eq!(decode_filename_single(bytes, &cp932()), "表.txt");
    }

    /// ファイル名単体の置換規則も選ばれたコードページに追随する（`decode_path_bytes` と同じ穴）。
    ///
    /// **`'_'` を含むかでは測らない。** 置換してしまった `0x5F` が先行バイトの後続として
    /// 別の 1 文字に化けると、結果に `'_'` は現れず「置換していない」と見分けが付かない
    /// （変異検証で実際に緑のまま通った）。置換が起きていないことは**バイト列をそのまま
    /// 復号した結果と一致するか**で見る。
    #[test]
    fn test_decode_filename_single_replacement_follows_the_code_page() {
        let bytes: &[u8] = &[0xA8, 0x5C, b'a'];

        let via_cp932 = decode_filename_single(bytes, &cp932());
        assert_eq!(
            via_cp932,
            format!(
                "{}_a",
                crate::infrastructure::code_page::decode(&[0xA8], 932)
            ),
            "CP932 では 0x5C は単独の区切り＝ _ へ置換"
        );

        let gbk = CodePageDecoder::new(936);
        assert_eq!(
            decode_filename_single(bytes, &gbk),
            gbk.decode(bytes),
            "GBK では 0xA8 0x5C で 1 文字＝置換せずそのまま復号すべき"
        );
    }

    // --- 書庫単位のエンコーディング指定（#1633） ---

    /// MS-DOS / LZH の CRC16（多項式 0xA001）。組み立てたヘッダーに正しい値を入れるためだけの
    /// 実装で、`delharc` が読み飛ばさないようにする。
    fn crc16(data: &[u8]) -> u16 {
        let mut crc: u16 = 0;
        for &byte in data {
            crc ^= byte as u16;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xA001
                } else {
                    crc >> 1
                };
            }
        }
        crc
    }

    /// **生バイトの名前**を 1 件だけ持つ level 0（無圧縮 `-lh0-`）の LZH を組み立てる。
    ///
    /// コミット済みの `test.lzh` は ASCII 名しか持たず、コードページを変えても表示が変わらない
    /// ——名前の復号を provider 越しに見るには、2 バイト文字の名前を持つ書庫がここで要る。
    ///
    /// level 0 ヘッダー: `[0]`=ヘッダーサイズ（`[2]` 以降の長さ） `[1]`=チェックサム
    /// `[2..7]`=圧縮法 `[7..11]`=圧縮後サイズ `[11..15]`=元サイズ `[15..19]`=MS-DOS 日時
    /// `[19]`=属性 `[20]`=レベル `[21]`=名前長 `[22..]`=名前 + データの CRC16。
    fn build_lzh_with_raw_name(raw_name: &[u8], body: &[u8]) -> Vec<u8> {
        build_lzh(&[(raw_name, body)])
    }

    /// level 0（無圧縮 `-lh0-`）のエントリを並べた LZH を組み立てる（複数エントリ版）。
    /// 走査の失敗・キャンセル境界のテストは、本文の読み飛ばしを挟む 2 件以上の書庫が要る。
    fn build_lzh(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut archive: Vec<u8> = Vec::new();
        for (raw_name, body) in entries {
            let mut header: Vec<u8> = Vec::new();
            header.extend_from_slice(b"-lh0-");
            header.extend_from_slice(&(body.len() as u32).to_le_bytes());
            header.extend_from_slice(&(body.len() as u32).to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes()); // 時刻
            header.extend_from_slice(&0u16.to_le_bytes()); // 日付
            header.push(0x20); // 属性
            header.push(0x00); // level 0
            header.push(raw_name.len() as u8);
            header.extend_from_slice(raw_name);
            header.extend_from_slice(&crc16(body).to_le_bytes());

            archive.push(header.len() as u8);
            archive.push(header.iter().fold(0u8, |acc, b| acc.wrapping_add(*b)));
            archive.extend_from_slice(&header);
            archive.extend_from_slice(body);
        }
        archive.push(0x00); // 終端（ヘッダーサイズ 0）
        archive
    }

    /// level 1 / level 2 のヘッダーを持つ LZH を組み立てる（#2159）。`method` は圧縮法の
    /// 識別子（`b"-lh5-"` など）で、**本文は復号しないので中身は何でもよい**——一覧の走査は
    /// 圧縮法に依らず `Take(compressed_size)` を読み飛ばすだけで、復号器はヘッダー直後に
    /// 作られるが先読みしない。その前提（`body_end_of` の等式）を圧縮法を宣言した書庫で見る。
    ///
    /// `delharc` の `LhaHeader::read` が読む順のとおりに並べる（`header/parser.rs`）:
    /// - level 1: `[0]`=ヘッダーサイズ `[1]`=チェックサム `[2..21]`=基本 19 B（圧縮法・圧縮後
    ///   サイズ・元サイズ・日時・属性・level）`[21]`=名前長・名前・CRC16・OS 種別・**次ヘッダー
    ///   サイズ u16**（ヘッダーサイズはここまでを数える）・拡張ヘッダー列（各: 種別 1 B + データ +
    ///   次サイズ u16）。**圧縮後サイズには
    ///   拡張ヘッダーの総バイト数を含める**（skip size。`delharc` が引いた値を `Take` に渡す）。
    ///   チェックサムは `[2..]` から次ヘッダーサイズ u16 まで（拡張ヘッダーは含まない）。
    /// - level 2: `[0..2]`=ヘッダー全長 u16・基本 19 B・CRC16・OS 種別・次ヘッダーサイズ u16・
    ///   拡張ヘッダー列・**パディング 1 B**（全長を「読んだ量 + 1」にすると `delharc` がそこで
    ///   1 B 読む分岐に入る）。名前は拡張ヘッダー `0x01` に置く（基本ヘッダーに名前欄が無い）。
    fn build_lzh_at(level: u8, method: &[u8; 5], entries: &[(&[u8], &[u8])]) -> Vec<u8> {
        assert!(level == 1 || level == 2, "level 0 は build_lzh、3 は未対応");
        let mut archive: Vec<u8> = Vec::new();
        for (raw_name, body) in entries {
            // 拡張ヘッダー: level 1 は MS-DOS 属性（0x40）、level 2 はファイル名（0x01）。
            let mut ext: Vec<u8> = Vec::new();
            if level == 1 {
                ext.push(0x40);
                ext.extend_from_slice(&0x20u16.to_le_bytes());
            } else {
                ext.push(0x01);
                ext.extend_from_slice(raw_name);
            }
            ext.extend_from_slice(&0u16.to_le_bytes()); // 次ヘッダーサイズ 0（最後）

            let compressed = if level == 1 {
                body.len() + ext.len()
            } else {
                body.len()
            };
            let mut base: Vec<u8> = Vec::new();
            base.extend_from_slice(method);
            base.extend_from_slice(&(compressed as u32).to_le_bytes());
            base.extend_from_slice(&(body.len() as u32).to_le_bytes());
            base.extend_from_slice(&0u32.to_le_bytes()); // 日時
            base.push(0x20); // 属性
            base.push(level);
            if level == 1 {
                base.push(raw_name.len() as u8);
                base.extend_from_slice(raw_name);
            }
            base.extend_from_slice(&crc16(body).to_le_bytes());
            base.push(b'M'); // OS 種別
            base.extend_from_slice(&(ext.len() as u16).to_le_bytes());

            if level == 1 {
                // ヘッダーサイズ = `[2..]` の基本部の長さ（次ヘッダーサイズ u16 まで含む。
                // `delharc` は「先頭 2 B を含めて読んだ量」と比べるので、ここが 2 少ないと
                // "wrong header size"）。
                archive.push(base.len() as u8);
                archive.push(base.iter().fold(0u8, |acc, b| acc.wrapping_add(*b)));
                archive.extend_from_slice(&base);
                archive.extend_from_slice(&ext);
            } else {
                let total = 2 + base.len() + ext.len() + 1;
                archive.extend_from_slice(&(total as u16).to_le_bytes());
                archive.extend_from_slice(&base);
                archive.extend_from_slice(&ext);
                archive.push(0x00); // パディング
            }
            archive.extend_from_slice(body);
        }
        archive.push(0x00); // 終端
        archive
    }

    /// 「表.txt」（CP932）の名前を持つ書庫を一時ディレクトリへ書き出す。
    fn sjis_archive(dir: &std::path::Path) -> (std::path::PathBuf, Vec<u8>) {
        let mut raw = SJIS_HYOU.to_vec();
        raw.extend_from_slice(b".txt");
        let path = dir.join("jp.lzh");
        std::fs::write(&path, build_lzh_with_raw_name(&raw, b"body")).expect("write archive");
        (path, raw)
    }

    fn listed_paths(provider: &LzhArchiveProvider, archive: &std::path::Path) -> Vec<String> {
        provider
            .list_entries(archive, None)
            .expect("list_entries")
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    /// **CP932 の「表」で終わる空ファイルはファイルのまま**（delharc 0.8、#2767）。
    ///
    /// level 0・`-lh0-`・サイズ 0 で名前の生バイト末尾が 0x5C（「表」の 2 バイト目）。
    /// delharc 0.8 の `LhaHeader::is_directory` はこれをディレクトリと答える
    /// （前提として表明する）ので、判定をそちらへ戻すとこのテストが落ちる。
    #[test]
    fn an_empty_file_ending_in_a_0x5c_trail_byte_stays_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("hyou.lzh");
        std::fs::write(&archive, build_lzh_with_raw_name(SJIS_HYOU, b"")).unwrap();

        let reader = delharc::parse_file(&archive).expect("parse archive");
        assert!(
            reader.header().is_directory(),
            "前提: delharc はこのエントリをディレクトリと判定する"
        );

        let provider =
            LzhArchiveProvider::new(Arc::new(ArchiveEncoding::new(LZH_DEFAULT_CODE_PAGE)));
        let entries = provider.list_entries(&archive, None).expect("list_entries");
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].path, "表");
        assert!(!entries[0].is_dir, "空ファイルがディレクトリに化けた");
    }

    /// **LZH の既定は設定 `zip_filename_encoding` ではなく CP932**（#1633 / 案 A）。
    ///
    /// 閲覧者の環境が CP1252 でも、LZH の名前は CP932 として読む。ここが設定値へ落ちると、
    /// 非日本語環境では従来（Shift_JIS 決め打ち）読めていた書庫が既定で化ける。
    #[test]
    fn the_setting_does_not_override_the_lzh_default() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _) = sjis_archive(dir.path());

        let provider = LzhArchiveProvider::new(Arc::new(ArchiveEncoding::new(1252)));
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()]
        );
        assert_eq!(
            provider.filename_code_page_default(),
            Some(LZH_DEFAULT_CODE_PAGE)
        );
    }

    /// 書庫ごとの指定が一覧まで届き、解除で既定へ戻る（#1502 の基盤 × LZH）。
    #[test]
    fn a_per_archive_override_changes_the_listed_names() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, raw) = sjis_archive(dir.path());

        let encoding = Arc::new(ArchiveEncoding::new(LZH_DEFAULT_CODE_PAGE));
        let provider = LzhArchiveProvider::new(encoding.clone());
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()]
        );

        encoding.set_override(&archive, Some(950));
        let via_big5 = listed_paths(&provider, &archive);
        assert_eq!(
            via_big5,
            vec![decode_path_bytes(&raw, &CodePageDecoder::new(950))]
        );
        assert_ne!(via_big5, vec!["表.txt".to_string()], "指定が効いていない");
        assert!(
            !via_big5[0].contains('/'),
            "Big5 でも 0x95 は先行バイト＝分割してはいけない: {via_big5:?}"
        );

        encoding.set_override(&archive, None);
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()],
            "解除で LZH の既定へ戻る"
        );
    }

    /// **申告した既定と、実際に復号に使う値は同じ**（#1633）。
    ///
    /// ポップアップの「既定」表示はこの申告を出す。片方だけ別の値を見ると「既定 (932)」と
    /// 出しながら別のコードページで読む状態になり、利用者は何を選び直せばよいか判断できない。
    #[test]
    fn the_declared_default_is_the_one_actually_used() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, raw) = sjis_archive(dir.path());

        for code_page in [932, 950, 1252] {
            let provider = LzhArchiveProvider::with_code_page(code_page);
            assert_eq!(provider.filename_code_page_default(), Some(code_page));
            assert_eq!(
                listed_paths(&provider, &archive),
                vec![decode_path_bytes(&raw, &CodePageDecoder::new(code_page))],
                "CP{code_page} の申告と復号がずれている"
            );
        }
    }

    /// 読み出しは**一覧に出た名前**で引ける（列挙と `read_entry` が同じ復号器を使う）。
    #[test]
    fn read_entry_finds_the_name_as_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _) = sjis_archive(dir.path());

        let encoding = Arc::new(ArchiveEncoding::new(LZH_DEFAULT_CODE_PAGE));
        let provider = LzhArchiveProvider::new(encoding.clone());
        let listed = listed_paths(&provider, &archive);
        assert_eq!(
            provider
                .read_entry(&archive, Path::new(&listed[0]), None)
                .expect("read_entry"),
            b"body"
        );

        encoding.set_override(&archive, Some(950));
        let listed = listed_paths(&provider, &archive);
        assert_eq!(
            provider
                .read_entry(&archive, Path::new(&listed[0]), None)
                .expect("指定後も一覧の名前で開けるべき"),
            b"body"
        );
    }

    // --- LzhArchiveProvider の統合テスト ---

    /// LZH はファイル名の文字コードを書庫の中に持たないので、書庫ごとの指定が効く（#1633）。
    #[test]
    fn test_lzh_uses_filename_code_page() {
        assert!(LzhArchiveProvider::default().uses_filename_code_page());
    }

    #[test]
    fn test_supports() {
        let provider = LzhArchiveProvider::default();
        assert!(provider.supports(Path::new("archive.lzh")));
        assert!(provider.supports(Path::new("archive.lha")));
        assert!(provider.supports(Path::new("ARCHIVE.LZH")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    /// 全エントリをフラットに列挙する。ヘッダーの格納順そのままで、
    /// ディレクトリエントリは含まれない（`test_lzh_implicit_directories` を参照）。
    #[test]
    fn test_lzh_list_entries() {
        let entries = LzhArchiveProvider::default()
            .list_entries(&fixture_path(), None)
            .unwrap();

        // list_entries の name はルートからのフルパス（= path と同値）。
        assert_eq!(
            summarize(&entries),
            vec![
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
                (
                    INNER_PATH,
                    INNER_PATH,
                    false,
                    inner_file_size(),
                    inner_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_lzh_list_directory_root() {
        let entries = LzhArchiveProvider::default()
            .list_directory(&fixture_path(), Path::new(""), None)
            .unwrap();

        // ルート直下はディレクトリが先、その中で名前順。
        assert_eq!(
            summarize(&entries),
            vec![
                (SUBDIR, SUBDIR, true, 0, 0),
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_lzh_list_directory_subdir() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        let sub = provider
            .list_directory(&path, Path::new(SUBDIR), None)
            .unwrap();

        // list_directory の name は直下のエントリ名だけ、path はルートからのフルパス。
        assert_eq!(
            summarize(&sub),
            vec![(
                INNER_FILE,
                INNER_PATH,
                false,
                inner_file_size(),
                inner_file_size()
            )]
        );

        // LZH は全エントリのパスを前方一致で絞り込むだけなので、存在しないディレクトリは
        // 空になる（ISO のようにエラーにはならない）。照合は大文字小文字を区別する。
        assert!(
            provider
                .list_directory(&path, Path::new("no_such_dir"), None)
                .unwrap()
                .is_empty()
        );
        assert!(
            provider
                .list_directory(&path, Path::new(&SUBDIR.to_uppercase()), None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_lzh_exists_root() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();
        assert!(provider.exists(&path, Path::new(""), None).unwrap());
    }

    #[test]
    fn test_lzh_exists_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        // ルート直下のファイル・暗黙ディレクトリ・その配下のファイルをそれぞれ明示的に見る。
        for entry_path in [ROOT_FILE, SUBDIR, INNER_PATH] {
            assert!(
                provider.exists(&path, Path::new(entry_path), None).unwrap(),
                "{entry_path} はフィクスチャに存在する"
            );
        }

        assert!(!provider.exists(&path, Path::new(MISSING), None).unwrap());
        assert!(
            !provider
                .exists(&path, Path::new(&format!("{SUBDIR}/{MISSING}")), None)
                .unwrap(),
            "親ディレクトリが存在しても、その配下に無い名前は存在しない"
        );
        assert!(
            !provider
                .exists(&path, Path::new(&SUBDIR[..SUBDIR.len() - 1]), None)
                .unwrap(),
            "パスは前方一致ではなくコンポーネント単位で一致すべき"
        );
    }

    /// LZH はディレクトリエントリを持たないため、子のパスから親ディレクトリを導く。
    /// 「列挙には現れないが、ディレクトリとしては見える」ことがこの契約の中身。
    #[test]
    fn test_lzh_implicit_directories() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        let entries = provider.list_entries(&path, None).unwrap();
        assert!(
            !entries.iter().any(|e| e.is_dir || e.path == SUBDIR),
            "フィクスチャは明示的なディレクトリエントリを持たない: {:?}",
            summarize(&entries)
        );

        let root = provider.list_directory(&path, Path::new(""), None).unwrap();
        let dirs: Vec<_> = root
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(
            dirs,
            vec![SUBDIR],
            "{INNER_PATH} のパスから {SUBDIR} を導くべき"
        );

        assert!(
            provider.exists(&path, Path::new(SUBDIR), None).unwrap(),
            "暗黙ディレクトリも存在するものとして扱うべき"
        );
    }

    /// エントリ内容を最後まで展開する。
    ///
    /// このテストは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
    /// アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
    /// の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#709）。
    #[test]
    fn test_lzh_read_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        assert_eq!(
            provider
                .read_entry(&path, Path::new(ROOT_FILE), None)
                .unwrap(),
            ROOT_FILE_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(&path, Path::new(INNER_PATH), None)
                .unwrap(),
            INNER_CONTENT
        );

        assert!(
            provider
                .read_entry(&path, Path::new(MISSING), None)
                .is_err(),
            "存在しないエントリの読み取りはエラーにすべき"
        );
        assert!(
            provider.read_entry(&path, Path::new(SUBDIR), None).is_err(),
            "暗黙ディレクトリはファイルとして読めない"
        );
    }

    // --- 読み口（`ArchiveSource`）の失敗の分類とキャンセル境界（#2149） ---

    use crate::infrastructure::local_filesystem::archive_source::testing::Script;
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

    /// 64 KiB の本文 1 件（`big.bin`）の無圧縮 LZH。`(本文, 書庫のバイト列)`。
    /// 本文が書庫の大半を占めるので、位置 `len / 2` は本文の中に落ちる。
    fn big_lzh() -> (Vec<u8>, Vec<u8>) {
        let content: Vec<u8> = (0..64 * 1024u32).map(|i| (i % 251) as u8).collect();
        let bytes = build_lzh(&[(b"big.bin", &content[..])]);
        (content, bytes)
    }

    /// `Script` を読み口にして `open_lzh_with` で開く（tar の `open_scripted_tar_gz` と同形）。
    fn open_scripted_lzh(script: Script) -> OpenedLzh<Counted<ArchiveSource<'static, Script>>> {
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open は成功する");
        open_lzh_with(source).expect("先頭のヘッダーは読み口が失敗する前に読める")
    }

    /// 走査を伴う操作。読み口を消費するので値で受け取る関数ポインタで持つ。
    type ScriptedWalk =
        fn(OpenedLzh<Counted<ArchiveSource<'static, Script>>>) -> Result<usize, AppError>;

    /// **開けない書庫は `ArchiveError` ではなく `Io`（`raw_os_error` 付き）として返る**。
    /// `ArchiveSource::open` の失敗は `File::open` の `io::Error` そのもの。5 入口すべてで見る。
    #[test]
    fn opening_a_missing_archive_is_reported_as_io() {
        let provider = LzhArchiveProvider::default();
        let missing = Path::new("C:/nonexistent/archive.lzh");
        let child = Path::new("hello.txt");
        let attempts: [(&str, Result<(), AppError>); 5] = [
            (
                "list_entries",
                provider.list_entries(missing, None).map(|_| ()),
            ),
            (
                "list_directory",
                provider
                    .list_directory(missing, Path::new(""), None)
                    .map(|_| ()),
            ),
            ("exists", provider.exists(missing, child, None).map(|_| ())),
            (
                "read_entry",
                provider.read_entry(missing, child, None).map(|_| ()),
            ),
            (
                "read_entry_bounded",
                provider
                    .read_entry_bounded(missing, child, 16, None)
                    .map(|_| ()),
            ),
        ];
        for (label, result) in attempts {
            let err = result.expect_err(&format!("{label}: 存在しない書庫で成功した"));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error().is_some()),
                "{label}: raw_os_error 付きの Io 以外で戻った: {err:?}"
            );
        }
    }

    /// **先頭のヘッダーを読む段階で読み口が再開し切れなくても `Io` として返る**。tar の
    /// `open_tar_with` は復号器を組むだけで読まないが、lzh は `LhaDecodeReader::begin_new` が
    /// ここで先頭のヘッダーを読むので、`open_lzh_with` の `map_err` は走査ループとは別の
    /// 分類点になる（セルフレビュー medium）。ここだけ `ArchiveError(e.to_string())` に戻す変異で落ちる。
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io() {
        let (_content, bytes) = big_lzh();
        let script = Script::new(bytes);
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open 自体は成功する（失敗するのは read）");
        let err = open_lzh_with(source)
            .err()
            .expect("読み口が失敗し続けているのに先頭のヘッダーが読めてしまった");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "Io(59) ではなく別の分類で戻った: {err:?}"
        );
    }

    /// 対照: **lzh でないファイルは `ArchiveError`**。`delharc::parse_file` 経由だった頃は
    /// `HeaderParse` が `io::Error(InvalidData)` に畳まれて `Io` で出ていた（rar の
    /// `a_non_rar_file_is_still_an_archive_error` と同じ対照）。読み口の記録が無い失敗を
    /// `Io` にする変異で落ちる。
    #[test]
    fn a_non_lzh_file_is_an_archive_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let not_lzh = dir.path().join("plain.lzh");
        // 先頭バイトをヘッダー長と読んでも足りるだけの長さにして、EOF ではなく解析で落とす。
        std::fs::write(&not_lzh, vec![b'x'; 512]).expect("write");

        let err = LzhArchiveProvider::default()
            .exists(&not_lzh, Path::new("hello.txt"), None)
            .expect_err("lzh でないファイルで成功した");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "ArchiveError 以外で戻った: {err:?}"
        );
    }

    // --- 空の書庫（#2161） ---

    /// `bytes` を `.lzh` として置き、5 入口すべてが「エントリ 0 件の書庫」として答えることを見る。
    /// `label` は失敗時にどちらの形（終端バイトのみ / 0 バイト）かを示す。
    fn assert_empty_archive(label: &str, bytes: &[u8]) {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.lzh");
        std::fs::write(&path, bytes).expect("write");
        let child = Path::new("hello.txt");

        let listed = provider
            .list_entries(&path, None)
            .unwrap_or_else(|e| panic!("{label}: list_entries が失敗した: {e:?}"));
        assert!(
            listed.is_empty(),
            "{label}: 空の書庫に項目が出た: {listed:?}"
        );
        let root = provider
            .list_directory(&path, Path::new(""), None)
            .unwrap_or_else(|e| panic!("{label}: list_directory が失敗した: {e:?}"));
        assert!(
            root.is_empty(),
            "{label}: 空の書庫のルートに項目が出た: {root:?}"
        );
        assert!(
            provider
                .exists(&path, Path::new(""), None)
                .unwrap_or_else(|e| panic!("{label}: exists(ルート) が失敗した: {e:?}")),
            "{label}: 書庫のルートは在る"
        );
        assert!(
            !provider
                .exists(&path, child, None)
                .unwrap_or_else(|e| panic!("{label}: exists(子) が失敗した: {e:?}")),
            "{label}: 空の書庫に子が在ると答えた"
        );
        for (entry, result) in [
            ("read_entry", provider.read_entry(&path, child, None)),
            (
                "read_entry_bounded",
                provider.read_entry_bounded(&path, child, 16, None),
            ),
        ] {
            let err = result.expect_err(&format!("{label}: {entry} が空の書庫で成功した"));
            assert!(
                matches!(&err, AppError::ArchiveError(ErrorDetail::Raw(m)) if m.contains("Entry not found")),
                "{label}: {entry} が「見つからない」以外で戻った: {err:?}"
            );
        }
    }

    /// **終端バイト `0x00` だけの lzh は「エントリ 0 件の書庫」として開ける。** LHA for UNIX の
    /// `lha a`（`lhadd.c` の `cmd_add`）は入力を 1 件も読めなくても終端バイトだけを書き出すので
    /// 実在する形。`LhaDecodeReader::new` はこれを `HeaderParse("a header is missing")` にするので、
    /// `open_lzh_with` を `new` に戻す変異で `ArchiveError` になって落ちる。
    #[test]
    fn an_empty_lzh_is_a_listing_of_zero_entries() {
        assert_empty_archive("終端バイトのみ", &[0x00]);
    }

    /// **0 バイトの lzh も空の書庫。** `LhaHeader::read` は先頭の EOF を終端マーカーと同じ
    /// `Ok(None)` にし（`end_of_walk` が終端バイト無しの EOF を正常終端として受け入れるのと同じ
    /// 読み方）、LHA for UNIX の `cmd_delete` も `new_archive_size <= 1` を「空」として扱う。
    /// 0 バイトだけ `ArchiveError` に分ける変更で落ちる（分けるなら根拠をここに書き直すこと）。
    #[test]
    fn a_zero_byte_lzh_is_also_an_empty_archive() {
        assert_empty_archive("0 バイト", &[]);
    }

    /// **対照: 終端マーカーの後ろに何かあるファイルは「空」でなく `ArchiveError`。** ゼロ埋め
    /// されたコピー途中の `.lzh` がこの形（先頭 `0x00` + 残り 0）で、`begin_new` は後続を見ずに
    /// `Ok(false)` を返す。そのまま空と答えると `exists(子)` の `Ok(false)` が「確かに無い」の
    /// 根拠になる（#2139 / #2162 の同型、セルフレビュー medium）。`ensure_nothing_follows` を
    /// 外す変異で `Ok(vec![])` / `Ok(false)` になって落ちる。
    #[test]
    fn a_zero_filled_lzh_is_not_an_empty_archive() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("copying.lzh");
        std::fs::write(&path, [0u8; 512]).expect("write");

        let err = provider
            .list_entries(&path, None)
            .expect_err("先頭 0x00 の後ろにデータがあるのに空の一覧として開けた");
        assert!(
            matches!(&err, AppError::ArchiveError(ErrorDetail::Raw(m)) if m.contains("follows")),
            "ArchiveError 以外で戻った: {err:?}"
        );
        let err = provider
            .exists(&path, Path::new("hello.txt"), None)
            .expect_err("判別できないファイルで exists が答えた");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "ArchiveError 以外で戻った: {err:?}"
        );
    }

    /// **空の書庫でも走査の終端 `end_of_walk` は通る。** 立っているトークンは
    /// `OperationCancelled` で返る。`has_header` が偽のとき `end_of_walk` を飛ばして
    /// `Ok(vec![])` / 「見つからない」を先に返す変異で落ちる（どちらも否定側の答え）。
    #[test]
    fn an_empty_lzh_still_honours_cancellation() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.lzh");
        std::fs::write(&path, [0x00]).expect("write");
        let token = AtomicBool::new(true);

        for (label, result) in [
            (
                "list_entries",
                provider.list_entries(&path, Some(&token)).map(|_| ()),
            ),
            (
                "read_entry",
                provider
                    .read_entry(&path, Path::new("hello.txt"), Some(&token))
                    .map(|_| ()),
            ),
        ] {
            let err = result.expect_err(&format!("{label}: 取り消し済みのトークンで成功した"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: OperationCancelled 以外で戻った: {err:?}"
            );
        }
    }

    /// **走査中に読み口が再開し切れなければ、`ArchiveError` ではなく `Io` として返る**。
    /// `delharc` は読み口の `io::Error` を `LhaError::Io` に包み、本文読みでは `io::Error` へ
    /// 畳み直して返すので、読み口の記録を先に見ないと NAS の瞬断が「書庫が壊れている」に化ける。
    /// `map_err` を `ArchiveError(e.to_string())` に戻す変異、本文読みの `Io` をそのまま返す
    /// 変異（`lzh_read_failure_or_io` を外す）で落ちる。
    #[test]
    fn a_source_failure_while_walking_is_reported_as_io() {
        let (_content, bytes) = big_lzh();
        let walks: [(&str, ScriptedWalk); 4] = [
            // 本文の読み飛ばし（`next_file` の `discard_to_end`）で落ちる。
            ("list_entries", |o| {
                entries_in(o, &cp932(), None).map(|v| v.len())
            }),
            // 見つからない名前で末尾まで走らせる——同じく読み飛ばしで落ちる。
            ("exists", |o| {
                exists_in(o, Path::new("missing.bin"), &cp932(), None).map(usize::from)
            }),
            ("read_entry(走査)", |o| {
                read_entry_in(o, Path::new("missing.bin"), u64::MAX, &cp932(), None)
                    .map(|v| v.len())
            }),
            // 本文そのものの読み取り（`read_prefix`）で落ちる。
            ("read_entry(本文)", |o| {
                read_entry_in(o, Path::new("big.bin"), u64::MAX, &cp932(), None).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let script = Script::new(bytes.clone());
            // (初回 + MAX_RETRIES) を超えて失敗し続ける——再開しても最後には諦める。
            for _ in 0..10 {
                script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
            }
            let opened = open_scripted_lzh(script);
            let err = walk(opened).expect_err(&format!(
                "{label}: 読み口が失敗し続けているのに走査できてしまった"
            ));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
                "{label}: Io(59) ではなく別の分類で戻った: {err:?}"
            );
        }
    }

    /// **走査中の一過性の失敗は、開き直して再開すれば普通に読める**。
    /// 読み口を `ArchiveSource` に載せない（`File` 直読み）変異で落ちる。
    #[test]
    fn a_transient_source_failure_is_retried_while_walking() {
        let (content, bytes) = big_lzh();

        // 一覧: 1 件が見え、開き直しは 1 回。
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let opened = open_scripted_lzh(script);
        let entries =
            entries_in(opened, &cp932(), None).expect("一過性の失敗は再開して一覧できるべき");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "big.bin");
        assert_eq!(opens.get(), 2, "list_entries: 初回 + 再開 1 回のはず");

        // 本文: 読み取り結果が一致し、開き直しは 1 回。
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let opened = open_scripted_lzh(script);
        let read = read_entry_in(opened, Path::new("big.bin"), u64::MAX, &cp932(), None)
            .expect("一過性の失敗は再開して読めるべき");
        assert_eq!(read, content);
        assert_eq!(opens.get(), 2, "read_entry: 初回 + 再開 1 回のはず");
    }

    /// 対照: **書庫が途中で切れていれば `ArchiveError`**。`delharc` は EOF を自前で
    /// `LhaError::Io(UnexpectedEof)` に**合成**する（`stub_io::read_exact` / `bitstream`）ので、
    /// variant で `Io → AppError::Io` に振り分けると切れた書庫が I/O エラーに化ける。読み口の
    /// 記録が無い `Io` を `AppError::Io` にする変異で落ちる。走査（2 件目のヘッダーの途中で
    /// 切る）と本文読み（本文の途中で切る）の 2 経路。
    #[test]
    fn a_truncated_archive_is_still_an_archive_error() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");

        // 走査: 2 件目のヘッダーの途中で切る（1 件目のヘッダー 29 B + 本文 100 B + 2 件目の 10 B）。
        let two = build_lzh(&[(b"a.bin", &[1u8; 100]), (b"b.bin", &[2u8; 100])]);
        let cut_in_header = dir.path().join("header.lzh");
        std::fs::write(&cut_in_header, &two[..2 + 22 + 5 + 100 + 10]).expect("write");
        let err = provider
            .list_entries(&cut_in_header, None)
            .expect_err("ヘッダーの途中で切れた書庫の走査が成功した");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "走査: ArchiveError 以外で戻った: {err:?}"
        );

        // 本文読み: 本文の途中で切る。見つかった側（`Ok(true)`）は走査の終端判定を通らないので、
        // ここで見るのは `read_prefix` の失敗の分類だけ（一覧側の切断検出は下の 2 本）。
        let (_content, bytes) = big_lzh();
        let cut_in_body = dir.path().join("body.lzh");
        std::fs::write(&cut_in_body, &bytes[..bytes.len() / 2]).expect("write");
        let err = provider
            .read_entry(&cut_in_body, Path::new("big.bin"), None)
            .expect_err("本文の途中で切れたエントリの読み取りが成功した");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "本文読み: ArchiveError 以外で戻った: {err:?}"
        );
    }

    // --- 本文の途中で切れた書庫の検出（rar の #2150 と同形、#2159） ---

    /// `a.bin`(100 B) / `b.bin`(100 B) の 2 件書庫。level 0 ヘッダーは 2 + 22 + 名前長(5) = 29 B
    /// なので、各エントリは 129 B、本文の終端は 258、終端バイトを足して 259 B。
    const TWO_ENTRY_HEADER: usize = 2 + 22 + 5;
    const TWO_ENTRY_BODY: usize = 100;
    const TWO_ENTRY_STRIDE: usize = TWO_ENTRY_HEADER + TWO_ENTRY_BODY;

    fn two_entry_lzh() -> Vec<u8> {
        let bytes = build_lzh(&[
            (b"a.bin", &[1u8; TWO_ENTRY_BODY]),
            (b"b.bin", &[2u8; TWO_ENTRY_BODY]),
        ]);
        assert_eq!(
            bytes.len(),
            2 * TWO_ENTRY_STRIDE + 1,
            "fixture の前提が崩れている"
        );
        bytes
    }

    /// **本文の途中で切れた書庫は部分一覧の `Ok` にならず、`exists` も `Ok(false)` にならない。**
    /// `delharc` の `next_file` は本文の読み飛ばしで EOF に当たっても `Ok(false)`＝正常終端と
    /// 読むので、`end_of_walk` の判定を外す変異では `list_entries` が切断位置までの一覧を `Ok`、
    /// `exists(切断以降の名前)` が `Ok(false)`（「確かに無い」）、`read_entry(同)` が
    /// "Entry not found" で落ちる。1 件目の本文の途中と 2 件目（最終）の本文の途中の 2 位置。
    /// 探す名前は切断より後ろのもの（1 件目で切れば `b.bin`、2 件目で切れば無い名前）——
    /// 切断より前で見つかる側は `Ok(true)` / 本文読みの `UnexpectedEof`（#2149）で、ここの主題ではない。
    #[test]
    fn a_body_truncated_lzh_is_an_archive_error_not_a_partial_listing() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = two_entry_lzh();
        let cuts = [
            (
                "1 件目の本文",
                TWO_ENTRY_HEADER + TWO_ENTRY_BODY / 2,
                "b.bin",
            ),
            (
                "2 件目の本文",
                TWO_ENTRY_STRIDE + TWO_ENTRY_HEADER + TWO_ENTRY_BODY / 2,
                "c.bin",
            ),
        ];
        for (label, cut, beyond) in cuts {
            let path = dir.path().join(format!("cut{cut}.lzh"));
            std::fs::write(&path, &whole[..cut]).expect("write");

            let attempts: [(&str, Result<(), AppError>); 4] = [
                (
                    "list_entries",
                    provider.list_entries(&path, None).map(|_| ()),
                ),
                (
                    "list_directory",
                    provider
                        .list_directory(&path, Path::new(""), None)
                        .map(|_| ()),
                ),
                (
                    "exists",
                    provider
                        .exists(&path, Path::new(beyond), None)
                        .map(|found| assert!(!found, "切断以降の {beyond} が見つかった")),
                ),
                (
                    "read_entry",
                    provider
                        .read_entry(&path, Path::new(beyond), None)
                        .map(|_| ()),
                ),
            ];
            for (entry, result) in attempts {
                let err = result.err().unwrap_or_else(|| {
                    panic!("{label}で切った書庫の {entry} が Ok で戻った（部分一覧 / 確かに無い）")
                });
                assert!(
                    matches!(&err, AppError::ArchiveError(ErrorDetail::Raw(m)) if m.contains("truncated")),
                    "{label}で切った書庫の {entry}: truncated の ArchiveError 以外で戻った: {err:?}"
                );
            }
        }
    }

    /// **切断より前に在るエントリの `exists` は `Ok(true)`**（#2160）。見つかった側は `end_of_walk`
    /// を通らない——一致したヘッダーが読めたことが前の本文が揃っていた証拠で、一致したエントリ
    /// 自身の本文が切れていても「在る」（`read_entry` が同じエントリを読んで初めて `ArchiveError`）。
    /// 全列挙してから探す旧形（`list_all_entries` → `any`）や、一致側にも `end_of_walk` を通す
    /// 変異では `Err(truncated)` になって落ちる。上のテストの `exists(切断以降)` → `Err` と対。
    #[test]
    fn exists_of_an_entry_before_the_cut_is_true() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = two_entry_lzh();
        let cuts: [(&str, usize, &[&str]); 2] = [
            // 1 件目の本文の途中: a.bin のヘッダーは読めている（本文は切れている）。
            (
                "1 件目の本文",
                TWO_ENTRY_HEADER + TWO_ENTRY_BODY / 2,
                &["a.bin"],
            ),
            // 2 件目の本文の途中: a.bin は本文も揃い、b.bin はヘッダーだけ読める。
            (
                "2 件目の本文",
                TWO_ENTRY_STRIDE + TWO_ENTRY_HEADER + TWO_ENTRY_BODY / 2,
                &["a.bin", "b.bin"],
            ),
        ];
        for (label, cut, before) in cuts {
            let path = dir.path().join(format!("cut{cut}.lzh"));
            std::fs::write(&path, &whole[..cut]).expect("write");
            for name in before {
                let found = provider
                    .exists(&path, Path::new(name), None)
                    .unwrap_or_else(|e| {
                        panic!("{label}で切った書庫の exists({name}) が Err で戻った: {e:?}")
                    });
                assert!(found, "{label}で切った書庫の {name} が見つからない");
            }
        }
    }

    /// 対照: **本文の終端ちょうどで切れた（終端バイト `0x00` だけ欠けた）書庫は正常として通る。**
    /// 終端マーカーを書かない正常な書庫と区別できないので検出しない（docs の「検出できない
    /// 限界」）。同時に判定の off-by-one（`<=` にする変異）を止める——それは終端バイトの無い
    /// 正常な書庫を全部「切れている」にする。
    #[test]
    fn a_lzh_cut_exactly_at_the_body_end_is_accepted() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = two_entry_lzh();
        let path = dir.path().join("no-terminator.lzh");
        std::fs::write(&path, &whole[..2 * TWO_ENTRY_STRIDE]).expect("write");

        let listed: Vec<String> = provider
            .list_entries(&path, None)
            .expect("終端バイトだけ欠けた書庫は正常として一覧できるべき")
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(listed, ["a.bin", "b.bin"]);
        assert!(
            !provider
                .exists(&path, Path::new("c.bin"), None)
                .expect("終端バイトだけ欠けた書庫の exists は判定できるべき"),
            "無い名前が見つかった"
        );
    }

    /// **「ヘッダー直後の累計 + `compressed_size` = 本文の終端」は level 1 / level 2 と圧縮法の
    /// 宣言があっても成立する。** `end_of_walk` は正常な一覧すべてが通る関門になったので、
    /// 等式が level 0 `-lh0-` でしか合っていないと、実在する書庫の大半（level 2・`-lh5-`）が
    /// 「truncated」で開けなくなる（セルフレビュー M1）。level 1 は `delharc` が拡張ヘッダー分を
    /// 引いた `compressed_size` を `Take` に渡す分岐、level 2 はパディング 1 B を `LhaHeader::read`
    /// 内で読み切る分岐。`-lh5-` を宣言した本文は一覧では復号されない（復号器はヘッダー直後に
    /// 作られるが先読みしない）ので、中身は何でもよい。等式が 1 B でもずれると (a) 完全な書庫が
    /// `Err`、または (c) 終端ちょうどの書庫が `Err` になる。
    #[test]
    fn the_body_end_equation_holds_for_level_1_and_2_headers() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let a: &[u8] = &[1u8; TWO_ENTRY_BODY];
        let b: &[u8] = &[2u8; TWO_ENTRY_BODY];
        for level in [1u8, 2u8] {
            let whole = build_lzh_at(level, b"-lh5-", &[(b"a.bin", a), (b"b.bin", b)]);
            // 1 件目のヘッダーの長さは、1 件だけの書庫の長さから本文と終端バイトを引いて求める。
            let first_header = build_lzh_at(level, b"-lh5-", &[(b"a.bin", a)]).len() - a.len() - 1;
            let label = format!("level {level}");

            // (a) 完全な書庫は 2 件が一覧できる（ヘッダーの組み立てが delharc に通る前提の確認も兼ねる）。
            let complete = dir.path().join(format!("l{level}-complete.lzh"));
            std::fs::write(&complete, &whole).expect("write");
            let listed: Vec<String> = provider
                .list_entries(&complete, None)
                .unwrap_or_else(|e| panic!("{label}: 完全な書庫が一覧できない: {e:?}"))
                .into_iter()
                .map(|e| e.path)
                .collect();
            assert_eq!(listed, ["a.bin", "b.bin"], "{label}: 完全な書庫の一覧");

            // (b) 1 件目の本文の途中で切ると truncated。
            let cut = dir.path().join(format!("l{level}-cut.lzh"));
            std::fs::write(&cut, &whole[..first_header + a.len() / 2]).expect("write");
            let err = provider.list_entries(&cut, None).expect_err(&format!(
                "{label}: 本文の途中で切った書庫が Ok で一覧できた"
            ));
            assert!(
                matches!(&err, AppError::ArchiveError(ErrorDetail::Raw(m)) if m.contains("truncated")),
                "{label}: truncated の ArchiveError 以外で戻った: {err:?}"
            );

            // (c) 終端バイトだけ欠けた書庫は正常（等式の off-by-one をここで止める）。
            let exact = dir.path().join(format!("l{level}-exact.lzh"));
            std::fs::write(&exact, &whole[..whole.len() - 1]).expect("write");
            assert_eq!(
                provider
                    .list_entries(&exact, None)
                    .unwrap_or_else(|e| panic!("{label}: 終端バイトだけ欠けた書庫が Err: {e:?}"))
                    .len(),
                2,
                "{label}: 終端バイトだけ欠けた書庫の一覧"
            );
        }
    }

    // --- エントリ境界のキャンセル（tar の #2109 と同型） ---

    /// 縞状の書庫: `e0.bin` … `e7.bin` の 8 件、各本文 `STRIPE_BODY` バイト。level 0 ヘッダーは
    /// 2 + 22 + 名前長(6) = 30 バイトなので、k 件目のヘッダーは `k * STRIPE` に置かれる。
    const STRIPE_COUNT: u64 = 8;
    const STRIPE_HEADER: u64 = 2 + 22 + 6;
    const STRIPE_BODY: u64 = 4096;
    const STRIPE: u64 = STRIPE_HEADER + STRIPE_BODY;

    fn make_striped_lzh() -> Vec<u8> {
        let bodies: Vec<Vec<u8>> = (0..STRIPE_COUNT)
            .map(|k| vec![k as u8; STRIPE_BODY as usize])
            .collect();
        let names: Vec<Vec<u8>> = (0..STRIPE_COUNT)
            .map(|k| format!("e{k}.bin").into_bytes())
            .collect();
        let entries: Vec<(&[u8], &[u8])> = names
            .iter()
            .zip(&bodies)
            .map(|(n, b)| (n.as_slice(), b.as_slice()))
            .collect();
        build_lzh(&entries)
    }

    /// 累計読み取りバイトが `at` 以上になった `read` の直後にトークンを立てる読み口。
    /// 累計は `consumed` で外から読める（どこまで読み飛ばしたか）。本番の `Counted` と同じ
    /// ハンドル型で持ち、`OpenedLzh::consumed` にもそのまま渡す。
    struct CancelAtOffset<'t> {
        inner: std::io::Cursor<Vec<u8>>,
        token: &'t AtomicBool,
        at: u64,
        consumed: Consumed,
    }

    impl Read for CancelAtOffset<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.consumed.add(n as u64);
            if self.consumed.get() >= self.at {
                self.token.store(true, Ordering::Relaxed);
            }
            Ok(n)
        }
    }

    /// `at` でトークンが立つ書庫と、その累計読み取り量の観測口。
    /// 読み口は `CancelAtOffset`（`ArchiveSource` でない）なので、失敗の記録は空のものを渡す。
    fn striped_archive<'t>(
        token: &'t AtomicBool,
        at: u64,
    ) -> (OpenedLzh<CancelAtOffset<'t>>, Consumed) {
        let consumed = Consumed::default();
        let reader = CancelAtOffset {
            inner: std::io::Cursor::new(make_striped_lzh()),
            token,
            at,
            consumed: consumed.clone(),
        };
        let reader = LhaDecodeReader::new(reader).unwrap_or_else(|e| panic!("open: {e}"));
        let opened = OpenedLzh {
            reader,
            failure: SourceFailure::new(),
            consumed: consumed.clone(),
            has_header: true,
        };
        (opened, consumed)
    }

    type CancelWalk =
        fn(OpenedLzh<CancelAtOffset<'_>>, Option<&AtomicBool>) -> Result<usize, AppError>;

    /// e3 のヘッダーを読み切った時点（＝トークンが立つ位置）。ここで止まれば e3 の本文は
    /// 読まれず、e4 のヘッダーへも進まない。
    const CANCEL_AT: u64 = 3 * STRIPE + STRIPE_HEADER;

    /// 走査はトークンが立った次のエントリ境界で `OperationCancelled` になり、それ以上は
    /// 読まない。境界のチェックを消す変異では `Ok` で末尾まで読んで落ちる。
    #[test]
    fn walking_stops_at_the_entry_boundary_when_cancelled() {
        let walks: [(&str, CancelWalk); 3] = [
            ("list_entries", |o, c| {
                entries_in(o, &cp932(), c).map(|v| v.len())
            }),
            // 一致するのは境界より後ろ（e7）——止まらなければ `Ok(true)` で返る。
            ("exists", |o, c| {
                exists_in(o, Path::new("e7.bin"), &cp932(), c).map(usize::from)
            }),
            ("read_entry", |o, c| {
                read_entry_in(o, Path::new("e7.bin"), u64::MAX, &cp932(), c).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let token = AtomicBool::new(false);
            let (opened, consumed) = striped_archive(&token, CANCEL_AT);
            let err = walk(opened, Some(&token))
                .expect_err(&format!("{label}: 止められたのに Ok で返った"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: OperationCancelled 以外で戻った: {err}"
            );
            assert_eq!(
                consumed.get(),
                CANCEL_AT,
                "{label}: 境界を越えて読んだ（e3 の本文か e4 のヘッダーへ進んだ）"
            );
        }
    }

    /// 最終エントリの本文を読み飛ばしている間に立ったトークンも `OperationCancelled` になる。
    /// その後の `next_file` は `Ok(false)` を返してループ本体の check を通らないので、
    /// 走査後の check を消す変異では `Ok`（`exists` は `Ok(false)`＝「確かに無い」、`read_entry` は
    /// "Entry not found"）で落ちる。
    #[test]
    fn a_cancel_during_the_last_body_is_still_reported() {
        // e7 のヘッダーを読み切った直後の read（＝e7 の本文の読み飛ばし）でトークンが立つ。
        let in_last_body = 7 * STRIPE + STRIPE_HEADER + 1;
        let walks: [(&str, CancelWalk); 3] = [
            ("list_entries", |o, c| {
                entries_in(o, &cp932(), c).map(|v| v.len())
            }),
            // 見つからない名前で末尾まで走らせる。
            ("exists", |o, c| {
                exists_in(o, Path::new("missing.bin"), &cp932(), c).map(usize::from)
            }),
            ("read_entry", |o, c| {
                read_entry_in(o, Path::new("missing.bin"), u64::MAX, &cp932(), c).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let token = AtomicBool::new(false);
            let (opened, consumed) = striped_archive(&token, in_last_body);
            let err = walk(opened, Some(&token))
                .expect_err(&format!("{label}: 最終本文の途中で止めたのに Ok で返った"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: OperationCancelled 以外で戻った: {err}"
            );
            assert!(
                consumed.get() >= STRIPE_COUNT * STRIPE,
                "{label}: 前提が崩れている（最終本文の読み飛ばしまで届いていない: {})",
                consumed.get()
            );
        }
    }

    /// `exists` は失敗を畳まないので、止められたら `Err(OperationCancelled)`（在るエントリを
    /// 探していても）。provider の入口からトークンが走査まで届くことの確認。
    #[test]
    fn exists_reports_cancelled_at_the_entry_boundary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("striped.lzh");
        std::fs::write(&path, make_striped_lzh()).expect("write");
        let raised = AtomicBool::new(true);
        let err = LzhArchiveProvider::default()
            .exists(&path, Path::new("e0.bin"), Some(&raised))
            .expect_err("止められたのに Ok で返った");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "OperationCancelled 以外で戻った: {err}"
        );
    }

    // --- `exists` は一致した時点で読むのをやめる（#2160） ---

    /// 本番の `Counted` でメモリ上の書庫を包み、`LhaDecodeReader::new` で先頭のヘッダーまで読む。
    /// 読み口は `ArchiveSource` でないので失敗の記録は空のものを渡す（`striped_archive` と同形）。
    fn counted_archive(bytes: Vec<u8>) -> (OpenedLzh<Counted<std::io::Cursor<Vec<u8>>>>, Consumed) {
        let counted = Counted::new(std::io::Cursor::new(bytes));
        let consumed = counted.consumed();
        let reader = LhaDecodeReader::new(counted).unwrap_or_else(|e| panic!("open: {e}"));
        let opened = OpenedLzh {
            reader,
            failure: SourceFailure::new(),
            consumed: consumed.clone(),
            has_header: true,
        };
        (opened, consumed)
    }

    /// **`exists_in` は一致した時点で `Ok(true)` を返し、一致したエントリの本文も次のヘッダーも
    /// 読まない**（消費バイト数の等式）。`next_file` は前の本文を読み飛ばすので、全列挙してから
    /// 探す旧形（`list_all_entries` → `any`）では累計が書庫全長になって落ちる。ファイル一致と
    /// 暗黙ディレクトリの接頭辞一致の 2 形——接頭辞一致だけ全列挙後に回す変異も後者で落ちる。
    #[test]
    fn exists_stops_reading_at_the_first_match() {
        // level 0 ヘッダーは 2 + 22 + 名前長。`sub/x.bin` は 9 文字なので 33 B。
        let nested = build_lzh(&[(b"sub/x.bin", &[1u8; 100]), (b"y.bin", &[2u8; 100])]);
        let nested_len = nested.len() as u64;
        let cases: [(&str, Vec<u8>, &str, u64); 2] = [
            // e3 のヘッダーを読み切った位置で止まる（e3 の本文にも e4 のヘッダーにも進まない）。
            (
                "ファイル一致",
                make_striped_lzh(),
                "e3.bin",
                3 * STRIPE + STRIPE_HEADER,
            ),
            // `sub` エントリは無く、`sub/x.bin` の接頭辞で 1 件目のヘッダーだけで決まる。
            ("暗黙ディレクトリ", nested, "sub", 2 + 22 + 9),
        ];
        for (label, bytes, target, expected) in cases {
            let whole = bytes.len() as u64;
            let (opened, consumed) = counted_archive(bytes);
            let found = exists_in(opened, Path::new(target), &cp932(), None)
                .unwrap_or_else(|e| panic!("{label}: exists_in({target}) が Err: {e:?}"));
            assert!(found, "{label}: {target} が見つからない");
            assert_eq!(
                consumed.get(),
                expected,
                "{label}: 一致した後も読み進めた（書庫全長 {whole}）"
            );
        }
        // 対照: 見つからない名前は末尾（終端バイトまで）を読む——早期 return が「探さない」に
        // なっていないことの確認。
        let (opened, consumed) = counted_archive(build_lzh(&[
            (b"sub/x.bin", &[1u8; 100]),
            (b"y.bin", &[2u8; 100]),
        ]));
        assert!(
            !exists_in(opened, Path::new("z.bin"), &cp932(), None).expect("exists_in(z.bin)"),
            "無い名前が見つかった"
        );
        assert_eq!(consumed.get(), nested_len, "無い名前は末尾まで読む");
        // ルート（空の名前）は走査せずに `Ok(true)`（tar の `exists_in` と同じ）。`dir_prefix` が
        // `"/"` になって `Ok(false)` を返す形で落ちる。
        let (opened, consumed) = counted_archive(make_striped_lzh());
        assert!(
            exists_in(opened, Path::new(""), &cp932(), None).expect("exists_in(ルート)"),
            "ルートが「無い」になった"
        );
        assert_eq!(consumed.get(), STRIPE_HEADER, "ルートは走査しない");
    }
}
