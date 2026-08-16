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
/// 判定は [`should_retry`] の**2 条件の論理積**にするのが要点。
///
/// 1. **接続確立段階の失敗であること**（[`is_connect_stage`]）
/// 2. チェーンに上の OS エラー番号が居ること（[`has_local_socket_shortage`]）
///
/// 片方だけでは足りない。`WSAENOBUFS` は「ローカル bind に失敗した」専用の番号ではなく、
/// **確立済みソケットの送信でも返る**。番号だけで拾うと、サーバーへ届いた後に同じ番号で
/// 失敗した作成・移動・削除の POST を再送し、二重実行させうる。「リクエストは 1 バイトも
/// 送られていない」が言えるのは接続段階に限った性質なので、その前提自体を条件に入れる。
///
/// 逆に `ConnectionRefused` のような「相手が居ない」失敗まで拾わないのは、失敗を待つ側の
/// テストが待たされるうえ、本物の障害を隠すから。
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
            let err = req_rep.error();
            if should_retry(is_connect_stage(err), err) {
                req_rep.retryable()
            } else {
                req_rep.success()
            }
        })
        .max_retries_per_request(2)
}

/// 接続確立段階の失敗か。段階の判定は reqwest 自身に引かせる
/// （`hyper_util` の接続エラーがチェーンに居るかを見ている）。
fn is_connect_stage(err: Option<&(dyn std::error::Error + 'static)>) -> bool {
    err.and_then(|e| e.downcast_ref::<reqwest::Error>())
        .is_some_and(reqwest::Error::is_connect)
}

/// 再試行してよいか。2 条件の論理積である理由は [`retry_policy`] に書いた。
fn should_retry(connect_stage: bool, err: Option<&(dyn std::error::Error + 'static)>) -> bool {
    connect_stage && has_local_socket_shortage(err)
}

/// `retry::for_host` の scope をホスト非依存にするための番人。
///
/// 相手はクラウド各社・WebDAV・S3 互換・テストのモックと開きがあり、ホストで絞る意味が
/// 無い。`retry::scope::Scope` を自前で実装するには `http` クレートを直接の依存に足して
/// 引数型を書く必要があるので、依存を増やさずに済む「常に真の比較子」を渡す。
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
fn has_local_socket_shortage(err: Option<&(dyn std::error::Error + 'static)>) -> bool {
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
    fn a_nested_addr_in_use_is_a_local_shortage() {
        let e = wrap(3, io::Error::from_raw_os_error(WSAEADDRINUSE));
        assert!(has_local_socket_shortage(Some(&e)));
    }

    #[test]
    fn a_nested_no_buffer_space_is_a_local_shortage() {
        let e = wrap(3, io::Error::from_raw_os_error(WSAENOBUFS));
        assert!(has_local_socket_shortage(Some(&e)));
    }

    /// 再試行の可否は「接続段階」と「ローカルポート不足」の**両方**が要る。
    ///
    /// とくに **接続段階でない × 同じ OS エラー番号** を落とすことが要点。`WSAENOBUFS` は
    /// 確立済みソケットの送信でも返るので、番号だけで拾うとサーバーへ届いた後の
    /// 作成・移動・削除の POST を再送し、二重実行させうる。
    #[test]
    fn retrying_needs_both_the_connect_stage_and_a_local_shortage() {
        let shortage = wrap(3, io::Error::from_raw_os_error(WSAENOBUFS));
        let other = wrap(3, io::Error::from_raw_os_error(10061));

        assert!(should_retry(true, Some(&shortage)));
        assert!(
            !should_retry(false, Some(&shortage)),
            "送信段階で同じ番号が出ても再送してはいけない"
        );
        assert!(!should_retry(true, Some(&other)));
        assert!(!should_retry(false, Some(&other)));
        assert!(!should_retry(true, None));
    }

    /// 拾わない側も、合成した `ErrorKind` ではなく OS が実際に返す番号で押さえる。
    ///
    /// - `WSAECONNREFUSED` (10061) — 相手が居ない。再試行しても居ないままで、失敗を待つ
    ///   側のテストが上限回数ぶん待たされる。
    /// - `WSAETIMEDOUT` (10060) — 相手が応答しない。**接続段階なので再送自体は安全だが**、
    ///   到達不能なホストを指定した利用者の待ち時間が上限回数ぶん延びるので入れない。
    #[test]
    fn errors_from_the_far_end_are_not_a_local_shortage() {
        for code in [10061, 10060] {
            let e = wrap(3, io::Error::from_raw_os_error(code));
            assert!(
                !has_local_socket_shortage(Some(&e)),
                "os error {code} を一過性として拾っている"
            );
        }
    }

    #[test]
    fn a_chain_without_a_matching_code_is_not_a_local_shortage() {
        let e = wrap(3, io::Error::from(io::ErrorKind::TimedOut));
        assert!(!has_local_socket_shortage(Some(&e)));
    }

    #[test]
    fn no_error_is_not_a_local_shortage() {
        assert!(!has_local_socket_shortage(None));
    }

    /// 段階の判定が**実物の `reqwest::Error` で引けること**を押さえる。
    ///
    /// `is_connect_stage` はダウンキャストを通してから `is_connect()` を引く。ここが崩れる
    /// と分類器は「接続段階でない」と判断して**一度も発火しなくなる**（#1692 で一度踏んだ、
    /// 緑のまま素通りする形）。合成したエラーでは `reqwest::Error` を作れないので実物で測る。
    ///
    /// 宛先はポート 0。**サービスへ割り当てられない**と決まっているので、誰かが listen
    /// していて接続が成功してしまう余地が無い（「今は空いていそうなポート」を選ぶと、
    /// それ自体が環境依存の赤になる——このPRが消そうとしているものと同じ形）。
    #[tokio::test]
    async fn a_real_connect_failure_is_seen_as_the_connect_stage() {
        let err = new_client()
            .get("http://127.0.0.1:0/")
            .send()
            .await
            .expect_err("ポート 0 へは接続できない");
        let as_dyn: &(dyn std::error::Error + 'static) = &err;
        assert!(
            is_connect_stage(Some(as_dyn)),
            "接続段階の失敗として見えるべき: {err:?}"
        );
        // 段階は合っていても番号が違うので再試行はしない（拒否は相手が居ないだけ）。
        assert!(!should_retry(is_connect_stage(Some(as_dyn)), Some(as_dyn)));
    }
}
