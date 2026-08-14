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
    CERT_CHAIN_PARA, CERT_CHAIN_POLICY_BASE, CERT_CHAIN_POLICY_IGNORE_CA_REV_UNKNOWN_FLAG,
    CERT_CHAIN_POLICY_IGNORE_CTL_SIGNER_REV_UNKNOWN_FLAG,
    CERT_CHAIN_POLICY_IGNORE_END_REV_UNKNOWN_FLAG, CERT_CHAIN_POLICY_IGNORE_ROOT_REV_UNKNOWN_FLAG,
    CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_SSL, CERT_CHAIN_POLICY_STATUS,
    CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY, CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
    CERT_CONTEXT, CERT_OPEN_STORE_FLAGS, CERT_STORE_ADD_ALWAYS, CERT_STORE_PROV_MEMORY,
    CERT_USAGE_MATCH, CTL_USAGE, CertAddEncodedCertificateToStore, CertCloseStore,
    CertCreateCertificateContext, CertFreeCertificateChain, CertFreeCertificateContext,
    CertGetCertificateChain, CertOpenStore, CertVerifyCertificateChainPolicy, HCERTCHAINENGINE,
    HCERTSTORE, HTTPSPolicyCallbackData, HTTPSPolicyCallbackData_0, USAGE_MATCH_TYPE_AND,
    X509_ASN_ENCODING, szOID_PKIX_KP_SERVER_AUTH,
};
use windows_core::{PCSTR, PSTR, PWSTR};

/// サーバー証明書チェーンを OS の信頼設定で検証する抽象。
///
/// 引数は DER のリーフ ＋ 中間証明書（サーバーが提示した順）とホスト名だけで、rustls にも
/// Win32 にも依存しない。真を返すのは「**外部アプリへ引き渡しても向こうが同じ判断をする**」と
/// 言い切れるときだけで、判定できなければ偽に倒す（安全側 ＝ ブラウザー経路）。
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
/// # 用途（EKU）の要求
///
/// `RequestedUsage` に **TLS サーバー認証**（`szOID_PKIX_KP_SERVER_AUTH`）を指定する。
/// 指定しないと用途で絞り込まれず、schannel が拒む「信頼 CA が発行しているが serverAuth では
/// 使えない証明書」まで通してしまい、こちらだけ真になって Office 側で無音の失敗になる。
///
/// # ネットワークへ出ない
///
/// `CERT_CHAIN_DISABLE_AIA` で不足中間証明書の取得を抑止し、失効確認は
/// `CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY` ＝ **キャッシュ済みの情報だけ**で行う。判定は
/// ハンドシェイク中に走るため、ここで外向きの取得を始めると接続がその分待たされる。
/// 中間証明書を送らないサーバーは「検証できない」と出るが、その帰結はブラウザー経路への
/// フォールバックなので安全側に倒れる。
///
/// 失効の扱いは非対称にする — **失効済みと分かっているものは落とし、不明は通す**
/// （`CERT_CHAIN_POLICY_IGNORE_*_REV_UNKNOWN_FLAG`）。取りに行かない以上「不明」は普通に起こる
/// ので、それを失敗にすると正常な証明書までブラウザー経路へ落ちて機能が死ぬ。一方でキャッシュ上
/// 失効済みと分かっているものを通すと、schannel は拒むのにこちらは真 ＝ 避けたい偽陽性になる。
fn verify_chain(chain: &[&[u8]], server_name: Option<&str>) -> Result<(), String> {
    verify_chain_with(chain, server_name, szOID_PKIX_KP_SERVER_AUTH, None)
}

/// [`verify_chain`] の本体。
///
/// テストのために 2 つだけ差し替えられるようにしてある（本番は前者が
/// `szOID_PKIX_KP_SERVER_AUTH`、後者が `None` ＝ 既定のチェーンエンジン ＝ マシンの信頼設定）:
///
/// - `usage_oid` — 要求する用途（EKU）。用途で確かに絞れていることを確かめる
/// - `engine` — チェーンエンジン。信頼ルートを差し替えた専用エンジンを渡せば、**マシンの
///   証明書ストアを一切変更せずに**「信頼できる CA が発行した証明書」側を検証できる
fn verify_chain_with(
    chain: &[&[u8]],
    server_name: Option<&str>,
    usage_oid: PCSTR,
    engine: Option<HCERTCHAINENGINE>,
) -> Result<(), String> {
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

        // 要求する用途。`para` が指すのでチェーン構築まで生かしておく。
        let mut usages = [PSTR(usage_oid.0.cast_mut())];
        let para = CERT_CHAIN_PARA {
            cbSize: size_of::<CERT_CHAIN_PARA>() as u32,
            RequestedUsage: CERT_USAGE_MATCH {
                dwType: USAGE_MATCH_TYPE_AND,
                Usage: CTL_USAGE {
                    cUsageIdentifier: usages.len() as u32,
                    rgpszUsageIdentifier: usages.as_mut_ptr(),
                },
            },
            ..Default::default()
        };
        let mut chain_context: *mut CERT_CHAIN_CONTEXT = null_mut();
        CertGetCertificateChain(
            engine,
            leaf_context.0,
            None,
            Some(store.0),
            &para,
            CERT_CHAIN_CACHE_END_CERT
                | CERT_CHAIN_DISABLE_AIA
                | CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT
                | CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY,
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
        // 失効「不明」だけを許す（取りに行かない以上ふつうに起こる）。失効済みと分かって
        // いるものは通さない。
        let ignore_unknown_revocation = CERT_CHAIN_POLICY_IGNORE_END_REV_UNKNOWN_FLAG
            | CERT_CHAIN_POLICY_IGNORE_CA_REV_UNKNOWN_FLAG
            | CERT_CHAIN_POLICY_IGNORE_CTL_SIGNER_REV_UNKNOWN_FLAG
            | CERT_CHAIN_POLICY_IGNORE_ROOT_REV_UNKNOWN_FLAG;
        let (policy_oid, policy_para) = match server_name {
            Some(_) => (
                CERT_CHAIN_POLICY_SSL,
                CERT_CHAIN_POLICY_PARA {
                    cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
                    dwFlags: ignore_unknown_revocation,
                    pvExtraPolicyPara: std::ptr::from_mut(&mut ssl_para).cast(),
                },
            ),
            None => (
                CERT_CHAIN_POLICY_BASE,
                CERT_CHAIN_POLICY_PARA {
                    cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
                    dwFlags: ignore_unknown_revocation,
                    pvExtraPolicyPara: null_mut(),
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
        CERT_CHAIN_ENGINE_CONFIG, CertCloseStore, CertCreateCertificateChainEngine,
        CertEnumCertificatesInStore, CertFreeCertificateChainEngine, CertOpenSystemStoreW,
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

    pub(super) fn self_signed_der() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(SELF_SIGNED_DER_BASE64)
            .expect("fixture is valid base64")
    }

    /// マシンの信頼ルートストアの証明書を DER で列挙する。
    ///
    /// 空（＝ストアを開けない／1 件も読めない）のときは信頼できる証明書を使うテストを
    /// スキップする。サンドボックス下のテストプロセスからは列挙結果が空になることがあり、
    /// それは実装の欠陥ではないため失敗にしない。
    pub(super) fn all_root_ders() -> Vec<Vec<u8>> {
        let mut ders = Vec::new();
        unsafe {
            let Ok(store) = CertOpenSystemStoreW(None, windows_core::w!("ROOT")) else {
                return ders;
            };
            let mut context = CertEnumCertificatesInStore(store, None);
            while !context.is_null() {
                ders.push(
                    std::slice::from_raw_parts(
                        (*context).pbCertEncoded,
                        (*context).cbCertEncoded as usize,
                    )
                    .to_vec(),
                );
                context = CertEnumCertificatesInStore(store, Some(context));
            }
            let _ = CertCloseStore(Some(store), 0);
        }
        ders
    }

    /// 信頼ルートストアから、単体で連鎖検証を通せる証明書を 1 つ探す。
    ///
    /// ルート証明書はそれ自身が信頼の起点なので、リーフとして渡してもチェーンは成立する。
    /// 期限切れ・用途制限付きのルートも混ざっているため、**最初に通ったもの**を採る。
    pub(super) fn a_trusted_root_der() -> Option<Vec<u8>> {
        all_root_ders()
            .into_iter()
            .find(|der| verify_chain(&[der], None).is_ok())
    }

    /// 信頼できる証明書が要るテストの前置き。ストアが空の環境ではスキップする。
    fn trusted_root_or_skip() -> Option<Vec<u8>> {
        if all_root_ders().is_empty() {
            eprintln!("信頼ルートストアを列挙できない環境のためスキップする");
            return None;
        }
        Some(a_trusted_root_der().expect("信頼ルートストアに検証できる証明書が 1 つも無い"))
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
        //
        // 失効確認をキャッシュ限定で有効にしている（＝ほとんどの証明書で「不明」になる）ため、
        // ここが通ることは「不明を失敗にしていない」ことの担保も兼ねる。倒すと正常な証明書まで
        // ブラウザー経路へ落ちて機能が死ぬ。
        let Some(der) = trusted_root_or_skip() else {
            return;
        };
        assert!(verify_chain(&[&der], None).is_ok());
    }

    #[test]
    fn test_host_name_mismatch_is_not_trusted() {
        // 指紋 TOFU は名前を見ないので、名前照合はここでしか効かない。信頼ルートは
        // サーバー証明書ではないため、SSL ポリシーを通せばホスト名で必ず落ちる。
        let Some(der) = trusted_root_or_skip() else {
            return;
        };
        assert!(verify_chain(&[&der], None).is_ok());
        assert!(verify_chain(&[&der], Some("nas.example.invalid")).is_err());
    }

    // ─── 信頼ストアを触らずに「信頼できる CA が発行した証明書」を検証する ──────
    //
    // 専用のチェーンエンジン（`hExclusiveRoot`）に固定値の CA だけを信頼ルートとして与える。
    // マシンの証明書ストアを一切変更せずに済むので CI でも回り、実運用の HTTPS
    // （CA → リーフの 2 段・SAN・EKU serverAuth）と同じ形を通せる。

    /// テスト用 CA（`CN=NextFiler Fixture CA`、有効期限 2126 年）の DER。
    const FIXTURE_CA_DER_BASE64: &str = concat!(
        "MIIDVDCCAjygAwIBAgIUNm31Z/0FxC2q0Z1AUibFfiCi9l0wDQYJKoZIhvcNAQELBQAwQTEdMBsGA1UEAwwUTmV4dEZpbGVy",
        "IEZpeHR1cmUgQ0ExIDAeBgNVBAoMF05leHRGaWxlciBUZXN0IEZpeHR1cmVzMCAXDTI2MDcyNjA3MjcyN1oYDzIxMjYwNzAy",
        "MDcyNzI3WjBBMR0wGwYDVQQDDBROZXh0RmlsZXIgRml4dHVyZSBDQTEgMB4GA1UECgwXTmV4dEZpbGVyIFRlc3QgRml4dHVy",
        "ZXMwggEiMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEKAoIBAQDaS4YLwRxmQYbiF9/hUM5NCR74yw3fGoj7o78qbJWD22kzG6DN",
        "tRNTo6Y+ybi4WfwBDEvBCSRT5kAf5zUyKbf/W8Kgb/+qynE1By8NItVfPNLy7rb80XgBqUmZrAYIOMhPEQbkS4fcWdStM98V",
        "XEqsqAllfmOU+AOUgvMuVFonaytzCIL2U+a6C7eBpdS/Wu8d5B9g/fejP9att5wDdJwCUTqaANIKOe0/LY4oKeR2HKJMmjhY",
        "fjQFfE54Nq9D1xRxAklimDCxIHpp1nGMBngs5vI4B/VEjKQBXldYjaOTRUJ8pKpTNv5opt09uqPxpA2CZaUvhFbkDbGsrDUL",
        "RrKLAgMBAAGjQjBAMA8GA1UdEwEB/wQFMAMBAf8wDgYDVR0PAQH/BAQDAgEGMB0GA1UdDgQWBBTYvNGOAvbIQjIEoz84A1WA",
        "yFo1VjANBgkqhkiG9w0BAQsFAAOCAQEAov0gTpDUNGG+pSDqUqcmHbcGhw1dngMZ8FAoNrphC1v/CfsN6Gn5qkONtS5yVZyB",
        "FsoenN5eyhPpW0JMZrMi5WTKiYDZ03R9WVa+d+SxPlZ+txcsuFDBpPWQ7U++sZ0KEwfh3sL3Mem+BKJq1jCueWuJLbJTSPsb",
        "B1uiWtN96QbtYYl/b9idzBM8Sc/aIpwCLjjh8iJ/ATqp4b2iOv1T+Y/c9IFjl8qMbpgOekI6Px34wi5gFrDs2vf6jmRjOU4v",
        "lBHLUauXvcJ+O8By5pakKElzCotDz3nL7i5v/o7/rMGVBBQse79IbJX9PSxWUBylDZ1W0ZsWNUwPKFdVkub19g==",
    );

    /// 上の CA が発行したサーバー証明書（SAN `nextfiler-fixture.invalid`、EKU serverAuth）。
    const FIXTURE_LEAF_DER_BASE64: &str = concat!(
        "MIIDtDCCApygAwIBAgIUcudpZce5TMR+LV5tm1UdKaTjk2IwDQYJKoZIhvcNAQELBQAwQTEdMBsGA1UEAwwUTmV4dEZpbGVy",
        "IEZpeHR1cmUgQ0ExIDAeBgNVBAoMF05leHRGaWxlciBUZXN0IEZpeHR1cmVzMCAXDTI2MDcyNjA3MjcyN1oYDzIxMjYwNzAy",
        "MDcyNzI3WjBGMSIwIAYDVQQDDBluZXh0ZmlsZXItZml4dHVyZS5pbnZhbGlkMSAwHgYDVQQKDBdOZXh0RmlsZXIgVGVzdCBG",
        "aXh0dXJlczCCASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAOA/BaD6wzbP+PWfjBNFxFCvZHxT2dL8s6gvIyEL30HJ",
        "E7CNCOCcQVtcCD7aV8H+X0Y2UNs9wR3FGZOgeXaVTPByX8D5pUMRSkgry/s/n43dT769V7SdKgaSEj9ERkNfH5vLURMgKPBi",
        "bol4ezgdTp+kpHzZQMVAClJxb1DJprsyKwlt1xQ2eXvEFGYWJ8FEfrhitxhQCUMeZXuGYCm9teTiv5lJWMGMc+7HYu414AzW",
        "xlTbH5VDn42GVPA8i/VLNMGtTRP1IrW+zbPeFPB1NSZtfPQcfTYb5gGH0Kvu2tUc/r2sU5FwTycRUXBsB6AOQKYZMzHVaBkH",
        "7U3h93yn098CAwEAAaOBnDCBmTAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIFoDATBgNVHSUEDDAKBggrBgEFBQcDATAk",
        "BgNVHREEHTAbghluZXh0ZmlsZXItZml4dHVyZS5pbnZhbGlkMB0GA1UdDgQWBBTTCv65FDa0UaNUMjsS6gqrqY9aUjAfBgNV",
        "HSMEGDAWgBTYvNGOAvbIQjIEoz84A1WAyFo1VjANBgkqhkiG9w0BAQsFAAOCAQEABK1XwEmrDZBdrFdLouQEmAIiHQi4Tpwg",
        "D02bx18x6k+Gx57q/jjrV7TnbWB+obzb3u7G+YyH+NYF/xua8CF//Uqfer3DMoZDM+2KhfK2eZvlIqX5XCUCixVrnA+Z21l2",
        "JTwcR8OQQrkfbYURJMzfLUQQGCAIxWfRAsgs3HRnZLEIQrP3DldDfLwBmxBOZbtHOmL3yuXqWJrgFfjCZ9Ae+hWVpo9AvS3s",
        "EiWEIi6pB/Nmz8YYVv/a82/kmEqAW7zSDTsBx5PSmdnHdcyMvd/z975PCbIMc4pKI+t3ECBRjlFlOhYDiciqSDNhZ53HjYvu",
        "WmlIiUSgCDj7mrZkeyEhHA==",
    );

    const FIXTURE_LEAF_HOST: &str = "nextfiler-fixture.invalid";
    const CODE_SIGNING: PCSTR = windows_core::s!("1.3.6.1.5.5.7.3.3");

    fn decode(base64_der: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(base64_der)
            .expect("fixture is valid base64")
    }

    /// 固定値 CA だけを信頼ルートに持つチェーンエンジン。`Drop` で解放する。
    struct FixtureEngine {
        engine: HCERTCHAINENGINE,
        _root_store: CertStoreGuard,
    }

    impl FixtureEngine {
        fn new() -> Self {
            unsafe {
                let root_store = CertOpenStore(
                    CERT_STORE_PROV_MEMORY,
                    X509_ASN_ENCODING,
                    None,
                    CERT_OPEN_STORE_FLAGS(0),
                    None,
                )
                .expect("memory store");
                CertAddEncodedCertificateToStore(
                    Some(root_store),
                    X509_ASN_ENCODING,
                    &decode(FIXTURE_CA_DER_BASE64),
                    CERT_STORE_ADD_ALWAYS,
                    None,
                )
                .expect("add fixture CA");
                let config = CERT_CHAIN_ENGINE_CONFIG {
                    cbSize: size_of::<CERT_CHAIN_ENGINE_CONFIG>() as u32,
                    hExclusiveRoot: root_store,
                    ..Default::default()
                };
                let mut engine = HCERTCHAINENGINE::default();
                CertCreateCertificateChainEngine(&config, &mut engine).expect("chain engine");
                Self {
                    engine,
                    _root_store: CertStoreGuard(root_store),
                }
            }
        }
    }

    impl Drop for FixtureEngine {
        fn drop(&mut self) {
            unsafe { CertFreeCertificateChainEngine(Some(self.engine)) }
        }
    }

    /// 信頼できる CA が発行したサーバー証明書は、ホスト名が一致すれば検証できる。
    ///
    /// 本番と同じ条件（serverAuth 要求・キャッシュ限定の失効確認・SSL ポリシー）を一度に通す
    /// 経路で、**「不明」な失効情報で正常な証明書まで落としていない**ことの担保でもある
    /// （PR#1040 レビュー [P1] の対応で失効確認を有効にしたため）。
    #[test]
    fn test_ca_issued_certificate_is_trusted_for_its_host() {
        let engine = FixtureEngine::new();
        let leaf = decode(FIXTURE_LEAF_DER_BASE64);
        assert_eq!(
            verify_chain_with(
                &[&leaf],
                Some(FIXTURE_LEAF_HOST),
                szOID_PKIX_KP_SERVER_AUTH,
                Some(engine.engine)
            ),
            Ok(())
        );
    }

    /// 同じ証明書でもホスト名が違えば検証できない（指紋 TOFU は名前を見ないので、ここが唯一の砦）。
    #[test]
    fn test_ca_issued_certificate_is_rejected_for_another_host() {
        let engine = FixtureEngine::new();
        let leaf = decode(FIXTURE_LEAF_DER_BASE64);
        assert!(
            verify_chain_with(
                &[&leaf],
                Some("nas.example.invalid"),
                szOID_PKIX_KP_SERVER_AUTH,
                Some(engine.engine)
            )
            .is_err()
        );
    }

    /// TLS サーバー認証に使えない証明書は、信頼できる CA のものでも検証できない（PR#1040
    /// レビュー [P1]）。`RequestedUsage` を指定しないと用途で絞られず、schannel が拒むものまで
    /// 真になり、Office 側だけが失敗して空の Office が残る。
    ///
    /// 材料は同じ証明書（EKU は serverAuth のみ）で、**要求する用途だけ**を変える。ほかの条件は
    /// 上のテストで通ると分かっているので、落ちる理由は用途だと言い切れる。
    #[test]
    fn test_certificate_not_valid_for_the_requested_usage_is_rejected() {
        let engine = FixtureEngine::new();
        let leaf = decode(FIXTURE_LEAF_DER_BASE64);
        assert!(
            verify_chain_with(
                &[&leaf],
                Some(FIXTURE_LEAF_HOST),
                CODE_SIGNING,
                Some(engine.engine)
            )
            .is_err()
        );
    }

    /// 自己署名は、その CA を信頼しているエンジンで見ても検証できない（連鎖しないため）。
    #[test]
    fn test_self_signed_is_rejected_even_by_the_fixture_engine() {
        let engine = FixtureEngine::new();
        let der = self_signed_der();
        assert!(
            verify_chain_with(
                &[&der],
                Some(SELF_SIGNED_HOST),
                szOID_PKIX_KP_SERVER_AUTH,
                Some(engine.engine)
            )
            .is_err()
        );
    }

    #[test]
    fn test_malformed_and_empty_chains_are_not_trusted() {
        // 証明書として解析できない入力・空チェーンでも panic せず「信頼しない」に倒す。
        let garbage = vec![0x30, 0x82, 0x00, 0x01];
        assert!(!WindowsChainVerifier.is_trusted(&[&garbage], "nas.example.invalid"));
        assert!(!WindowsChainVerifier.is_trusted(&[], "nas.example.invalid"));
    }
}
