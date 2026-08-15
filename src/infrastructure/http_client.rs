//! 共有 HTTP クライアント生成。
//!
//! reqwest を `rustls-no-provider` 構成にしているため (ARM64 Windows で
//! aws-lc-sys のビルドを回避する目的)、暗号 provider が未指定となる。
//! `reqwest::Client` を生成する前に ring provider をプロセス既定として
//! 登録しないと TLS 設定の構築で panic するため、本モジュールの
//! コンストラクタ経由で生成を一本化する。
//!
//! 一本化した以上、全クライアントに共通で効かせたい設定もここへ置く。現在は
//! ring provider の登録に加えて接続段階の再試行方針（[`retry_policy`]）を載せている。
//! `reqwest::Client::builder()` を直に呼ぶと両方とも抜けるので、必ず [`builder`] を通す。

use std::sync::Once;

static INIT: Once = Once::new();

/// rustls の ring provider をプロセス既定として一度だけ登録する。
///
/// 既に他経路で登録済みの場合は `install_default` がエラーを返すが、
/// その場合は無視してよい (登録済みであれば目的は達成されている)。
pub fn ensure_crypto_provider() {
    INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// 全クライアント共通の設定を載せた `ClientBuilder` を返す。
///
/// ring provider の登録と再試行方針をここで済ませるため、`reqwest::Client::builder()`
/// を直に呼ばず必ずこれを通す。個別の timeout やリダイレクト方針は呼び出し側で足す。
pub(crate) fn builder() -> reqwest::ClientBuilder {
    ensure_crypto_provider();
    reqwest::Client::builder().retry(retry_policy())
}

/// 既定構成の `reqwest::Client` を生成する。
///
/// 散在する `reqwest::Client::new()` の置き換えとして用いる。
pub(crate) fn new_client() -> reqwest::Client {
    builder()
        .build()
        .expect("既定構成の HTTP クライアントは生成できるはず")
}

/// ローカルポートを確保できなかった接続だけを再試行する方針（#1692）。
///
/// Windows は外向き接続のローカルポートを自動で選ぶが、短時間に大量の接続を張ると
/// たまに確保に失敗する。実測では 2 種類出る。
///
/// - `WSAENOBUFS` (10055) — 段階は `tcp bind local error`。通常の負荷で出るのはこちら。
/// - `WSAEADDRINUSE` (10048) — 段階は `tcp connect error`。宛先が多く飽和した状態で出る。
///
/// どちらも直後に張り直すと成功する（生ソケットでの実測）。放置すると HTTP を使う
/// テスト全体が 400,000 接続あたり数件の割合でくじを引き、全件実行 20〜30 回に 1 回
/// どれかが赤くなる。本番でも同じ経路で偽のエラーになりうるので、クライアント生成を
/// 一本化したこの場所で吸収する。
///
/// 分類を [`is_transient_local_socket_error`] だけに絞るのが要点。**ローカルポートの
/// 確保に失敗した＝接続が確立しておらず、リクエストは 1 バイトも送られていない**ので、
/// 再送は POST でも安全である。逆に `ConnectionRefused` のような「相手が居ない」失敗まで
/// 拾うと、失敗を待つ側のテストが待たされるうえ、本物の障害を隠す。
///
/// 実測では 1 回の再送で全件（5/5）拾えたが、上限は既定と同じ 2 回のまま明示しておく。
/// 併せて reqwest 側の予算（既定で 20% の追加負荷まで）が効くので、相手が継続的に落ちて
/// いても再試行が嵐にはならない。ボディを複製できないストリーミング送信は reqwest が
/// 再送対象から外すため、アップロードの二重送信も起きない。
///
/// なお本プロジェクトは reqwest の `http2` / `http3` を無効にしているため、既定方針
/// （protocol NACK の再試行）は実質何も再試行しない。置き換えで失うものは無い。
fn retry_policy() -> reqwest::retry::Builder {
    reqwest::retry::for_host(AnyHost)
        .classify_fn(|req_rep| {
            let transient = is_transient_local_socket_error(req_rep.error());
            if transient {
                req_rep.retryable()
            } else {
                req_rep.success()
            }
        })
        .max_retries_per_request(2)
}

/// `retry::for_host` の scope をホスト非依存にするための番人。
///
/// 相手はクラウド各社・WebDAV・S3 互換・テストのモックと開きがあり、ホストで絞る意味が
/// 無い。`Scope` トレイトは実装できない（引数型が非公開）ので、常に真の比較子を渡す。
struct AnyHost;

impl PartialEq<&str> for AnyHost {
    fn eq(&self, _: &&str) -> bool {
        true
    }
}

/// WinSock の `WSAEADDRINUSE`。`std::io::ErrorKind::AddrInUse` へ落ちる。
const WSAEADDRINUSE: i32 = 10048;
/// WinSock の `WSAENOBUFS`。対応する [`std::io::ErrorKind`] が無く `Uncategorized` へ
/// 落ちるため、`ErrorKind` では判別できない。だから生の OS エラー番号で見る。
const WSAENOBUFS: i32 = 10055;

/// エラーチェーンに「ローカルポートを確保できなかった」I/O エラーが含まれるか。
///
/// reqwest のエラーは `reqwest::Error` → hyper-util の接続エラー → `std::io::Error` と
/// 包まれて届くため、`source()` を辿って `io::Error` を取り出す必要がある。
fn is_transient_local_socket_error(err: Option<&(dyn std::error::Error + 'static)>) -> bool {
    let mut current = err;
    while let Some(e) = current {
        if let Some(io) = e.downcast_ref::<std::io::Error>()
            && matches!(io.raw_os_error(), Some(WSAEADDRINUSE | WSAENOBUFS))
        {
            return true;
        }
        current = e.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    /// `source()` を持つだけの入れ物。reqwest の包み方を模す。
    #[derive(Debug)]
    struct Wrapper(Box<dyn std::error::Error + Send + Sync + 'static>);

    impl std::fmt::Display for Wrapper {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("wrapper")
        }
    }

    impl std::error::Error for Wrapper {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self.0.as_ref())
        }
    }

    fn wrap(depth: usize, inner: io::Error) -> Wrapper {
        let mut e: Box<dyn std::error::Error + Send + Sync + 'static> = Box::new(inner);
        for _ in 1..depth {
            e = Box::new(Wrapper(e));
        }
        Wrapper(e)
    }

    /// `WSAENOBUFS` を `ErrorKind` で判別しようとしても届かないことを固定する。
    ///
    /// 実際に出るのはこちらなので、`ErrorKind` で書いた判定は「通常の負荷では一度も
    /// 発火しない」分類器になる（#1692 の実装で一度そうなった）。生の OS エラー番号で
    /// 見る理由をここに残す。
    #[test]
    fn wsaenobufs_has_no_dedicated_error_kind() {
        let raw = io::Error::from_raw_os_error(WSAENOBUFS);
        assert_ne!(raw.kind(), io::ErrorKind::AddrInUse);
        assert_ne!(raw.kind(), io::ErrorKind::OutOfMemory);
        assert_eq!(raw.raw_os_error(), Some(WSAENOBUFS));
    }

    #[test]
    fn a_nested_addr_in_use_is_transient() {
        let e = wrap(3, io::Error::from_raw_os_error(WSAEADDRINUSE));
        assert!(is_transient_local_socket_error(Some(&e)));
    }

    #[test]
    fn a_nested_no_buffer_space_is_transient() {
        let e = wrap(3, io::Error::from_raw_os_error(WSAENOBUFS));
        assert!(is_transient_local_socket_error(Some(&e)));
    }

    #[test]
    fn a_refused_connection_is_not_transient() {
        let e = wrap(3, io::Error::from(io::ErrorKind::ConnectionRefused));
        assert!(!is_transient_local_socket_error(Some(&e)));
    }

    /// 相手が居ない側の代表として、実際に接続を拒否させて生のエラーで測る。
    /// 合成した `ErrorKind` だけで塞ぐと、OS が返す番号が違ったときに素通しする。
    #[test]
    fn a_real_refused_connection_is_not_transient() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        drop(listener);
        let err = std::net::TcpStream::connect(addr).expect_err("誰も待っていない");
        assert!(!is_transient_local_socket_error(Some(&err)));
    }

    #[test]
    fn a_chain_without_a_matching_code_is_not_transient() {
        let e = wrap(3, io::Error::from(io::ErrorKind::TimedOut));
        assert!(!is_transient_local_socket_error(Some(&e)));
    }

    #[test]
    fn no_error_is_not_transient() {
        assert!(!is_transient_local_socket_error(None));
    }
}
