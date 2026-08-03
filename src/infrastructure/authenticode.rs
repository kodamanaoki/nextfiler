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

use crate::application::file_signature::{SignatureReport, SignatureTrust, SignatureVerifier};
use crate::domain::error::AppError;
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::SystemTime;
use windows::Win32::Foundation::{
    CERT_E_CHAINING, CERT_E_EXPIRED, CERT_E_PURPOSE, CERT_E_REVOKED, CERT_E_UNTRUSTEDROOT,
    CERT_E_UNTRUSTEDTESTROOT, CERT_E_WRONG_USAGE, CRYPT_E_REVOCATION_OFFLINE,
    CRYPT_E_SECURITY_SETTINGS, GetLastError, HANDLE, HWND, TRUST_E_BAD_DIGEST,
    TRUST_E_EXPLICIT_DISTRUST, TRUST_E_NOSIGNATURE, TRUST_E_PROVIDER_UNKNOWN,
    TRUST_E_SUBJECT_FORM_UNKNOWN, TRUST_E_SUBJECT_NOT_TRUSTED,
};
use windows::Win32::Security::Cryptography::{CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW};
use windows::Win32::Security::WinTrust::{
    CRYPT_PROVIDER_SGNR, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
    WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
    WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData,
    WinVerifyTrust,
};

/// `WinVerifyTrust` の `hwnd` に渡す「UI を出さない」印（`INVALID_HANDLE_VALUE`）。
///
/// `WTD_UI_NONE` と併せて**必ず**指定する。ジョブスレッドから呼ぶので、証明書の信頼を
/// 尋ねるダイアログが出ると誰も応えられないまま固まる。
const NO_UI_WINDOW: HWND = HWND(-1isize as *mut core::ffi::c_void);

/// 証明書の表示名を読む際の上限。`CertGetNameStringW` は必要長を返すので本来は不要だが、
/// 壊れた証明書で異常な長さを返された場合に確保量を抑える。
const MAX_NAME_CHARS: usize = 1024;

pub struct AuthenticodeVerifier;

impl SignatureVerifier for AuthenticodeVerifier {
    fn verify(&self, path: &Path) -> Result<SignatureReport, AppError> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            // 途中に NUL があるパスは PCWSTR にした時点で別のパスになる。黙って別ファイルを
            // 検証するより、検証しなかったと言う。
            return Err(AppError::InvalidPath(path.display().to_string()));
        }
        wide.push(0);

        let mut file_info = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: windows::core::PCWSTR(wide.as_ptr()),
            hFile: HANDLE::default(),
            pgKnownSubject: std::ptr::null_mut(),
        };
        let mut data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            // 失効確認はチェーン全体に掛ける。**ここを切ると、このモジュールの存在理由
            // （信頼判定の結論を出す）が失われる**——失効した証明書で署名された配布物を
            // 「有効」と表示するのは、判定しないより悪い。ルート自身は自己署名で失効の
            // 概念が無いため除外する。
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 {
                pFile: &mut file_info,
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
            ..Default::default()
        };
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;

        // SAFETY: `data` / `file_info` / `wide` はこの関数が生きている間だけ参照され、
        // `WinVerifyTrust` の呼び出し中に移動しない。
        let status = unsafe {
            WinVerifyTrust(
                NO_UI_WINDOW,
                &mut action,
                &mut data as *mut WINTRUST_DATA as *mut core::ffi::c_void,
            )
        };
        // `TRUST_E_NOSIGNATURE` は「署名が無い」と「署名はあるが読み取れない」の両方で返る。
        // 区別は直後の `GetLastError` にしか出ない（MSDN の検証サンプルと同じ手順）ので、
        // 他の Win32 呼び出しを挟む前に読む。
        let last_error = unsafe { GetLastError() }.0 as i32;

        let details = unsafe { collect_details(data.hWVTStateData) };

        // 開いた検証状態は必ず閉じる。閉じ忘れると証明書チェーンごと漏れる。
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        unsafe {
            WinVerifyTrust(
                NO_UI_WINDOW,
                &mut action,
                &mut data as *mut WINTRUST_DATA as *mut core::ffi::c_void,
            );
        }

        // 署名が無いと判定したのに署名の中身が残っていることはない（署名者が取れなければ
        // チェーンも副署も空で返る）が、**片方だけ守ると不変条件にならない**。
        // 「署名されていません」の直後に署名者やタイムスタンプが並ぶ表示は、この画面が
        // 出してはいけない種類の矛盾なので、判定と中身をここで一度に揃える。
        let trust = classify(status, last_error);
        let (chain, timestamp) = if trust.has_signature() {
            details
        } else {
            (Vec::new(), None)
        };
        Ok(SignatureReport {
            trust,
            chain,
            timestamp,
        })
    }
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
