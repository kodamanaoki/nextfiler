use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, fail_undelivered};
use crate::domain::error::AppError;
// `unrar` の `file_time` は MS-DOS の日付/時刻ビット列 (u32)。タイムゾーン情報を持たない
// 現地時刻なので `dos_bits_to_system_time` が現地時刻として解釈する（#1154）。
use crate::infrastructure::dos_time::dos_bits_to_system_time;
use crate::infrastructure::local_filesystem::archive_source::ArchiveSource;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;
use unrar::error::{Code, UnrarError};
use unrar::{Archive, CursorBeforeFile, CursorBeforeHeader, List, OpenArchive, Process};

#[derive(Default)]
pub struct RarArchiveProvider {
    /// 暗号化書庫の鍵の預かり所（#1397 / #2151）。zip / 7z の provider と**同じ `Arc`**
    /// （`archive_wiring`）。
    ///
    /// **ここは尋ねない**（`SevenZArchiveProvider::password` と同じ分担）。rar は 7z と同じく
    /// **ヘッダー自体を暗号化できる**（`rar a -hp`）ので、鍵が無いと一覧すら出せない書庫が
    /// ある。その場合のプロンプトは、利用者が `archive://` を開こうとして失敗した合流点
    /// （UI スレッド）が出す。ファイルだけを暗号化した書庫（`-p`）は一覧が通り、`read_entry`
    /// で初めて鍵が要る——rar は展開対象外（閲覧のみの形式）なので、この形に鍵を入れる
    /// 導線は今のところ無い。
    password: Arc<ArchivePassword>,
}

impl RarArchiveProvider {
    /// アプリで唯一の [`ArchivePassword`] を配る（#2151）。
    pub fn new(password: Arc<ArchivePassword>) -> Self {
        Self { password }
    }

    /// `archive_path` を一覧モードで開く。預かっている鍵があれば `Archive::with_password`
    /// （`RARSetPassword`）で渡す。この provider が書庫を開く入口はここと
    /// [`Self::open_for_processing`] の 2 つだけ。
    ///
    /// 返すガードは [`UNRAR`] のもの。**書庫を閉じ終えるまで持つ**——呼び出し側は
    /// `let (unrar, archive) = …` の順で束縛し（逆順に落ちるので書庫が先に閉じる）、
    /// libunrar を使わない後始末（`ensure_not_truncated`）の前に手放す。
    fn open_for_listing(
        &self,
        archive_path: &Path,
    ) -> Result<(UnrarGuard, OpenArchive<List, CursorBeforeHeader>), AppError> {
        let key = self.key(archive_path)?;
        let guard = lock_unrar();
        let archive = self
            .archive(archive_path, key.as_deref())
            .open_for_listing()
            .map_err(|e| classify(e, archive_path))?;
        Ok((guard, archive))
    }

    /// `archive_path` を展開モードで開く（`read_entry` 用）。鍵の扱いは
    /// [`Self::open_for_listing`] と同じ。
    fn open_for_processing(
        &self,
        archive_path: &Path,
    ) -> Result<(UnrarGuard, OpenArchive<Process, CursorBeforeHeader>), AppError> {
        #[cfg(test)]
        tests::PROCESSING_OPENS.with(|n| n.set(n.get() + 1));
        let key = self.key(archive_path)?;
        let guard = lock_unrar();
        let archive = self
            .archive(archive_path, key.as_deref())
            .open_for_processing()
            .map_err(|e| classify(e, archive_path))?;
        Ok((guard, archive))
    }

    /// `archive_path` に預かっている鍵を、libunrar へ渡せるバイト列にする。預かっていなければ
    /// `Ok(None)`。
    ///
    /// **UTF-8 のまま渡してはいけない。** `unrar` クレートの `with_password` は `&[u8]` を
    /// `CString` にして `RARSetPassword(char*)` へ渡し、libunrar はそれを `CharToWide`＝
    /// `MultiByteToWideChar(CP_ACP, …)`（`unicode.cpp`）で読む。ワイド版の入口
    /// （`UCM_NEEDPASSWORDW` コールバック）はクレートが公開していない。UTF-8 を渡すと ASCII
    /// 以外の鍵が ACP で読み替えられて**別の鍵**になり、利用者は正しい鍵を入れているのに
    /// 「パスワードが違います」を繰り返す（セルフレビュー high）。7z はクレートが仕様どおり
    /// UTF-16LE にするので変換不要、zip は作成側ツール依存なので候補を順に試す
    /// （`zip_utils::password_candidates`、#2178）。
    ///
    /// ACP に表せない文字（絵文字など）を含む鍵は、`char*` の入口では原理的に渡せない。
    /// best-fit で似た文字に落とすと黙って別の鍵になるので変換せず、**`ArchivePasswordIncorrect`
    /// として返す**（PR#2176 レビュー P2）。ナビゲーション側は入力値を検証前に預け、
    /// `ArchivePasswordIncorrect` のときだけ尋ね直す直前に預かりを捨てる
    /// （`open_archive_password`）——それ以外の失敗（`ArchiveError` 等）では捨てないので、
    /// 正しい鍵が ASCII の書庫で 1 度 `pass🔑word` と打ち間違えると、渡せない値が同一セッション
    /// 中その書庫に貼り付き、libunrar に届く前に毎回ここで失敗して正しい鍵を入れ直せなくなる。
    /// 「違う」として返せば預かりが消えて次は入力し直せる。本当に ACP に無い文字を鍵に持つ
    /// 書庫はこの入口からは開けない（文言は「パスワードが違います」で理由は出ない）ので、
    /// 理由はログに残す。
    fn key(&self, archive_path: &Path) -> Result<Option<Vec<u8>>, AppError> {
        let Some(password) = self.password.password_for(archive_path) else {
            return Ok(None);
        };
        let acp = unsafe { windows::Win32::Globalization::GetACP() };
        match crate::infrastructure::code_page::encode(&password, acp) {
            Some(bytes) => Ok(Some(bytes)),
            None => {
                let name = archive_name(archive_path);
                log::warn!(
                    "rar {name}: the stored password contains characters that cannot be passed \
                     to libunrar through the system code page ({acp}); reporting it as incorrect \
                     so the prompt discards it"
                );
                Err(AppError::ArchivePasswordIncorrect(name))
            }
        }
    }

    /// 鍵の有無で `Archive` の作り方を分ける。`with_password` は鍵を借用で持つので、
    /// 呼び出し側がバイト列を生かしている間に開き切る（`OpenArchive` は借用を持たない——
    /// `RARSetPassword` がワイド文字列へ写し終えている）。
    fn archive<'a>(&self, archive_path: &'a Path, key: Option<&'a [u8]>) -> Archive<'a> {
        match key {
            Some(key) => Archive::with_password(archive_path, key),
            None => Archive::new(archive_path),
        }
    }
}

/// 一括読み（#2640）で要らないエントリを飛ばす。ソリッドでは本文の展開になるので、テストでは
/// 回数を数えて「要らない展開をしていない」ことを確かめる。
fn skip_entry(
    header: OpenArchive<Process, CursorBeforeFile>,
) -> Result<OpenArchive<Process, CursorBeforeHeader>, UnrarError> {
    #[cfg(test)]
    tests::SKIPS.with(|n| n.set(n.get() + 1));
    header.skip()
}

/// libunrar の利用をプロセス内で 1 本に絞る錠（#2451）。
///
/// **libunrar のエラー状態はプロセスに 1 つしかない**（`global.hpp` の `ErrHandler`）。
/// `RAROpenArchiveEx` は冒頭で `ErrHandler.Clean()` し、rar でないと分かったときは
/// その時点の `ErrHandler.GetErrorCode()` から `OpenResult` を決める（`dll.cpp`）。一方、
/// 書き込みは走査・展開の至るところにある（誤鍵の `RARReadHeaderEx` が `RARX_BADPWD` を
/// 立てる `arcread.cpp` など）。並走すると他スレッドの失敗がこちらの「rar でない」を
/// 上書きし、ただの `.rar` が「パスワードが違います」（`BadPassword`）や `Io`（`RARX_OPEN`）
/// で返る——尋ね直しの経路に乗り、鍵では決して開かない。
///
/// 粒度は「開いてから閉じるまで」。FFI 呼び出しごとに取るほうが待ちは短いが、走査の `for` を
/// 全部手書きの `next()` に崩すことになる（open だけに絞っても、open の最中に他スレッドが
/// 書き込めば同じなので、書き込み側も止めることになり結局全呼び出しを囲む）。
///
/// **代償: 別の書庫どうしでも rar の操作はすべて 1 本に並ぶ。** 一覧・プレビューだけでなく、
/// 書庫からのコピー（`ArchiveFileSystem::open_read` はエントリごとに `read_entry`）・フォルダー
/// サイズ・ネスト書庫の取り出しも通る。NAS 上の rar の読み取りが止まっている間は、無関係な
/// ローカルの rar の一覧も待つ。**錠の待ちは `cancel` を見ない**（効くのは錠を得た後の
/// `ensure_not_truncated` から）。
static UNRAR: Mutex<()> = Mutex::new(());

type UnrarGuard = MutexGuard<'static, ()>;

/// [`UNRAR`] を取る。保持中のスレッドが panic しても `()` に壊れる状態は無いので続行する。
fn lock_unrar() -> UnrarGuard {
    UNRAR.lock().unwrap_or_else(PoisonError::into_inner)
}

fn normalize_path(name: &str) -> String {
    name.replace('\\', "/").trim_end_matches('/').to_string()
}

// この provider のエントリ走査（`Archive::new` / `with_password`、パスから直接開く）は
// `ArchiveSource` を経由せず、そこでは `cancel` を使わない（#2090）。読み口の失敗の分類は
// `classify` が `UnrarError::code` で行う（#2141）。一方、切断検出 `ensure_not_truncated`（#2150）
// の読み口は `ArchiveSource` に載っており、瞬断が再開され、`cancel` はその再開待ちの打ち切りに
// 効く（#2122）。

/// `unrar` の失敗を、環境側（I/O）・鍵・書庫側で `AppError` に振り分ける（#2141 / #2151）。
///
/// `UnrarError` は `code` と `when` しか持たず、OS のエラーコードは libunrar が捨てる
/// （`CreateFile` の失敗を `ERAR_EOPEN` に畳み、`\\?\` 前置で開き直してから戻るので、戻った
/// 直後の `GetLastError` も契約ではない）。したがって `Io` にしても `raw_os_error()` は `None` で、
/// 種別は `Other`。それでも `ArchiveError` に潰すよりは正しい——開けない書庫を
/// 「書庫が壊れている」と見せず、呼び出し側（`try_exists` の「分からない」側）にも I/O として届く。
///
/// **`ERead` は I/O に数えない**（PR#2148 レビュー P2）。libunrar の `RarErrorToDll` は
/// `RARX_READ`（`ErrorHandler::ReadError`＝読み取りの失敗）だけでなく `RARX_FATAL` も
/// `ERAR_EREAD` に畳み、後者は書庫側の異常でも立つ——分割ボリュームの次巻が RAR でない
/// （`Archive::CheckArc`）・巻の途中で暗号化状態が変わる（`volume.cpp`）・未知の暗号化
/// バージョン（`UnkEncVerMsg`、開くときに `ERead@Open`）。`code` / `when` からは識別できないので、
/// 曖昧な側は従来どおり `ArchiveError` に残す。走査中の NAS の瞬断が「書庫が壊れている」に
/// 見える点は rar では直らない。
///
/// **鍵の問題は型に載せる**（#2151。7z の `password_error` と同じ分担）。`MissingPassword` は
/// `ArchivePasswordRequired`、`BadPassword` は `ArchivePasswordIncorrect`。汎用の `ArchiveError`
/// に混ぜると、`archive://` を開けなかった合流点が「鍵が要る」を見分けられず、尋ねて開き直す
/// 経路に乗らない。`when` は見ない——ヘッダー暗号化書庫は `RAROpenArchiveEx` がコールバック
/// 未設定のとき HEAD_CRYPT の手前で止まって成功し、鍵が要ると分かるのは最初の
/// `RARReadHeaderEx`（`@Read`）、ファイルだけ暗号化した書庫は本文を読む `@Process` で、
/// どちらも同じ 2 つへ落とす。**RAR4 のファイル暗号化に誤鍵を渡した失敗は `BadData`**
/// （パスワード検証値を持たないので復号結果の CRC 不一致にしかならない）で、ここでは鍵の
/// せいにしない——書庫が壊れているのと区別できず、正しい鍵で壊れた書庫を「パスワードが
/// 違います」にすると同じ鍵を入れ続ける限り終わらない（#1397 の規則）。RAR5 は検証値を持ち
/// `BadPassword` で返る。
fn classify(e: UnrarError, archive_path: &Path) -> AppError {
    match e.code {
        // libunrar の `RarErrorToDll`: RARX_OPEN → EOpen（`File::Open` の失敗・次巻が開けない）、
        // RARX_WRITE → EWrite、RARX_CREATE → ECreate。EClose も閉じられないファイル側の失敗。
        // どれも書庫側の異常からは立たない。
        Code::EOpen | Code::EClose | Code::EWrite | Code::ECreate => {
            AppError::Io(std::io::Error::other(e.to_string()))
        }
        Code::MissingPassword => AppError::ArchivePasswordRequired(archive_name(archive_path)),
        Code::BadPassword => AppError::ArchivePasswordIncorrect(archive_name(archive_path)),
        _ => AppError::ArchiveError(e.to_string().into()),
    }
}

/// 鍵のエラーに載せる書庫の名前（7z の `password_error` と同じ取り方）。
fn archive_name(archive_path: &Path) -> String {
    archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// 書庫の末尾がブロックの途中で切れていないか（#2150）。[`walk_blocks`] の結果。
#[derive(Debug, PartialEq, Eq)]
enum Layout {
    /// 最後のブロックが ENDARC か、ブロック境界ちょうどでファイルが終わっている。
    Complete,
    /// `block_pos` から始まるブロックが `block_end` まで続くと申告しているのに、ファイルが
    /// その手前で終わっている。
    Truncated { block_pos: u64, block_end: u64 },
    /// ヘッダーが暗号化されている・形式を知らない等で、切断の有無を判定できない。
    Unverifiable(&'static str),
}

const RAR4_MARKER: [u8; 7] = *b"Rar!\x1a\x07\x00";
const RAR5_MARKER: [u8; 8] = *b"Rar!\x1a\x07\x01\x00";

/// 書庫のブロック構造を先頭から辿り、本文の途中で切れていないかを判定する（#2150）。
///
/// libunrar は本文の途中でファイルが終わると `Archive::UnexpEndArcMsg` で `RARX_WARNING` を
/// 立てるだけで、`RARReadHeaderEx` は `ERAR_END_ARCHIVE` を返す。`unrar` クレートはそれを
/// 正常終了（iterator の `None`）に畳むので、切断位置までの部分一覧が `Ok` に、切断以降の
/// エントリが `Ok(false)`（「確かに無い」）になる。libunrar 自身の判定
/// （`arcread.cpp` `UnexpEndArcMsg`: `NextBlockPos > ArcSize`）は公開 API に出ないが、
/// ヘッダーサイズと本文サイズだけで同じ規則を再現できる——RAR4 は `HEAD_SIZE` + `PACK_SIZE`
/// （`LHD_LARGE` なら上位 32 bit も）、RAR5 は `vint HeadSize` + `vint DataSize`。
///
/// **libunrar の走査が正常終了した後にだけ呼ぶ前提**。ヘッダー CRC は libunrar が検査済みで、
/// ここは同じ欄を読み直すだけなので、libunrar が受け入れた書庫で libunrar と違う判定にはならない
/// （RAR4 でヘッダーの途中で切れた書庫は先に `BadData` で止まる。RAR5 は `ReadHeader50` が
/// CRC を見る前に `UnexpEndArcMsg` で `ERAR_END_ARCHIVE` にするので、ヘッダー途中の切断も
/// ここが唯一の観測点）。
///
/// libunrar と同じく **ブロック境界ちょうどで切れた書庫は検出できない**（ENDARC だけが欠けた形。
/// RAR 1.5 の ENDARC 無し書庫と区別が付かない）。**分割ボリュームは渡された巻しか見ない**
/// （`unrar` クレートは次巻へ続けて走査するが、2 巻目以降の切断はここでは分からない）。
/// 暗号化ヘッダー（RAR4 `MHD_PASSWORD`、RAR5 の暗号化ヘッダー）と、先頭に signature が無い
/// ファイル（SFX 前置を含む）は `Unverifiable` で、判定しない。
fn walk_blocks<R: Read + Seek>(reader: &mut R, file_len: u64) -> io::Result<Layout> {
    let mut head = [0u8; 8];
    let got = read_at(reader, 0, &mut head)?;
    if got >= RAR5_MARKER.len() && head[..8] == RAR5_MARKER {
        walk_rar5_blocks(reader, RAR5_MARKER.len() as u64, file_len)
    } else if got >= RAR4_MARKER.len() && head[..7] == RAR4_MARKER {
        walk_rar4_blocks(reader, RAR4_MARKER.len() as u64, file_len)
    } else {
        Ok(Layout::Unverifiable("unknown signature"))
    }
}

/// `pos` から `buf` を埋められるだけ読む（末尾で短くなる）。読めたバイト数を返す。
fn read_at<R: Read + Seek>(reader: &mut R, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
    reader.seek(SeekFrom::Start(pos))?;
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// RAR4（`RARFMT15`）のブロック: `HEAD_CRC u16 / HEAD_TYPE u8 / HEAD_FLAGS u16 / HEAD_SIZE u16`
/// に続いて、ファイル・サービスヘッダー（0x74 / 0x7a）と保護・旧サービスヘッダー（0x78 / 0x77）
/// は本文サイズ `u32` を持ち、それ以外は `LONG_BLOCK`（0x8000）が立つときだけ持つ。ファイル
/// ヘッダーで `LHD_LARGE`（0x0100）が立つと、属性の後ろ（オフセット 32）に上位 32 bit が続く
/// （`arcread.cpp` `ReadHeader15`）。
fn walk_rar4_blocks<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    file_len: u64,
) -> io::Result<Layout> {
    const HEAD_MAIN: u8 = 0x73;
    const HEAD_FILE: u8 = 0x74;
    const HEAD_CMT: u8 = 0x75;
    const HEAD_OLDSERVICE: u8 = 0x77;
    const HEAD_PROTECT: u8 = 0x78;
    const HEAD_SERVICE: u8 = 0x7a;
    const HEAD_ENDARC: u8 = 0x7b;
    const MHD_PASSWORD: u16 = 0x0080;
    const LHD_LARGE: u16 = 0x0100;
    const LONG_BLOCK: u16 = 0x8000;
    const SHORT_BLOCK: usize = 7;
    const HIGH_PACK_SIZE_OFFSET: usize = 32;

    let mut pos = start;
    loop {
        if pos == file_len {
            return Ok(Layout::Complete);
        }
        let mut buf = [0u8; HIGH_PACK_SIZE_OFFSET + 4];
        let got = read_at(reader, pos, &mut buf)?;
        if got < SHORT_BLOCK {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end: pos + SHORT_BLOCK as u64,
            });
        }
        let head_type = buf[2];
        let flags = u16::from_le_bytes([buf[3], buf[4]]);
        let head_size = u64::from(u16::from_le_bytes([buf[5], buf[6]]));
        if head_size < SHORT_BLOCK as u64 {
            return Ok(Layout::Unverifiable(
                "rar4 header shorter than the fixed part",
            ));
        }
        if head_type == HEAD_MAIN && flags & MHD_PASSWORD != 0 {
            return Ok(Layout::Unverifiable("rar4 encrypted headers"));
        }

        let is_file = matches!(head_type, HEAD_FILE | HEAD_SERVICE);
        // `LONG_BLOCK` を見るのは libunrar の `default` 分岐に落ちる種別だけ。main / ENDARC /
        // 旧コメントは専用の分岐で本文サイズを足さない（main のオフセット 7 は `PosAV`）。
        let has_data_size = match head_type {
            HEAD_FILE | HEAD_SERVICE | HEAD_OLDSERVICE | HEAD_PROTECT => true,
            HEAD_MAIN | HEAD_ENDARC | HEAD_CMT => false,
            _ => flags & LONG_BLOCK != 0,
        };
        let mut data_size = 0u64;
        if has_data_size {
            if got < SHORT_BLOCK + 4 {
                return Ok(Layout::Truncated {
                    block_pos: pos,
                    block_end: pos + head_size,
                });
            }
            data_size = u64::from(u32::from_le_bytes([buf[7], buf[8], buf[9], buf[10]]));
            if is_file && flags & LHD_LARGE != 0 {
                if got < HIGH_PACK_SIZE_OFFSET + 4 {
                    return Ok(Layout::Truncated {
                        block_pos: pos,
                        block_end: pos + head_size,
                    });
                }
                let high = u32::from_le_bytes([
                    buf[HIGH_PACK_SIZE_OFFSET],
                    buf[HIGH_PACK_SIZE_OFFSET + 1],
                    buf[HIGH_PACK_SIZE_OFFSET + 2],
                    buf[HIGH_PACK_SIZE_OFFSET + 3],
                ]);
                data_size |= u64::from(high) << 32;
            }
        }

        let block_end = pos.saturating_add(head_size).saturating_add(data_size);
        if block_end > file_len {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end,
            });
        }
        if head_type == HEAD_ENDARC {
            return Ok(Layout::Complete);
        }
        pos = block_end;
    }
}

/// RAR5 のブロック: `CRC32 u32 / vint HeadSize / vint HeadType / vint HeadFlags /
/// [vint ExtraSize if 0x1] / [vint DataSize if 0x2]`。ブロックの終わりは
/// `pos + 4 + len(vint HeadSize) + HeadSize + DataSize`（`arcread.cpp` `ReadHeader50`）。
/// libunrar は先頭 7 バイトが読めない時点で `UnexpEndArcMsg` を出す（ENDARC の途中で切れても
/// `ERAR_END_ARCHIVE`）。
fn walk_rar5_blocks<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    file_len: u64,
) -> io::Result<Layout> {
    const HEAD_CRYPT: u64 = 4;
    const HEAD_ENDARC: u64 = 5;
    const HFL_EXTRA: u64 = 0x1;
    const HFL_DATA: u64 = 0x2;
    const SMALLEST_BLOCK: usize = 7;
    // CRC 4 + vint 5 本（各 10 バイト以内）。ここで読むのは先頭の数欄だけ。
    const PREFIX: usize = 4 + 10 * 5;

    let mut pos = start;
    loop {
        if pos == file_len {
            return Ok(Layout::Complete);
        }
        let mut buf = [0u8; PREFIX];
        let got = read_at(reader, pos, &mut buf)?;
        if got < SMALLEST_BLOCK {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end: pos + SMALLEST_BLOCK as u64,
            });
        }
        let mut cursor = 4usize;
        let Some(head_size) = read_vint(&buf[..got], &mut cursor) else {
            return Ok(Layout::Unverifiable("rar5 header size vint"));
        };
        let header_end = pos.saturating_add(cursor as u64).saturating_add(head_size);
        let (Some(head_type), Some(flags)) = (
            read_vint(&buf[..got], &mut cursor),
            read_vint(&buf[..got], &mut cursor),
        ) else {
            // ヘッダーの先頭欄すら読み切れない＝ブロックがファイルの外に出ている。
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end: header_end,
            });
        };
        if head_type == HEAD_CRYPT {
            return Ok(Layout::Unverifiable("rar5 encrypted headers"));
        }
        if flags & HFL_EXTRA != 0 && read_vint(&buf[..got], &mut cursor).is_none() {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end: header_end,
            });
        }
        let mut data_size = 0u64;
        if flags & HFL_DATA != 0 {
            let Some(size) = read_vint(&buf[..got], &mut cursor) else {
                return Ok(Layout::Truncated {
                    block_pos: pos,
                    block_end: header_end,
                });
            };
            data_size = size;
        }

        let block_end = header_end.saturating_add(data_size);
        if block_end > file_len {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end,
            });
        }
        if head_type == HEAD_ENDARC {
            return Ok(Layout::Complete);
        }
        pos = block_end;
    }
}

/// RAR5 の可変長整数（7 bit ずつ little-endian、最上位 bit が継続）。`buf` の中で終わらなければ
/// `None`（`cursor` はそのまま）。
fn read_vint(buf: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for (i, &byte) in buf[*cursor..].iter().enumerate().take(10) {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            *cursor += i + 1;
            return Some(value);
        }
    }
    None
}

/// 走査が正常に終わった書庫が本文の途中で切れていないことを確かめる（#2150）。
///
/// 一覧の完了・`exists` の `Ok(false)`・`read_entry` の「見つからない」の**直前**で呼ぶ。
/// 見つかった側（`Ok(true)`）は開かないので、コストが乗るのは否定側の答えだけ。読み口は
/// `ArchiveSource`（#2122）——NAS の瞬断はここで再開される。
fn ensure_not_truncated(archive_path: &Path, cancel: Option<&AtomicBool>) -> Result<(), AppError> {
    let mut source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    let file_len = source.metadata().map_err(AppError::Io)?.len();
    ensure_not_truncated_in(&mut source, file_len, archive_path)
}

/// [`ensure_not_truncated`] の判定部分。読み口を切り出してテストできるようにしてある。
///
/// 切れていれば `ArchiveError`（走査中に壊れたヘッダーへ当たったときの `BadData` と同じ側）、
/// 書庫を読めなければ `Io`——どちらも「確かに無い」には畳まない。
fn ensure_not_truncated_in<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    archive_path: &Path,
) -> Result<(), AppError> {
    match walk_blocks(reader, file_len).map_err(AppError::Io)? {
        Layout::Complete => Ok(()),
        Layout::Unverifiable(reason) => {
            log::debug!(
                "rar {}: cannot verify whether the archive is truncated ({reason})",
                archive_path.display()
            );
            Ok(())
        }
        Layout::Truncated {
            block_pos,
            block_end,
        } => Err(AppError::ArchiveError(
            format!(
                "archive is truncated: the block at {block_pos} extends to {block_end} \
                 but the file is {file_len} bytes"
            )
            .into(),
        )),
    }
}

impl ArchiveProvider for RarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["rar"]
    }

    /// `ArchivePassword` から鍵を引いて復号する（#2177）。
    fn accepts_password(&self) -> bool {
        true
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (unrar, archive) = self.open_for_listing(archive_path)?;

        let mut entries = Vec::new();
        for result in archive {
            let header = result.map_err(|e| classify(e, archive_path))?;
            let name = normalize_path(&header.filename.to_string_lossy());
            if name.is_empty() {
                continue;
            }
            entries.push(ArchiveEntry {
                name: name.clone(),
                path: name,
                is_dir: header.is_directory(),
                size: header.unpacked_size,
                compressed_size: 0,
                last_modified: dos_bits_to_system_time(header.file_time),
            });
        }
        drop(unrar);
        // 走査の正常終了は「最後まで読めた」を意味しない（本文途中の切断は `None` に畳まれる）。
        ensure_not_truncated(archive_path, cancel)?;
        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (unrar, archive) = self.open_for_listing(archive_path)?;

        let target_dir = normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let mut raw_entries: Vec<(String, bool, u64, Option<SystemTime>)> = Vec::new();
        for result in archive {
            let header = result.map_err(|e| classify(e, archive_path))?;
            let path = normalize_path(&header.filename.to_string_lossy());
            if path.is_empty() {
                continue;
            }
            if !target_prefix.is_empty() && !path.starts_with(&target_prefix) {
                continue;
            }
            raw_entries.push((
                path,
                header.is_directory(),
                header.unpacked_size,
                dos_bits_to_system_time(header.file_time),
            ));
        }
        drop(unrar);
        ensure_not_truncated(archive_path, cancel)?;

        let mut entries = raw_entries
            .into_iter()
            .filter_map(|(full_path, is_dir_entry, size, last_modified)| {
                let relative_path = &full_path[target_prefix.len()..];
                if relative_path.is_empty() {
                    return None;
                }

                if let Some(idx) = relative_path.find('/') {
                    let entry_name = &relative_path[0..idx];
                    if entry_name.is_empty() {
                        None
                    } else {
                        Some(ArchiveEntry {
                            name: entry_name.to_string(),
                            path: format!("{}{}", target_prefix, entry_name),
                            is_dir: true,
                            size: 0,
                            compressed_size: 0,
                            last_modified: None, // 暗黙ディレクトリ: 日時不明
                        })
                    }
                } else {
                    Some(ArchiveEntry {
                        name: relative_path.to_string(),
                        path: full_path,
                        is_dir: is_dir_entry,
                        size,
                        compressed_size: 0,
                        last_modified, // 直下エントリ: ヘッダの日時を使用
                    })
                }
            })
            // 重複排除: 明示的ディレクトリの last_modified で暗黙エントリを補完
            .fold(
                (HashMap::<String, usize>::new(), Vec::<ArchiveEntry>::new()),
                |(mut seen, mut acc), entry| {
                    if let Some(&pos) = seen.get(&entry.name) {
                        if acc[pos].last_modified.is_none() && entry.last_modified.is_some() {
                            acc[pos].last_modified = entry.last_modified;
                        }
                    } else {
                        seen.insert(entry.name.clone(), acc.len());
                        acc.push(entry);
                    }
                    (seen, acc)
                },
            )
            .1;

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
        // ルートは書庫を開かずに「在る」と答える（`ArchiveProvider::exists` の契約）。
        let path_str = normalize_path(&entry_path.to_string_lossy());
        if path_str.is_empty() {
            return Ok(true);
        }

        let (unrar, archive) = self.open_for_listing(archive_path)?;

        let dir_prefix = format!("{}/", path_str);

        for result in archive {
            let header = result.map_err(|e| classify(e, archive_path))?;
            let name = normalize_path(&header.filename.to_string_lossy());
            if name == path_str || name.starts_with(&dir_prefix) {
                return Ok(true);
            }
        }

        drop(unrar);
        // 「確かに無い」と答える前に、切断以降に在ったかもしれない可能性を消す（#2150）。
        ensure_not_truncated(archive_path, cancel)?;
        Ok(false)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, None, cancel)
    }

    /// **先頭だけの取り出しには対応できない**（#1091）。unrar は展開結果を `Vec<u8>` で一括に
    /// しか返さず、データコールバックから途中中断する手段も公開していない。
    ///
    /// 代わりにヘッダー申告の展開サイズで事前に打ち切る。RAR ではこれが健全な上限になる:
    /// libunrar は `Unpack::UnpWriteData` で申告サイズ（`DestUnpSize`）を超える出力を
    /// クランプするため（`unrar_sys` 同梱の `vendor/unrar/unpack50.cpp`）、**実際に吐かれる
    /// バイト数が申告値を上回ることはない**。zip のように「申告が嘘でも読み切る」形とは違う。
    ///
    /// 上限を超えるエントリはエラーになる（呼び出し側はフォールバックする）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, Some(limit), cancel)
    }

    /// 書庫を 1 パスで走査して、要るエントリだけを読む（#2640）。
    ///
    /// 既定実装（`read_entry_bounded` の繰り返し）はソリッド RAR で O(N²) になる。libunrar は
    /// ソリッド書庫の `RAR_SKIP` を出力なしの展開で処理する（vendor の `dll.cpp` `ProcessFile`）ので、
    /// 1 件読むたびに先頭から展開し直すことになる。ここは要るエントリを `read`、それ以外を `skip`
    /// して、書庫を通常 1 回だけ開く。
    ///
    /// **上限の扱いは `read_entry_bounded` と同じ**: 申告展開サイズが `limit` を超えるエントリは
    /// `read` せず [`AppError::ArchiveEntryTooLarge`] を届けて `skip` する。ソリッドの `skip` は
    /// 展開するが出力を溜めないので、メモリは上限内に収まる。
    ///
    /// 失敗の規則は 7z と揃える。書庫全体の失敗（開けない・ヘッダーが読めない・鍵・I/O・取り消し・
    /// `skip` の失敗）は未着の全添字へ届ける。**1 エントリの本文の破損（`ArchiveError`）はその要求に
    /// だけ届け**、書庫を開き直して残りを続ける——クレートの `read` は失敗するとカーソルごと
    /// 消費するので、同じ走査は続けられない。開き直しは毎回少なくとも 1 件を決着させるので、
    /// 回数は要求件数で抑えられる。ソリッドで壊れたエントリより後ろは、開き直した走査の `skip`
    /// がその破損で失敗するので全件へ届く（非ソリッドの `skip` はシークだけで本文を読まない）。
    ///
    /// **`on_entry` は [`UNRAR`] の錠を持ったまま呼ぶ**（書庫を開いている間に届けるため）。
    /// コールバックから rar の操作へ再入するとデッドロックする（`Mutex` は再入できない）し、
    /// 重い処理をすると無関係な rar の操作まで待たせる。届いた値は控えるだけにすること。
    fn read_entries_bounded(
        &self,
        archive_path: &Path,
        entry_paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        self.read_wanted_entries(archive_path, entry_paths, limit, cancel, on_entry);
    }
}

impl RarArchiveProvider {
    /// エントリ内容を読む。`limit` が `Some` なら、申告展開サイズが上限を超えるエントリは
    /// 読まずにエラーにする。
    fn read_entry_limited(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: Option<u64>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let path_str = normalize_path(&entry_path.to_string_lossy());

        let (unrar, mut cursor) = self.open_for_processing(archive_path)?;

        loop {
            let header = cursor
                .read_header()
                .map_err(|e| classify(e, archive_path))?;

            match header {
                None => break,
                Some(header) => {
                    let name = normalize_path(&header.entry().filename.to_string_lossy());
                    if name == path_str {
                        let unpacked_size = header.entry().unpacked_size;
                        if let Some(limit) = limit
                            && unpacked_size > limit
                        {
                            // 「上限超過」は型で伝える（#1094）。汎用の `ArchiveError` に混ぜると、
                            // 呼び出し側が超過を破損等と区別できず、用途ごとの文言へ変換できない。
                            log::debug!(
                                "rar entry {path_str} unpacks to {unpacked_size} bytes, over the {limit} byte limit; \
                                 the unrar crate cannot yield only the first bytes"
                            );
                            return Err(AppError::ArchiveEntryTooLarge(path_str));
                        }
                        let (data, _) = header.read().map_err(|e| classify(e, archive_path))?;
                        return Ok(data);
                    }
                    cursor = header.skip().map_err(|e| classify(e, archive_path))?;
                }
            }
        }

        drop(unrar);
        ensure_not_truncated(archive_path, cancel)?;
        Err(AppError::ArchiveError(
            format!("Entry not found: {path_str}").into(),
        ))
    }

    /// [`ArchiveProvider::read_entries_bounded`] の実体（#2640）。規則はそちらの doc。
    ///
    /// 同じ名前のエントリが書庫に複数あれば先勝ち（`read_entry_limited` と同じ）。同じパスの
    /// 要求が複数あれば、どの添字にも同じ内容を届ける。
    fn read_wanted_entries(
        &self,
        archive_path: &Path,
        entry_paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        use std::sync::atomic::Ordering;

        if entry_paths.is_empty() {
            return;
        }
        let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        let mut delivered = vec![false; entry_paths.len()];
        let all: Vec<usize> = (0..entry_paths.len()).collect();

        // 正規化名 -> 要求添字。決着した名前は取り除くので、残りが「まだ探している名前」。
        let mut wanted: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, entry_path) in entry_paths.iter().enumerate() {
            wanted
                .entry(normalize_path(&entry_path.to_string_lossy()))
                .or_default()
                .push(i);
        }

        loop {
            if is_cancelled() {
                fail_undelivered(on_entry, &mut delivered, &all, AppError::OperationCancelled);
                return;
            }
            let (unrar, mut cursor) = match self.open_for_processing(archive_path) {
                Ok(opened) => opened,
                Err(e) => {
                    fail_undelivered(on_entry, &mut delivered, &all, e);
                    return;
                }
            };

            // 走査を終えたら `false`、1 エントリの破損で開き直すなら `true`。どの `break` でも
            // 書庫（`cursor`）は閉じ終えている——錠（`unrar`）より先に閉じるため。
            let reopen = loop {
                if wanted.is_empty() {
                    drop(cursor);
                    break false;
                }
                if is_cancelled() {
                    drop(cursor);
                    drop(unrar);
                    fail_undelivered(on_entry, &mut delivered, &all, AppError::OperationCancelled);
                    return;
                }
                let header = match cursor.read_header() {
                    Ok(Some(header)) => header,
                    Ok(None) => break false,
                    Err(e) => {
                        drop(unrar);
                        let error = classify(e, archive_path);
                        fail_undelivered(on_entry, &mut delivered, &all, error);
                        return;
                    }
                };
                let name = normalize_path(&header.entry().filename.to_string_lossy());
                let Some(indices) = wanted.remove(&name) else {
                    match skip_entry(header) {
                        Ok(next) => cursor = next,
                        Err(e) => {
                            drop(unrar);
                            let error = classify(e, archive_path);
                            fail_undelivered(on_entry, &mut delivered, &all, error);
                            return;
                        }
                    }
                    continue;
                };

                let unpacked_size = header.entry().unpacked_size;
                if unpacked_size > limit {
                    log::debug!(
                        "rar entry {name} unpacks to {unpacked_size} bytes, over the {limit} byte limit; \
                         the unrar crate cannot yield only the first bytes"
                    );
                    for &i in &indices {
                        on_entry(i, Err(AppError::ArchiveEntryTooLarge(name.clone())));
                        delivered[i] = true;
                    }
                    // 残りの要求が無ければ skip しない。ソリッドの skip は本文を展開するので、上限超過の
                    // 巨大なエントリ 1 件のために全体の展開を待ち、その間 `UNRAR` を握ることになる
                    // （1 件読みの `read_entry_limited` はヘッダー判定で即座に返していた。PR#2736 P2）。
                    if wanted.is_empty() {
                        drop(header);
                        break false;
                    }
                    match skip_entry(header) {
                        Ok(next) => cursor = next,
                        Err(e) => {
                            drop(unrar);
                            let error = classify(e, archive_path);
                            fail_undelivered(on_entry, &mut delivered, &all, error);
                            return;
                        }
                    }
                    continue;
                }

                match header.read() {
                    Ok((data, next)) => {
                        let (last, rest) = indices.split_last().expect("indices is never empty");
                        for &i in rest {
                            on_entry(i, Ok(data.clone()));
                            delivered[i] = true;
                        }
                        on_entry(*last, Ok(data));
                        delivered[*last] = true;
                        cursor = next;
                    }
                    Err(e) => {
                        let error = classify(e, archive_path);
                        // 本文の破損だけをこの要求に閉じる。鍵・I/O は他のエントリでも同じなので全件へ。
                        if !matches!(error, AppError::ArchiveError(_)) {
                            drop(unrar);
                            fail_undelivered(on_entry, &mut delivered, &all, error);
                            return;
                        }
                        fail_undelivered(on_entry, &mut delivered, &indices, error);
                        // 壊れた件が最後の要求なら開き直さない（NAS では開くだけで待たされる）。
                        break !wanted.is_empty();
                    }
                }
            };
            drop(unrar);

            if reopen {
                continue;
            }
            if wanted.is_empty() {
                return;
            }
            // 「見つからない」と答える前に、切断以降に在ったかもしれない可能性を消す（#2150）。
            if let Err(e) = ensure_not_truncated(archive_path, cancel) {
                fail_undelivered(on_entry, &mut delivered, &all, e);
                return;
            }
            for (name, indices) in wanted {
                for i in indices {
                    on_entry(
                        i,
                        Err(AppError::ArchiveError(
                            format!("Entry not found: {name}").into(),
                        )),
                    );
                }
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::error::ErrorDetail;
    use std::path::PathBuf;

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    /// RAR は「先頭だけ取り出す」ができないので、上限を超えるエントリは**読まずにエラー**に
    /// する（#1091）。呼び出し側はこれを受けて従来経路へフォールバックする。
    ///
    /// 上限内のエントリは従来どおり読める。
    #[test]
    fn bounded_read_rejects_entries_over_the_limit() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider::default();

        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("hello.txt"), 1 << 20, None)
            .expect("上限内のエントリは読めるべき");
        assert!(!whole.is_empty());

        assert!(
            provider
                .read_entry_bounded(&archive_path, Path::new("hello.txt"), 1, None)
                .is_err(),
            "上限を超えるエントリは展開せずエラーにすべき"
        );
    }

    /// RAR の MS-DOS 日時は現地時刻として解釈する（#1154）。
    ///
    /// ZIP / CAB / LZH と違い、`unrar`（libunrar）の `file_time` は**格納された絶対時刻を
    /// 実行環境の現地時刻へ変換した** MS-DOS ビット列で、ビット列自体がタイムゾーンに依存する
    /// （`tests/fixtures/test.rar` の `hello.txt` は JST で 09:00、UTC で 00:00）。これを現地
    /// 時刻として解釈することで、**どのタイムゾーンでも格納された絶対時刻が復元される**。
    ///
    /// したがって壁時計はタイムゾーンで変わり検証に使えない。**絶対時刻**で検証する
    /// （#1171: 壁時計 `1985-01-01 09:00:00` を決め打ちしていたため CI（UTC）で落ちていた）。
    #[test]
    fn list_entries_restores_the_stored_instant_from_local_dos_time() {
        let entry = RarArchiveProvider::default()
            .list_entries(&fixture_path("test.rar"), None)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "hello.txt")
            .expect("エントリが見つからない");

        let utc: chrono::DateTime<chrono::Utc> =
            entry.last_modified.expect("更新日時が無い").into();
        assert_eq!(
            utc.format("%Y-%m-%d %H:%M:%S").to_string(),
            "1985-01-01 00:00:00"
        );
    }

    #[test]
    fn test_rar_provider_integration() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider::default();

        // list_entries
        let entries = provider
            .list_entries(&archive_path, None)
            .expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(entries.iter().any(|e| e.name == "folder" && e.is_dir));
        assert!(
            entries
                .iter()
                .any(|e| e.name == "folder/inner.txt" && !e.is_dir)
        );

        // exists
        assert!(
            provider
                .exists(&archive_path, Path::new("hello.txt"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder/inner.txt"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&archive_path, Path::new("nonexistent"), None)
                .unwrap()
        );

        // list_directory (root)
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list root");
        assert!(root.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(root.iter().any(|e| e.name == "folder" && e.is_dir));
        assert_eq!(root.len(), 2);

        // list_directory (subfolder)
        let sub = provider
            .list_directory(&archive_path, Path::new("folder"), None)
            .expect("list folder");
        assert!(sub.iter().any(|e| e.name == "inner.txt" && !e.is_dir));
        assert_eq!(sub.len(), 1);

        // read_entry
        //
        // このブロックは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
        // アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
        // の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#1230）。
        let content = provider
            .read_entry(&archive_path, Path::new("hello.txt"), None)
            .expect("read hello.txt");
        assert_eq!(content, b"Hello World");

        let inner = provider
            .read_entry(&archive_path, Path::new("folder/inner.txt"), None)
            .expect("read folder/inner.txt");
        assert_eq!(inner, b"Inner");
    }

    #[test]
    fn test_rar_provider_last_modified_in_list_directory() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider::default();

        let entries = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list_directory failed");

        let dir_entry = entries.iter().find(|e| e.name == "folder").unwrap();
        assert!(
            dir_entry.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file_entry = entries.iter().find(|e| e.name == "hello.txt").unwrap();
        assert!(
            file_entry.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }

    #[test]
    fn test_rar_provider_implicit_directories() {
        let archive_path = fixture_path("implicit_dirs.rar");
        let provider = RarArchiveProvider::default();

        // exists
        assert!(
            provider
                .exists(&archive_path, Path::new("a"), None)
                .unwrap(),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("a/b"), None)
                .unwrap(),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("a/b/c.txt"), None)
                .unwrap()
        );

        // list_directory - root
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "a");
        assert!(root[0].is_dir);

        // list_directory - a
        let a = provider
            .list_directory(&archive_path, Path::new("a"), None)
            .unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "b");
        assert!(a[0].is_dir);

        // list_directory - a/b
        let ab = provider
            .list_directory(&archive_path, Path::new("a/b"), None)
            .unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].name, "c.txt");
        assert!(!ab[0].is_dir);
    }

    /// **ルートは書庫を開かずに「在る」と答える**（`ArchiveProvider::exists` の契約。PR#2137
    /// レビュー P2）。開けない書庫でもルートは `Ok(true)`、子パスは `Err`。
    /// ルート判定を `open_for_listing` の後ろへ戻す変異で落ちる。
    #[test]
    fn the_root_exists_without_opening_the_archive() {
        let provider = RarArchiveProvider::default();
        let missing = Path::new("C:/nonexistent/archive.rar");
        assert!(
            provider.exists(missing, Path::new(""), None).unwrap(),
            "ルートは開かずに在ると答えるべき"
        );
        assert!(
            provider
                .exists(missing, Path::new("hello.txt"), None)
                .is_err(),
            "子パスは開こうとして失敗するべき"
        );
    }

    /// **開けない書庫は `ArchiveError` ではなく `Io` として返る**（#2141）。`unrar` は
    /// `ArchiveSource` を通らないので `SourceFailure` の記録は無く、`UnrarError::code`（`EOpen`）
    /// だけが手掛かり。`classify` を `ArchiveError(e.to_string())` に戻す変異で落ちる。
    /// 4 経路（`open_for_listing` ×3 と `open_for_processing`）をまとめて見る。
    #[test]
    fn opening_a_missing_archive_is_reported_as_io() {
        let provider = RarArchiveProvider::default();
        let missing = Path::new("C:/nonexistent/archive.rar");
        let child = Path::new("hello.txt");
        let attempts: [(&str, Result<(), AppError>); 4] = [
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
        ];
        for (label, result) in attempts {
            let err = result.expect_err(&format!("{label}: 存在しない書庫で成功した"));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error().is_none()),
                "{label}: Io 以外で戻った: {err:?}"
            );
        }
    }

    /// 対照: **rar でないファイルは `ArchiveError`のまま**（`BadArchive`）。開く失敗を一律
    /// `Io` にする変異で落ちる。
    #[test]
    fn a_non_rar_file_is_still_an_archive_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let not_rar = dir.path().join("plain.rar");
        std::fs::write(&not_rar, b"this is not a rar archive").expect("write");

        let err = RarArchiveProvider::default()
            .exists(&not_rar, Path::new("hello.txt"), None)
            .expect_err("rar でないファイルで成功した");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "ArchiveError 以外で戻った: {err:?}"
        );
    }

    /// **他スレッドの rar 操作の失敗が、こちらの「rar でない」に混ざらない**（#2451）。
    /// libunrar のエラー状態はプロセスに 1 つで、誤鍵の書庫を走査するスレッドが立てる
    /// `RARX_BADPWD` を、rar でないファイルを開いたスレッドが自分の結果として読む。錠が無いと
    /// 2000 回中数十回 `ArchivePasswordIncorrect` で返った（フル `--lib` で
    /// `a_non_rar_file_is_still_an_archive_error` が稀に落ちていた原因）。[`UNRAR`] を外す
    /// 変異で落ちる。
    ///
    /// 回数はこちらでなく**誤鍵側で決める**。こちらの回数を固定すると、錠が無いときは誤鍵側が
    /// 走り出す前に終わって重ならないことがある。誤鍵側が走り終えるまで開き続ければ、重なりは
    /// 錠の有無によらず保証される。
    #[test]
    fn a_concurrent_wrong_password_does_not_leak_into_another_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let not_rar = dir.path().join("plain.rar");
        std::fs::write(&not_rar, b"this is not a rar archive").expect("write");

        let hammers: Vec<_> = (0..2)
            .map(|_| {
                std::thread::spawn(|| {
                    let encrypted = fixture_path("rar5_encrypted_headers.rar");
                    let provider = provider_with_key(&encrypted, "wrong");
                    // 前提: 叩く側は `RARX_BADPWD` を立てる経路に乗っている（乗っていなければ
                    // 何も汚さず、錠が無くても緑になる）。
                    for _ in 0..100 {
                        assert!(
                            matches!(
                                provider.list_entries(&encrypted, None),
                                Err(AppError::ArchivePasswordIncorrect(_))
                            ),
                            "誤鍵の走査が BadPassword の経路を通っていない"
                        );
                    }
                })
            })
            .collect();

        let provider = RarArchiveProvider::default();
        let mut opens = 0;
        let mut leaked = Vec::new();
        while opens == 0 || !hammers.iter().all(|h| h.is_finished()) {
            opens += 1;
            match provider.exists(&not_rar, Path::new("hello.txt"), None) {
                Err(AppError::ArchiveError(_)) => {}
                other => leaked.push(other.expect_err("rar でないファイルで成功した")),
            }
        }
        for hammer in hammers {
            hammer.join().expect("hammer thread");
        }
        assert!(
            leaked.is_empty(),
            "{opens} 回中 {} 回 ArchiveError 以外: {:?}",
            leaked.len(),
            leaked.first()
        );
    }

    /// 対照: **走査中に壊れたヘッダーに当たれば `ArchiveError`**（`BadData@Read`）。fixture を
    /// 途中で切ると開くところまでは通り、2 件目のヘッダーで落ちる。走査側の `map_err` を
    /// 一律 `Io` にする変異で落ちる。
    #[test]
    fn a_damaged_header_while_walking_is_an_archive_error() {
        let whole = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let dir = tempfile::tempdir().expect("tempdir");
        let truncated = dir.path().join("truncated.rar");
        std::fs::write(&truncated, &whole[..whole.len() / 2]).expect("write");

        let provider = RarArchiveProvider::default();
        let err = provider
            .list_entries(&truncated, None)
            .expect_err("切れた書庫の走査が成功した");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "ArchiveError 以外で戻った: {err:?}"
        );
        // 前提: 開くところは通っている（開けなければ `Io` で上の assert が別の理由で落ちる）。
        assert!(
            provider
                .exists(&truncated, Path::new("hello.txt"), None)
                .expect("1 件目までは読める"),
            "1 件目の hello.txt は切る前に在る"
        );
    }

    /// `classify` の振り分けを `Code` 全 variant で固定する。`EClose` 等は実ファイルでは
    /// 作れない（読み口を差し替えられない）ので、ここが唯一の観測点。**`ERead` は書庫側
    /// （`RARX_FATAL`）も混じるので `ArchiveError` 側**（PR#2148 レビュー P2）。`ERead` を
    /// `Io` に足す変異で落ちる。
    ///
    /// 鍵の 2 つ（`MissingPassword` / `BadPassword`）は第 3 の分類（#2151）。`when` は見ない
    /// ——ヘッダー暗号化は `@Read`、ファイル暗号化は `@Process` で同じ code が立つので、
    /// `When` 3 種すべてで同じ答えになることも固定する。
    #[test]
    fn classify_maps_file_side_codes_to_io_password_codes_to_password_and_the_rest_to_archive_error()
     {
        use unrar::error::When;
        let io_side = [Code::EOpen, Code::EClose, Code::EWrite, Code::ECreate];
        let password_side = [
            (Code::MissingPassword, "required"),
            (Code::BadPassword, "incorrect"),
        ];
        let archive_side = [
            Code::ERead,
            Code::Success,
            Code::EndArchive,
            Code::NoMemory,
            Code::BadData,
            Code::BadArchive,
            Code::UnknownFormat,
            Code::SmallBuf,
            Code::Unknown,
            Code::EReference,
        ];
        let archive_path = Path::new(r"C:\data\secret.rar");
        for when in [When::Open, When::Read, When::Process] {
            for code in io_side {
                let err = classify(UnrarError::from(code, when), archive_path);
                assert!(matches!(err, AppError::Io(_)), "{code:?}@{when:?}: {err:?}");
            }
            for (code, expected) in password_side {
                let err = classify(UnrarError::from(code, when), archive_path);
                let actual = match &err {
                    AppError::ArchivePasswordRequired(name) if name == "secret.rar" => "required",
                    AppError::ArchivePasswordIncorrect(name) if name == "secret.rar" => "incorrect",
                    _ => "other",
                };
                assert_eq!(actual, expected, "{code:?}@{when:?}: {err:?}");
            }
            for code in archive_side {
                let err = classify(UnrarError::from(code, when), archive_path);
                assert!(
                    matches!(err, AppError::ArchiveError(_)),
                    "{code:?}@{when:?}: {err:?}"
                );
            }
        }
    }

    // ---- #2151: 暗号化書庫の鍵 ----
    //
    // fixture は `unrar` 0.5.8 クレート同梱 `data/` の複製（WinRAR が無い環境で作れないため。
    // #2150 の `rar5_single.rar` と同じ供給源）。どちらも `.gitignore` 1 件（18 B、
    // `target\nCargo.lock\n`）を持つ:
    //
    // - `rar5_encrypted_headers.rar` = `comment-hpw-password.rar`（RAR5、`-hp`、鍵 `password`）。
    //   ヘッダーごと暗号化されており、鍵が無いと一覧も出ない。
    // - `rar4_encrypted_files.rar` = `crypted.rar`（RAR4、`-p`、鍵 `unrar`）。ヘッダーは平文で
    //   一覧は通り、本文を読むときだけ鍵が要る。

    const RAR5_HEADERS_KEY: &str = "password";
    const RAR4_FILES_KEY: &str = "unrar";
    const ENCRYPTED_ENTRY: &str = ".gitignore";
    const ENCRYPTED_ENTRY_BODY: &[u8] = b"target\nCargo.lock\n";

    fn provider_with_key(archive_path: &Path, key: &str) -> RarArchiveProvider {
        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.to_path_buf()),
            Some(key.to_string()),
        );
        RarArchiveProvider::new(store)
    }

    /// **ヘッダー暗号化の rar は「鍵が要る」として返る。**
    ///
    /// 7z の `-mhe=on` と同じで一覧すら出せない形。`ArchiveError` に混ぜたままだと（#2141 の
    /// `classify` がそうだった）、`archive://` を開けなかった合流点が尋ねる経路に乗せられず、
    /// 「アーカイブエラー: Password for encrypted archive not specified」で終わる。
    /// ルートの `exists` は書庫を開かずに「在る」と答え、子パスは「分からない」＝`Err` で
    /// 上がる（#2127。ここで `Ok(false)` に畳むと `resolve` が `PathNotFound` へ潰す）。
    #[test]
    fn a_header_encrypted_rar_reports_that_a_password_is_required() {
        let archive_path = fixture_path("rar5_encrypted_headers.rar");
        let provider = RarArchiveProvider::default();

        let err = provider
            .list_entries(&archive_path, None)
            .expect_err("鍵なしで一覧できてしまった");
        assert!(
            matches!(&err, AppError::ArchivePasswordRequired(name) if name == "rar5_encrypted_headers.rar"),
            "ArchivePasswordRequired 以外で戻った: {err:?}"
        );
        assert!(matches!(
            provider.list_directory(&archive_path, Path::new(""), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));

        assert!(
            provider.exists(&archive_path, Path::new(""), None).unwrap(),
            "ルートが「無い」と答えると、鍵を尋ねる前に PathNotFound へ潰れる"
        );
        assert!(matches!(
            provider.exists(&archive_path, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
        assert!(matches!(
            provider.read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
    }

    /// **預かっている鍵があれば、一覧も中身も読める。** 鍵は `Archive::with_password`
    /// （`RARSetPassword`）で渡す。分類だけ直して受け渡しを忘れると、尋ねたのに渡す口が無く
    /// 同じ失敗を繰り返す（Issue が「分類と受け渡しは一緒に入れる」とした理由）。
    ///
    /// 預かりは書庫 1 つ単位——別の書庫の鍵は使わない。
    #[test]
    fn a_stored_password_opens_a_header_encrypted_rar() {
        let archive_path = fixture_path("rar5_encrypted_headers.rar");
        let provider = provider_with_key(&archive_path, RAR5_HEADERS_KEY);

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("預かっている鍵で一覧できるべき");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec![ENCRYPTED_ENTRY]
        );
        assert!(
            provider
                .exists(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
                .unwrap()
        );
        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
                .expect("預かっている鍵で読めるべき"),
            ENCRYPTED_ENTRY_BODY
        );

        // 同じ預かり所でも、鍵を預けていない別の書庫には効かない。
        let other = fixture_path("rar4_encrypted_files.rar");
        assert!(matches!(
            provider.read_entry(&other, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
    }

    /// **間違った鍵は「違う」として返る。** RAR5 はパスワード検証値を持つので、libunrar が
    /// `ERAR_BAD_PASSWORD` で区別してくれる。呼び出し側はこれで文言を出し分け、尋ね直す前に
    /// 預かりを捨てる（`open_archive_password`）。
    #[test]
    fn a_wrong_stored_password_reports_that_it_is_incorrect() {
        let archive_path = fixture_path("rar5_encrypted_headers.rar");
        let provider = provider_with_key(&archive_path, "wrong");

        let err = provider
            .list_entries(&archive_path, None)
            .expect_err("違う鍵で一覧できてしまった");
        assert!(
            matches!(&err, AppError::ArchivePasswordIncorrect(name) if name == "rar5_encrypted_headers.rar"),
            "ArchivePasswordIncorrect 以外で戻った: {err:?}"
        );
        assert!(matches!(
            provider.read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordIncorrect(_))
        ));
    }

    /// **ヘッダーが平文なら、鍵が無くても一覧は出る。** 本文を読むときだけ「鍵が要る」になり、
    /// 預ければ読める（展開モードの入口 `open_for_processing` にも鍵が届いている）。
    ///
    /// 「rar は鍵が無いと何も見えない」と一般化しないための境界。この形は一覧が通るので
    /// 鍵を尋ねる合流点に届かず、rar は展開対象外なので鍵を入れる導線が無い（docs に明記）。
    #[test]
    fn a_file_only_encrypted_rar_still_lists_its_entries() {
        let archive_path = fixture_path("rar4_encrypted_files.rar");
        let provider = RarArchiveProvider::default();

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("ヘッダーが平文なら鍵なしで一覧できるべき");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec![ENCRYPTED_ENTRY]
        );
        assert!(
            provider
                .exists(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
                .unwrap()
        );
        assert!(matches!(
            provider.read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));

        let provider = provider_with_key(&archive_path, RAR4_FILES_KEY);
        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
                .expect("預かっている鍵で読めるべき"),
            ENCRYPTED_ENTRY_BODY
        );
    }

    /// **RAR4 のファイル暗号化に誤鍵を渡した失敗は書庫側（`ArchiveError`）のまま。**
    ///
    /// RAR4 はパスワード検証値を持たず、誤鍵は復号結果の CRC 不一致＝`ERAR_BAD_DATA` にしか
    /// ならない。壊れた書庫と区別できないので「パスワードが違います」にしない——#1397 の
    /// 「正しい鍵で壊れた書庫を鍵のせいにすると同じ鍵を入れ続ける限り終わらない」の規則。
    /// `BadData` を `ArchivePasswordIncorrect` へ読み替える変更で落ちる。
    #[test]
    fn a_wrong_key_on_a_rar4_file_only_archive_reads_as_damage() {
        let archive_path = fixture_path("rar4_encrypted_files.rar");
        let provider = provider_with_key(&archive_path, "wrong");

        let err = provider
            .read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
            .expect_err("違う鍵で読めてしまった");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "RAR4 の誤鍵は破損と区別できないので ArchiveError のまま: {err:?}"
        );
    }

    /// **ACP に表せない文字を含む鍵は「違う」として返り、UI が預かりを捨てて尋ね直せる**
    /// （PR#2176 レビュー P2）。
    ///
    /// `RARSetPassword(char*)` は libunrar 側で `CP_ACP` として読まれるので、絵文字のように
    /// ACP に無い文字は渡しようがない。best-fit で似た文字に落とすと黙って別の鍵になる。
    /// `ArchiveError` にすると UI の破棄経路（`open_archive_password` は
    /// `ArchivePasswordIncorrect` のときだけ捨てる）に乗らず、打ち間違えた値がその書庫に
    /// セッション中ずっと貼り付いて正しい鍵を入れ直せない。
    ///
    /// 材料は **RAR4 のファイル暗号化**にする——RAR5 ヘッダー暗号化だと、UTF-8 のまま渡す変異でも
    /// libunrar の `BadPassword` → `Incorrect` になって見分けが付かない。RAR4 は誤鍵が `BadData`
    /// （`ArchiveError`）なので、`Incorrect` で戻るのは変換の段で止めたときだけ。ACP が UTF-8
    /// （65001）の環境では表せない文字が無いので、この境界は現れない（`encode` の単体テストが
    /// 変換そのものを固定している）。
    #[test]
    fn a_key_the_system_code_page_cannot_carry_is_reported_as_incorrect_so_the_ui_discards_it() {
        let acp = unsafe { windows::Win32::Globalization::GetACP() };
        if acp == crate::infrastructure::code_page::CP_UTF8 {
            return;
        }
        let archive_path = fixture_path("rar4_encrypted_files.rar");
        let provider = provider_with_key(&archive_path, "pass\u{1F511}word");

        let err = provider
            .read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
            .expect_err("表せない鍵で読めてしまった");
        assert!(
            matches!(&err, AppError::ArchivePasswordIncorrect(name) if name == "rar4_encrypted_files.rar"),
            "ArchivePasswordIncorrect 以外で戻った: {err:?}"
        );
        // ヘッダー暗号化でも同じ段で止まる（一覧の入口）。
        let header_encrypted = fixture_path("rar5_encrypted_headers.rar");
        let provider = provider_with_key(&header_encrypted, "pass\u{1F511}word");
        assert!(matches!(
            provider.list_entries(&header_encrypted, None),
            Err(AppError::ArchivePasswordIncorrect(_))
        ));
    }

    // ---- #2150: 本文の途中で切れた書庫 ----
    //
    // `test.rar`（RAR4、170 B）のブロック配置:
    //   0x00 marker / 0x07 main / 0x14 hello.txt header（本文 0x3d..0x48）/ 0x48 folder /
    //   0x6e folder/inner.txt header（本文 0x9e..0xa3）/ 0xa3 ENDARC（..0xaa）
    // `rar5_single.rar`（RAR5、100 B。unrar 0.5.8 クレート同梱 `data/solid.rar` の複製）:
    //   0x00 marker / 0x08 main / 0x17 .gitignore header（本文 0x3c..0x5c）/ 0x5c ENDARC（..0x64）

    fn truncated_copy(dir: &Path, name: &str, len: usize) -> PathBuf {
        let whole = std::fs::read(fixture_path(name)).expect("fixture");
        let path = dir.join(format!("{}-{len}.rar", name.trim_end_matches(".rar")));
        std::fs::write(&path, &whole[..len]).expect("write");
        path
    }

    fn layout_of(bytes: &[u8]) -> Layout {
        walk_blocks(&mut std::io::Cursor::new(bytes), bytes.len() as u64).expect("walk")
    }

    /// `walk_blocks` は libunrar の `UnexpEndArcMsg` と同じ規則（`NextBlockPos > ArcSize`）を
    /// RAR4 で再現する。本文途中（0x42）・ヘッダー途中（0x55）・本文欠落（0x9e）・ENDARC 途中
    /// （0xa6）は `Truncated`、ブロック境界ちょうど（0x48 / 0xa3）は libunrar 同様に `Complete`。
    /// 境界判定を `>=` にする変異・ENDARC を要求する変異で落ちる。
    #[test]
    fn walk_blocks_reproduces_unrar_end_of_archive_rule_for_rar4() {
        let whole = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let truncated = |pos, end| Layout::Truncated {
            block_pos: pos,
            block_end: end,
        };
        let table = [
            (0x42, truncated(0x14, 0x48)),
            (0x48, Layout::Complete),
            (0x55, truncated(0x48, 0x6e)),
            (0x9e, truncated(0x6e, 0xa3)),
            (0xa0, truncated(0x6e, 0xa3)),
            (0xa3, Layout::Complete),
            (0xa6, truncated(0xa3, 0xaa)),
            (whole.len(), Layout::Complete),
        ];
        for (len, expected) in table {
            assert_eq!(layout_of(&whole[..len]), expected, "cut at {len:#x}");
        }
    }

    /// 同じ規則を RAR5 で。`vint DataSize` を読まない変異（本文欠落 0x3c が `Complete` になる）・
    /// 先頭 7 バイト未満を `Complete` にする変異（ENDARC 途中 0x60）で落ちる。
    #[test]
    fn walk_blocks_reproduces_unrar_end_of_archive_rule_for_rar5() {
        let whole = std::fs::read(fixture_path("rar5_single.rar")).expect("fixture");
        let truncated = |pos, end| Layout::Truncated {
            block_pos: pos,
            block_end: end,
        };
        let table = [
            (0x25, truncated(0x17, 0x5c)),
            (0x3c, truncated(0x17, 0x5c)),
            (0x50, truncated(0x17, 0x5c)),
            (0x5c, Layout::Complete),
            (0x60, truncated(0x5c, 0x63)),
            (whole.len(), Layout::Complete),
        ];
        for (len, expected) in table {
            assert_eq!(layout_of(&whole[..len]), expected, "cut at {len:#x}");
        }
    }

    /// RAR4 の `LHD_LARGE` は本文サイズの上位 32 bit を属性の後ろに置く。上位を無視する変異では
    /// `block_end` が `1 << 32` 小さくなって落ちる。
    #[test]
    fn walk_blocks_counts_the_high_pack_size_of_large_rar4_entries() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RAR4_MARKER);
        // main header: CRC / 0x73 / flags 0 / size 13 / 6 bytes
        bytes.extend_from_slice(&[0, 0, 0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0]);
        let file_pos = bytes.len() as u64;
        // file header: CRC / 0x74 / flags LHD_LARGE / size 41 / pack 11 / unp 11 / os / crc /
        // time / ver / method / name size 1 / attr / HIGH_PACK 1 / HIGH_UNP 0 / name "a"
        let mut header = vec![0, 0, 0x74, 0x00, 0x01, 41, 0];
        header.extend_from_slice(&11u32.to_le_bytes());
        header.extend_from_slice(&11u32.to_le_bytes());
        header.push(2);
        header.extend_from_slice(&[0; 4]);
        header.extend_from_slice(&[0; 4]);
        header.push(0x14);
        header.push(0x30);
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&[0; 4]);
        assert_eq!(header.len(), 32, "HIGH_PACK_SIZE はオフセット 32");
        header.extend_from_slice(&1u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.push(b'a');
        assert_eq!(header.len(), 41);
        bytes.extend_from_slice(&header);

        assert_eq!(
            layout_of(&bytes),
            Layout::Truncated {
                block_pos: file_pos,
                block_end: file_pos + 41 + (1u64 << 32) + 11,
            }
        );
    }

    /// RAR4 の `LONG_BLOCK`（0x8000）を本文サイズとして足すのは libunrar の `default` 分岐に落ちる
    /// 種別だけ。main header のオフセット 7 は `PosAV` なので、そこを本文サイズと読む変異では
    /// ENDARC までしか無い書庫が `Truncated` になって落ちる（libunrar が受け入れる書庫を
    /// 偽陽性にしない、の固定）。
    #[test]
    fn walk_blocks_ignores_long_block_on_headers_unrar_handles_specially() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RAR4_MARKER);
        // main header: CRC / 0x73 / flags LONG_BLOCK / size 13 / HighPosAV / PosAV = 0xffffffff
        bytes.extend_from_slice(&[0, 0, 0x73, 0x00, 0x80, 13, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        // ENDARC: CRC / 0x7b / flags LONG_BLOCK / size 7
        bytes.extend_from_slice(&[0, 0, 0x7b, 0x00, 0x80, 7, 0]);
        assert_eq!(layout_of(&bytes), Layout::Complete);
    }

    /// 暗号化ヘッダー（RAR4 main header の `MHD_PASSWORD`、RAR5 の暗号化ヘッダー type 4）は
    /// 以降のヘッダーを読めないので判定しない。暗号化を無視して読み進める変異では、後続の
    /// 暗号文をヘッダーとして解釈して `Truncated` を返しうるので落ちる。
    #[test]
    fn walk_blocks_does_not_judge_encrypted_headers() {
        let mut rar4 = Vec::new();
        rar4.extend_from_slice(&RAR4_MARKER);
        rar4.extend_from_slice(&[0, 0, 0x73, 0x80, 0x00, 13, 0, 0, 0, 0, 0, 0, 0]);
        rar4.extend_from_slice(&[0xff; 24]); // 暗号化されたヘッダーの代役
        assert_eq!(
            layout_of(&rar4),
            Layout::Unverifiable("rar4 encrypted headers")
        );

        let mut rar5 = Vec::new();
        rar5.extend_from_slice(&RAR5_MARKER);
        // CRC / size 4 / type 4 (crypt) / flags 0 / version 0 / enc flags 0 、続きは暗号文
        rar5.extend_from_slice(&[0, 0, 0, 0, 4, 4, 0, 0, 0]);
        rar5.extend_from_slice(&[0xff; 24]);
        assert_eq!(
            layout_of(&rar5),
            Layout::Unverifiable("rar5 encrypted headers")
        );

        assert_eq!(
            layout_of(b"this is not a rar archive"),
            Layout::Unverifiable("unknown signature")
        );
    }

    /// **本文の途中で切れた書庫は部分一覧を `Ok` にしない**（#2150）。libunrar は `hello.txt` の
    /// 本文途中で終わる書庫を `ERAR_END_ARCHIVE` で正常終了させるので、切断以降の
    /// `folder/inner.txt` が `Ok(false)`（「確かに無い」）に化けていた。`ensure_not_truncated`
    /// の呼び出しをどれか 1 本外すと、その経路が落ちる。見つかった側の `exists("hello.txt")` は
    /// 書庫を再度開かずに `Ok(true)` のまま。
    #[test]
    fn a_body_truncated_rar_is_an_archive_error_not_a_partial_listing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let truncated = truncated_copy(dir.path(), "test.rar", 0x42);
        let provider = RarArchiveProvider::default();

        let err = provider
            .list_entries(&truncated, None)
            .expect_err("list_entries: 部分一覧が Ok で返った");
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");

        let err = provider
            .list_directory(&truncated, Path::new(""), None)
            .expect_err("list_directory: 部分一覧が Ok で返った");
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");

        let err = provider
            .exists(&truncated, Path::new("folder/inner.txt"), None)
            .expect_err("exists: 切断以降のエントリが Ok(false) になった");
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");

        let err = provider
            .read_entry(&truncated, Path::new("folder/inner.txt"), None)
            .expect_err("read_entry: 切断以降のエントリで成功した");
        assert!(
            matches!(&err, AppError::ArchiveError(ErrorDetail::Raw(m)) if m.contains("truncated")),
            "not found でなく truncated と言うべき: {err:?}"
        );

        assert!(
            provider
                .exists(&truncated, Path::new("hello.txt"), None)
                .expect("切断より前のエントリは在る"),
            "hello.txt のヘッダーは切る前に在る"
        );
    }

    /// RAR5 でも同じ。ファイルヘッダーの途中（0x25）と ENDARC の途中（0x60）で切れた書庫は
    /// libunrar が `BadData` すら出さずに正常終了する（`ReadHeader50` は CRC より先に
    /// `UnexpEndArcMsg` で返す）ので、ここが唯一の観測点。
    #[test]
    fn a_body_truncated_rar5_is_an_archive_error() {
        let provider = RarArchiveProvider::default();
        let whole = provider
            .list_entries(&fixture_path("rar5_single.rar"), None)
            .expect("無傷の RAR5 は読める");
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].name, ".gitignore");

        let dir = tempfile::tempdir().expect("tempdir");
        for len in [0x25, 0x50, 0x60] {
            let truncated = truncated_copy(dir.path(), "rar5_single.rar", len);
            let err = provider
                .list_entries(&truncated, None)
                .err()
                .unwrap_or_else(|| {
                    panic!("cut at {len:#x}: list_entries が部分一覧を Ok で返した")
                });
            assert!(
                matches!(err, AppError::ArchiveError(_)),
                "cut at {len:#x}: {err:?}"
            );
            let err = provider
                .exists(&truncated, Path::new("missing"), None)
                .err()
                .unwrap_or_else(|| panic!("cut at {len:#x}: exists が Ok(false) を返した"));
            assert!(
                matches!(err, AppError::ArchiveError(_)),
                "cut at {len:#x}: {err:?}"
            );
        }
    }

    /// **限界の固定**: ブロック境界ちょうどで切れた書庫（ENDARC だけ欠けた形）は libunrar が
    /// RAR 1.5 の ENDARC 無し書庫と区別しないので、こちらも受け入れる。ENDARC を要求する変異で
    /// 落ちる。
    #[test]
    fn a_rar_cut_exactly_at_a_block_boundary_is_still_accepted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cut = truncated_copy(dir.path(), "test.rar", 0xa3);
        let provider = RarArchiveProvider::default();
        let entries = provider
            .list_entries(&cut, None)
            .expect("境界ちょうどの書庫は読める");
        assert_eq!(entries.len(), 3);
        assert!(
            !provider
                .exists(&cut, Path::new("nonexistent"), None)
                .expect("境界ちょうどの書庫は確かに無いと答えられる")
        );
    }

    // ---- #2122: 切断検出（`ensure_not_truncated`）の読み口は `ArchiveSource` ----

    /// **読み口の失敗を `ArchiveError` に潰す／`Unverifiable` に倒す変異で落ちる**。
    /// `ensure_not_truncated_in` は `walk_blocks` の `io::Error` をそのまま `Io` へ包むので、
    /// `ArchiveSource` が再開を使い切って返す最後の失敗の `raw_os_error` がそのまま出る。
    /// 外側の `ensure_not_truncated` が素の `File::open` に戻る変異はここでは捕まらない——
    /// それを止めるのは `tests/archive_source_open_scan_test.rs`。
    #[test]
    fn a_source_failure_during_the_truncation_check_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let bytes = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let code = ERROR_UNEXP_NET_ERR.0 as i32;
        let script = Script::new(bytes.clone());
        // MAX_RETRIES (3) を超える回数——再開し続けても最後には諦める。
        for _ in 0..10 {
            script.schedule_read_failure(0, code);
        }
        let mut source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open は成功する");

        let err = ensure_not_truncated_in(&mut source, bytes.len() as u64, Path::new("test.rar"))
            .expect_err("読み口が失敗し続けているのに判定できてしまった");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(code)),
            "Io ではなく別の分類で戻った: {err:?}"
        );
    }

    /// **一過性の失敗は開き直して再開すれば普通に判定できる**。
    ///
    /// `walk_blocks` はブロック境界へ `seek` して小さいヘッダーだけを読むので、本文中ほどの
    /// 位置に read は来ない——最初の read（先頭 8 バイトの signature 判定、位置 0）に予定する。
    #[test]
    fn a_transient_source_failure_during_the_truncation_check_is_retried() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let bytes = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let code = ERROR_UNEXP_NET_ERR.0 as i32;
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(0, code);
        let opens = script.opens.clone();
        let mut source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open は成功する");

        ensure_not_truncated_in(&mut source, bytes.len() as u64, Path::new("test.rar"))
            .expect("一過性の失敗は再開して判定できるべき");
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }

    // ---- #2640: 一括読み（read_entries_bounded） ----
    //
    // ソリッド・複数エントリの fixture は WinRAR が無い環境で作れないため、公開テストスイートから取得:
    //
    // - `rar5_solid_multi.rar` = libarchive `libarchive/test/test_read_format_rar5_multiple_files_solid.rar.uu`
    //   を uudecode したもの（BSD-2-Clause）。RAR5・ソリッド・`test1.bin`〜`test4.bin` の 4 件、
    //   各 4096 B で中身は互いに違う。
    // - `rar4_solid.rar` = rarfile `test/files/rar3-solid.rar`（ISC）。RAR4・ソリッド・`stest1.txt` /
    //   `stest2.txt` の 2 件、各 2048 B。2 件目の圧縮本文は 14 B で、1 件目を展開した状態からしか
    //   復号できない。

    thread_local! {
        /// このスレッドで `open_for_processing` が書庫を開いた回数（1 パスであることの観測点）。
        pub(super) static PROCESSING_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// このスレッドで一括読みが `skip_entry` を呼んだ回数（ソリッドでは本文の展開になる）。
        pub(super) static SKIPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// **残りの要求が無ければ、上限超過のエントリを skip しない**（PR#2736 P2）。ソリッドの skip は
    /// 本文を展開するので、巨大な 1 件のために全体の展開を待つことになる。後ろに要求が残るときだけ
    /// skip する（ソリッドの辞書を進める必要がある）。
    #[test]
    fn read_entries_bounded_does_not_skip_past_the_last_over_limit_entry() {
        let archive_path = fixture_path("rar5_solid_multi.rar");
        let provider = RarArchiveProvider::default();

        SKIPS.with(|n| n.set(0));
        let (results, _) = read_batch(&provider, &archive_path, &["test1.bin"], 4095, None);
        assert!(
            matches!(&results[0], Err(AppError::ArchiveEntryTooLarge(_))),
            "{:?}",
            results[0]
        );
        assert_eq!(
            SKIPS.with(|n| n.get()),
            0,
            "最後の要求を決着させた後に skip した"
        );

        SKIPS.with(|n| n.set(0));
        let (results, _) = read_batch(
            &provider,
            &archive_path,
            &["test1.bin", "test2.bin"],
            4095,
            None,
        );
        assert!(
            results
                .iter()
                .all(|r| matches!(r, Err(AppError::ArchiveEntryTooLarge(_))))
        );
        assert_eq!(
            SKIPS.with(|n| n.get()),
            1,
            "後ろに要求が残る test1 だけを skip するはず"
        );
    }

    type Delivered = Vec<Result<Vec<u8>, AppError>>;

    /// `read_entries_bounded` を呼び、**各添字にちょうど 1 回**届いたことを確かめて、添字順の結果と
    /// 書庫を開いた回数を返す。
    fn read_batch(
        provider: &RarArchiveProvider,
        archive_path: &Path,
        entries: &[&str],
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> (Delivered, usize) {
        let paths: Vec<&Path> = entries.iter().map(Path::new).collect();
        let mut slots: Vec<Option<Result<Vec<u8>, AppError>>> =
            (0..entries.len()).map(|_| None).collect();
        PROCESSING_OPENS.with(|n| n.set(0));
        provider.read_entries_bounded(archive_path, &paths, limit, cancel, &mut |i, r| {
            assert!(slots[i].is_none(), "添字 {i} に 2 回届いた");
            slots[i] = Some(r);
        });
        let opens = PROCESSING_OPENS.with(|n| n.get());
        let results = slots
            .into_iter()
            .enumerate()
            .map(|(i, r)| r.unwrap_or_else(|| panic!("添字 {i} に届かなかった")))
            .collect();
        (results, opens)
    }

    /// **ソリッド RAR5 の要るエントリを、書庫を 1 回開くだけで読む。** 要求順は書庫内の順と逆でも、
    /// 先頭の要らないエントリ（`test1.bin`）を飛ばしても、1 件ずつ読んだ値と一致する。
    ///
    /// 既定実装（1 件ずつ）だと開く回数は要求件数ぶん（3）になる。値の一致は、`skip` がソリッドの
    /// 展開状態を進めていなければ崩れる（後続の本文は先行エントリの辞書に依存する）。
    #[test]
    fn read_entries_bounded_reads_a_solid_rar5_in_one_pass() {
        let archive_path = fixture_path("rar5_solid_multi.rar");
        let provider = RarArchiveProvider::default();
        let wanted = ["test4.bin", "test2.bin", "test3.bin"];

        let (results, opens) = read_batch(&provider, &archive_path, &wanted, 1 << 20, None);

        assert_eq!(opens, 1, "書庫を開き直している（1 パスでない）");
        let mut seen = Vec::new();
        for (name, result) in wanted.iter().zip(results) {
            let data = result.unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let expected = provider
                .read_entry(&archive_path, Path::new(name), None)
                .expect("1 件読み");
            assert_eq!(data.len(), 4096, "{name}");
            assert_eq!(data, expected, "{name} の中身が 1 件読みと違う");
            assert!(
                !seen.contains(&data),
                "{name} が別エントリと同じ中身で届いた"
            );
            seen.push(data);
        }
    }

    /// RAR4 のソリッドでも、1 件目を飛ばして 2 件目だけを読める（2 件目の本文は 14 B で、
    /// 1 件目の展開状態が無いと復号できない）。
    #[test]
    fn read_entries_bounded_reads_a_solid_rar4_entry_after_a_skipped_one() {
        let archive_path = fixture_path("rar4_solid.rar");
        let provider = RarArchiveProvider::default();

        let (mut results, opens) =
            read_batch(&provider, &archive_path, &["stest2.txt"], 1 << 20, None);

        assert_eq!(opens, 1);
        let data = results.remove(0).expect("stest2.txt");
        assert_eq!(data.len(), 2048);
        assert_eq!(
            data,
            provider
                .read_entry(&archive_path, Path::new("stest2.txt"), None)
                .expect("1 件読み")
        );
    }

    /// **上限は一括読みでも保つ。** 申告展開サイズが `limit` を超えるエントリは読まずに
    /// `ArchiveEntryTooLarge`（`read_entry_bounded` と同じ型）、上限内の他のエントリは読める。
    /// ソリッドで超過エントリを飛ばしても走査は続く。
    #[test]
    fn read_entries_bounded_keeps_the_limit_per_entry() {
        let provider = RarArchiveProvider::default();

        let (results, opens) = read_batch(
            &provider,
            &fixture_path("test.rar"),
            &["hello.txt", "folder/inner.txt"],
            8,
            None,
        );
        assert_eq!(opens, 1);
        assert!(
            matches!(&results[0], Err(AppError::ArchiveEntryTooLarge(name)) if name == "hello.txt"),
            "11 B のエントリは上限 8 を超える: {:?}",
            results[0]
        );
        assert_eq!(results[1].as_deref().expect("inner.txt"), b"Inner");

        let (results, opens) = read_batch(
            &provider,
            &fixture_path("rar5_solid_multi.rar"),
            &["test1.bin", "test2.bin", "test4.bin"],
            4095,
            None,
        );
        assert_eq!(opens, 1);
        for r in &results {
            assert!(matches!(r, Err(AppError::ArchiveEntryTooLarge(_))), "{r:?}");
        }
    }

    /// 書庫に無いエントリは「見つからない」、同じパスの重複要求はどの添字にも同じ内容が届く。
    #[test]
    fn read_entries_bounded_reports_missing_entries_and_serves_duplicates() {
        let provider = RarArchiveProvider::default();

        let (results, opens) = read_batch(
            &provider,
            &fixture_path("test.rar"),
            &["hello.txt", "nope.txt", "hello.txt"],
            1 << 20,
            None,
        );

        assert_eq!(opens, 1);
        assert_eq!(results[0].as_deref().expect("hello.txt"), b"Hello World");
        assert!(
            matches!(&results[1], Err(AppError::ArchiveError(ErrorDetail::Raw(m))) if m.contains("not found")),
            "{:?}",
            results[1]
        );
        assert_eq!(
            results[2].as_deref().expect("hello.txt (重複)"),
            b"Hello World"
        );
    }

    /// 取り消し済みなら書庫を開かず、全添字へ `OperationCancelled`。
    #[test]
    fn read_entries_bounded_cancelled_delivers_cancelled_to_every_index() {
        let cancel = AtomicBool::new(true);
        let (results, opens) = read_batch(
            &RarArchiveProvider::default(),
            &fixture_path("rar5_solid_multi.rar"),
            &["test1.bin", "test2.bin"],
            1 << 20,
            Some(&cancel),
        );
        assert_eq!(opens, 0);
        for r in &results {
            assert!(matches!(r, Err(AppError::OperationCancelled)), "{r:?}");
        }
    }

    /// 書庫全体の失敗は全添字へ同じ分類で届く: 開けない書庫は `Io`、鍵の無いヘッダー暗号化書庫は
    /// `ArchivePasswordRequired`（尋ねる経路に乗る型のまま）。
    #[test]
    fn read_entries_bounded_whole_archive_failure_reaches_every_index_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (results, _) = read_batch(
            &RarArchiveProvider::default(),
            &dir.path().join("missing.rar"),
            &["a", "b"],
            1 << 20,
            None,
        );
        for r in &results {
            assert!(matches!(r, Err(AppError::Io(_))), "{r:?}");
        }

        let (results, _) = read_batch(
            &RarArchiveProvider::default(),
            &fixture_path("rar5_encrypted_headers.rar"),
            &[ENCRYPTED_ENTRY, "other"],
            1 << 20,
            None,
        );
        for r in &results {
            assert!(
                matches!(r, Err(AppError::ArchivePasswordRequired(_))),
                "{r:?}"
            );
        }
    }

    /// **非ソリッドで 1 件の本文が壊れていても、他の件は読める。** 壊れた件にだけ `ArchiveError` を
    /// 届け、書庫を開き直して残りを続ける（クレートの `read` は失敗でカーソルを消費する）。
    ///
    /// `test.rar` の `hello.txt` は無圧縮で、本文 `Hello World` がオフセット 61 にある。1 バイト
    /// 書き換えると CRC が合わなくなる。
    #[test]
    fn read_entries_bounded_damaged_entry_fails_only_itself() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut bytes = std::fs::read(fixture_path("test.rar")).expect("fixture");
        assert_eq!(&bytes[61..72], b"Hello World", "fixture の配置が変わった");
        bytes[61] = b'J';
        let damaged = dir.path().join("damaged.rar");
        std::fs::write(&damaged, &bytes).expect("write");

        let (results, opens) = read_batch(
            &RarArchiveProvider::default(),
            &damaged,
            &["hello.txt", "folder/inner.txt"],
            1 << 20,
            None,
        );

        assert!(
            matches!(&results[0], Err(AppError::ArchiveError(_))),
            "{:?}",
            results[0]
        );
        assert_eq!(results[1].as_deref().expect("inner.txt"), b"Inner");
        assert_eq!(opens, 2, "破損 1 件で 1 回だけ開き直すはず");

        // 壊れた件で要求がすべて決着したなら、開き直さない（書庫内の順で最後の要求が壊れた形）。
        let (results, opens) = read_batch(
            &RarArchiveProvider::default(),
            &damaged,
            &["hello.txt"],
            1 << 20,
            None,
        );
        assert!(
            matches!(&results[0], Err(AppError::ArchiveError(_))),
            "{:?}",
            results[0]
        );
        assert_eq!(opens, 1, "決着済みなのに書庫を開き直した");
    }

    /// **ソリッドで本文が壊れると、それより後ろの要求も失敗で届く**（誤った内容の `Ok` にならない）。
    ///
    /// 壊れた件には `read` の失敗が届き、開き直した走査ではその件の `skip` が同じ破損で失敗して
    /// 残りの全件へ届く——libunrar はソリッドの `RAR_SKIP` を展開して CRC を検査するため
    /// （vendor の `extract.cpp`）。libunrar の更新でこの検査が省かれると、後続は壊れた辞書から
    /// 展開した内容を `Ok` で受け取りうるので、ここで固定する。
    ///
    /// `rar5_solid_multi.rar` の `test2.bin` の圧縮本文はオフセット 489 から 25 B。
    #[test]
    fn read_entries_bounded_damaged_solid_entry_fails_the_entries_after_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut bytes = std::fs::read(fixture_path("rar5_solid_multi.rar")).expect("fixture");
        assert_eq!(
            bytes.len(),
            677,
            "fixture が変わった（オフセットを測り直すこと）"
        );
        bytes[489 + 10] ^= 0xFF;
        let damaged = dir.path().join("damaged_solid.rar");
        std::fs::write(&damaged, &bytes).expect("write");

        let (results, opens) = read_batch(
            &RarArchiveProvider::default(),
            &damaged,
            &["test2.bin", "test4.bin"],
            1 << 20,
            None,
        );

        for (name, r) in ["test2.bin", "test4.bin"].iter().zip(&results) {
            assert!(matches!(r, Err(AppError::ArchiveError(_))), "{name}: {r:?}");
        }
        assert_eq!(opens, 2, "破損 1 件で 1 回だけ開き直すはず");
    }

    /// 本文の途中で切れた書庫では、切断以降のエントリは「見つからない」でなく切断として返る
    /// （#2150 の `ensure_not_truncated` を一括読みでも通す）。
    #[test]
    fn read_entries_bounded_reports_truncation_instead_of_not_found() {
        let dir = tempfile::tempdir().expect("tempdir");
        let truncated = truncated_copy(dir.path(), "test.rar", 0x42);

        let (results, _) = read_batch(
            &RarArchiveProvider::default(),
            &truncated,
            &["folder/inner.txt"],
            1 << 20,
            None,
        );

        assert!(
            matches!(&results[0], Err(AppError::ArchiveError(ErrorDetail::Raw(m))) if m.contains("truncated")),
            "not found でなく truncated と言うべき: {:?}",
            results[0]
        );
    }
}
