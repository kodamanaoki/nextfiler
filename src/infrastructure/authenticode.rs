//! Authenticode 署名の検証（#1240）。`WinVerifyTrust` を直に叩く
//! [`SignatureVerifier`](crate::application::file_signature::SignatureVerifier) の実装。
//!
//! **OS のプロパティシートとの差は「結論を出すこと」。** シェルの「デジタル署名」タブは
//! 証明書を見せるだけで有効／無効を言わない。ここでは `WinVerifyTrust` の信頼判定
//! （失効・ルート未信頼・署名後の改変）をそのまま結論として持ち帰る。
//!
//! **UI スレッドから呼んではならない。** 失効確認（CRL / OCSP）でネットワークに出るため、
//! 遅い経路では秒単位でブロックする（#1198 / #1206 / #1214）。呼び出しは `FileHashJob`
//! （Concurrent レーン）からに限る。
//!
//! 検証状態（`hWVTStateData`）は `WTD_STATEACTION_VERIFY` で開いたら**必ず**
//! `WTD_STATEACTION_CLOSE` で閉じる。閉じないと証明書チェーンごとハンドルが漏れる。
//!
//! **埋め込み署名が無いときはカタログ署名も探す。** `WTD_CHOICE_FILE` はファイル自身に
//! 埋め込まれた署名しか見ないため、これだけだと Windows のシステムバイナリやドライバー
//! （カタログでのみ署名される）を「署名されていません」と**誤って断定する**。OS のシートは
//! そういうファイルにタブを出さないだけで「無い」とは言わないが、こちらは結論を出す画面なので
//! 黙る選択肢が無い。

use crate::application::file_signature::{
    FileIdentity, SignatureReport, SignatureTrust, SignatureVerifier,
};
use crate::domain::error::AppError;
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use crate::infrastructure::win32_path;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::SystemTime;
use windows::Win32::Foundation::{
    CERT_E_CHAINING, CERT_E_EXPIRED, CERT_E_PURPOSE, CERT_E_REVOKED, CERT_E_UNTRUSTEDROOT,
    CERT_E_UNTRUSTEDTESTROOT, CERT_E_WRONG_USAGE, CRYPT_E_REVOCATION_OFFLINE,
    CRYPT_E_SECURITY_SETTINGS, CloseHandle, GENERIC_READ, GetLastError, HANDLE, HWND,
    TRUST_E_BAD_DIGEST, TRUST_E_EXPLICIT_DISTRUST, TRUST_E_NOSIGNATURE, TRUST_E_PROVIDER_UNKNOWN,
    TRUST_E_SUBJECT_FORM_UNKNOWN, TRUST_E_SUBJECT_NOT_TRUSTED,
};
use windows::Win32::Security::Cryptography::Catalog::{
    CATALOG_INFO, CryptCATAdminAcquireContext2, CryptCATAdminCalcHashFromFileHandle2,
    CryptCATAdminEnumCatalogFromHash, CryptCATAdminReleaseCatalogContext,
    CryptCATAdminReleaseContext, CryptCATCatalogInfoFromContext,
};
use windows::Win32::Security::Cryptography::{CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW};
use windows::Win32::Security::WinTrust::{
    CRYPT_PROVIDER_SGNR, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_CATALOG_INFO, WINTRUST_DATA,
    WINTRUST_DATA_0, WINTRUST_DATA_UNION_CHOICE, WINTRUST_FILE_INFO, WTD_CHOICE_CATALOG,
    WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain,
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_BASIC_INFO, FILE_FLAGS_AND_ATTRIBUTES, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FileBasicInfo,
    FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx, OPEN_EXISTING,
};
use windows::core::{PCWSTR, w};

/// `WinVerifyTrust` の `hwnd` に渡す「UI を出さない」印（`INVALID_HANDLE_VALUE`）。
///
/// `WTD_UI_NONE` と併せて**必ず**指定する。ジョブスレッドから呼ぶので、証明書の信頼を
/// 尋ねるダイアログが出ると誰も応えられないまま固まる。
const NO_UI_WINDOW: HWND = HWND(-1isize as *mut core::ffi::c_void);

/// 証明書の表示名を読む際の上限。`CertGetNameStringW` は必要長を返すので本来は不要だが、
/// 壊れた証明書で異常な長さを返された場合に確保量を抑える。
const MAX_NAME_CHARS: usize = 1024;

pub struct AuthenticodeVerifier;

/// 検証で Win32 へ渡す UTF-16（NUL 終端）を組む。途中に NUL があるパスは `None`。
///
/// 相手は一覧から手にしている実在の項目なので [`win32_path::existing_item_wide`] を通す
/// （#1327 の長パスと #1727 の異常名を同時に満たす）。既定の変換だと `C:\dir\dot.` は通常
/// 名前空間で `C:\dir\dot` に解決されるので、隣に署名済みの `dot` が在ると**その署名を
/// この項目のものとして報告する**——書き込みではないぶん静かだが、誤報は「署名を確かめた」と
/// いう画面の結論そのものを裏切る。
///
/// `MAX_PATH`(260) 超でも通るよう verbatim 形にする（#1327）。ここは
/// `CreateFileW`（kernel32）と `WinVerifyTrust`（wintrust）の両方へ同じバッファが行くが、
/// **wintrust も `\\?\` を受け付ける**ことを実測で確かめてある——`WTD_CHOICE_FILE`
/// （`a_signed_system_binary_yields_signer_chain_and_timestamp`）と `WTD_CHOICE_CATALOG`
/// （`a_catalog_signed_binary_is_not_reported_as_unsigned`）の両経路が verbatim でも署名を
/// 読めている。シェル API とは違う（あちらは長さに関係なく `E_INVALIDARG`）。
///
/// 途中の NUL を先に弾くのは、`PCWSTR` にした時点で別のパスになるから。黙って別ファイルを
/// 検証するより、検証しなかったと言う。
fn verification_wide(path: &Path) -> Option<Vec<u16>> {
    if path.as_os_str().encode_wide().any(|u| u == 0) {
        return None;
    }
    Some(win32_path::existing_item_wide(path))
}

impl SignatureVerifier for AuthenticodeVerifier {
    fn verify(&self, path: &Path) -> Result<SignatureReport, AppError> {
        let Some(wide) = verification_wide(path) else {
            return Err(AppError::InvalidPath(path.display().to_string().into()));
        };

        let embedded = unsafe { verify_embedded(&wide) };
        // **埋め込み署名が無いときだけカタログを探す。** 署名が付いていれば結論は既に出ており、
        // カタログを引く必要は無い（そのぶんファイルをもう一度ハッシュすることになる）。
        if embedded.trust != SignatureTrust::NoSignature {
            return Ok(embedded);
        }
        Ok(unsafe { verify_catalog(&wide) }.unwrap_or(embedded))
    }

    fn identity(&self, path: &Path) -> Option<FileIdentity> {
        unsafe { file_identity(&verification_wide(path)?) }
    }
}

/// 実体の目印を撮る。
///
/// **`FILE_READ_ATTRIBUTES` だけで開く。** 読み取り権限を要求すると、権限の無いファイルで
/// 目印が取れずに「確かめられない」へ倒れる。共有は 3 種すべて許し、他プロセスの読み書き・
/// 削除を妨げない（検証のために外の世界を止めてはいけない）。
///
/// # Safety
/// `wide` は NUL 終端のパスであること。
unsafe fn file_identity(wide: &[u16]) -> Option<FileIdentity> {
    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        let handle = FileHandle(handle);

        let mut id = FILE_ID_INFO::default();
        GetFileInformationByHandleEx(
            handle.0,
            FileIdInfo,
            &mut id as *mut FILE_ID_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
        .ok()?;

        let mut basic = FILE_BASIC_INFO::default();
        GetFileInformationByHandleEx(
            handle.0,
            FileBasicInfo,
            &mut basic as *mut FILE_BASIC_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
        .ok()?;

        let mut standard = FILE_STANDARD_INFO::default();
        GetFileInformationByHandleEx(
            handle.0,
            FileStandardInfo,
            &mut standard as *mut FILE_STANDARD_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
        .ok()?;

        Some(FileIdentity {
            volume: id.VolumeSerialNumber,
            file_id: id.FileId.Identifier,
            size: standard.EndOfFile as u64,
            last_write: basic.LastWriteTime,
            change_time: basic.ChangeTime,
        })
    }
}

/// `WinVerifyTrust` の生の結果。判定へ写す前の材料。
struct RawVerdict {
    status: i32,
    /// `TRUST_E_NOSIGNATURE` のときだけ意味を持つ（[`classify`] 参照）。
    last_error: i32,
    chain: Vec<String>,
    timestamp: Option<SystemTime>,
}

/// 検証状態を開き、判定と中身を取り出して**必ず閉じる**。
///
/// `union` が指す構造体（`WINTRUST_FILE_INFO` / `WINTRUST_CATALOG_INFO`）は呼び出し側が
/// この関数の呼び出し中ずっと生かしておくこと。
///
/// # Safety
/// `union` の中身が `choice` と対応し、指す先が有効であること。
unsafe fn run_verify(union: WINTRUST_DATA_0, choice: WINTRUST_DATA_UNION_CHOICE) -> RawVerdict {
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        // 失効確認はチェーン全体に掛ける。**ここを切ると、このモジュールの存在理由
        // （信頼判定の結論を出す）が失われる**——失効した証明書で署名された配布物を
        // 「有効」と表示するのは、判定しないより悪い。ルート自身は自己署名で失効の
        // 概念が無いため除外する。
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: choice,
        Anonymous: union,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;

    unsafe {
        let status = WinVerifyTrust(
            NO_UI_WINDOW,
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut core::ffi::c_void,
        );
        // `TRUST_E_NOSIGNATURE` は「署名が無い」と「署名はあるが読み取れない」の両方で返る。
        // 区別は直後の `GetLastError` にしか出ない（MSDN の検証サンプルと同じ手順）ので、
        // 他の Win32 呼び出しを挟む前に読む。
        let last_error = GetLastError().0 as i32;
        let (chain, timestamp) = collect_details(data.hWVTStateData);

        // 開いた検証状態は必ず閉じる。閉じ忘れると証明書チェーンごと漏れる。
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(
            NO_UI_WINDOW,
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut core::ffi::c_void,
        );

        RawVerdict {
            status,
            last_error,
            chain,
            timestamp,
        }
    }
}

/// 生の結果を [`SignatureReport`] へ写す。
///
/// 署名が無いと判定したのに署名の中身が残っていることはない（署名者が取れなければチェーンも
/// 副署も空で返る）が、**片方だけ守ると不変条件にならない**。「署名されていません」の直後に
/// 署名者やタイムスタンプが並ぶ表示は、この画面が出してはいけない種類の矛盾なので、判定と
/// 中身をここで一度に揃える。
fn to_report(verdict: RawVerdict, catalog: bool) -> SignatureReport {
    let trust = classify(verdict.status, verdict.last_error);
    let (chain, timestamp) = if trust.has_signature() {
        (verdict.chain, verdict.timestamp)
    } else {
        (Vec::new(), None)
    };
    SignatureReport {
        trust,
        chain,
        timestamp,
        catalog,
    }
}

/// ファイルに埋め込まれた署名を検証する。
///
/// # Safety
/// `wide` は NUL 終端のパスであること。
unsafe fn verify_embedded(wide: &[u16]) -> SignatureReport {
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        hFile: HANDLE::default(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    // SAFETY: `file_info` / `wide` はこの関数が生きている間だけ参照され、呼び出し中に動かない。
    let verdict = unsafe {
        run_verify(
            WINTRUST_DATA_0 {
                pFile: &mut file_info,
            },
            WTD_CHOICE_FILE,
        )
    };
    to_report(verdict, false)
}

/// 所属カタログを探して検証する。カタログが見つからなければ `None`。
///
/// **これが無いと Windows のシステムバイナリやドライバーを「署名されていません」と誤って
/// 断定する。** `WTD_CHOICE_FILE` は埋め込み署名しか見ないのに対し、この経路はファイルの
/// ハッシュから所属カタログを引き当てて、そのカタログの署名を検証する。
///
/// ファイルをもう一度ハッシュする（`CryptCATAdminCalcHashFromFileHandle2`）ので、埋め込み
/// 署名が無いと分かった場合にだけ呼ぶこと。
///
/// # Safety
/// `wide` は NUL 終端のパスであること。
unsafe fn verify_catalog(wide: &[u16]) -> Option<SignatureReport> {
    unsafe {
        let mut admin: isize = 0;
        // SHA-256 のカタログを対象にする（SHA-1 版の `CryptCATAdminAcquireContext` では
        // 現行 Windows のカタログを引けない）。
        CryptCATAdminAcquireContext2(&mut admin, None, w!("SHA256"), None, None).ok()?;
        let admin = CatAdminHandle(admin);

        // 共有は 3 種すべて許す。検証のために開くだけなので、他プロセスの読み書き・削除を
        // 妨げてはならない。
        let file = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        let file = FileHandle(file);

        // 1 回目は必要長を得るための呼び出しで、バッファ不足として**失敗が返る**。
        // ここで `?` すると常に諦めることになる。
        let mut hash_len: u32 = 0;
        let _ = CryptCATAdminCalcHashFromFileHandle2(admin.0, file.0, &mut hash_len, None, None);
        if hash_len == 0 {
            return None;
        }
        let mut hash = vec![0u8; hash_len as usize];
        CryptCATAdminCalcHashFromFileHandle2(
            admin.0,
            file.0,
            &mut hash_len,
            Some(hash.as_mut_ptr()),
            None,
        )
        .ok()?;

        let catalog = CryptCATAdminEnumCatalogFromHash(admin.0, &hash, None, None);
        if catalog == 0 {
            // どのカタログにも属していない＝本当に未署名。
            return None;
        }
        let catalog = CatalogContext {
            admin: admin.0,
            context: catalog,
        };

        let mut info = CATALOG_INFO {
            cbStruct: std::mem::size_of::<CATALOG_INFO>() as u32,
            ..Default::default()
        };
        CryptCATCatalogInfoFromContext(catalog.context, &mut info, 0).ok()?;

        // メンバータグはファイルハッシュの大文字 16 進表記（カタログ内の項目名）。
        let mut tag: Vec<u16> = hex_upper(&hash).encode_utf16().collect();
        tag.push(0);

        let mut catalog_info = WINTRUST_CATALOG_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_CATALOG_INFO>() as u32,
            pcwszCatalogFilePath: PCWSTR(info.wszCatalogFile.as_ptr()),
            pcwszMemberTag: PCWSTR(tag.as_ptr()),
            pcwszMemberFilePath: PCWSTR(wide.as_ptr()),
            hMemberFile: file.0,
            pbCalculatedFileHash: hash.as_mut_ptr(),
            cbCalculatedFileHash: hash_len,
            hCatAdmin: admin.0,
            ..Default::default()
        };
        let verdict = run_verify(
            WINTRUST_DATA_0 {
                pCatalog: &mut catalog_info,
            },
            WTD_CHOICE_CATALOG,
        );
        Some(to_report(verdict, true))
    }
}

/// `CryptCATAdminAcquireContext2` のハンドル。**早期 return でも必ず解放する**ために持つ。
struct CatAdminHandle(isize);

impl Drop for CatAdminHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CryptCATAdminReleaseContext(self.0, 0);
        }
    }
}

/// `CryptCATAdminEnumCatalogFromHash` が返したカタログ文脈。
struct CatalogContext {
    admin: isize,
    context: isize,
}

impl Drop for CatalogContext {
    fn drop(&mut self) {
        unsafe {
            let _ = CryptCATAdminReleaseCatalogContext(self.admin, self.context, 0);
        }
    }
}

/// `CreateFileW` のハンドル。
struct FileHandle(HANDLE);

impl Drop for FileHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// バイト列を大文字 16 進へ（カタログのメンバータグ表記）。
fn hex_upper(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // `String` への `write!` は失敗しない。
        let _ = write!(s, "{b:02X}");
    }
    s
}

/// `WinVerifyTrust` の戻り値（と `TRUST_E_NOSIGNATURE` のときの `GetLastError`）を判定へ写す。
///
/// **HRESULT をそのまま UI へ流さない。** 利用者が取るべき行動は「署名が無い」「改変されて
/// いる」「ルートが信頼されていない」で全く違うため、意味のある単位まで畳んでから渡す。
/// 表に無い値は [`SignatureTrust::Other`] として値ごと運ぶ（潰すと理由が消える）。
///
/// Win32 を呼ばない純粋関数にしてあるのは、この対応表こそが判定の中身だから——実ファイルを
/// 用意しないと確かめられない形にすると、取り違えに気付けない。
fn classify(status: i32, last_error: i32) -> SignatureTrust {
    // `HRESULT` 定数はそのままではパターンに書けない（フィールドアクセスは不可）ため、
    // i32 の const へ写してから match する。
    const NO_SIGNATURE: i32 = TRUST_E_NOSIGNATURE.0;
    const FORM_UNKNOWN: i32 = TRUST_E_SUBJECT_FORM_UNKNOWN.0;
    const PROVIDER_UNKNOWN: i32 = TRUST_E_PROVIDER_UNKNOWN.0;
    const BAD_DIGEST: i32 = TRUST_E_BAD_DIGEST.0;
    const EXPLICIT_DISTRUST: i32 = TRUST_E_EXPLICIT_DISTRUST.0;
    const UNTRUSTED_ROOT: i32 = CERT_E_UNTRUSTEDROOT.0;
    const UNTRUSTED_TEST_ROOT: i32 = CERT_E_UNTRUSTEDTESTROOT.0;
    const EXPIRED: i32 = CERT_E_EXPIRED.0;
    const REVOKED: i32 = CERT_E_REVOKED.0;
    const REVOCATION_OFFLINE: i32 = CRYPT_E_REVOCATION_OFFLINE.0;
    const NOT_TRUSTED: i32 = TRUST_E_SUBJECT_NOT_TRUSTED.0;
    const CHAINING: i32 = CERT_E_CHAINING.0;
    const PURPOSE: i32 = CERT_E_PURPOSE.0;
    const WRONG_USAGE: i32 = CERT_E_WRONG_USAGE.0;
    const SECURITY_SETTINGS: i32 = CRYPT_E_SECURITY_SETTINGS.0;

    if status == 0 {
        return SignatureTrust::Trusted;
    }
    match status {
        // 「署名が無い」と「署名はあるが壊れている」はここでしか分かれない。
        NO_SIGNATURE => match last_error {
            NO_SIGNATURE | FORM_UNKNOWN | PROVIDER_UNKNOWN => SignatureTrust::NoSignature,
            _ => SignatureTrust::Malformed,
        },
        // この形式は Authenticode の対象外（署名を持ちようがない）。
        FORM_UNKNOWN | PROVIDER_UNKNOWN => SignatureTrust::NotApplicable,
        // 署名後にファイルが変わっている。**この画面で最も重い事実。**
        BAD_DIGEST => SignatureTrust::BadDigest,
        EXPLICIT_DISTRUST => SignatureTrust::ExplicitDistrust,
        UNTRUSTED_ROOT | UNTRUSTED_TEST_ROOT => SignatureTrust::UntrustedRoot,
        EXPIRED => SignatureTrust::Expired,
        REVOKED => SignatureTrust::Revoked,
        // 失効しているかどうかが**分からない**。「有効」とも「失効」とも言えない。
        REVOCATION_OFFLINE => SignatureTrust::RevocationUnavailable,
        NOT_TRUSTED | CHAINING | PURPOSE | WRONG_USAGE | SECURITY_SETTINGS => {
            SignatureTrust::NotTrusted
        }
        // ファイルを開けない（消えた・ロックされている）等。署名の問題ではないので
        // 「信頼できない」とは言わず、値のまま出す。
        _ => SignatureTrust::Other(status),
    }
}

/// 検証状態から署名者・証明書チェーン・タイムスタンプを取り出す。
///
/// 署名が無ければ署名者が取れず `(空, None)` になる。**判定そのものは呼び出し側が
/// `WinVerifyTrust` の戻り値から決める**ので、ここが空でも「署名が無い」とは限らない
/// （壊れた署名では判定だけが出る）。
///
/// # Safety
/// `state` は `WTD_STATEACTION_VERIFY` が返した有効な検証状態で、まだ閉じていないこと。
unsafe fn collect_details(state: HANDLE) -> (Vec<String>, Option<SystemTime>) {
    if state.is_invalid() {
        return (Vec::new(), None);
    }
    unsafe {
        let prov = WTHelperProvDataFromStateData(state);
        if prov.is_null() {
            return (Vec::new(), None);
        }
        // 署名は複数付きうる（デュアル署名）が、判定は `WinVerifyTrust` が選んだ 1 本目に
        // 対して出ているので、表示もそれに合わせる。
        let signer = WTHelperGetProvSignerFromChain(prov, 0, false, 0);
        if signer.is_null() {
            return (Vec::new(), None);
        }

        let chain = (0..(*signer).csCertChain)
            .filter_map(|index| {
                let cert = WTHelperGetProvCertFromChain(signer, index);
                if cert.is_null() {
                    return None;
                }
                cert_display_name((*cert).pCert)
            })
            .collect();

        (chain, timestamp_of(signer))
    }
}

/// 副署（タイムスタンプ）の時刻。付いていなければ `None`。
///
/// 署名者自身の `sftVerifyAsOf` は**タイムスタンプが無いと現在時刻になる**ので使えない
/// （「今日署名された」ように見えてしまう）。副署が存在するときだけ、その時刻を採る。
///
/// # Safety
/// `signer` は有効な `CRYPT_PROVIDER_SGNR` を指すこと。
unsafe fn timestamp_of(signer: *mut CRYPT_PROVIDER_SGNR) -> Option<SystemTime> {
    unsafe {
        if (*signer).csCounterSigners == 0 || (*signer).pasCounterSigners.is_null() {
            return None;
        }
        filetime_to_system_time((*(*signer).pasCounterSigners).sftVerifyAsOf)
    }
}

/// 証明書の表示名（`CN` があればそれ、無ければ他の名前属性）。空なら `None`。
///
/// # Safety
/// `cert` は有効な `CERT_CONTEXT` を指すこと。
unsafe fn cert_display_name(
    cert: *const windows::Win32::Security::Cryptography::CERT_CONTEXT,
) -> Option<String> {
    if cert.is_null() {
        return None;
    }
    unsafe {
        // 必要長（終端 NUL を含む文字数）を先に問い合わせる。名前が無いときは 1 が返る。
        let len = CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, None) as usize;
        if len <= 1 {
            return None;
        }
        let mut buf = vec![0u16; len.min(MAX_NAME_CHARS)];
        let written =
            CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut buf))
                as usize;
        if written <= 1 {
            return None;
        }
        // 戻り値は終端 NUL を含む文字数。
        let name = String::from_utf16_lossy(&buf[..written - 1]);
        (!name.trim().is_empty()).then_some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::CRYPT_E_FILE_ERROR;

    /// 成功は `S_OK`（0）だけ。**`GetLastError` は見ない**——直前の無関係な API が残した値で
    /// 成功が失敗に化ける。
    #[test]
    fn success_is_trusted_regardless_of_last_error() {
        assert_eq!(classify(0, 0), SignatureTrust::Trusted);
        assert_eq!(
            classify(0, TRUST_E_BAD_DIGEST.0),
            SignatureTrust::Trusted,
            "S_OK なら last_error は無関係"
        );
    }

    /// **`TRUST_E_NOSIGNATURE` は 2 つの意味を持つ。** 「署名が無い」と「署名はあるが読み取れ
    /// ない」は `GetLastError` でしか分かれず、後者を「署名されていません」と表示すると、
    /// 壊れた署名（＝疑うべき状態）が「ただの未署名」に見える。
    #[test]
    fn no_signature_and_malformed_signature_are_distinguished_by_last_error() {
        for last in [
            TRUST_E_NOSIGNATURE.0,
            TRUST_E_SUBJECT_FORM_UNKNOWN.0,
            TRUST_E_PROVIDER_UNKNOWN.0,
        ] {
            assert_eq!(
                classify(TRUST_E_NOSIGNATURE.0, last),
                SignatureTrust::NoSignature,
                "last_error={last:#x}"
            );
        }
        assert_eq!(
            classify(TRUST_E_NOSIGNATURE.0, CRYPT_E_FILE_ERROR.0),
            SignatureTrust::Malformed
        );
    }

    /// 実際に返りうる HRESULT が、それぞれ**別の**判定へ落ちること。同じ判定へ潰れていると
    /// 「失効している」と「失効か分からない」の区別が消える。
    #[test]
    fn known_failures_map_to_distinct_verdicts() {
        let cases = [
            (
                TRUST_E_SUBJECT_FORM_UNKNOWN.0,
                SignatureTrust::NotApplicable,
            ),
            (TRUST_E_BAD_DIGEST.0, SignatureTrust::BadDigest),
            (
                TRUST_E_EXPLICIT_DISTRUST.0,
                SignatureTrust::ExplicitDistrust,
            ),
            (CERT_E_UNTRUSTEDROOT.0, SignatureTrust::UntrustedRoot),
            (CERT_E_UNTRUSTEDTESTROOT.0, SignatureTrust::UntrustedRoot),
            (CERT_E_EXPIRED.0, SignatureTrust::Expired),
            (CERT_E_REVOKED.0, SignatureTrust::Revoked),
            (
                CRYPT_E_REVOCATION_OFFLINE.0,
                SignatureTrust::RevocationUnavailable,
            ),
            (TRUST_E_SUBJECT_NOT_TRUSTED.0, SignatureTrust::NotTrusted),
            (CERT_E_CHAINING.0, SignatureTrust::NotTrusted),
            (CERT_E_PURPOSE.0, SignatureTrust::NotTrusted),
            (CERT_E_WRONG_USAGE.0, SignatureTrust::NotTrusted),
            (CRYPT_E_SECURITY_SETTINGS.0, SignatureTrust::NotTrusted),
        ];
        for (status, expected) in cases {
            assert_eq!(classify(status, 0), expected, "status={status:#x}");
        }
        // 失効の 3 状態（している / していない / 分からない）が畳まれていないこと。
        assert_ne!(
            classify(CERT_E_REVOKED.0, 0),
            classify(CRYPT_E_REVOCATION_OFFLINE.0, 0)
        );
    }

    /// 未知の HRESULT は値ごと持ち帰る。**潰すと「なぜ駄目なのか分からない」だけが残る。**
    #[test]
    fn unknown_status_keeps_the_code() {
        let status = 0x8007_0005_u32 as i32; // E_ACCESSDENIED
        assert_eq!(classify(status, 0), SignatureTrust::Other(status));
    }

    /// 署名を持ちようがない形式は「対象外」。**「署名されていません」ではない**——
    /// テキストや画像に毎回「署名されていません」と出ると、実行形式の未署名という
    /// 本当に見るべき事実がその中に埋もれる。
    #[test]
    fn a_plain_data_file_is_reported_as_not_applicable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"not signed").unwrap();

        // 繰り返し呼ぶ：検証状態を閉じ忘れていれば破綻する経路でもある。
        for _ in 0..3 {
            let report = AuthenticodeVerifier.verify(&path).unwrap();
            assert_eq!(report.trust, SignatureTrust::NotApplicable);
            assert!(report.chain.is_empty());
            assert_eq!(report.timestamp, None);
        }
    }

    /// 実際に署名されたファイルから、署名者・証明書チェーン・タイムスタンプまで取り出せる
    /// （`WTHelper*` の配線が生きていること）。
    ///
    /// **信頼判定そのものは assert しない。** 失効確認はネットワークに出るため、遮断された
    /// 環境では `Trusted` にならない。ここで確かめたいのは「署名を見つけて中身を読めるか」。
    /// カタログ署名しか持たない `notepad.exe` 等ではなく、埋め込み署名を持つ `kernel32.dll`
    /// を対象にする（`WTD_CHOICE_FILE` はカタログを探さない）。
    #[test]
    fn a_signed_system_binary_yields_signer_chain_and_timestamp() {
        let path = std::path::Path::new(r"C:\Windows\System32\kernel32.dll");
        if !path.exists() {
            return;
        }
        let report = AuthenticodeVerifier.verify(path).unwrap();

        assert!(
            report.trust.has_signature(),
            "署名済みバイナリを未署名と判定した: {:?}",
            report.trust
        );
        assert!(
            report.chain.len() >= 2,
            "署名者からルートまでのチェーンが取れていない: {:?}",
            report.chain
        );
        assert!(
            report.chain.iter().all(|n| !n.trim().is_empty()),
            "名前が空の証明書がある: {:?}",
            report.chain
        );
        assert!(
            report.timestamp.is_some(),
            "副署（タイムスタンプ）を取り出せていない"
        );
        assert!(!report.catalog, "埋め込み署名なのでカタログではない");
    }

    /// **カタログ署名しか持たないファイルを「署名されていません」と言わない**（レビュー指摘 P1）。
    ///
    /// `notepad.exe` は Windows のカタログでのみ署名されており、埋め込み署名だけを見る
    /// `WTD_CHOICE_FILE` では未署名に見える。ここが落ちると、一般的な Windows バイナリと
    /// ドライバー（`is_normally_signed` に `sys` を含む）に対して逆の結論を表示することになる。
    #[test]
    fn a_catalog_signed_binary_is_not_reported_as_unsigned() {
        let path = std::path::Path::new(r"C:\Windows\System32\notepad.exe");
        if !path.exists() {
            return;
        }
        let report = AuthenticodeVerifier.verify(path).unwrap();

        assert!(
            report.trust.has_signature(),
            "カタログ署名を見落として未署名と判定した: {:?}",
            report.trust
        );
        assert!(
            report.catalog,
            "カタログ経由で検証したことが呼び出し側に伝わらない"
        );
        assert!(
            !report.chain.is_empty(),
            "カタログの署名者が取れていない: {:?}",
            report.chain
        );
    }

    /// カタログにも属さない本物の未署名ファイルは、これまでどおり「署名なし」。
    /// **カタログ検索の追加で何でも「署名あり」に転ばないこと**の裏取り。
    #[test]
    fn a_genuinely_unsigned_binary_stays_unsigned() {
        let path = std::env::current_exe().unwrap();
        let report = AuthenticodeVerifier.verify(&path).unwrap();

        assert_eq!(
            report.trust,
            SignatureTrust::NoSignature,
            "自ビルドのテストバイナリは署名されていない"
        );
        assert!(!report.catalog);
    }

    /// **同じサイズのファイルへ差し替えて更新日時を書き戻しても、目印は変わる。**
    /// サイズと更新日時だけを見ていると素通りする経路で、ここが効かないとハッシュと署名で
    /// 別々の実体を見た結果が 1 行に並ぶ。
    #[test]
    fn a_same_size_replacement_with_a_restored_timestamp_changes_the_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.bin");
        std::fs::write(&path, b"aaaa").unwrap();
        let original_write = std::fs::metadata(&path).unwrap().modified().unwrap();

        let before = AuthenticodeVerifier
            .identity(&path)
            .expect("目印が撮れるべき");

        // 差し替え（削除 → 同じサイズで作成）＋ 更新日時の書き戻し。
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"bbbb").unwrap();
        set_last_write(&path, original_write);

        let after = AuthenticodeVerifier
            .identity(&path)
            .expect("目印が撮れるべき");
        assert_eq!(before.size, after.size, "サイズは同じ（この test の前提）");
        assert_eq!(
            before.last_write, after.last_write,
            "更新日時も書き戻されている（この test の前提）"
        );
        assert_ne!(
            before, after,
            "差し替えられたのに同じ実体だと判定してはならない"
        );
    }

    /// 触っていなければ目印は変わらない（過剰検出の回帰止め）。
    #[test]
    fn an_untouched_file_keeps_the_same_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.bin");
        std::fs::write(&path, b"aaaa").unwrap();

        let first = AuthenticodeVerifier.identity(&path).unwrap();
        let second = AuthenticodeVerifier.identity(&path).unwrap();
        assert_eq!(first, second);
    }

    /// `MAX_PATH`(260) 超のファイルでも目印を撮れること（#1327 / PR#1703 レビュー指摘 P2）。
    ///
    /// **失敗の出方が「検証エラー」ではなく「ハッシュ結果の消失」になる**のがこの穴の質の悪い
    /// ところ。`file_identity` の `CreateFileW` が長パスで開けないと `identity` は前後とも
    /// `None` を返し、[`FileHashJob::execute`] の
    /// `(before, after)` 照合が `_` 枝——「変わっていないことを確かめられなかった」——へ落ちる。
    /// そこは成功したハッシュ結果を `file-verify-identity-unknown` のエラーへ置き換え、署名結果も
    /// 消すので、一覧も読み取りも通っているのに**ファイル検証機能だけが失敗する**。
    ///
    /// 前後 2 回撮って一致まで見るのは、片方だけ撮れても照合は `_` 枝へ落ちるため。
    ///
    /// [`FileHashJob::execute`]: crate::application::job_manager::jobs
    #[test]
    fn a_file_longer_than_max_path_still_yields_an_identity() {
        let dir = tempfile::tempdir().unwrap();
        let deep = crate::tests::long_paths::deep_dir(dir.path());
        let path = deep.join("payload.bin");
        std::fs::write(&path, b"aaaa").unwrap();

        let before = AuthenticodeVerifier
            .identity(&path)
            .expect("長パスでも目印を撮れること（撮れないとハッシュ結果ごと捨てられる）");
        let after = AuthenticodeVerifier
            .identity(&path)
            .expect("2 回目も撮れること");
        assert_eq!(before, after, "触っていないので目印は変わらない");
    }

    /// `MAX_PATH` 超のファイルでも署名を読めること（同 P2）。
    ///
    /// 署名済みバイナリを長パス配下へ複製して検証する。Authenticode は中身に対する署名なので、
    /// 複製しても埋め込み署名は有効なまま——`WTD_CHOICE_FILE` の経路が長パスで通るかだけが
    /// 出る。`WinVerifyTrust` へも `\\?\` 付きのバッファが渡る（[`verification_wide`]）ので、
    /// **wintrust が verbatim を受け付ける**ことの裏取りも兼ねる。
    #[test]
    fn a_signed_binary_under_a_long_path_still_reports_its_signature() {
        let source = std::path::Path::new(r"C:\Windows\System32\kernel32.dll");
        if !source.exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let deep = crate::tests::long_paths::deep_dir(dir.path());
        let copy = deep.join("kernel32.dll");
        std::fs::copy(source, &copy).expect("長パスへ複製できること");

        let report = AuthenticodeVerifier.verify(&copy).unwrap();
        assert!(
            report.trust.has_signature(),
            "長パス配下の署名済みバイナリを未署名と判定した: {:?}",
            report.trust
        );
        assert!(
            !report.chain.is_empty(),
            "署名者を取り出せていない: {:?}",
            report.chain
        );
    }

    /// 異常名のファイルの署名検証が**隣の項目**を見ないこと（#1727）。
    ///
    /// 既定の変換だと `C:\dir\sig.` は通常名前空間で `C:\dir\sig` に解決される。隣が在れば
    /// `CreateFileW` も `WinVerifyTrust` も**成功して隣の署名を報告する**——書き込みではない
    /// ぶん静かだが、「この実行ファイルは署名されている」という結論そのものが別のファイルの
    /// ものになる。
    ///
    /// **署名済みの側を異常名にする。** 逆（異常名＝未署名）だけだと、`\\?\` 付きの異常名で
    /// wintrust が開けなかった場合も「未署名」に見えて合格してしまう。署名済みを異常名側に
    /// 置けば、報告が出ること自体が**verbatim + 異常名で署名を読めた**ことの裏取りになる。
    /// 逆向き（未署名の異常名が隣の署名を借りない）も同じ材料の対で見る。
    #[test]
    fn signature_verification_does_not_look_at_the_normalized_neighbour() {
        use crate::tests::abnormal_names as fixture;

        let source = std::path::Path::new(r"C:\Windows\System32\kernel32.dll");
        if !source.exists() {
            return;
        }

        // 署名済みが異常名 / 未署名が隣。
        let dir = tempfile::tempdir().unwrap();
        let neighbour = dir.path().join("sig");
        std::fs::write(&neighbour, b"not a signed binary").expect("隣を作れること");
        let odd = fixture::create_file(dir.path(), "sig.");
        std::fs::copy(source, win32_path::exact_path(&odd)).expect("異常名へ複製できること");

        let report = AuthenticodeVerifier.verify(&odd).unwrap();
        assert!(
            report.trust.has_signature(),
            "異常名の側の署名を読めていない（隣の未署名ファイルを見ている）: {:?}",
            report.trust
        );
        let odd_id = AuthenticodeVerifier
            .identity(&odd)
            .expect("異常名でも目印を撮れること");
        let neighbour_id = AuthenticodeVerifier
            .identity(&neighbour)
            .expect("隣の目印も撮れること");
        assert_ne!(odd_id, neighbour_id, "隣と同じ実体を撮ってはいけない");

        // 逆向き: 未署名が異常名 / 署名済みが隣。隣の署名をこの項目のものとして報告しない。
        let dir = tempfile::tempdir().unwrap();
        let neighbour = dir.path().join("sig");
        std::fs::copy(source, &neighbour).expect("隣へ複製できること");
        let odd = fixture::create_file(dir.path(), "sig.");
        std::fs::write(win32_path::exact_path(&odd), b"not a signed binary").expect("write");

        assert!(
            AuthenticodeVerifier
                .verify(&neighbour)
                .unwrap()
                .trust
                .has_signature(),
            "材料の裏取り: 隣は署名済みであること"
        );
        let report = AuthenticodeVerifier.verify(&odd).unwrap();
        assert!(
            !report.trust.has_signature(),
            "隣の署名をこの項目のものとして報告してはいけない: {:?}",
            report.trust
        );
    }

    /// 実在しないファイルの目印は撮れない（＝呼び出し側は「確かめられない」扱いにする）。
    #[test]
    fn a_missing_file_has_no_identity() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            AuthenticodeVerifier.identity(&dir.path().join("nope")),
            None
        );
    }

    /// 更新日時だけを書き戻すヘルパー（`SetFileTime`）。
    fn set_last_write(path: &std::path::Path, time: SystemTime) {
        use crate::infrastructure::filetime_utils::system_time_to_filetime;
        use windows::Win32::Storage::FileSystem::{FILE_GENERIC_WRITE, SetFileTime};

        // 被テスト側と同じ変換を通す。ここだけ通常形式にすると、長パス（#1327）や異常名
        // （#1727）の材料を使う検査が「実装の穴」ではなく**ヘルパーの都合**で落ちる。
        let wide = win32_path::existing_item_wide(path);
        let ft = system_time_to_filetime(time).unwrap();
        unsafe {
            let handle = CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
            .unwrap();
            SetFileTime(handle, None, None, Some(&ft)).unwrap();
            let _ = CloseHandle(handle);
        }
    }

    /// 実在しないパスでも落ちない（`Err` か、署名なし相当の判定を返す）。
    #[test]
    fn verifying_a_missing_file_does_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let report = AuthenticodeVerifier.verify(&dir.path().join("nope.exe"));
        if let Ok(report) = report {
            assert!(!matches!(report.trust, SignatureTrust::Trusted));
        }
    }
}
