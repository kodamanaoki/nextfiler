//! 提示されたサーバー証明書チェーンを **Windows の証明書ストア**で検証する（#1035）。
//!
//! 本プロジェクトの TLS 検証は指紋 TOFU（親モジュール [`crate::infrastructure::cert_tofu`]）
//! だけで、公的 CA チェーンもホスト名も見ない。それは自己署名の NAS へ繋ぐためには正しいが、
//! 「この接続を**外部アプリ**（デスクトップ Office）へ引き渡してよいか」の判断には足りない。
//! Office は NextFiler の TOFU 判断を知らず schannel で検証をやり直すため、こちらが繋がって
//! いても向こうは TLS ハンドシェイクで切る。しかも `ShellExecuteW` は URI を渡した時点で成功を
//! 返すので、**失敗を検出してフォールバックできない**（空の Office が起動して終わる）。
//!
//! そこで「Office / schannel と**同じ** Windows 証明書ストアで検証できる証明書か」を
//! ハンドシェイク中に判定し、[`CapturedCert`](super::CapturedCert) へ持たせる。判定できる接続に
//! 限って Office 直リンクを出す（[`WebDavFileSystem`](crate::infrastructure::webdav_filesystem)）。
//!
//! # 構成
//!
//! - [`ChainVerifier`] — DER チェーンとホスト名だけを受ける抽象。呼び出し側（rustls の検証器）は
//!   Win32 を知らずに済み、テストは偽実装を挿せる。
//! - [`WindowsChainVerifier`] — crypt32（`CertGetCertificateChain` +
//!   `CertVerifyCertificateChainPolicy`）による実装。Win32 依存はこの型の中だけに閉じる。

use std::fmt::Debug;
use std::ptr::null_mut;
use windows::Win32::Security::Cryptography::{
    AUTHTYPE_SERVER, CERT_CHAIN_CACHE_END_CERT, CERT_CHAIN_CONTEXT, CERT_CHAIN_DISABLE_AIA,
    CERT_CHAIN_PARA, CERT_CHAIN_POLICY_BASE, CERT_CHAIN_POLICY_FLAGS, CERT_CHAIN_POLICY_PARA,
    CERT_CHAIN_POLICY_SSL, CERT_CHAIN_POLICY_STATUS, CERT_CONTEXT, CERT_OPEN_STORE_FLAGS,
    CERT_STORE_ADD_ALWAYS, CERT_STORE_PROV_MEMORY, CertAddEncodedCertificateToStore,
    CertCloseStore, CertCreateCertificateContext, CertFreeCertificateChain,
    CertFreeCertificateContext, CertGetCertificateChain, CertOpenStore,
    CertVerifyCertificateChainPolicy, HCERTSTORE, HTTPSPolicyCallbackData,
    HTTPSPolicyCallbackData_0, X509_ASN_ENCODING,
};
use windows_core::PWSTR;

/// サーバー証明書チェーンを OS の信頼設定で検証する抽象。
///
/// 引数は DER のリーフ ＋ 中間証明書（サーバーが提示した順）とホスト名だけで、rustls にも
/// Win32 にも依存しない。真を返すのは「**外部アプリへ引き渡しても向こうが同じ判断をする**」と
/// 言い切れるときだけで、判定できなければ偽に倒す（安全側 ＝ ブラウザ経路）。
pub trait ChainVerifier: Debug + Send + Sync {
    /// `chain[0]` をリーフ、以降を中間証明書として、`host` 向けのサーバー証明書として
    /// 検証できるかを返す。
    fn is_trusted(&self, chain: &[&[u8]], host: &str) -> bool;
}

/// Windows 証明書ストア（crypt32）でチェーンを検証する [`ChainVerifier`]。
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsChainVerifier;

impl ChainVerifier for WindowsChainVerifier {
    fn is_trusted(&self, chain: &[&[u8]], host: &str) -> bool {
        match verify_chain(chain, Some(host)) {
            Ok(()) => true,
            Err(reason) => {
                // 失敗は日常（自己署名の NAS が典型）。接続自体は TOFU で成立するため警告にしない。
                log::debug!("certificate chain is not trusted by Windows for {host}: {reason}");
                false
            }
        }
    }
}

/// `CertCreateCertificateContext` で作った証明書コンテキストの寿命管理。
struct CertContextGuard(*mut CERT_CONTEXT);

impl Drop for CertContextGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CertFreeCertificateContext(Some(self.0));
        }
    }
}

/// `CertOpenStore` で開いたストアの寿命管理。
struct CertStoreGuard(HCERTSTORE);

impl Drop for CertStoreGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CertCloseStore(Some(self.0), 0);
        }
    }
}

/// `CertGetCertificateChain` が構築したチェーンコンテキストの寿命管理。
struct CertChainGuard(*mut CERT_CHAIN_CONTEXT);

impl Drop for CertChainGuard {
    fn drop(&mut self) {
        unsafe { CertFreeCertificateChain(self.0) }
    }
}

/// 末尾に NUL を足した UTF-16 バッファへ変換する（`PWSTR` 用）。
fn to_wide_nul(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// チェーンを構築して信頼ポリシーを適用する。成功なら `Ok(())`、それ以外は理由を返す。
///
/// `server_name` に `Some` を渡すと SSL ポリシー（`CERT_CHAIN_POLICY_SSL` ＋ `AUTHTYPE_SERVER`）で
/// **ホスト名も照合する** — 指紋 TOFU は名前を一切見ないため、「Windows 的には有効だが別ホスト
/// 向け」の証明書をここで落とさないと、Office へ渡してから無音で失敗する。`None` は連鎖検証
/// だけの `CERT_CHAIN_POLICY_BASE`（名前照合を切り離してテストするための入口で、本番は常に
/// `Some`）。
///
/// # ネットワークへ出ない
///
/// `CERT_CHAIN_DISABLE_AIA` で不足中間証明書の取得を抑止し、失効確認のフラグも立てない。
/// 判定はハンドシェイク中に走るため、ここで外向きの取得を始めると接続がその分待たされる。
/// 中間証明書を送らないサーバーは「検証できない」と出るが、その帰結はブラウザ経路への
/// フォールバックなので安全側に倒れる。失効確認を省くのも同じ理由で、失効済み証明書は
/// TOFU 側の指紋照合と、最終的には Office 自身の検証が受け持つ。
fn verify_chain(chain: &[&[u8]], server_name: Option<&str>) -> Result<(), String> {
    let (leaf, intermediates) = chain
        .split_first()
        .ok_or_else(|| "empty certificate chain".to_string())?;

    unsafe {
        let leaf_context = CertCreateCertificateContext(X509_ASN_ENCODING, leaf);
        if leaf_context.is_null() {
            return Err(format!(
                "CertCreateCertificateContext failed: {}",
                windows_core::Error::from_thread()
            ));
        }
        let leaf_context = CertContextGuard(leaf_context);

        // 中間証明書は一時メモリストアへ入れ、チェーン構築の追加ストアとして渡す。
        let store = CertOpenStore(
            CERT_STORE_PROV_MEMORY,
            X509_ASN_ENCODING,
            None,
            CERT_OPEN_STORE_FLAGS(0),
            None,
        )
        .map_err(|e| format!("CertOpenStore failed: {e}"))?;
        let store = CertStoreGuard(store);
        for der in intermediates {
            CertAddEncodedCertificateToStore(
                Some(store.0),
                X509_ASN_ENCODING,
                der,
                CERT_STORE_ADD_ALWAYS,
                None,
            )
            .map_err(|e| format!("CertAddEncodedCertificateToStore failed: {e}"))?;
        }

        let para = CERT_CHAIN_PARA {
            cbSize: size_of::<CERT_CHAIN_PARA>() as u32,
            ..Default::default()
        };
        let mut chain_context: *mut CERT_CHAIN_CONTEXT = null_mut();
        CertGetCertificateChain(
            None,
            leaf_context.0,
            None,
            Some(store.0),
            &para,
            CERT_CHAIN_CACHE_END_CERT | CERT_CHAIN_DISABLE_AIA,
            None,
            &mut chain_context,
        )
        .map_err(|e| format!("CertGetCertificateChain failed: {e}"))?;
        let chain_context = CertChainGuard(chain_context);

        // SSL ポリシーの追加パラメーター。`policy_para` が指すので検証まで生かしておく。
        let mut name = server_name.map(to_wide_nul).unwrap_or_default();
        let mut ssl_para = HTTPSPolicyCallbackData {
            Anonymous: HTTPSPolicyCallbackData_0 {
                cbStruct: size_of::<HTTPSPolicyCallbackData>() as u32,
            },
            dwAuthType: AUTHTYPE_SERVER,
            fdwChecks: 0,
            pwszServerName: PWSTR(name.as_mut_ptr()),
        };
        let (policy_oid, policy_para) = match server_name {
            Some(_) => (
                CERT_CHAIN_POLICY_SSL,
                CERT_CHAIN_POLICY_PARA {
                    cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
                    dwFlags: CERT_CHAIN_POLICY_FLAGS(0),
                    pvExtraPolicyPara: std::ptr::from_mut(&mut ssl_para).cast(),
                },
            ),
            None => (
                CERT_CHAIN_POLICY_BASE,
                CERT_CHAIN_POLICY_PARA {
                    cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
                    ..Default::default()
                },
            ),
        };

        let mut status = CERT_CHAIN_POLICY_STATUS {
            cbSize: size_of::<CERT_CHAIN_POLICY_STATUS>() as u32,
            ..Default::default()
        };
        let called = CertVerifyCertificateChainPolicy(
            policy_oid,
            chain_context.0,
            &policy_para,
            &mut status,
        );
        if !called.as_bool() {
            return Err(format!(
                "CertVerifyCertificateChainPolicy failed: {}",
                windows_core::Error::from_thread()
            ));
        }
        if status.dwError != 0 {
            return Err(format!("chain policy error 0x{:08X}", status.dwError));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use windows::Win32::Security::Cryptography::{
        CertCloseStore, CertEnumCertificatesInStore, CertOpenSystemStoreW,
    };

    /// 自己署名証明書（CN / SAN = `nextfiler-selfsigned.invalid`、有効期限 2120 年）の DER。
    ///
    /// どの CA にも連なっていないため Windows では**常に**検証できない。期限切れで結果が
    /// 変わらないよう遠い将来まで有効なものを固定値で置く（生成には秘密鍵が要り、実行時に
    /// 作ると鍵生成のぶんテストが遅くなる）。
    const SELF_SIGNED_DER_BASE64: &str = concat!(
        "MIIC/jCCAeagAwIBAgIJAIcx8KcwNjp+MA0GCSqGSIb3DQEBCwUAMCcxJTAjBgNVBAMTHG5leHRmaWxlci1zZWxmc2ln",
        "bmVkLmludmFsaWQwIBcNMjAwMTAxMDAwMDAwWhgPMjEyMDAxMDEwMDAwMDBaMCcxJTAjBgNVBAMTHG5leHRmaWxlci1z",
        "ZWxmc2lnbmVkLmludmFsaWQwggEiMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEKAoIBAQDJmCleEOl6ziN2ovzzZCWFmf8a",
        "B4yZmlosBsv9DVtLF1s7vSgnoZFYfuVQa9LF3+vPKYQx57eGD4yUEMjOY1L4JGp0C56mArHZyyknwn/wViJFznqcFYSx",
        "9nFpTJXc2ShO7+RSOIPX8LAHETEIDYTGGVhOVZWxvc0heUXFSGQK024+m0a6Wr3rlA3aslue8P2dDQGZWVrf0aG81FQE",
        "8uDSsW6wcWIQM+qYfYxijjlzj2zeuXdmmJQLWJi486imFGpCP5nd4RxsyoMswPsaseD/r6qI0Hh3gViU/qJmzvdf1Sec",
        "ihF5mEh6qFLasO6mspO8D+wQiAlqfqE+g5jiEYmBAgMBAAGjKzApMCcGA1UdEQQgMB6CHG5leHRmaWxlci1zZWxmc2ln",
        "bmVkLmludmFsaWQwDQYJKoZIhvcNAQELBQADggEBAFBdgmbhBfnJhViC5dHL+UolNUYcfBenWtJm2qV4ixZ2gpcNVF22",
        "t0tooG9Q82vnXpfOlHm1QfhOyg49vG1KUO6UzrSwMDf/ood95cxau/1vcsD8gwubDjR91bqB5mgLPil1WDb330gk+ih8",
        "NbVdhUDkS2r+UQHQQRJ6+Fv0IwnmhWbXMAycgnFR+9xTF4pMKF5PICZ6gBnX7ckPGWwZSWYrVRh2i/K3If4V48tzcgIc",
        "e2oDoBCMDIfRg7EwybqtFpkYtZxvEyP89IZw45BCuF1KJTbj08ZEovdzZpNUG2hWto97EsZJt7vl7jnvtUUQ+2V2yqP8",
        "61XoSIJvd9ljuIw=",
    );

    const SELF_SIGNED_HOST: &str = "nextfiler-selfsigned.invalid";

    fn self_signed_der() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(SELF_SIGNED_DER_BASE64)
            .expect("fixture is valid base64")
    }

    /// マシンの信頼ルートストアから、単体で連鎖検証を通せる証明書を 1 つ探す。
    ///
    /// ルート証明書はそれ自身が信頼の起点なので、リーフとして渡してもチェーンは成立する。
    /// 期限切れのルートも混ざっているため、**最初に通ったもの**を採る。
    fn a_trusted_root_der() -> Option<Vec<u8>> {
        unsafe {
            let store = CertOpenSystemStoreW(None, windows_core::w!("ROOT")).ok()?;
            let mut found = None;
            let mut context = CertEnumCertificatesInStore(store, None);
            while !context.is_null() {
                let der = std::slice::from_raw_parts(
                    (*context).pbCertEncoded,
                    (*context).cbCertEncoded as usize,
                )
                .to_vec();
                if verify_chain(&[&der], None).is_ok() {
                    found = Some(der);
                    // 列挙を打ち切るときは最後のコンテキストを解放する必要がある。
                    let _ = CertFreeCertificateContext(Some(context));
                    break;
                }
                context = CertEnumCertificatesInStore(store, Some(context));
            }
            let _ = CertCloseStore(Some(store), 0);
            found
        }
    }

    #[test]
    fn test_self_signed_certificate_is_not_trusted() {
        // 自己署名 ＝ #1030 で「Office が TLS ハンドシェイクで切る」ことを実機確認した構成。
        // ここが真になると空の Office が起動して終わる経路が復活してしまう。
        let der = self_signed_der();
        assert!(verify_chain(&[&der], Some(SELF_SIGNED_HOST)).is_err());
        // ホスト名は合っている（SAN 一致）。落ちる理由は連鎖検証の側であることを押さえる。
        assert!(verify_chain(&[&der], None).is_err());
        assert!(!WindowsChainVerifier.is_trusted(&[&der], SELF_SIGNED_HOST));
    }

    #[test]
    fn test_trusted_root_certificate_is_trusted() {
        // 「信頼できる証明書」側。マシンの信頼ルートを借りて、検証が通る経路が実在することを
        // 確かめる（固定値の証明書では失効・期限でいつか必ず壊れる）。
        let Some(der) = a_trusted_root_der() else {
            panic!("信頼ルートストアに検証できる証明書が 1 つも無い");
        };
        assert!(verify_chain(&[&der], None).is_ok());
    }

    #[test]
    fn test_host_name_mismatch_is_not_trusted() {
        // 指紋 TOFU は名前を見ないので、名前照合はここでしか効かない。信頼ルートは
        // サーバー証明書ではないため、SSL ポリシーを通せばホスト名で必ず落ちる。
        let Some(der) = a_trusted_root_der() else {
            panic!("信頼ルートストアに検証できる証明書が 1 つも無い");
        };
        assert!(verify_chain(&[&der], None).is_ok());
        assert!(verify_chain(&[&der], Some("nas.example.invalid")).is_err());
    }

    #[test]
    fn test_malformed_and_empty_chains_are_not_trusted() {
        // 証明書として解析できない入力・空チェーンでも panic せず「信頼しない」に倒す。
        let garbage = vec![0x30, 0x82, 0x00, 0x01];
        assert!(!WindowsChainVerifier.is_trusted(&[&garbage], "nas.example.invalid"));
        assert!(!WindowsChainVerifier.is_trusted(&[], "nas.example.invalid"));
    }
}
