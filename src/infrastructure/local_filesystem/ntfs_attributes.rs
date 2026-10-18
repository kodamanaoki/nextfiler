//! NTFS 固有の属性（圧縮 `C` / 暗号化 `E`）の変更（#1464）。
//!
//! `SetFileAttributesW` に `FILE_ATTRIBUTE_COMPRESSED` / `FILE_ATTRIBUTE_ENCRYPTED` を渡しても
//! **成功を返して何も変わらない**（実機で測った挙動で、文書化された契約ではない）。実際に
//! 変えるには圧縮は `FSCTL_SET_COMPRESSION`、暗号化は `EncryptFileW` / `DecryptFileW` を
//! 呼ぶ必要がある。そのため「何をどの順で行うか」を純粋関数 [`plan_steps`] に切り出し、
//! [`apply`] がそれを順に実行する。
//!
//! - 圧縮と暗号化は同時に付けられない（`C` と `E` の両方を含む指定は拒否する）。
//! - 読み取り専用ファイルは書き込みアクセスで開けないことがあるため、`C` / `E` を変えるときは
//!   先頭で `R` を外し、最後の `SetAttrs(new)` で戻す。
//! - `EncryptFileW` は圧縮済みファイルを自分で解凍してから暗号化するので、圧縮解除は挟まない。
//! - 圧縮に対応しないボリューム（FAT / exFAT / ReFS、圧縮を報告しない共有先など）や
//!   Windows Home の暗号化は
//!   `ERROR_INVALID_FUNCTION`(1) / `ERROR_NOT_SUPPORTED`(50) で失敗する → [`AppError::Unsupported`]。

use crate::domain::error::AppError;
use std::io;
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    COMPRESSION_FORMAT_DEFAULT, COMPRESSION_FORMAT_NONE, CreateFileW, DecryptFileW, EncryptFileW,
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, SetFileAttributesW,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_SET_COMPRESSION;
use windows::core::{Owned, PCWSTR};

const COMPRESSED: u32 = FILE_ATTRIBUTE_COMPRESSED.0;
const ENCRYPTED: u32 = FILE_ATTRIBUTE_ENCRYPTED.0;
const READONLY: u32 = FILE_ATTRIBUTE_READONLY.0;
const REPARSE_POINT: u32 = FILE_ATTRIBUTE_REPARSE_POINT.0;

/// `ERROR_INVALID_FUNCTION`。圧縮に対応しないボリュームの FSCTL が返す。
const ERROR_INVALID_FUNCTION: u32 = 1;
/// `ERROR_NOT_SUPPORTED`。暗号化に対応しない SKU / ボリュームが返す。
const ERROR_NOT_SUPPORTED: u32 = 50;
/// `ERROR_ACCESS_DENIED`。`DecryptFileW` が鍵の無い項目・書き込み拒否で返す（#2668）。
const ERROR_ACCESS_DENIED: u32 = 5;

/// [`plan_steps`] が返す 1 手。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// `SetFileAttributesW` で属性を書く（`C` / `E` ビットは OS が無視する）。
    SetAttrs(u32),
    /// `DecryptFileW`。
    Decrypt,
    /// `EncryptFileW`。
    Encrypt,
    /// `FSCTL_SET_COMPRESSION`（`true` で圧縮、`false` で解除）。
    Compress(bool),
}

/// 現在の属性 `cur` から `new` へ変えるための手順を組む（純粋関数）。
pub(super) fn plan_steps(cur: u32, new: u32) -> Result<Vec<Step>, AppError> {
    if new & COMPRESSED != 0 && new & ENCRYPTED != 0 {
        return Err(AppError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "compression and encryption cannot be set at the same time",
        )));
    }
    if (cur ^ new) & (COMPRESSED | ENCRYPTED) == 0 {
        return Ok(vec![Step::SetAttrs(new)]);
    }
    // リンク（シンボリックリンク / ジャンクション）は拒否する。`CreateFileW` も `EncryptFileW` も
    // リンク先の実体を開くので、リンク自体を対象にする属性・日時変更の方針（#1402）と食い違い、
    // 一覧に出ているのとは別の項目を圧縮・暗号化してしまう。
    if cur & REPARSE_POINT != 0 {
        return Err(AppError::Unsupported);
    }

    let mut steps = Vec::new();
    if cur & READONLY != 0 {
        steps.push(Step::SetAttrs(cur & !READONLY));
    }
    let cur_e = cur & ENCRYPTED != 0;
    let new_e = new & ENCRYPTED != 0;
    if cur_e && !new_e {
        steps.push(Step::Decrypt);
    }
    if !new_e && (cur & COMPRESSED) != (new & COMPRESSED) {
        steps.push(Step::Compress(new & COMPRESSED != 0));
    }
    if !cur_e && new_e {
        steps.push(Step::Encrypt);
    }
    steps.push(Step::SetAttrs(new));
    Ok(steps)
}

/// Win32 エラーコードが「この環境では非対応」を意味するなら [`AppError::Unsupported`] に写し、
/// それ以外は `err` をそのまま包む。
fn map_win32_error(code: u32, err: io::Error) -> AppError {
    match code {
        ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED => AppError::Unsupported,
        _ => AppError::Io(err),
    }
}

/// `windows::core::Error` から Win32 エラーコードを取り出す。FACILITY_WIN32 の HRESULT
/// （`0x8007xxxx`）のときだけ `Some`。
///
/// `io::Error::from(e).raw_os_error()` は使えない——Win32 コードではなく **HRESULT そのもの**
/// （例: `ERROR_NOT_SUPPORTED` は `-2147024846` = `0x80070032`）を返すので、1 / 50 と一致せず
/// 非対応が汎用の入出力エラーとして出ていた（#1464 の実機検証で実測）。下位 16 bit を無条件に
/// 読むと、今度は別 facility の HRESULT を Win32 コードと取り違える。
fn win32_code_of(e: &windows::core::Error) -> Option<u32> {
    const FACILITY_WIN32: u32 = 7;
    let hr = e.code().0 as u32;
    let failure = hr & 0x8000_0000 != 0;
    (failure && (hr >> 16) & 0x1FFF == FACILITY_WIN32).then_some(hr & 0xFFFF)
}

fn map_windows_error(e: windows::core::Error) -> AppError {
    match win32_code_of(&e) {
        Some(code) => map_win32_error(code, e.into()),
        None => AppError::Io(e.into()),
    }
}

/// `DecryptFileW` の失敗の写像（#2668）。アクセス拒否は他ユーザーの EFS 鍵が無い場合に
/// 届くので、`WriteAccessDenied`（管理者権限の案内）へ変わる `Io(5)` ではなく専用の型にする。
fn map_decrypt_error(e: windows::core::Error) -> AppError {
    if win32_code_of(&e) == Some(ERROR_ACCESS_DENIED) {
        AppError::DecryptKeyUnavailable
    } else {
        map_windows_error(e)
    }
}

fn set_compression(path_wide: &[u16], compress: bool) -> Result<(), AppError> {
    // FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES 相当。
    let access = GENERIC_READ.0 | GENERIC_WRITE.0;
    // SAFETY: `path_wide` は NUL 終端済みで、呼び出し中は生存する。返ったハンドルは所有権ごと
    // `Owned` へ預け、どの経路でも一度だけ閉じさせる（guide 1.10）。
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map(|handle| Owned::new(handle))
    }
    .map_err(map_windows_error)?;

    let format: u16 = if compress {
        COMPRESSION_FORMAT_DEFAULT.0
    } else {
        COMPRESSION_FORMAT_NONE.0
    };
    let mut returned = 0u32;
    unsafe {
        DeviceIoControl(
            *handle,
            FSCTL_SET_COMPRESSION,
            Some(&format as *const u16 as *const core::ffi::c_void),
            std::mem::size_of::<u16>() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .map_err(map_windows_error)
}

fn run_step(path_wide: &[u16], step: Step) -> Result<(), AppError> {
    let pcw = PCWSTR(path_wide.as_ptr());
    match step {
        Step::SetAttrs(a) => unsafe { SetFileAttributesW(pcw, FILE_FLAGS_AND_ATTRIBUTES(a)) }
            .map_err(|e| AppError::Io(e.into())),
        Step::Decrypt => unsafe { DecryptFileW(pcw, None) }.map_err(map_decrypt_error),
        Step::Encrypt => unsafe { EncryptFileW(pcw) }.map_err(map_windows_error),
        Step::Compress(on) => set_compression(path_wide, on),
    }
}

/// `cur` から `new` へ属性を変える。途中で失敗したら best-effort で `cur` へ戻し
/// （[`rollback`]）、元のエラーを返す。
pub(super) fn apply(path_wide: &[u16], cur: u32, new: u32) -> Result<(), AppError> {
    let steps = plan_steps(cur, new)?;
    let multi_step = steps.len() > 1;
    for step in steps {
        if let Err(e) = run_step(path_wide, step) {
            if multi_step {
                rollback(path_wide, cur);
            }
            return Err(e);
        }
    }
    // API の成功だけでは C / E が変わったと言えない。`EncryptFileW` は読み取り専用の子を含む
    // フォルダーに対して**成功を返して暗号化しない**（公式仕様）し、`DecryptFileW` にも同じ形の
    // 条件がある。成功扱いにするとジョブが適用済みとして履歴へ載せ、利用者は暗号化できたと思う。
    if (cur ^ new) & (COMPRESSED | ENCRYPTED) != 0 {
        let now = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
        if now == INVALID_FILE_ATTRIBUTES || !ntfs_bits_took_effect(now, new) {
            rollback(path_wide, cur);
            return Err(AppError::Unsupported);
        }
    }
    Ok(())
}

/// 適用後の実属性 `now` の C / E が、要求した `new` と一致しているか。
fn ntfs_bits_took_effect(now: u32, new: u32) -> bool {
    (now ^ new) & (COMPRESSED | ENCRYPTED) == 0
}

/// 途中で止まった項目を `cur` へ戻す（best-effort）。
///
/// 外した `R` だけでなく、**済ませた C / E の変換も戻す**。暗号化済みの項目へ圧縮を付ける手順は
/// `Decrypt → Compress` で、圧縮できないボリューム（クラスタ 4KB 超の NTFS 等）では復号だけが
/// 済んで止まる。ジョブはこの項目を「適用できた分」に数えないので Undo にも載らず、戻さなければ
/// 利用者が「非対応」の通知しか見ないまま**平文で残る**。
///
/// 戻す手順は済んだ手順を裏返して組むのではなく、**実際の属性を読み直して [`plan_steps`] に
/// 組ませる**——`EncryptFileW` が黙って圧縮を解くような副作用まで裏返しの表に持たずに済む。
fn rollback(path_wide: &[u16], cur: u32) {
    let now = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
    if now == INVALID_FILE_ATTRIBUTES {
        return;
    }
    let Ok(steps) = plan_steps(now, cur) else {
        return;
    };
    for step in steps {
        if run_step(path_wide, step).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: u32 = READONLY;
    const H: u32 = 0x2;
    const A: u32 = 0x20;
    const N: u32 = 0x2000;

    #[test]
    fn plan_compress_readonly_clears_and_restores_r() {
        let steps = plan_steps(R | A, R | A | COMPRESSED).unwrap();
        assert_eq!(
            steps,
            vec![
                Step::SetAttrs(A),
                Step::Compress(true),
                Step::SetAttrs(R | A | COMPRESSED)
            ]
        );
    }

    #[test]
    fn plan_encrypt_from_compressed_skips_fsctl() {
        let steps = plan_steps(COMPRESSED, ENCRYPTED).unwrap();
        assert_eq!(steps, vec![Step::Encrypt, Step::SetAttrs(ENCRYPTED)]);
        assert!(!steps.contains(&Step::Compress(false)));
    }

    #[test]
    fn plan_compress_from_encrypted_decrypts_first() {
        let steps = plan_steps(ENCRYPTED, COMPRESSED).unwrap();
        assert_eq!(
            steps,
            vec![
                Step::Decrypt,
                Step::Compress(true),
                Step::SetAttrs(COMPRESSED)
            ]
        );
    }

    /// 戻しは [`plan_steps`] に「止まった時点の実属性 → 元の属性」を組ませる。復号だけ済んで
    /// 圧縮で止まった項目（R 付き）は、R を外したまま再暗号化して最後に R を戻す。
    #[test]
    fn rollback_plan_after_decrypt_reencrypts() {
        let cur = R | A | ENCRYPTED;
        // 先頭で R を外し、復号まで済んだ状態。
        let now = A;
        assert_eq!(
            plan_steps(now, cur).unwrap(),
            vec![Step::Encrypt, Step::SetAttrs(cur)]
        );
    }

    /// `EncryptFileW` が成功を返しても E が立っていなければ未反映（読み取り専用の子を含む
    /// フォルダー）。C / E 以外のビットの差（OS が付ける A 等）は判定に入れない。
    #[test]
    fn ntfs_bits_took_effect_checks_only_c_and_e() {
        let dir = 0x10;
        assert!(
            !ntfs_bits_took_effect(dir, dir | ENCRYPTED),
            "成功扱いの未暗号化"
        );
        assert!(
            !ntfs_bits_took_effect(dir | ENCRYPTED, dir),
            "成功扱いの未復号"
        );
        assert!(!ntfs_bits_took_effect(A, A | COMPRESSED));
        assert!(ntfs_bits_took_effect(dir | ENCRYPTED | A, dir | ENCRYPTED));
        assert!(ntfs_bits_took_effect(A | COMPRESSED, COMPRESSED | H));
    }

    #[test]
    fn plan_rejects_both_c_and_e() {
        assert!(plan_steps(0, COMPRESSED | ENCRYPTED).is_err());
    }

    #[test]
    fn plan_rhsa_only_has_no_ntfs_step() {
        let new = R | H | A | N;
        assert_eq!(plan_steps(0, new).unwrap(), vec![Step::SetAttrs(new)]);
        // cur に C があり、new にも C が残る場合。
        let new = COMPRESSED | H | N;
        assert_eq!(
            plan_steps(COMPRESSED | A, new).unwrap(),
            vec![Step::SetAttrs(new)]
        );
        // 0 は NORMAL 扱いの全クリアとしてそのまま渡る。
        assert_eq!(plan_steps(A, 0).unwrap(), vec![Step::SetAttrs(0)]);
    }

    #[test]
    fn plan_rejects_ntfs_change_on_reparse_point() {
        let link = REPARSE_POINT | A;
        assert!(matches!(
            plan_steps(link, link | COMPRESSED),
            Err(AppError::Unsupported)
        ));
        assert!(matches!(
            plan_steps(link, link | ENCRYPTED),
            Err(AppError::Unsupported)
        ));
        // C / E に触れない変更はリンクでも通常どおり。
        assert_eq!(
            plan_steps(link, link | H).unwrap(),
            vec![Step::SetAttrs(link | H)]
        );
    }

    #[test]
    fn map_unsupported_errors() {
        for code in [1u32, 50] {
            let e = map_win32_error(code, io::Error::from_raw_os_error(code as i32));
            assert!(matches!(e, AppError::Unsupported), "code {code}: {e:?}");
        }
        let e = map_win32_error(5, io::Error::from_raw_os_error(5));
        assert!(matches!(e, AppError::Io(ref io) if io.raw_os_error() == Some(5)));
    }

    /// API が実際に返す形（`windows::core::Error` の HRESULT）から写す。`map_win32_error` だけを
    /// 測っていたため、HRESULT を Win32 コードとして渡す退行（実機で「入出力エラー」表示）を
    /// 見逃した。
    #[test]
    fn map_windows_error_from_hresult() {
        use windows::core::{Error, HRESULT};
        let err = |hr: u32| Error::from(HRESULT(hr as i32));
        // HRESULT_FROM_WIN32(ERROR_NOT_SUPPORTED / ERROR_INVALID_FUNCTION)。
        for hr in [0x8007_0032u32, 0x8007_0001] {
            assert!(
                matches!(map_windows_error(err(hr)), AppError::Unsupported),
                "{hr:#x}"
            );
        }
        // HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED) は Io のまま。
        assert!(matches!(
            map_windows_error(err(0x8007_0005)),
            AppError::Io(_)
        ));
        // 別 facility で下位 16 bit が 50 のもの（FACILITY_ITF）は Win32 コードとみなさない。
        assert!(matches!(
            map_windows_error(err(0x8004_0032)),
            AppError::Io(_)
        ));
    }

    /// 復号のアクセス拒否だけが専用の型になる（#2668）。それ以外は通常の写像のまま。
    #[test]
    fn map_decrypt_error_separates_access_denied() {
        use windows::core::{Error, HRESULT};
        let err = |hr: u32| Error::from(HRESULT(hr as i32));
        assert!(matches!(
            map_decrypt_error(err(0x8007_0005)),
            AppError::DecryptKeyUnavailable
        ));
        assert!(matches!(
            map_decrypt_error(err(0x8007_0032)),
            AppError::Unsupported
        ));
        assert!(matches!(
            map_decrypt_error(err(0x8007_0020)),
            AppError::Io(_)
        ));
    }
}
