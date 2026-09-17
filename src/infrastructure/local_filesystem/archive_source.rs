//! 書庫ファイルの読み口（#2074）。
//!
//! 展開・検証（`archive.rs`）はこれまで `std::fs::File` を直接 `zip::ZipArchive` や
//! `sevenz_rust2::ArchiveReader` へ渡していた。NAS（SMB）上の書庫を読むと、途中の
//! `File::read` が **os error 59 (ERROR_UNEXP_NET_ERR)** を返すことがある（開発機の
//! Buffalo NAS で実測。std はこれを `ErrorKind::Uncategorized` に落とすので、種類だけでは
//! 「書庫が壊れている」のか「ネットワークが一過性に切れた」のかを区別できない）。
//!
//! `File` を直接渡すと2つの問題が生まれる。
//!
//! 1. **出所で分類できない。** 検証側（`drain_for_verification`）は `io::ErrorKind` の
//!    許可リストで環境要因を判定しているが、`Uncategorized` はそこに乗らず「書庫が壊れて
//!    いる」と誤診する。
//! 2. **再開できない。** 同じ NAS で `reopen` + `seek` すると全件読めることを実測済みで、
//!    一過性のネットワークエラーは切断ではなく瞬断に近い。にもかかわらず `File` は失敗した
//!    ハンドルをそのまま使い続けるしかない。
//!
//! [`ArchiveSource`] はこの2点を1つの読み口へ集約する。失敗の出所は [`SourceFailure`] で
//! 呼び出し側へ持ち帰り、一過性のネットワークエラーは [`is_transient_network_error`] が
//! 判定して自動的に開き直して再開する。
//!
//! **開き直した先が同じファイルであることは、パスではなく同一性で確かめる**（#2102）。
//! 開き直しはパスで `open` するので、途中まで A を読んだ後の再試行までに（同期ソフトや
//! temp+rename の保存で）パスが**同じ長さの** B へ原子的に置き換えられると、A の prefix と
//! B の suffix が申告どおりの長さで続きとして流れる。長さの関門（tar の書き出し）も検査和
//! （zip の CRC32・gz の CRC32・xz の CRC64）も無い経路（tar の展開）ではそれが `Ok` のまま
//! 出ていく。初回ハンドルの [`SourceFileId`]（`FileIdInfo` の 128-bit file ID。返さない FS では
//! legacy の 64-bit file index）を保持し、開き直したハンドルの同一性が違えば一過性扱いをやめて
//! 中断する（[`SourceIdentity`]）。同一性が取れない FS（`None`）や採った API の形が違う 2 値は
//! 照合しない——初回でも開き直し後でも同じ扱いで、「取れなくなった」は別ファイルの証拠ではない
//! （#2074 の実測環境 Buffalo NAS / SMB では `FileIdInfo` が 87 で取れず、legacy は非ゼロで
//! open をまたいで安定し、置換後は変わることを実測済み）。

use super::win32_error_codes;
use crate::domain::error::AppError;
use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_BAD_NETPATH, ERROR_CALL_NOT_IMPLEMENTED, ERROR_DEV_NOT_EXIST, ERROR_HOST_UNREACHABLE,
    ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL, ERROR_INVALID_PARAMETER, ERROR_NETNAME_DELETED,
    ERROR_NETWORK_BUSY, ERROR_NETWORK_UNREACHABLE, ERROR_NO_NETWORK, ERROR_NOT_SUPPORTED,
    ERROR_REM_NOT_LIST, ERROR_SEM_TIMEOUT, ERROR_UNEXP_NET_ERR, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};

/// 読み口自身（復号器ではなく）が最後に返した失敗。
///
/// 検証側（`drain_for_verification`）は読み取りの前に [`clear`](Self::clear) してから読み、
/// 失敗したときに [`take`](Self::take) して値が付いていれば「出所は読み口（≒環境要因）」、
/// 付いていなければ「出所は復号器（≒書庫の破損）」と判定できる。
#[derive(Clone, Default)]
pub struct SourceFailure(Rc<RefCell<Option<io::Error>>>);

impl SourceFailure {
    pub fn new() -> Self {
        Self::default()
    }

    /// `e` の複製を記録する。`io::Error` は `Clone` を実装しないため、
    /// `raw_os_error()` があれば同じコードで、無ければ種類とメッセージで作り直す。
    pub fn record(&self, e: &io::Error) {
        let copy = match e.raw_os_error() {
            Some(code) => io::Error::from_raw_os_error(code),
            None => io::Error::new(e.kind(), e.to_string()),
        };
        *self.0.borrow_mut() = Some(copy);
    }

    pub fn take(&self) -> Option<io::Error> {
        self.0.borrow_mut().take()
    }

    pub fn clear(&self) {
        *self.0.borrow_mut() = None;
    }
}

/// 復号器・パーサーの失敗を、**読み口の記録を先に見てから** `classify` へ回す（#2082 / #2088）。
///
/// 読み口が再開を使い切ると、上に乗る復号器（`zip` / `sevenz-rust2` / `cab` / `hadris-iso` /
/// 各ストリーム復号器）はその I/O 失敗を自分のエラー型に包んで返す。それを文字列に潰して
/// `ArchiveError` へ落とすと、環境側の失敗が「書庫が壊れている」「パスワードが違う」に化ける。
/// 読み口が自分の失敗を記録していれば出所は環境側で、原因（`AppError::Io`）をそのまま返す。
///
/// 形式ごとの入口（`zip_failure_or_io` / `sevenz_failure_or_io`）はこれへ委譲する。
/// 分類の合流点を 1 つにしておかないと、形式を足すたびに片方へ規則が残る。
pub fn failure_or_io<E>(
    source: &SourceFailure,
    error: E,
    classify: impl FnOnce(E) -> AppError,
) -> AppError {
    failure_or(source, error, AppError::Io, classify)
}

/// [`failure_or_io`] の本体で、戻りの型を固定しない形。`AppError` を持たない呼び出し元
/// （設定一式の読み込み `settings_archive`、#2121）が自分のエラー型で同じ規則を使う口。
/// 読み口が失敗を記録していれば `io` で、無ければ `classify` で組む。
pub fn failure_or<E, R>(
    source: &SourceFailure,
    error: E,
    io: impl FnOnce(io::Error) -> R,
    classify: impl FnOnce(E) -> R,
) -> R {
    match source.take() {
        Some(recorded) => io(recorded),
        None => classify(error),
    }
}

/// 既に `AppError` になっている読み取りの結果（`read_prefix` など）に、
/// [`failure_or_io`] と同じ規則を掛ける。失敗していて読み口に記録があれば、
/// 復号器が包み直した失敗ではなく読み口の原因を返す。
pub fn io_or_recorded<T>(
    source: &SourceFailure,
    result: Result<T, AppError>,
) -> Result<T, AppError> {
    result.map_err(|error| failure_or_io(source, error, |error| error))
}

/// [`SourceFileId`] をどの API で採ったか。**同じ形どうしでしか比べない**——`FileIdInfo` の
/// 64-bit volume serial と legacy の 32-bit serial は同じボリュームでも別の値なので、
/// 形が違う 2 値の不一致は「別ファイル」の証拠にならない。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceFileIdKind {
    /// `GetFileInformationByHandleEx(FileIdInfo)`: 64-bit volume serial + 128-bit file ID。
    /// ReFS でも一意（legacy の 64-bit index は ReFS で一意を保証されない・PR#2103 レビュー）。
    Extended,
    /// `GetFileInformationByHandle`: 32-bit volume serial + 64-bit file index。
    /// `FileIdInfo` を返さない FS（Buffalo NAS / Samba は `ERROR_INVALID_PARAMETER` (87) で
    /// 実測）のフォールバック。
    Legacy,
}

/// 開いたハンドルが指すファイルの同一性（#2102）。
///
/// パスの同一性ではなく**ファイルオブジェクトの同一性**なので、rename で退かして同名で
/// 書いた別ファイルは別の値になり、退かした先の元ファイルは同じ値のままになる。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SourceFileId {
    kind: SourceFileIdKind,
    volume_serial: u64,
    file_id: [u8; 16],
}

impl SourceFileId {
    /// テスト用の値（`index` を file ID の下位 8 バイトに置く）。
    #[cfg(test)]
    pub(super) fn for_test(kind: SourceFileIdKind, index: u64) -> Self {
        let mut file_id = [0u8; 16];
        file_id[..8].copy_from_slice(&index.to_le_bytes());
        Self {
            kind,
            volume_serial: 0,
            file_id,
        }
    }

    /// **開いているハンドル自身**から採る。パスから開き直さない。
    ///
    /// `FileIdInfo`（128-bit）を先に試し、FS が返さなければ legacy の 64-bit index へ落ちる。
    /// 決め方は [`resolve`](Self::resolve)。
    pub fn of(file: &File) -> io::Result<Option<Self>> {
        Self::resolve(Self::extended_of(file), || Self::legacy_of(file))
    }

    /// 採り方の決定。`extended` が失敗したときだけでなく、**成功して file ID が全ゼロ**の
    /// ときも legacy へ落ちる——MS-FSCC の `FileIdInformation` は「128-bit file ID を持たない
    /// FS は失敗させず `FileId` を 0 で返す」契約で（PR#2103 レビュー P2）、volume serial だけ
    /// 非ゼロの値を有効扱いすると同じボリューム上の全ファイルが同一値になり、置換を見逃す。
    /// legacy でも file ID がゼロなら「この FS は同一性を出さない」とみて `None`——常に等しい
    /// 値で照合しても意味が無く、呼び出し側が「照合しない」を選べるようにする。volume serial は
    /// ファイルの同一性ではないので、単独では `Some` にしない。
    ///
    /// **`extended` の失敗で legacy へ落ちるのは「情報クラス非対応」と確定できるコードだけ**
    /// （[`is_unsupported_query`]）。一過性のネットワークエラー（59 など）まで落とすと、初回は
    /// `Extended` を持てたのに開き直しでは `Legacy` になり、再開側が「形が違うので比べない」で
    /// 通して置換を見逃す（PR#2103 レビュー P2）。それ以外の失敗はそのまま返し、`recover` に
    /// 開き直しをやり直させる。
    fn resolve(
        extended: io::Result<Self>,
        legacy: impl FnOnce() -> io::Result<Self>,
    ) -> io::Result<Option<Self>> {
        match extended {
            Ok(identity) if identity.has_file_id() => return Ok(Some(identity)),
            Ok(identity) => log::debug!(
                "FileIdInfo の file ID が全ゼロなので legacy の file index へ落とします: {identity:?}"
            ),
            Err(e) if is_unsupported_query(&e) => {
                log::debug!(
                    "FileIdInfo に対応しない FS なので legacy の file index へ落とします: {e}"
                )
            }
            Err(e) => return Err(e),
        }
        let identity = legacy()?;
        Ok(identity.has_file_id().then_some(identity))
    }

    fn has_file_id(&self) -> bool {
        self.file_id != [0; 16]
    }

    /// `GetFileInformationByHandleEx(FileIdInfo)` で採る（[`SourceFileIdKind::Extended`]）。
    pub(crate) fn extended_of(file: &File) -> io::Result<Self> {
        let mut info = FILE_ID_INFO::default();
        // SAFETY: `file` が生きている間、その raw handle は有効な開いたファイルハンドル。
        // `info` は `FileIdInfo` が書く `FILE_ID_INFO` そのもので、サイズもそれに合わせている。
        unsafe {
            GetFileInformationByHandleEx(
                HANDLE(file.as_raw_handle()),
                FileIdInfo,
                &mut info as *mut FILE_ID_INFO as *mut core::ffi::c_void,
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        }
        .map_err(win32_to_io)?;
        Ok(Self {
            kind: SourceFileIdKind::Extended,
            volume_serial: info.VolumeSerialNumber,
            file_id: info.FileId.Identifier,
        })
    }

    /// `GetFileInformationByHandle` で採る（[`SourceFileIdKind::Legacy`]）。
    pub(crate) fn legacy_of(file: &File) -> io::Result<Self> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` が生きている間、その raw handle は有効な開いたファイルハンドル。
        // `info` は書き込み先として十分な大きさの初期化済み構造体。
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(win32_to_io)?;
        let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        let mut file_id = [0u8; 16];
        file_id[..8].copy_from_slice(&index.to_le_bytes());
        Ok(Self {
            kind: SourceFileIdKind::Legacy,
            volume_serial: info.dwVolumeSerialNumber as u64,
            file_id,
        })
    }
}

/// `FileIdInfo` の失敗が「この FS / リダイレクタは情報クラスに対応しない」と確定できるか。
///
/// 実測は Samba（Buffalo NAS）の `ERROR_INVALID_PARAMETER` (87)——カーネルの
/// `STATUS_INVALID_INFO_CLASS` はこれに写る。他は同じ意味で返りうる隣接コード
/// （`ERROR_INVALID_FUNCTION` / `ERROR_NOT_SUPPORTED` / `ERROR_CALL_NOT_IMPLEMENTED` /
/// `ERROR_INVALID_LEVEL`）。**ここに無いコードは legacy へ落とさない**——一過性の失敗なら
/// `recover` が開き直しをやり直す。
fn is_unsupported_query(e: &io::Error) -> bool {
    let Some(code) = e.raw_os_error() else {
        return false;
    };
    const UNSUPPORTED_CODES: [i32; 5] = [
        ERROR_INVALID_PARAMETER.0 as i32,
        ERROR_INVALID_FUNCTION.0 as i32,
        ERROR_NOT_SUPPORTED.0 as i32,
        ERROR_CALL_NOT_IMPLEMENTED.0 as i32,
        ERROR_INVALID_LEVEL.0 as i32,
    ];
    UNSUPPORTED_CODES.contains(&code)
}

/// Win32 コードが取れるときはそれで `io::Error` を組む（`query.rs::to_io_error` と同じ規則。
/// HRESULT のまま `into()` すると利用者に `os error -2147024891` の形で出る）。
fn win32_to_io(e: windows::core::Error) -> io::Error {
    match win32_error_codes::win32_code(&e) {
        Some(code) => io::Error::from_raw_os_error(code as i32),
        None => e.into(),
    }
}

/// 読み口が「今どのファイルを指しているか」を答える手。[`ArchiveSource`] が開き直しの後に
/// 初回と照合する。`Ok(None)` は「同一性が取れない」で、照合は行われない。
pub trait SourceIdentity {
    fn identity(&self) -> io::Result<Option<SourceFileId>>;
}

impl SourceIdentity for File {
    fn identity(&self) -> io::Result<Option<SourceFileId>> {
        SourceFileId::of(self)
    }
}

/// 読み口を開き直す手段。本番は [`FileOpener`]（`File::open`）。テストは失敗を差し込む
/// mock を返す。
pub trait SourceOpener {
    type Source: Read + Seek + SourceIdentity;
    fn open(&mut self) -> io::Result<Self::Source>;
}

/// 本番の [`SourceOpener`]。`File::open(path)` を開き直しのたびに呼ぶ。
pub struct FileOpener(PathBuf);

impl SourceOpener for FileOpener {
    type Source = File;
    fn open(&mut self) -> io::Result<File> {
        File::open(&self.0)
    }
}

/// 最大再開回数（1 回の read / seek につき）。成功すれば数え直す。
///
/// `extract_output`（#2081・展開先の書き出し）も同じ回数で共有する。
pub(super) const MAX_RETRIES: u32 = 3;

/// 再開前の待ちの刻み（#2090）。この間隔でキャンセルトークンを見る。
///
/// 待ちを 1 回の `sleep` で取ると、トークンが立ってから最大で `pause`（本番 1 秒）は
/// 止まらない——閲覧（一覧・プレビュー）は展開より低レイテンシが期待される操作なので、
/// 別のナビゲーションが来たときに前の一覧が 1 秒ぶん引きずるのが目立つ。
const PAUSE_SLICE: Duration = Duration::from_millis(50);

/// 書庫ファイルの読み口。`Read` / `Seek` を実装し、一過性のネットワークエラーを
/// 自動的に開き直して再開する。詳細はモジュール doc を参照。
pub struct ArchiveSource<'a, O: SourceOpener = FileOpener> {
    opener: O,
    inner: O::Source,
    /// 論理位置。read の成功で進み、seek の成功で置き換わる。再開後の
    /// `seek(SeekFrom::Start(pos))` に使う。
    pos: u64,
    /// 再開前の待ち。本番は 1 秒、テストはゼロ。
    pause: Duration,
    cancellation_token: Option<&'a AtomicBool>,
    failure: SourceFailure,
    /// 初回に開いたハンドルの同一性（#2102）。開き直したハンドルをこれと照合する。
    /// `None` は「この読み口では同一性が取れない」で、照合しない（現状維持）。
    identity: Option<SourceFileId>,
}

impl<'a> ArchiveSource<'a, FileOpener> {
    /// `path` を開く。`File::open` 自体の失敗はそのまま返す
    /// （開けない書庫は再試行の対象でない）。
    pub fn open(path: &Path, cancellation_token: Option<&'a AtomicBool>) -> io::Result<Self> {
        Self::with_opener(
            FileOpener(path.to_path_buf()),
            Duration::from_secs(1),
            cancellation_token,
        )
    }

    /// **開いているハンドル自身**の metadata。パスから取り直さない。
    ///
    /// tar の書き出し（#2089）はヘッダー（size / mtime / mode）と本文を**同じファイル**から
    /// 採らなければならない。`fs::metadata(path)` → `open(path)` と 2 操作に分けると、その間に
    /// 対象が原子的に置き換えられた（同期ソフトや temp+rename の保存）とき、旧ファイルの size を
    /// 持つヘッダーと新ファイルの本文が組み合わさり、`tar::Builder::append_data` はそれを検査
    /// しないので壊れた書庫が `Ok` で出来上がる（PR#2101 レビュー）。置き換え前の
    /// `append_path_with_name` は `File::open` 後に同じハンドルの `metadata()` を使っていた
    /// （tar 0.4.46 `builder.rs` `append_file`）ので、それと同じ同一性をここで提供する。
    pub fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.inner.metadata()
    }
}

impl<'a, O: SourceOpener> ArchiveSource<'a, O> {
    pub fn with_opener(
        mut opener: O,
        pause: Duration,
        cancellation_token: Option<&'a AtomicBool>,
    ) -> io::Result<Self> {
        let inner = opener.open()?;
        // 同一性が取れないのは開けないのとは別で、読み口としては使える。照合を諦めるだけ
        // （開き直しが別ファイルに当たる形は今までどおり捕まらない）にして、その事実は残す。
        let identity = match inner.identity() {
            Ok(identity) => identity,
            Err(e) => {
                log::warn!(
                    "書庫の読み口の同一性が取れませんでした。開き直し先の照合は行いません: {e}"
                );
                None
            }
        };
        Ok(Self {
            opener,
            inner,
            pos: 0,
            pause,
            cancellation_token,
            failure: SourceFailure::new(),
            identity,
        })
    }

    /// 検証側へ渡す複製ハンドル（`Rc` の clone）。
    pub fn failure(&self) -> SourceFailure {
        self.failure.clone()
    }

    /// read / seek に共通の再試行ロジック。`op` の成功値を `apply` へ渡し、`self.pos` の
    /// 更新をそこへ委ねる（read は `pos += n`、seek は `pos = 結果`）。
    ///
    /// **`op` をやり直すのは、位置を復元できたときだけ。** 開き直しの途中で失敗したら
    /// （開けたが `seek` が落ちた、あるいは開けなかった）、`op` ではなく開き直しをやり直す。
    /// 開けたが `seek` が落ちた状態は「先頭を指す新しいハンドル」なので、そこへ `read` を
    /// 掛けると**エラーも出さずに先頭からのバイト列が続きとして流れる**——長さは申告どおりに
    /// なるので `extract_entry` の照合でも捕まらない（#2074 セルフレビュー high）。
    fn with_retry<T>(
        &mut self,
        mut op: impl FnMut(&mut O::Source) -> io::Result<T>,
        mut apply: impl FnMut(&mut Self, &T),
    ) -> io::Result<T> {
        let mut retries = 0u32;
        loop {
            let error = match op(&mut self.inner) {
                Ok(value) => {
                    apply(self, &value);
                    return Ok(value);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => e,
            };
            self.recover(&mut retries, error)?;
        }
    }

    /// 一過性のネットワークエラー `error` から、位置を復元した状態まで戻す。
    ///
    /// 戻れないとき（一過性でない・回数超過・キャンセル済み）は最後の失敗を記録して返す。
    /// `Ok(())` で返ったときは `inner` が `pos` を指しており、`op` をやり直してよい。
    ///
    /// キャンセル済みでも返すのは**元の失敗**で、「取り消し」に相当する `io::Error` は作らない
    /// （`Interrupted` は上に乗る `with_retry` / `io::copy` が再試行する種別）。それを
    /// `OperationCancelled` として出すのは境界の仕事——閲覧側 `ArchiveFileSystem`（#2090）と
    /// ジョブ側 `archive::compress_items` / `extract_items`（#2126）がトークン確認のうえ畳む。
    fn recover(&mut self, retries: &mut u32, mut error: io::Error) -> io::Result<()> {
        loop {
            if !is_transient_network_error(&error) || *retries >= MAX_RETRIES {
                self.failure.record(&error);
                return Err(error);
            }
            if self
                .cancellation_token
                .is_some_and(|t| t.load(Ordering::Relaxed))
            {
                self.failure.record(&error);
                return Err(error);
            }
            *retries += 1;
            log::warn!(
                "書庫の読み取りが一過性のネットワークエラーで失敗しました。開き直して再開します ({retries}/{MAX_RETRIES}): {error}"
            );
            if !pause_unless_cancelled(self.pause, self.cancellation_token, std::thread::sleep) {
                // 待っている間に止められた。上の「立っていたら待たない」と同じ扱い——
                // 開き直さず、最後の失敗を記録して返す。
                self.failure.record(&error);
                return Err(error);
            }
            match self.reopen_and_seek() {
                Ok(()) => return Ok(()),
                // 開き直し自体の失敗も同じ規則で扱う——回数を消費して**開き直しを**やり直す
                // （`op` には戻らない）。
                Err(reopen_err) => error = reopen_err,
            }
        }
    }

    /// 開き直して `pos` へ戻す。**開き直した先が初回と同じファイルでなければ中断する**（#2102）。
    ///
    /// パスで開き直すので、再試行までにパスが別ファイルへ原子的に置き換えられていると、
    /// `seek` は成功し、そこからの `read` は**エラーも出さずに別ファイルの続き**を流す。
    /// 同じ長さなら長さの関門も通る。同一性の不一致は `raw_os_error` を持たない失敗で返す——
    /// [`recover`](Self::recover) はそれを「一過性でない」と読んで再試行せず、読み口の失敗として
    /// 記録する（復号器側の「書庫が壊れている」に化けない）。
    fn reopen_and_seek(&mut self) -> io::Result<()> {
        let reopened = self.opener.open()?;
        if let Some(expected) = self.identity {
            // 取れなかった（`Err`）のは開き直しの失敗と同じ扱い——一過性ならもう一度開き直す。
            verify_reopened_identity("書庫", expected, reopened.identity()?)?;
        }
        self.inner = reopened;
        self.inner.seek(SeekFrom::Start(self.pos))?;
        Ok(())
    }
}

/// 開き直したハンドルの同一性 `actual` を初回の `expected` と照合する（#2102）。
/// 読み口（[`ArchiveSource`]）と展開先の書き口（`extract_output`、#2081 PR レビュー P2）で
/// 同じ規則を使う——書き口でも、瞬断待ちの間に出力が rename で同名の別ファイルに置き換わると、
/// 長さの関門だけでは残りをそこへ書き `finish` で切り詰めてしまう。
///
/// 不一致は `raw_os_error` を持たない失敗で返す——呼び出し側の再開ループはそれを
/// 「一過性でない」と読んで再試行しない。`what` はログの主語（「書庫」「展開先の出力」）。
pub(super) fn verify_reopened_identity(
    what: &str,
    expected: SourceFileId,
    actual: Option<SourceFileId>,
) -> io::Result<()> {
    match actual {
        // 採った API が違う 2 値は同じボリュームでも別の値になる（volume serial の幅が
        // 違う）ので、不一致を「別ファイル」とは読めない。取れなくなった形と同じく諦める。
        Some(actual) if actual.kind != expected.kind => log::warn!(
            "{what}の開き直し先の同一性が初回と別の形で取れました。照合せずに再開します (expected {expected:?}, got {actual:?})"
        ),
        Some(actual) if actual != expected => {
            log::warn!(
                "{what}の開き直し先が初回と別のファイルです。再開せずに中断します (expected {expected:?}, got {actual:?})"
            );
            return Err(io::Error::other(
                "file replaced during retry: reopened a different file",
            ));
        }
        Some(_) => {}
        // 初回は取れたのに取れなくなった。同じパス＝同じボリュームなので FS が変わった
        // わけではなく、リダイレクタ側の都合とみて初回 `None` と同じく照合を諦める——
        // ここを中断に倒すと、置き換えられていないファイルの再開まで潰す。
        None => log::warn!(
            "{what}の開き直し先の同一性が取れませんでした。照合せずに再開します (expected {expected:?})"
        ),
    }
    Ok(())
}

/// 再開前の待ち。[`PAUSE_SLICE`] ごとにキャンセルトークンを見て、立っていれば途中で
/// 切り上げる。待ち切ったら `true`、止められたら `false`。
///
/// **トークンは期限より先に見る**（PR#2105 レビュー P2）。期限を先に見ると、最後のスライス
/// （最大 50 ms）の途中で立ったトークンは「待ち切った」に負けて `true` が返り、止められた
/// 後に開き直しが 1 回走る。残りは `Instant` でなく眠った量の差し引きで持つ——`sleep` を
/// 差し替えたテストで時計を進めずに最後のスライスを狙えるようにするため。
pub(super) fn pause_unless_cancelled(
    pause: Duration,
    token: Option<&AtomicBool>,
    mut sleep: impl FnMut(Duration),
) -> bool {
    let mut remaining = pause;
    loop {
        if token.is_some_and(|t| t.load(Ordering::Relaxed)) {
            return false;
        }
        if remaining.is_zero() {
            return true;
        }
        let slice = remaining.min(PAUSE_SLICE);
        sleep(slice);
        remaining -= slice;
    }
}

impl<'a, O: SourceOpener> Read for ArchiveSource<'a, O> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.with_retry(|s| s.read(buf), |this, n| this.pos += *n as u64)
    }
}

impl<'a, O: SourceOpener> Seek for ArchiveSource<'a, O> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.with_retry(move |s| s.seek(pos), |this, result| this.pos = *result)
    }
}

/// この失敗が一過性のネットワークエラーか。
///
/// 実測で出たのは `ERROR_UNEXP_NET_ERR`(59) だけ。他は同じ系統の隣接コード
/// （SMB 接続の瞬断・輻輳・経路断で観測されうるもの）で、network 越しの書庫読み取りで
/// 起きうると判断して一律再試行の対象にしている。
pub fn is_transient_network_error(e: &io::Error) -> bool {
    let Some(code) = e.raw_os_error() else {
        return false;
    };
    const TRANSIENT_CODES: [i32; 10] = [
        ERROR_REM_NOT_LIST.0 as i32,
        ERROR_BAD_NETPATH.0 as i32,
        ERROR_NETWORK_BUSY.0 as i32,
        ERROR_DEV_NOT_EXIST.0 as i32,
        ERROR_UNEXP_NET_ERR.0 as i32,
        ERROR_NETNAME_DELETED.0 as i32,
        ERROR_SEM_TIMEOUT.0 as i32,
        ERROR_NO_NETWORK.0 as i32,
        ERROR_NETWORK_UNREACHABLE.0 as i32,
        ERROR_HOST_UNREACHABLE.0 as i32,
    ];
    TRANSIENT_CODES.contains(&code)
}

/// テスト用の [`SourceOpener`]（`Script`）と、それが返す `MockSource`（#2082）。
///
/// `sevenz_provider` のテストが読み口の失敗を差し込んだ書庫を作るのに使うため、`mod tests` の
/// 外へ出して `pub(crate)` にしてある。本体の挙動は `mod tests` のケースと共通。
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::io::Cursor;
    use std::sync::Arc;

    /// 予定された失敗: この位置**以上**の read/seek で `code` を1回返す。
    #[derive(Clone, Copy)]
    struct ScheduledFailure {
        at_or_after: u64,
        code: i32,
        for_seek: bool,
    }

    pub(crate) struct Script {
        /// 「パスの今の中身」。[`SourceReplacer::replace`] で丸ごと差し替わる。開いた
        /// `MockSource` は開いた時点の `Arc` を持ち続ける（開いたハンドルは置き換えの影響を
        /// 受けない、という実ファイルと同じ形）。
        data: Rc<RefCell<Arc<Vec<u8>>>>,
        /// 「パスの今のファイル」の同一性。差し替えのたびに進む。
        identity: Rc<Cell<u64>>,
        /// `true` の間に開いた `MockSource` は同一性を `None`（取れない FS）で答える。
        pub(crate) identity_hidden: Rc<Cell<bool>>,
        /// `true` の間に開いた `MockSource` は同一性を `Legacy` の形で答える（既定は `Extended`）。
        pub(crate) identity_legacy: Rc<Cell<bool>>,
        failures: Rc<RefCell<VecDeque<ScheduledFailure>>>,
        /// 呼び出し回数で予定した失敗（[`FailureScheduler::schedule_read_failure_on_call`]）。
        call_failures: Rc<RefCell<VecDeque<(usize, i32)>>>,
        pub(crate) opens: Rc<Cell<usize>>,
        /// `read` の呼び出し回数（開き直しをまたいで数える）。
        pub(crate) reads: Rc<Cell<usize>>,
        /// 次の `open` を（この回数だけ）os error 59 で失敗させる。
        pub(crate) open_failures: Rc<Cell<u32>>,
    }

    impl Script {
        pub(crate) fn new(data: Vec<u8>) -> Self {
            Self {
                data: Rc::new(RefCell::new(Arc::new(data))),
                identity: Rc::new(Cell::new(1)),
                identity_hidden: Rc::new(Cell::new(false)),
                identity_legacy: Rc::new(Cell::new(false)),
                failures: Rc::new(RefCell::new(VecDeque::new())),
                call_failures: Rc::new(RefCell::new(VecDeque::new())),
                opens: Rc::new(Cell::new(0)),
                reads: Rc::new(Cell::new(0)),
                open_failures: Rc::new(Cell::new(0)),
            }
        }

        pub(crate) fn schedule_read_failure(&self, at_or_after: u64, code: i32) {
            self.scheduler().schedule_read_failure(at_or_after, code);
        }

        pub(crate) fn schedule_seek_failure(&self, at_or_after: u64, code: i32) {
            self.scheduler().schedule_seek_failure(at_or_after, code);
        }

        /// `Script` を `ArchiveSource` へ渡した**後**からも失敗を予定できる手（PR#2085）。
        /// 「開けた後のエントリ読み取りで落ちる」を作るのに使う。
        pub(crate) fn scheduler(&self) -> FailureScheduler {
            FailureScheduler {
                failures: self.failures.clone(),
                call_failures: self.call_failures.clone(),
            }
        }

        /// 「パスの中身を別ファイルへ原子的に置き換える」手（#2102）。`Script` を
        /// `ArchiveSource` へ渡した**後**から使う——次の `open` から新しい中身と新しい同一性が
        /// 返り、既に開いている `MockSource` は旧ファイルのまま。
        pub(crate) fn replacer(&self) -> SourceReplacer {
            SourceReplacer {
                data: self.data.clone(),
                identity: self.identity.clone(),
            }
        }
    }

    /// [`Script::replacer`] が返す、「パスの今のファイル」への複製ハンドル。
    #[derive(Clone)]
    pub(crate) struct SourceReplacer {
        data: Rc<RefCell<Arc<Vec<u8>>>>,
        identity: Rc<Cell<u64>>,
    }

    impl SourceReplacer {
        /// 中身を `data` に差し替え、同一性を進める（temp+rename の保存と同じ形）。
        pub(crate) fn replace(&self, data: Vec<u8>) {
            *self.data.borrow_mut() = Arc::new(data);
            self.identity.set(self.identity.get() + 1);
        }
    }

    /// [`Script::scheduler`] が返す、失敗の予定表への複製ハンドル。
    #[derive(Clone)]
    pub(crate) struct FailureScheduler {
        failures: Rc<RefCell<VecDeque<ScheduledFailure>>>,
        call_failures: Rc<RefCell<VecDeque<(usize, i32)>>>,
    }

    impl FailureScheduler {
        pub(crate) fn schedule_read_failure(&self, at_or_after: u64, code: i32) {
            self.failures.borrow_mut().push_back(ScheduledFailure {
                at_or_after,
                code,
                for_seek: false,
            });
        }

        pub(crate) fn schedule_seek_failure(&self, at_or_after: u64, code: i32) {
            self.failures.borrow_mut().push_back(ScheduledFailure {
                at_or_after,
                code,
                for_seek: true,
            });
        }

        /// 通算 `nth` 回目（1 始まり・[`Script::reads`] と同じ数え方）**以降**の `read` を
        /// 1 回 `code` で落とす（#2088）。位置では狙えない読み取り——ディレクトリ本体の後に
        /// 来る子の ICB など、同じ位置へ戻らない飛び飛びの読み取り——を落とすのに使う。
        pub(crate) fn schedule_read_failure_on_call(&self, nth: usize, code: i32) {
            self.call_failures.borrow_mut().push_back((nth, code));
        }
    }

    pub(crate) struct MockSource {
        data: Arc<Vec<u8>>,
        /// 開いた時点の [`Script::identity`]（`identity_hidden` なら `None`）。
        identity: Option<u64>,
        /// 開いた時点の [`Script::identity_legacy`]。
        identity_kind: SourceFileIdKind,
        pos: u64,
        failures: Rc<RefCell<VecDeque<ScheduledFailure>>>,
        call_failures: Rc<RefCell<VecDeque<(usize, i32)>>>,
        reads: Rc<Cell<usize>>,
    }

    impl SourceIdentity for MockSource {
        fn identity(&self) -> io::Result<Option<SourceFileId>> {
            Ok(self.identity.map(|index| {
                let mut file_id = [0u8; 16];
                file_id[..8].copy_from_slice(&index.to_le_bytes());
                SourceFileId {
                    kind: self.identity_kind,
                    volume_serial: 0,
                    file_id,
                }
            }))
        }
    }

    impl MockSource {
        /// 今回（`reads` を進めた後）の呼び出し回数に予定された失敗があれば取り出す。
        fn take_due_call_failure(&mut self) -> Option<i32> {
            let nth = self.reads.get();
            let mut failures = self.call_failures.borrow_mut();
            if let Some(&(due, code)) = failures.front()
                && due <= nth
            {
                failures.pop_front();
                return Some(code);
            }
            None
        }

        fn take_due_failure(&mut self, for_seek: bool) -> Option<i32> {
            let mut failures = self.failures.borrow_mut();
            if let Some(front) = failures.front()
                && front.for_seek == for_seek
                && self.pos >= front.at_or_after
            {
                let code = front.code;
                failures.pop_front();
                return Some(code);
            }
            None
        }
    }

    impl Read for MockSource {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.set(self.reads.get() + 1);
            if let Some(code) = self.take_due_call_failure() {
                return Err(io::Error::from_raw_os_error(code));
            }
            if let Some(code) = self.take_due_failure(false) {
                return Err(io::Error::from_raw_os_error(code));
            }
            let mut cursor = Cursor::new(self.data.as_slice());
            cursor.set_position(self.pos);
            let n = cursor.read(buf)?;
            self.pos += n as u64;
            Ok(n)
        }
    }

    impl Seek for MockSource {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if let Some(code) = self.take_due_failure(true) {
                return Err(io::Error::from_raw_os_error(code));
            }
            let mut cursor = Cursor::new(self.data.as_slice());
            cursor.set_position(self.pos);
            let new_pos = cursor.seek(pos)?;
            self.pos = new_pos;
            Ok(new_pos)
        }
    }

    impl SourceOpener for Script {
        type Source = MockSource;
        fn open(&mut self) -> io::Result<MockSource> {
            self.opens.set(self.opens.get() + 1);
            let pending = self.open_failures.get();
            if pending > 0 {
                self.open_failures.set(pending - 1);
                return Err(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
            }
            Ok(MockSource {
                data: self.data.borrow().clone(),
                identity: (!self.identity_hidden.get()).then(|| self.identity.get()),
                identity_kind: if self.identity_legacy.get() {
                    SourceFileIdKind::Legacy
                } else {
                    SourceFileIdKind::Extended
                },
                pos: 0,
                failures: self.failures.clone(),
                call_failures: self.call_failures.clone(),
                reads: self.reads.clone(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    /// 決定的な擬似乱数列（LCG）。
    fn pseudo_random_bytes(len: usize) -> Vec<u8> {
        let mut state: u64 = 0x1234_5678_9abc_def0;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 56) as u8
            })
            .collect()
    }

    #[test]
    fn retries_a_transient_network_error_and_resumes_at_the_same_offset() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source.read(&mut buf).expect("再開して読み切れる");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    #[test]
    fn gives_up_after_three_retries() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut buf = [0u8; 16];
        let err = source.read(&mut buf).expect_err("再開し切れず失敗する");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(opens.get(), 4);

        let recorded = source.failure().take().expect("失敗が記録されている");
        assert_eq!(recorded.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
    }

    #[test]
    fn does_not_retry_a_non_network_error() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        script.schedule_read_failure(0, ERROR_ACCESS_DENIED.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("非ネットワークエラーは即座に失敗する");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(opens.get(), 1);
        assert!(source.failure().take().is_some());
    }

    #[test]
    fn a_seek_failure_is_retried_the_same_way() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data.clone());
        script.schedule_seek_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let pos = source
            .seek(SeekFrom::Start(100))
            .expect("再開して seek できる");
        assert_eq!(pos, 100);

        let mut buf = [0u8; 32];
        let n = source.read(&mut buf).expect("seek 後の位置から読める");
        assert_eq!(&buf[..n], &data[100..100 + n]);
        assert_eq!(opens.get(), 2);
    }

    #[test]
    fn stops_retrying_when_cancelled() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let opens = script.opens.clone();
        let token = AtomicBool::new(true);

        let mut source = ArchiveSource::with_opener(script, Duration::ZERO, Some(&token))
            .expect("open は成功する");

        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("キャンセル済みなら待たずに失敗する");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(opens.get(), 1);
        assert!(source.failure().take().is_some());
    }

    /// **待っている途中で止められたら、待ち切らずに返す**（#2090）。待ちが 1 回の `sleep` だと
    /// トークンが立ってから `pause` ぶん（本番 1 秒）止まらない。pause を 2 秒にして 50 ms 後に
    /// 別スレッドからトークンを立て、pause を待ち切る前に元エラーで返ることを固定する（刻み待ちが無ければ
    /// 2 秒待ってから開き直しに進み、`opens` が 2 になる）。
    #[test]
    fn a_cancel_during_the_pause_ends_the_wait_early() {
        use std::sync::Arc;

        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let token = Arc::new(AtomicBool::new(false));

        let mut source = ArchiveSource::with_opener(script, Duration::from_secs(2), Some(&*token))
            .expect("open は成功する");

        let setter = {
            let token = Arc::clone(&token);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                token.store(true, Ordering::Relaxed);
            })
        };
        let started = std::time::Instant::now();
        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("待っている途中で止められたら失敗で返る");
        let elapsed = started.elapsed();
        setter.join().unwrap();

        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert!(
            elapsed < Duration::from_secs(2),
            "待ち切ってから返っている: {elapsed:?}"
        );
        assert_eq!(opens.get(), 1, "止められた後に開き直している");
        assert!(source.failure().take().is_some());
    }

    /// **最後のスライスの途中で立ったトークンも待ち切りに負けない**（PR#2105 レビュー P2）。
    /// 期限を先に見る形だと、最後の `sleep` 中に立ったトークンは次の周回で「残り 0」に
    /// 先を越されて `true`（待ち切った）になり、止められた後に開き直しが 1 回走る。`sleep` を
    /// 差し替えて最後のスライス（残りが [`PAUSE_SLICE`] 未満の回）でトークンを立て、`false` で
    /// 返ることを固定する。時計は進めないので実時間に依存しない。
    #[test]
    fn a_cancel_during_the_last_slice_still_stops_the_wait() {
        let token = AtomicBool::new(false);
        let mut slept = Vec::new();
        let stopped = !pause_unless_cancelled(Duration::from_millis(120), Some(&token), |d| {
            slept.push(d);
            if d < PAUSE_SLICE {
                token.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(
            slept,
            vec![PAUSE_SLICE, PAUSE_SLICE, Duration::from_millis(20)],
            "刻みが 50 / 50 / 20 になっていない"
        );
        assert!(
            stopped,
            "最後のスライス中のキャンセルが待ち切りに負けている"
        );
    }

    /// 対照: 立たなければ待ち切って `true`。
    #[test]
    fn the_pause_completes_when_not_cancelled() {
        let token = AtomicBool::new(false);
        let mut calls = 0;
        assert!(pause_unless_cancelled(
            Duration::from_millis(120),
            Some(&token),
            |_| calls += 1
        ));
        assert_eq!(calls, 3);
    }

    /// **開き直しの `seek` が落ちたら、`op` ではなく開き直しをやり直す**（#2074 セルフレビュー
    /// high）。開けたが `seek` が落ちた状態は先頭を指す新しいハンドルで、そこへ `read` を
    /// 掛けると**エラーも出さずに先頭からのバイト列が続きとして流れる**。バイト列の一致で
    /// 固定する——長さだけでは捕まらない。
    #[test]
    fn a_failed_seek_during_reopen_reopens_again_instead_of_reading_from_the_start() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        // 開き直した直後の `seek(Start(24 KiB))` を落とす（新しいハンドルは位置 0 なので
        // `at_or_after: 0` がそれに当たる）。
        script.schedule_seek_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source
                .read(&mut buf)
                .expect("開き直しをやり直して読み切れる");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(out, data, "先頭からのバイト列が続きとして流れている");
        assert_eq!(opens.get(), 3, "seek が落ちた開き直しをやり直していない");
        assert!(source.failure().take().is_none());
    }

    /// 開き直しの `open` 自体が一過性に落ちても、回数の範囲で開き直しをやり直す。
    #[test]
    fn a_failed_open_during_reopen_is_retried_within_the_limit() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let open_failures = script.open_failures.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        // 初回の open は通し、**開き直し**だけを 1 回落とす。
        open_failures.set(1);

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source
                .read(&mut buf)
                .expect("開き直しをやり直して読み切れる");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(out, data);
        // 初回 + 落ちた開き直し + 通った開き直し。
        assert_eq!(opens.get(), 3);
        assert!(source.failure().take().is_none());
    }

    /// 開き直しの失敗も回数を消費する——`open` が落ち続ければ 3 回で諦め、最後の失敗を記録する。
    #[test]
    fn repeated_open_failures_during_reopen_count_toward_the_limit() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let open_failures = script.open_failures.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        open_failures.set(10);

        let mut buf = [0u8; 16];
        let err = source.read(&mut buf).expect_err("開き直せないまま諦める");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        // 初回 + 落ちた開き直し 3 回。
        assert_eq!(opens.get(), 4);
        assert!(source.failure().take().is_some());
    }

    /// **開き直した先が別ファイルなら、再開せずに中断する**（#2102 / PR#2101 レビュー P2）。
    /// 途中まで A を読んだ後に 59 が起き、再試行までにパスが**同じ長さの** B へ置き換わる形。
    /// 照合が無ければ B を開いて同じ位置へ seek し、A の prefix + B の suffix が申告どおりの
    /// 長さで `Ok` のまま流れる。バイト列でなく**失敗すること**で固定する。
    #[test]
    fn a_reopen_onto_a_different_file_is_refused_instead_of_resumed() {
        let original = pseudo_random_bytes(100 * 1024);
        let replacement: Vec<u8> = original.iter().map(|b| !b).collect();
        assert_eq!(
            original.len(),
            replacement.len(),
            "同じ長さで差し替える前提"
        );
        let script = Script::new(original.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let replacer = script.replacer();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        // 開いた後・再試行の前に、パスの中身を別ファイルへ置き換える。
        replacer.replace(replacement);

        let mut out = Vec::with_capacity(original.len());
        let mut buf = [0u8; 8 * 1024];
        let err = loop {
            match source.read(&mut buf) {
                Ok(0) => panic!("別ファイルへの再開が Ok のまま読み切れてしまった"),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) => break e,
            }
        };

        assert_eq!(
            err.raw_os_error(),
            None,
            "同一性の不一致は OS エラーではない（再試行の対象に見えてはいけない）: {err}"
        );
        assert!(
            err.to_string().contains("file replaced during retry"),
            "文言に理由が無い: {err}"
        );
        assert_eq!(opens.get(), 2, "不一致の後にさらに開き直している");
        assert_eq!(
            out,
            &original[..24 * 1024],
            "落ちる前に読めた分は A の prefix のまま"
        );
        let recorded = source
            .failure()
            .take()
            .expect("読み口の失敗として記録されている（復号器側の分類に落ちてはいけない）");
        assert!(recorded.to_string().contains("file replaced during retry"));
    }

    /// 同一性を出さない FS（初回から `None`）では照合せず、今までどおり再開する。
    /// 「取れない」を「不一致」と読むと、そういう FS 上の書庫は瞬断のたびに失敗する。
    #[test]
    fn a_source_without_identity_still_resumes() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.identity_hidden.set(true);
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        assert!(
            source.identity.is_none(),
            "前提: 初回の同一性が取れていない"
        );

        let mut out = Vec::with_capacity(data.len());
        source
            .read_to_end(&mut out)
            .expect("同一性が無くても再開して読み切れる");
        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    /// 初回は取れた同一性が開き直しで取れなくなっても（`Some → None`）、不一致とは読まずに
    /// 再開する。同じパス＝同じボリュームなので別ファイルの証拠にはならず、ここを中断に倒すと
    /// 置き換えられていない書庫の再開まで潰す。
    #[test]
    fn an_identity_that_becomes_unavailable_on_reopen_does_not_abort() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let hidden = script.identity_hidden.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        assert!(source.identity.is_some(), "前提: 初回の同一性は取れている");
        // 開いた後・再試行の前に、同一性が取れなくなる。
        hidden.set(true);

        let mut out = Vec::with_capacity(data.len());
        source
            .read_to_end(&mut out)
            .expect("取れなくなった同一性は不一致ではない");
        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    /// [`SourceFileId`] は**パスでなくファイルオブジェクト**の同一性。開いたまま rename で
    /// 退かして同名・同長で書き直すと、同じパスを開き直した同一性は初回と**違い**、退かした先の
    /// 元ファイルを開いた同一性は初回と**同じ**。Win32 の配線が間違っていればどちらかが落ちる。
    /// 本番の `of`（ローカル NTFS では `FileIdInfo` の 128-bit）と、`FileIdInfo` を返さない FS の
    /// ための legacy（64-bit index）の両方で測る——legacy は NTFS では直接呼ばれないので、
    /// ここで呼ばないと配線が測れない。
    #[test]
    fn file_identity_distinguishes_a_replaced_file_from_the_original() {
        type Acquire = fn(&File) -> io::Result<Option<SourceFileId>>;
        let acquire: [(&str, Acquire); 2] = [
            ("of", SourceFileId::of),
            ("legacy_of", |f| SourceFileId::legacy_of(f).map(Some)),
        ];
        for (label, acquire) in acquire {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("source.bin");
            std::fs::write(&path, b"original content").unwrap();

            let first = File::open(&path).unwrap();
            let first_identity = acquire(&first)
                .expect("GetFileInformationByHandle(Ex)")
                .expect("ローカル NTFS は同一性を返す");
            let expected_kind = match label {
                "of" => SourceFileIdKind::Extended,
                _ => SourceFileIdKind::Legacy,
            };
            assert_eq!(first_identity.kind, expected_kind, "{label}: 採った API");

            let moved = dir.path().join("moved-away.bin");
            std::fs::rename(&path, &moved).unwrap();
            std::fs::write(&path, b"replaced content").unwrap();
            assert_eq!(
                std::fs::metadata(&path).unwrap().len(),
                b"original content".len() as u64,
                "同じ長さで置き換える前提"
            );

            let reopened = File::open(&path).unwrap();
            let reopened_identity = acquire(&reopened).unwrap().unwrap();
            assert_ne!(
                reopened_identity, first_identity,
                "{label}: 同名の別ファイルが同じ同一性になっている"
            );

            let original_again = File::open(&moved).unwrap();
            let original_identity = acquire(&original_again).unwrap().unwrap();
            assert_eq!(
                original_identity, first_identity,
                "{label}: 退かした元ファイルの同一性が変わっている"
            );
            // 開いたままのハンドル自身も変わらない。
            assert_eq!(acquire(&first).unwrap().unwrap(), first_identity);
        }
    }

    /// **`FileIdInfo` が成功して file ID が全ゼロなら legacy へ落ちる**（PR#2103 レビュー P2）。
    /// MS-FSCC は 128-bit を持たない FS に「失敗させず `FileId` を 0 で返す」ことを許すので、
    /// volume serial だけ非ゼロの値を有効扱いすると同じボリューム上の全ファイルが同一値になり、
    /// 置換を見逃す。実 FS ではこの応答を作れないので、決定関数へ構成した値を直接渡す。
    #[test]
    fn a_zero_extended_file_id_falls_back_to_the_legacy_index() {
        let id = |kind, volume_serial: u64, low: u64| SourceFileId {
            kind,
            volume_serial,
            file_id: {
                let mut b = [0u8; 16];
                b[..8].copy_from_slice(&low.to_le_bytes());
                b
            },
        };
        let extended_ok = id(SourceFileIdKind::Extended, 0x1234, 0x99);
        let extended_zero = id(SourceFileIdKind::Extended, 0x1234, 0);
        let legacy_ok = id(SourceFileIdKind::Legacy, 0x1234, 0x42);
        let legacy_zero = id(SourceFileIdKind::Legacy, 0x1234, 0);
        let unreachable = || panic!("Extended が有効なら legacy を呼ばない");

        // 有効な 128-bit はそのまま。
        assert_eq!(
            SourceFileId::resolve(Ok(extended_ok), unreachable).unwrap(),
            Some(extended_ok)
        );
        // 成功 + ゼロ ID + 非ゼロ volume → legacy。
        assert_eq!(
            SourceFileId::resolve(Ok(extended_zero), || Ok(legacy_ok)).unwrap(),
            Some(legacy_ok),
            "volume serial だけ非ゼロの Extended を有効扱いしている"
        );
        // 情報クラス非対応（Samba の 87）→ legacy。
        assert_eq!(
            SourceFileId::resolve(Err(io::Error::from_raw_os_error(87)), || Ok(legacy_ok)).unwrap(),
            Some(legacy_ok)
        );
        // **一過性のネットワークエラー（59）は legacy へ落とさずそのまま返す**（PR#2103 レビュー
        // P2）。落とすと初回 Extended / 開き直し Legacy の形違いで照合が素通りする。
        let err = SourceFileId::resolve(
            Err(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32)),
            || panic!("一過性の失敗で legacy へ落ちている"),
        )
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        // legacy もゼロ index → この FS は同一性を出さない。
        assert_eq!(
            SourceFileId::resolve(Ok(extended_zero), || Ok(legacy_zero)).unwrap(),
            None
        );
        // legacy が失敗 → その失敗。
        let err =
            SourceFileId::resolve(Ok(extended_zero), || Err(io::Error::from_raw_os_error(87)))
                .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(87));
    }

    /// 採った API の形が初回と違う 2 値（`Extended` と `Legacy`）は比べない——volume serial
    /// の幅が違うので同じボリュームでも別の値になり、不一致は別ファイルの証拠にならない。
    /// 取れなくなった形（`Some → None`）と同じく warn して再開する。
    #[test]
    fn an_identity_of_a_different_kind_on_reopen_is_not_compared() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let legacy = script.identity_legacy.clone();
        let replacer = script.replacer();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        assert_eq!(
            source.identity.map(|id| id.kind),
            Some(SourceFileIdKind::Extended),
            "前提: 初回は Extended"
        );
        // 同一性の値も進めておく——形が同じなら不一致で中断する値。形が違うので比べない。
        replacer.replace(data.clone());
        legacy.set(true);

        let mut out = Vec::with_capacity(data.len());
        source
            .read_to_end(&mut out)
            .expect("形の違う同一性は不一致ではない");
        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    /// `schedule_read_failure_on_call` は通算の呼び出し回数で落とす（#2088 の iso / udf の
    /// テストが使う手）。位置の予定と違い、同じ位置へ戻らない読み取りでも狙える。
    #[test]
    fn a_read_failure_scheduled_by_call_count_hits_that_read_and_is_retried() {
        let data = pseudo_random_bytes(64);
        let script = Script::new(data.clone());
        let opens = script.opens.clone();
        let reads = script.reads.clone();
        script
            .scheduler()
            .schedule_read_failure_on_call(2, ERROR_UNEXP_NET_ERR.0 as i32);

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut buf = [0u8; 16];
        source.read_exact(&mut buf).expect("1 回目は通る");
        assert_eq!(&buf, &data[..16]);
        assert_eq!(reads.get(), 1);
        source
            .read_exact(&mut buf)
            .expect("2 回目は落ちるが再開して読める");
        assert_eq!(&buf, &data[16..32], "再開後に同じ位置から続いていない");
        assert_eq!(opens.get(), 2);
        assert_eq!(
            reads.get(),
            3,
            "落ちた 2 回目と再開後の 3 回目を数えていない"
        );
    }

    /// `failure_or_io` は記録があれば出所を読み口に倒し、無ければ `classify` に委ねる。
    /// `io_or_recorded` も同じ規則で、成功はそのまま通す。
    #[test]
    fn failure_or_io_prefers_the_recorded_source_failure() {
        let failure = SourceFailure::new();
        let classified = failure_or_io(&failure, "decoder", |e| {
            AppError::ArchiveError(e.to_string().into())
        });
        assert!(matches!(classified, AppError::ArchiveError(_)));

        failure.record(&io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
        let recorded = failure_or_io(&failure, "decoder", |e| {
            AppError::ArchiveError(e.to_string().into())
        });
        assert!(
            matches!(&recorded, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "記録があるのに復号器側の分類に落ちた: {recorded:?}"
        );
        assert!(failure.take().is_none(), "take で消費されていない");

        failure.record(&io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(io_or_recorded(&failure, Ok(1)).unwrap(), 1);
        assert!(failure.take().is_some(), "成功で記録を消費してはいけない");

        failure.record(&io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
        let wrapped = io_or_recorded::<()>(
            &failure,
            Err(AppError::Io(io::Error::other("wrapped by the decoder"))),
        )
        .unwrap_err();
        assert!(
            matches!(&wrapped, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "包み直された失敗のまま返した: {wrapped:?}"
        );
    }

    /// **`metadata()` は開いたハンドルのもので、パスの現在の中身ではない**（#2089 / PR#2101）。
    /// 開いた後にパスを別の長さのファイルへ原子的に置き換えても（rename で退かして新しく
    /// 書く＝temp+rename の保存と同じ形）、`metadata().len()` と `read` の本文は開いたときの
    /// ファイルのままで揃っている。`fs::metadata(path)` を使うとここで新しい長さが返る。
    #[test]
    fn metadata_comes_from_the_open_handle_not_from_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.bin");
        std::fs::write(&path, b"original content").unwrap();

        let mut source = ArchiveSource::open(&path, None).expect("open");

        // 開いたまま退かして、同じ名前で別の長さのファイルを置く。
        std::fs::rename(&path, dir.path().join("moved-away.bin")).unwrap();
        std::fs::write(&path, b"new").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            3,
            "パス側は置き換わっている"
        );

        let meta = source.metadata().expect("handle metadata");
        assert_eq!(meta.len(), b"original content".len() as u64);
        let mut body = Vec::new();
        source.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"original content");
    }

    #[test]
    fn is_transient_network_error_matches_the_listed_codes() {
        for code in [
            ERROR_UNEXP_NET_ERR.0 as i32,
            ERROR_NETNAME_DELETED.0 as i32,
            ERROR_BAD_NETPATH.0 as i32,
        ] {
            assert!(
                is_transient_network_error(&io::Error::from_raw_os_error(code)),
                "code {code} は一過性ネットワークエラーとして扱われるべき"
            );
        }

        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND};
        for code in [ERROR_ACCESS_DENIED.0 as i32, ERROR_FILE_NOT_FOUND.0 as i32] {
            assert!(
                !is_transient_network_error(&io::Error::from_raw_os_error(code)),
                "code {code} は一過性ネットワークエラーとして扱われないべき"
            );
        }

        assert!(!is_transient_network_error(&io::Error::other(
            "raw os error のない失敗",
        )));
    }
}
