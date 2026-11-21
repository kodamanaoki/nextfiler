//! Loopback HTTP endpoints that misbehave in time, for the timeout tests of the cloud clients
//! (#3184). mockito answers at once, so it cannot stand in for a server that stays silent or
//! answers late.

use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// How the endpoint behaves once a request has fully arrived.
#[derive(Clone)]
pub(crate) enum Reply {
    /// Never answers; the connection is held open until the client gives up.
    Silent,
    /// Answers `status` with a JSON `body`, after `delay`.
    After {
        delay: Duration,
        status: u16,
        body: String,
    },
    /// Answers 200 with `len` bytes of body, one byte every `every`.
    Trickle { len: usize, every: Duration },
}

/// Starts an endpoint on `127.0.0.1` that serves every connection with `reply`, and returns its
/// base URL (`http://127.0.0.1:<port>`, no trailing slash).
pub(crate) async fn serve(reply: Reply) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port should be bindable");
    let addr = listener
        .local_addr()
        .expect("a bound listener has an address");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(handle(stream, reply.clone()));
        }
    });
    format!("http://{addr}")
}

async fn handle(mut stream: TcpStream, reply: Reply) {
    if read_request(&mut stream).await.is_none() {
        return;
    }
    match reply {
        Reply::Silent => {
            // Hold the connection without answering; the client's drop closes it.
            let mut sink = [0u8; 1024];
            while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
        }
        Reply::After {
            delay,
            status,
            body,
        } => {
            tokio::time::sleep(delay).await;
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body.as_bytes()).await;
        }
        Reply::Trickle { len, every } => {
            let head =
                format!("HTTP/1.1 200 OK\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n");
            let _ = stream.write_all(head.as_bytes()).await;
            for _ in 0..len {
                tokio::time::sleep(every).await;
                if stream.write_all(b"x").await.is_err() {
                    return;
                }
            }
        }
    }
}

/// Reads one request to its end (by `content-length`, or to the last chunk of a chunked body).
/// `None` when the client went away first.
async fn read_request(stream: &mut TcpStream) -> Option<()> {
    let mut data = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    let head_end = loop {
        if let Some(pos) = find(&data, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut buf).await.ok().filter(|&n| n > 0)?;
        data.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8_lossy(&data[..head_end]).to_ascii_lowercase();
    let content_length = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok());
    let chunked = head.contains("transfer-encoding: chunked");
    loop {
        let body = &data[head_end..];
        let done = match content_length {
            Some(len) => body.len() >= len,
            None if chunked => find(body, b"0\r\n\r\n").is_some(),
            None => true,
        };
        if done {
            return Some(());
        }
        let n = stream.read(&mut buf).await.ok().filter(|&n| n > 0)?;
        data.extend_from_slice(&buf[..n]);
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
