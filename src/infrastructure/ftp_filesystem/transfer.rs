//! FTP / FTPS 転送ストリーム（#871）。
//!
//! suppaftp の `retr_as_stream` / `put_with_stream` が返すデータ接続
//! （[`TransferStream`]）を、同期の [`std::io::Read`] / [`std::io::Write`] へ橋渡しする。転送の間は
//! [`SessionLease`] で 1 本の制御接続を占有し、ストリームが drop されると健全なら
//! セッションはプールへ返る（I/O 失敗・中途終了時は [`SessionLease::poison`] で返却を抑止）。
//!
//! # データ接続の finalize
//!
//! FTP はデータ接続とは別に制御接続へ転送完了応答（226）を返す。suppaftp では転送後に
//! [`TransferStream::finish`] を呼んでデータ接続を閉じ、この応答を読む。応答の成否が転送の
//! 成否そのものなので、本モジュールは **EOF（ダウンロード）／flush・drop（アップロード）で必ず
//! finish** してエラーを伝播し、未完了のまま drop された場合は poison して中途セッションを
//! プールへ返さない（転送が途中で切れたかどうかを応答だけでは区別しきれないため）。
//!
//! suppaftp 12 から `TransferStream` は **drop でも自分で完了処理をする**（データ接続を閉じ、
//! 制御接続で応答を待つ。失敗はログだけ）。中断（キャンセル・I/O 失敗）でそのまま drop すると、
//! どうせ捨てるセッションの応答を `op_timeout`（既定 30 秒）まで待ってしまう。そこで中断の経路は
//! [`discard`] を通し、**先に制御とデータの両ソケットを `shutdown` してから drop する**——応答の
//! 読み取りは即座に失敗し、待ちは入らない（suppaftp 10 の「データ接続を閉じるだけ」と同じ速さ）。
//!
//! ストリーム型パラメーター `T`（実体は crate 非公開の `RustlsStream`）は名指しできないため、
//! [`TlsStream`] 境界のジェネリックにして型推論に委ねる（`RustlsFtpStream` 由来の 1 種のみ）。

use crate::domain::connection_provider::SessionLease;
use crate::infrastructure::ftp_filesystem::session::FtpSession;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use suppaftp::{TlsStream, TransferStream};

/// 中途の転送を、完了応答を待たずに捨てる（キャンセル・I/O 失敗・途中 drop）。
///
/// `TransferStream` の drop は制御接続で完了応答を読むので、そのまま落とすと応答の遅い
/// （または返さない）サーバーで `op_timeout` まで止まる。セッションは poison して捨てるので
/// 応答は要らない——両ソケットを先に閉じ、読み取りを即座に失敗させてから drop する。
fn discard<T: TlsStream>(data: Option<TransferStream<T>>, lease: &mut SessionLease<FtpSession>) {
    if let Some(data) = data {
        let _ = data.get_ref().get_ref().shutdown(Shutdown::Both);
        lease.get().with(|ftp| {
            let _ = ftp.get_ref().shutdown(Shutdown::Both);
        });
        drop(data);
    }
    lease.poison();
}

/// アップロードのデータ接続を閉じ、完了応答（226）を読む。0 バイトでも待ちが入らない（#2901）。
///
/// suppaftp 12.2.1 の `TransferStream::finish` は、TLS のデータ接続を閉じる前に受信の残り
/// （TLS 1.3 の session ticket）を読み捨てる drain を、**`write` が 1 度でも呼ばれたときだけ**行う。
/// 1 バイトも書かないと drain が飛び、drop の `flush` で済んだハンドシェイクの受信の残りを
/// 抱えたまま閉じるので OS が RST を送る。pyftpdlib はこの RST で SSL の shutdown を空回りさせて
/// 226 を返さず、クライアントは `op_timeout`（既定 30 秒）まで止まる（実測 2026-10-31）。
///
/// 空の `write` を先に 1 回呼ぶと、rustls の `Stream::write` がハンドシェイクを完了させ、
/// `TransferStream` も drain の経路に乗る。書き込み済みでも平文でも害は無い（0 バイトを送るだけ）。
/// その失敗は記録だけして `finish` の結果を成否とする——ここで返すと `finish` を経ずに drop され、
/// drop が同じ応答待ちをするため。
pub(crate) fn finish_upload<T: TlsStream>(mut data: TransferStream<T>) -> suppaftp::FtpResult<()> {
    if let Err(e) = data.write(&[]) {
        log::debug!("FTP upload: empty write before finish failed: {e}");
    }
    data.finish()
}

/// FTP ファイルのダウンロード用リーダー。
///
/// `data`（データ接続）を読み切る（EOF）と `finish` で制御応答を読み、健全なら
/// リースがセッションをプールへ返す。途中で drop された場合は制御チャネルの同期がずれるため
/// poison して再利用させない。
pub(crate) struct FtpReader<T: TlsStream> {
    /// データ接続。finalize でムーブして消費するため `Option`。
    data: Option<TransferStream<T>>,
    lease: SessionLease<FtpSession>,
    finalized: bool,
}

impl<T: TlsStream> FtpReader<T> {
    pub(crate) fn new(data: TransferStream<T>, lease: SessionLease<FtpSession>) -> Self {
        Self {
            data: Some(data),
            lease,
            finalized: false,
        }
    }

    /// 転送完了応答（226/250）を読み、データ接続を閉じる。健全ならリースはそのままプールへ返る。
    ///
    /// `finish` の戻り値は**転送の成否そのもの**（426 Transfer aborted / 550 等なら
    /// Err）。エラーは握り潰さず呼び出し側（`read`）へ伝播し、切り詰め・中断したダウンロードを
    /// 「成功」と誤認させない（アップロード側 `FtpWriter::finalize`／`flush` と対称）。
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        if let Some(data) = self.data.take()
            && let Err(e) = data.finish()
        {
            // 転送異常。セッションを壊してプールへ返さず、エラーを伝播する。
            self.lease.poison();
            return Err(io::Error::other(format!("FTP retr finish failed: {e}")));
        }
        Ok(())
    }
}

impl<T: TlsStream> Read for FtpReader<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(data) = self.data.as_mut() else {
            return Ok(0);
        };
        match data.read(buf) {
            Ok(0) => {
                // データを読み切った → 制御応答（226）を読む。転送異常なら EOF でなくエラーを返す。
                self.finalize()?;
                Ok(0)
            }
            Ok(n) => Ok(n),
            Err(e) => {
                // I/O 失敗はセッションを壊す。プールへ返さない（次の転送で再接続させる）。
                self.finalized = true;
                discard(self.data.take(), &mut self.lease);
                Err(e)
            }
        }
    }
}

impl<T: TlsStream> Drop for FtpReader<T> {
    fn drop(&mut self) {
        if !self.finalized {
            // 途中で drop された（部分読み・キャンセル等）。データ接続を閉じ、制御チャネルの
            // 同期ずれを避けるため poison して中途セッションをプールへ返さない。
            discard(self.data.take(), &mut self.lease);
        }
    }
}

/// FTP ファイルのアップロード用ライター。
///
/// `put_with_stream` で開いたデータ接続へ書き込み、`flush`（共通層が転送後に必ず呼ぶ）または
/// drop 時に `finish` で確定応答（226）を読む。`write` は毎回キャンセルを確認し、
/// 要求されていれば中途セッションを poison してから中断エラーを返す。
///
/// # `flush` の役割はエラー検出＋転送確定
///
/// SFTP と異なり FTP のアップロードは finalize で初めてサーバーが確定応答を返す。共通層の
/// クロス FS ループは転送後に必ず `flush` を呼ぶため、そこで finalize してサーバー側エラーを
/// 伝播する。保険として drop 時にも未 finalize なら finalize を試みる（best-effort）。
pub(crate) struct FtpWriter<T: TlsStream> {
    data: Option<TransferStream<T>>,
    lease: SessionLease<FtpSession>,
    /// これまでに書き込んだ累積バイト数（進捗コールバック用）。
    written: u64,
    /// 確定バイト数を通知する進捗コールバック（`None` なら通知しない）。
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    /// チャンク間での中断に使うキャンセルトークン（`None` なら中断しない）。
    cancel: Option<Arc<AtomicBool>>,
    finalized: bool,
}

impl<T: TlsStream> FtpWriter<T> {
    pub(crate) fn new(
        data: TransferStream<T>,
        lease: SessionLease<FtpSession>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            data: Some(data),
            lease,
            written: 0,
            progress,
            cancel,
            finalized: false,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    /// データ接続を閉じ確定応答（226）を読む。成功でセッション健全（プールへ返る）。
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        let Some(data) = self.data.take() else {
            return Ok(());
        };
        match finish_upload(data) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.lease.poison();
                Err(io::Error::other(format!("FTP put finish failed: {e}")))
            }
        }
    }

    /// 中途アップロードを破棄する（キャンセル・I/O 失敗時）。セッションを再利用させない。
    fn abort(&mut self) {
        self.finalized = true;
        discard(self.data.take(), &mut self.lease);
    }
}

impl<T: TlsStream> Write for FtpWriter<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` は `write_all` が再試行の合図として扱い無限ループになるため
            // 使わない。切断系（ConnectionReset 等）も避け、プールの自動再接続を誤誘発しない。
            return Err(io::Error::other("upload cancelled"));
        }
        let Some(data) = self.data.as_mut() else {
            return Err(io::Error::other("FTP upload stream already finalized"));
        };
        match data.write(buf) {
            Ok(n) => {
                self.written += n as u64;
                if let Some(cb) = &self.progress {
                    cb(self.written);
                }
                Ok(n)
            }
            Err(e) => {
                self.abort();
                Err(e)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        // 共通層は転送後にここを呼ぶ。finalize してサーバー側エラーを伝播する。
        self.finalize()
    }
}

impl<T: TlsStream> Drop for FtpWriter<T> {
    fn drop(&mut self) {
        if !self.finalized {
            // flush されずに drop された（保険）。finalize を試みる。失敗すれば finalize が
            // poison する。成功すればセッションは健全のままプールへ返る。Drop からはエラーを
            // 伝播できないため、少なくともログに残して観測性を確保する（通常は共通層が flush
            // 済みでここは no-op）。
            if let Err(e) = self.finalize() {
                log::warn!("FTP upload finalize on drop failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::credential::Credential;
    use crate::infrastructure::cert_tofu::{CertMode, TrustedCertsStore};
    use crate::infrastructure::ftp_filesystem::session::establish;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// 制御ソケットの読み取り上限。これより十分短く終われば「応答を待っていない」。
    const OP_TIMEOUT: Duration = Duration::from_secs(20);
    /// 中断がこれ以上かかったら、捨てるセッションの完了応答を待っている。
    const ABORT_BUDGET: Duration = Duration::from_secs(5);

    /// 転送を始めたきり**完了応答（226）を返さない** FTP サーバー。
    ///
    /// ログインと EPSV・`RETR` / `STOR` の 150 までは普通に答え、ダウンロードなら本文の一部を
    /// 送ってデータ接続を開けたままにする。`stop` が送られるまで両ソケットを持ち続けるので、
    /// クライアントが応答を待てば `OP_TIMEOUT` まで止まる。
    fn silent_server() -> (u16, mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = control.local_addr().unwrap().port();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let (socket, _) = control.accept().unwrap();
            let mut writer = socket.try_clone().unwrap();
            let mut reader = BufReader::new(socket);
            let mut data_listener: Option<TcpListener> = None;
            let mut held: Vec<TcpStream> = Vec::new();
            writer.write_all(b"220 ready\r\n").unwrap();
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let verb = line
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_uppercase();
                let reply = match verb.as_str() {
                    "USER" => "331 password\r\n".to_string(),
                    "PASS" => "230 logged in\r\n".to_string(),
                    "EPSV" => {
                        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                        let dport = listener.local_addr().unwrap().port();
                        data_listener = Some(listener);
                        format!("229 Entering Extended Passive Mode (|||{dport}|)\r\n")
                    }
                    "RETR" | "STOR" => {
                        writer
                            .write_all(b"150 opening data connection\r\n")
                            .unwrap();
                        let (mut data, _) = data_listener.take().unwrap().accept().unwrap();
                        if verb == "RETR" {
                            data.write_all(b"partial").unwrap();
                        }
                        held.push(data);
                        // 完了応答は返さない。止めの合図まで黙って待つ。
                        let _ = stop_rx.recv();
                        break;
                    }
                    _ => "200 ok\r\n".to_string(),
                };
                writer.write_all(reply.as_bytes()).unwrap();
            }
            drop(held);
        });
        (port, stop_tx, handle)
    }

    fn connect(port: u16) -> SessionLease<FtpSession> {
        let dir = tempfile::tempdir().unwrap();
        let trusted = Arc::new(TrustedCertsStore::with_path(dir.path().join("certs.json")));
        let credential = Credential::UsernamePassword {
            username: "tester".to_string(),
            domain: None,
            password: "secret".to_string(),
        };
        let (session, _) = establish(
            "127.0.0.1",
            port,
            "tester",
            Some(&credential),
            false,
            trusted,
            Duration::from_secs(5),
            OP_TIMEOUT,
            CertMode::Strict,
            true,
        )
        .expect("フェイクサーバーへ接続できる");
        SessionLease::detached(session)
    }

    /// 途中まで読んだダウンロードを drop しても、完了応答を待たない（#2767）。
    ///
    /// suppaftp 12 の `TransferStream` は drop で応答を読むので、[`discard`] を通さずに
    /// 落とすと `OP_TIMEOUT`（20 秒）止まってこのテストが落ちる。
    #[test]
    fn dropping_a_partial_download_does_not_wait_for_the_reply() {
        let (port, stop, server) = silent_server();
        let lease = connect(port);
        let data = lease
            .get()
            .with(|ftp| ftp.retr_as_stream("file.bin"))
            .expect("RETR が 150 で始まる");
        let mut reader = FtpReader::new(data, lease);
        let mut buf = [0u8; 7];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"partial", "前提: 本文の一部を受け取ってから中断する");

        let started = Instant::now();
        drop(reader);
        let elapsed = started.elapsed();
        let _ = stop.send(());
        server.join().unwrap();
        assert!(
            elapsed < ABORT_BUDGET,
            "ダウンロードの中断に {elapsed:?} かかった（完了応答を待っている）"
        );
    }

    /// キャンセルしたアップロードも、完了応答を待たずに中断エラーを返す（#2767）。
    #[test]
    fn cancelling_an_upload_does_not_wait_for_the_reply() {
        let (port, stop, server) = silent_server();
        let lease = connect(port);
        let data = lease
            .get()
            .with(|ftp| ftp.put_with_stream("file.bin"))
            .expect("STOR が 150 で始まる");
        let cancel = Arc::new(AtomicBool::new(false));
        let mut writer = FtpWriter::new(data, lease, None, Some(cancel.clone()));
        writer.write_all(b"partial").unwrap();
        cancel.store(true, Ordering::Relaxed);

        let started = Instant::now();
        let result = writer.write(b"more");
        drop(writer);
        let elapsed = started.elapsed();
        let _ = stop.send(());
        server.join().unwrap();
        assert!(result.is_err(), "キャンセル後の write は中断エラーになる");
        assert!(
            elapsed < ABORT_BUDGET,
            "アップロードの中断に {elapsed:?} かかった（完了応答を待っている）"
        );
    }

    /// FTPS モック専用の自己署名証明書（P-256・127.0.0.1・2126 年まで）。テスト以外では使わない。
    const TEST_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBPzCB5aADAgECAhQMkdIeZwGz2m43Bdvt/Mcc6/QDYzAKBggqhkjOPQQDAjAU
MRIwEAYDVQQDDAkxMjcuMC4wLjEwIBcNMjYwMTAxMDAwMDAwWhgPMjEyNjAxMDEw
MDAwMDBaMBQxEjAQBgNVBAMMCTEyNy4wLjAuMTBZMBMGByqGSM49AgEGCCqGSM49
AwEHA0IABF/Anbg/TXc6grzcy2ghsidis/0eGfVK31wYbplXlcO2G27aAX+3ivQV
YP9CIggdo1qbmyVBQlJn2A3kYZwMU4+jEzARMA8GA1UdEQQIMAaHBH8AAAEwCgYI
KoZIzj0EAwIDSQAwRgIhAIoaBSE0g30cDCRjnvXd5SaTbaFfV3RIKXFp6r/zJuPm
AiEAryfGm+aS3EMgfssrVBldo3m71Fl/Rl5Zilda+uyMnjg=
-----END CERTIFICATE-----
";
    const TEST_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg5B50WojZ4l+x9FQQ
fGdnN9OXLetFjIVmjWmR75mXZfyhRANCAARfwJ24P013OoK83MtoIbInYrP9Hhn1
St9cGG6ZV5XDthtu2gF/t4r0FWD/QiIIHaNam5slQUJSZ9gN5GGcDFOP
-----END PRIVATE KEY-----
";

    /// 受信を始める前に待つ時間。この間に session ticket がクライアントへ届く。
    const TICKET_GRACE: Duration = Duration::from_millis(200);

    fn tls_server_config() -> Arc<rustls::ServerConfig> {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let cert = CertificateDer::from_pem_slice(TEST_CERT_PEM.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(TEST_KEY_PEM.as_bytes()).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
        Arc::new(config)
    }

    /// TLS のデータ接続の閉じ方で完了応答を変える FTPS サーバー（explicit TLS、1 接続・STOR 1 回）。
    ///
    /// データ接続ではハンドシェイクを済ませると rustls が TLS 1.3 の session ticket を送る。
    /// [`TICKET_GRACE`] だけ待ってから受信し、close_notify で閉じられたときだけ 226、
    /// RST・close_notify の無い EOF なら 426 を返す。ticket を読まずに閉じたクライアントには
    /// OS が RST を返すので、drain をせずに閉じた 0 バイトのアップロードは 426 で失敗する（#2901。
    /// pyftpdlib は同じ RST で 226 を返さなくなり 30 秒の待ちになる——モックは待たずに失敗させる）。
    /// 戻り値の受信側には、受け取った本文のバイト数が届く。
    fn ftps_server() -> (u16, mpsc::Receiver<usize>, std::thread::JoinHandle<()>) {
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = control.local_addr().unwrap().port();
        let (stored_tx, stored_rx) = mpsc::channel::<usize>();
        let config = tls_server_config();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = control.accept().unwrap();
            socket.write_all(b"220 ready\r\n").unwrap();
            // AUTH TLS までは平文。1 行ずつ読む（TLS の ClientHello を先読みしないよう 1 バイトずつ）。
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            while !line.ends_with(b"\r\n") {
                socket.read_exact(&mut byte).unwrap();
                line.push(byte[0]);
            }
            assert!(line.starts_with(b"AUTH TLS"), "前提: 最初の命令は AUTH TLS");
            socket.write_all(b"234 AUTH TLS ok\r\n").unwrap();
            let conn = rustls::ServerConnection::new(config.clone()).unwrap();
            let mut control = BufReader::new(rustls::StreamOwned::new(conn, socket));
            let mut data_listener: Option<TcpListener> = None;
            let mut line = String::new();
            loop {
                line.clear();
                if control.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let verb = line
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_uppercase();
                let reply = match verb.as_str() {
                    "USER" => "331 password\r\n".to_string(),
                    "PASS" => "230 logged in\r\n".to_string(),
                    "EPSV" => {
                        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                        let dport = listener.local_addr().unwrap().port();
                        data_listener = Some(listener);
                        format!("229 Entering Extended Passive Mode (|||{dport}|)\r\n")
                    }
                    "STOR" => {
                        control
                            .get_mut()
                            .write_all(b"150 opening data connection\r\n")
                            .unwrap();
                        let (socket, _) = data_listener.take().unwrap().accept().unwrap();
                        let conn = rustls::ServerConnection::new(config.clone()).unwrap();
                        let mut data = rustls::StreamOwned::new(conn, socket);
                        let mut body = Vec::new();
                        let clean = (|| -> io::Result<()> {
                            while data.conn.is_handshaking() {
                                data.conn.complete_io(&mut data.sock)?;
                            }
                            // 送り残しの ticket を出し切ってから、クライアントが閉じるのを待つ。
                            data.conn.complete_io(&mut data.sock)?;
                            std::thread::sleep(TICKET_GRACE);
                            data.read_to_end(&mut body).map(|_| ())
                        })()
                        .is_ok();
                        let _ = stored_tx.send(body.len());
                        drop(data);
                        if clean {
                            "226 transfer complete\r\n".to_string()
                        } else {
                            "426 connection closed; transfer aborted\r\n".to_string()
                        }
                    }
                    "QUIT" => {
                        let _ = control.get_mut().write_all(b"221 bye\r\n");
                        break;
                    }
                    _ => "200 ok\r\n".to_string(),
                };
                control.get_mut().write_all(reply.as_bytes()).unwrap();
            }
        });
        (port, stored_rx, handle)
    }

    fn connect_ftps(port: u16) -> SessionLease<FtpSession> {
        let dir = tempfile::tempdir().unwrap();
        let trusted = Arc::new(TrustedCertsStore::with_path(dir.path().join("certs.json")));
        let credential = Credential::UsernamePassword {
            username: "tester".to_string(),
            domain: None,
            password: "secret".to_string(),
        };
        // 証明書の検証は TOFU の領分でこのテストの対象ではないので、CaptureOnly で受理する。
        let (session, _) = establish(
            "127.0.0.1",
            port,
            "tester",
            Some(&credential),
            true,
            trusted,
            Duration::from_secs(5),
            OP_TIMEOUT,
            CertMode::CaptureOnly,
            true,
        )
        .expect("FTPS のモックへ接続できる");
        SessionLease::detached(session)
    }

    /// 1 バイトも書かずに確定した FTPS のアップロードが成功する（#2901）。
    ///
    /// [`finish_upload`] の空の `write` が無いと、drain をせずに閉じたデータ接続へモックが
    /// 426 を返してこのテストが落ちる（実サーバーの pyftpdlib では 30 秒止まる）。
    #[test]
    fn empty_ftps_upload_finishes_cleanly() {
        let (port, stored, server) = ftps_server();
        let lease = connect_ftps(port);
        let data = lease
            .get()
            .with(|ftp| ftp.put_with_stream("empty.bin"))
            .expect("STOR が 150 で始まる");
        let mut writer = FtpWriter::new(data, lease, None, None);
        let result = writer.flush();
        drop(writer);
        server.join().unwrap();
        result.expect("0 バイトのアップロードは close_notify で閉じて 226 で確定する");
        assert_eq!(stored.recv().unwrap(), 0);
    }

    /// FTPS の `create_file`（空の STOR）が成功する（#2901）。`put_file` へ戻すと落ちる。
    #[test]
    fn create_file_over_ftps_finishes_cleanly() {
        use crate::domain::connection_provider::ConnectionProvider;
        use crate::infrastructure::ftp_filesystem::provider::FtpProvider;
        let (port, stored, server) = ftps_server();
        let lease = connect_ftps(port);
        let dir = tempfile::tempdir().unwrap();
        let provider = FtpProvider::new(
            Arc::new(TrustedCertsStore::with_path(dir.path().join("certs.json"))),
            Duration::from_secs(5),
            OP_TIMEOUT,
        );
        let result = provider.create_file(lease.get(), std::path::Path::new("/"), "new.txt");
        drop(lease);
        server.join().unwrap();
        result.expect("空ファイルの作成は close_notify で閉じて 226 で確定する");
        assert_eq!(stored.recv().unwrap(), 0);
    }

    /// 書き込んだアップロードは従来どおり確定する（[`finish_upload`] の空の `write` が本文を壊さない）。
    #[test]
    fn non_empty_ftps_upload_still_finishes_cleanly() {
        let (port, stored, server) = ftps_server();
        let lease = connect_ftps(port);
        let data = lease
            .get()
            .with(|ftp| ftp.put_with_stream("data.bin"))
            .expect("STOR が 150 で始まる");
        let mut writer = FtpWriter::new(data, lease, None, None);
        writer.write_all(b"hello").unwrap();
        let result = writer.flush();
        drop(writer);
        server.join().unwrap();
        result.expect("書き込んだアップロードは 226 で確定する");
        assert_eq!(stored.recv().unwrap(), 5);
    }
}
