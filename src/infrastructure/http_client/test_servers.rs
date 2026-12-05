//! Loopback HTTP endpoints that misbehave in time, for the timeout tests of the cloud clients
//! (#3184). mockito answers at once, so it cannot stand in for a server that stays silent or
//! answers late.

use std::sync::{Arc, Mutex};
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
    /// Answers `status` with a body that is announced as longer than what is sent: a few bytes,
    /// then silence while the connection stays open (a body that stops in the middle).
    StallBody { status: u16 },
    /// Answers by the path of the request: the first route whose `prefix` the path starts with
    /// (a `404` with no body when none does).
    Routes(Vec<Route>),
    /// Answers `status` with `body` announced as `announced` bytes, then closes the connection
    /// (a body cut short, PR#3196 review).
    ShortBody {
        status: u16,
        announced: usize,
        body: String,
    },
    /// Accepts the connection and never reads from it (#3185): once the socket buffers are full,
    /// the client cannot send any more of a request body (a connection that stops taking data).
    Deaf,
    /// Writes these bytes as the whole response and closes the connection: a response no mock
    /// server can build, such as a header with raw non-ASCII bytes (#3353, `http` 1.6 refuses to
    /// make one from a string).
    Raw(Vec<u8>),
    /// Answers the first request with `401` and `WWW-Authenticate: <challenge>`, and every later
    /// one with `204`, recording the raw header bytes of each request in `seen` (#3357). For
    /// checking what an authenticating client resends as bytes: mockito reads header values as
    /// strings, which fail on non-ASCII.
    DigestChallenge {
        challenge: String,
        seen: Arc<Mutex<Vec<Vec<u8>>>>,
    },
}

/// One path of [`Reply::Routes`].
#[derive(Clone)]
pub(crate) struct Route {
    pub prefix: &'static str,
    pub delay: Duration,
    pub status: u16,
    pub body: String,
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
    if matches!(reply, Reply::Deaf) {
        // Hold the connection unread; the test ends long before this.
        tokio::time::sleep(Duration::from_secs(120)).await;
        drop(stream);
        return;
    }
    let Some((path, head)) = read_request(&mut stream).await else {
        return;
    };
    match reply {
        Reply::DigestChallenge { challenge, seen } => {
            let first = {
                let mut seen = seen.lock().unwrap();
                seen.push(head);
                seen.len() == 1
            };
            let head = if first {
                format!(
                    "HTTP/1.1 401 X\r\nwww-authenticate: {challenge}\r\ncontent-length: 0\r\n\
                     connection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 204 X\r\nconnection: close\r\n\r\n".to_string()
            };
            let _ = stream.write_all(head.as_bytes()).await;
        }
        Reply::StallBody { status } => {
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\
                 connection: close\r\n\r\n{{\"res"
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let mut sink = [0u8; 1024];
            while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
        }
        Reply::Routes(routes) => {
            let (delay, status, body) = routes
                .iter()
                .find(|r| path.starts_with(r.prefix))
                .map_or((Duration::ZERO, 404, String::new()), |r| {
                    (r.delay, r.status, r.body.clone())
                });
            tokio::time::sleep(delay).await;
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body.as_bytes()).await;
        }
        // Served before the request is read, above.
        Reply::Deaf => {}
        Reply::Raw(bytes) => {
            let _ = stream.write_all(&bytes).await;
        }
        Reply::ShortBody {
            status,
            announced,
            body,
        } => {
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: \
                 {announced}\r\nconnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body.as_bytes()).await;
            // Dropping the stream closes the connection before the announced length.
        }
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

/// Reads one request to its end (by `content-length`, or to the last chunk of a chunked body) and
/// returns its path with the query and the raw bytes of its head (the request line and the
/// headers). `None` when the client went away first.
async fn read_request(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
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
    let path = String::from_utf8_lossy(&data[..head_end])
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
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
            return Some((path, data[..head_end].to_vec()));
        }
        let n = stream.read(&mut buf).await.ok().filter(|&n| n > 0)?;
        data.extend_from_slice(&buf[..n]);
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
