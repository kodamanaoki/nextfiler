//! FTP / FTPS transfer streams (#871).
//!
//! Bridges the data connection ([`TransferStream`]) returned by suppaftp's `retr_as_stream` /
//! `put_with_stream` to the synchronous [`std::io::Read`] / [`std::io::Write`]. During the transfer
//! one control connection is occupied through a [`SessionLease`], and when the stream is dropped
//! the session returns to the pool if it is healthy (on an I/O failure or an early end, the return
//! is suppressed with [`SessionLease::poison`]).
//!
//! # Finalizing the data connection
//!
//! FTP returns the transfer completion reply (226) on the control connection, separately from the
//! data connection. With suppaftp, [`TransferStream::finish`] is called after the transfer to close
//! the data connection and read this reply. The success of the reply is the success of the
//! transfer itself, so this module **always calls finish at EOF (download) / flush or drop
//! (upload)** and propagates the error, and when dropped unfinished it poisons the session so that
//! the halfway session is not returned to the pool (because the reply alone cannot fully tell
//! whether the transfer was cut midway).
//!
//! Since suppaftp 12, `TransferStream` **also finalizes by itself on drop** (closes the data
//! connection and waits for the reply on the control connection; a failure only goes to the log).
//! If it were dropped as is on an abort (cancel or I/O failure), it would wait up to `op_timeout`
//! (30 seconds by default) for the reply of a session that is thrown away anyway. So the abort
//! route goes through [`discard`], which **first `shutdown`s both the control and the data sockets
//! and then drops** — reading the reply fails immediately and no wait occurs (as fast as the
//! "just close the data connection" of suppaftp 10).
//!
//! The stream type parameter `T` (really the crate-private `RustlsStream`) cannot be named, so it
//! is made generic over the [`TlsStream`] bound and left to type inference (there is only the one
//! kind that comes from `RustlsFtpStream`).

use crate::domain::connection_provider::SessionLease;
use crate::domain::error::ErrorDetail;
use crate::infrastructure::ftp_filesystem::session::FtpSession;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use suppaftp::{TlsStream, TransferStream};

/// Throws away a halfway transfer without waiting for the completion reply (cancel, I/O failure,
/// drop midway).
///
/// Dropping a `TransferStream` reads the completion reply on the control connection, so dropping it
/// as is stalls up to `op_timeout` on a server that is slow to reply (or does not reply). The
/// session is poisoned and thrown away, so the reply is not needed — close both sockets first,
/// make the read fail immediately, and then drop.
fn discard<T: TlsStream>(data: Option<TransferStream<T>>, lease: &mut SessionLease<FtpSession>) {
    if let Some(data) = data {
        let _ = data.get_ref().get_ref().shutdown(Shutdown::Both);
        lease.get().shutdown_control();
        drop(data);
    }
    lease.poison();
}

/// Closes the data connection of an upload and reads the completion reply (226). No wait occurs
/// even for 0 bytes (#2901).
///
/// Before closing a TLS data connection, `TransferStream::finish` of suppaftp 13.0.0 (unchanged
/// since 12.2.1) does a drain that reads away and discards the remainder of the receive (the TLS
/// 1.3 session ticket)
/// **only when `write` has been called at least once**. If not a single byte is written, the drain
/// is skipped, and the connection is closed still holding the receive remainder of the handshake
/// that the `flush` at drop would have taken care of, so the OS sends an RST. With this RST,
/// pyftpdlib idles its SSL shutdown and does not return 226, and the client stalls up to
/// `op_timeout` (30 seconds by default) (measured 2026-10-31).
///
/// Calling an empty `write` once first makes rustls's `Stream::write` complete the handshake, and
/// `TransferStream` also gets on the drain route. It does no harm even if data was already written
/// or the connection is plain text (it just sends 0 bytes). Its failure is only logged, and the
/// result of `finish` decides success — returning here would drop it without going through
/// `finish`, and the drop does the same wait for the reply.
pub(crate) fn finish_upload<T: TlsStream>(mut data: TransferStream<T>) -> suppaftp::FtpResult<()> {
    if let Err(e) = data.write(&[]) {
        log::debug!("FTP upload: empty write before finish failed: {e}");
    }
    data.finish()
}

/// Reader for downloading an FTP file.
///
/// When `data` (the data connection) is read to the end (EOF), it reads the control reply with
/// `finish`, and if healthy the lease returns the session to the pool. If dropped midway, the
/// synchronization of the control channel goes out of step, so it poisons the session to prevent
/// reuse.
pub(crate) struct FtpReader<T: TlsStream> {
    /// The data connection. An `Option` because finalize moves it out and consumes it.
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

    /// Reads the transfer completion reply (226/250) and closes the data connection. If healthy,
    /// the lease returns to the pool as is.
    ///
    /// The return value of `finish` is **the success of the transfer itself** (Err for 426
    /// Transfer aborted / 550, etc.). The error is not swallowed but propagated to the caller
    /// (`read`), so a truncated or aborted download is not mistaken for "success" (symmetric with
    /// `FtpWriter::finalize` / `flush` on the upload side).
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        if let Some(data) = self.data.take()
            && let Err(e) = data.finish()
        {
            // Transfer abnormality. Break the session so it is not returned to the pool, and
            // propagate the error.
            self.lease.poison();
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("FTP RETR: {e}"),
            )
            .into_io(io::ErrorKind::Other));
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
                // The data was read to the end → read the control reply (226). On a transfer
                // abnormality, return an error rather than EOF.
                self.finalize()?;
                Ok(0)
            }
            Ok(n) => Ok(n),
            Err(e) => {
                // An I/O failure breaks the session. Do not return it to the pool (make the next
                // transfer reconnect).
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
            // Dropped midway (partial read, cancel, etc.). Close the data connection, and to avoid
            // the control channel going out of step, poison the session so the halfway session is
            // not returned to the pool.
            discard(self.data.take(), &mut self.lease);
        }
    }
}

/// Writer for uploading an FTP file.
///
/// Writes to the data connection opened with `put_with_stream`, and reads the confirmation reply
/// (226) with `finish` at `flush` (which the common layer always calls after the transfer) or at
/// drop. `write` checks for cancellation every time, and if requested it poisons the halfway
/// session and then returns an abort error.
///
/// # The role of `flush` is error detection + transfer confirmation
///
/// Unlike SFTP, an FTP upload gets its confirmation reply from the server only at finalize. The
/// cross-FS loop of the common layer always calls `flush` after the transfer, so it finalizes
/// there and propagates server-side errors. As a safety net, on drop too it tries to finalize if
/// not yet finalized (best-effort).
pub(crate) struct FtpWriter<T: TlsStream> {
    data: Option<TransferStream<T>>,
    lease: SessionLease<FtpSession>,
    /// Cumulative number of bytes written so far (for the progress callback).
    written: u64,
    /// Progress callback that reports the confirmed byte count (`None` means no reporting).
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    /// Cancel token used to abort between chunks (`None` means no abort).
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

    /// Closes the data connection and reads the confirmation reply (226). On success the session
    /// is healthy (returns to the pool).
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
                Err(ErrorDetail::with_diagnostic(
                    "error-detail-server-operation-failed",
                    format!("FTP STOR: {e}"),
                )
                .into_io(io::ErrorKind::Other))
            }
        }
    }

    /// Discards a halfway upload (on cancel or I/O failure). Does not let the session be reused.
    fn abort(&mut self) {
        self.finalized = true;
        discard(self.data.take(), &mut self.lease);
    }
}

impl<T: TlsStream> Write for FtpWriter<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // Do not use `ErrorKind::Interrupted`: `write_all` treats it as a signal to retry and
            // loops forever. Also avoid disconnect kinds (ConnectionReset, etc.) so as not to
            // wrongly trigger the pool's automatic reconnection.
            return Err(
                ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
            );
        }
        let Some(data) = self.data.as_mut() else {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "FTP upload stream already finalized",
            )
            .into_io(io::ErrorKind::Other));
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
        // The common layer calls this after the transfer. Finalize and propagate server-side
        // errors.
        self.finalize()
    }
}

impl<T: TlsStream> Drop for FtpWriter<T> {
    fn drop(&mut self) {
        if !self.finalized {
            // Dropped without being flushed (safety net). Try to finalize. If it fails, finalize
            // poisons the session. If it succeeds, the session returns to the pool still healthy.
            // An error cannot be propagated from Drop, so at least leave it in the log to secure
            // observability (normally the common layer has already flushed and this is a no-op).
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

    /// Read limit of the control socket. If it finishes well within this, it is "not waiting for
    /// the reply".
    const OP_TIMEOUT: Duration = Duration::from_secs(20);
    /// If an abort takes this long or more, it is waiting for the completion reply of the session
    /// being thrown away.
    const ABORT_BUDGET: Duration = Duration::from_secs(5);

    /// An FTP server that, once a transfer starts, **never returns the completion reply (226)**.
    ///
    /// It answers normally through login, EPSV and the 150 of `RETR` / `STOR`; for a download it
    /// sends part of the body and leaves the data connection open. It keeps holding both sockets
    /// until `stop` is sent, so if the client waits for the reply it stalls up to `OP_TIMEOUT`.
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
                        // Do not return the completion reply. Wait silently until the stop signal.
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
        .expect("can connect to the fake server");
        SessionLease::detached(session)
    }

    /// Dropping a download that was read partway does not wait for the completion reply (#2767).
    ///
    /// The `TransferStream` of suppaftp 12 and later reads the reply on drop, so dropping it
    /// without going through [`discard`] stalls for `OP_TIMEOUT` (20 seconds) and this test fails.
    #[test]
    fn dropping_a_partial_download_does_not_wait_for_the_reply() {
        let (port, stop, server) = silent_server();
        let lease = connect(port);
        let data = lease
            .get()
            .run(|ftp| ftp.retr_as_stream("file.bin"))
            .expect("RETR starts with a 150");
        let mut reader = FtpReader::new(data, lease);
        let mut buf = [0u8; 7];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(
            &buf, b"partial",
            "premise: abort after receiving part of the body"
        );

        let started = Instant::now();
        drop(reader);
        let elapsed = started.elapsed();
        let _ = stop.send(());
        server.join().unwrap();
        assert!(
            elapsed < ABORT_BUDGET,
            "aborting the download took {elapsed:?} (waiting for the completion reply)"
        );
    }

    /// A canceled upload also returns an abort error without waiting for the completion reply
    /// (#2767).
    #[test]
    fn cancelling_an_upload_does_not_wait_for_the_reply() {
        let (port, stop, server) = silent_server();
        let lease = connect(port);
        let data = lease
            .get()
            .run(|ftp| ftp.put_with_stream("file.bin"))
            .expect("STOR starts with a 150");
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
        assert!(
            result.is_err(),
            "a write after cancel becomes an abort error"
        );
        assert!(
            elapsed < ABORT_BUDGET,
            "aborting the upload took {elapsed:?} (waiting for the completion reply)"
        );
    }

    /// Self-signed certificate dedicated to the FTPS mock (P-256, 127.0.0.1, until the year 2126).
    /// Not used outside tests.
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

    /// Time to wait before starting to receive. The session ticket reaches the client during this
    /// time.
    const TICKET_GRACE: Duration = Duration::from_millis(200);

    fn tls_server_config() -> Arc<rustls::ServerConfig> {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let cert = CertificateDer::from_pem_slice(TEST_CERT_PEM.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(TEST_KEY_PEM.as_bytes()).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            crate::infrastructure::http_client::crypto_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
        Arc::new(config)
    }

    /// An FTPS server that changes the completion reply depending on how the TLS data connection is
    /// closed (explicit TLS, one connection, one STOR).
    ///
    /// On the data connection, once the handshake is done rustls sends the TLS 1.3 session ticket.
    /// It waits [`TICKET_GRACE`] before receiving, and returns 226 only when closed with
    /// close_notify, and 426 for an RST or an EOF without close_notify. To a client that closes
    /// without reading the ticket the OS returns an RST, so a 0-byte upload closed without the
    /// drain fails with 426 (#2901. With the same RST pyftpdlib stops returning 226 and the wait
    /// becomes 30 seconds — the mock fails without waiting). The receiver in the return value gets
    /// the byte count of the body received.
    fn ftps_server() -> (u16, mpsc::Receiver<usize>, std::thread::JoinHandle<()>) {
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = control.local_addr().unwrap().port();
        let (stored_tx, stored_rx) = mpsc::channel::<usize>();
        let config = tls_server_config();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = control.accept().unwrap();
            socket.write_all(b"220 ready\r\n").unwrap();
            // Plain text up to AUTH TLS. Read one line at a time (byte by byte, so as not to read
            // ahead into the TLS ClientHello).
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            while !line.ends_with(b"\r\n") {
                socket.read_exact(&mut byte).unwrap();
                line.push(byte[0]);
            }
            assert!(
                line.starts_with(b"AUTH TLS"),
                "premise: the first command is AUTH TLS"
            );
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
                            // Send out any unsent ticket, then wait for the client to close.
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
        // Certificate verification is the domain of TOFU and not the subject of this test, so
        // accept with CaptureOnly.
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
        .expect("can connect to the FTPS mock");
        SessionLease::detached(session)
    }

    /// An FTPS upload finalized without writing a single byte succeeds (#2901).
    ///
    /// Without the empty `write` of [`finish_upload`], the mock returns 426 to the data connection
    /// closed without the drain and this test fails (with the real server pyftpdlib it stalls for
    /// 30 seconds).
    #[test]
    fn empty_ftps_upload_finishes_cleanly() {
        let (port, stored, server) = ftps_server();
        let lease = connect_ftps(port);
        let data = lease
            .get()
            .run(|ftp| ftp.put_with_stream("empty.bin"))
            .expect("STOR starts with a 150");
        let mut writer = FtpWriter::new(data, lease, None, None);
        let result = writer.flush();
        drop(writer);
        server.join().unwrap();
        result.expect("a 0-byte upload closes with close_notify and finalizes with 226");
        assert_eq!(stored.recv().unwrap(), 0);
    }

    /// `create_file` over FTPS (an empty STOR) succeeds (#2901). Going back to `put_file` fails it.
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
        result.expect("creating an empty file closes with close_notify and finalizes with 226");
        assert_eq!(stored.recv().unwrap(), 0);
    }

    /// An upload with data written still finalizes as before (the empty `write` of
    /// [`finish_upload`] does not corrupt the body).
    #[test]
    fn non_empty_ftps_upload_still_finishes_cleanly() {
        let (port, stored, server) = ftps_server();
        let lease = connect_ftps(port);
        let data = lease
            .get()
            .run(|ftp| ftp.put_with_stream("data.bin"))
            .expect("STOR starts with a 150");
        let mut writer = FtpWriter::new(data, lease, None, None);
        writer.write_all(b"hello").unwrap();
        let result = writer.flush();
        drop(writer);
        server.join().unwrap();
        result.expect("an upload with data written finalizes with 226");
        assert_eq!(stored.recv().unwrap(), 5);
    }
}
