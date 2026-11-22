//! The timeouts of the cloud clients (#3184), measured against loopback endpoints with the limits
//! shortened to one second.

use super::test_servers::{Reply, serve};
use super::*;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

const CONNECT: Duration = Duration::from_secs(5);
const IDLE: Duration = Duration::from_secs(1);

/// A request body that yields 1 KiB every 500 ms, `chunks` times: an upload that keeps sending for
/// longer than [`IDLE`].
struct PacedBody {
    chunks: u32,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl PacedBody {
    fn new(chunks: u32) -> Self {
        Self {
            chunks,
            sleep: None,
        }
    }
}

impl futures_core::Stream for PacedBody {
    type Item = std::io::Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.chunks == 0 {
            return Poll::Ready(None);
        }
        if let Some(sleep) = self.sleep.as_mut()
            && sleep.as_mut().poll(cx).is_pending()
        {
            return Poll::Pending;
        }
        self.sleep = Some(Box::pin(tokio::time::sleep(Duration::from_millis(500))));
        self.chunks -= 1;
        Poll::Ready(Some(Ok(vec![b'x'; 1024])))
    }
}

fn ok_reply() -> Reply {
    Reply::After {
        delay: Duration::ZERO,
        status: 200,
        body: "{}".to_string(),
    }
}

/// Pins why uploads need a client of their own: reqwest's `read_timeout` cuts off an upload that
/// is **still sending**, because until the response headers it is one deadline the body does not
/// reset.
///
/// If a reqwest upgrade makes it a real idle timeout for the request too, this turns red — then the
/// two clients could become one again.
#[tokio::test]
async fn read_timeout_cuts_an_upload_that_is_still_sending() {
    let url = serve(ok_reply()).await;
    let started = Instant::now();
    let err = cloud_api_client_with(CONNECT, IDLE)
        .put(&url)
        .body(reqwest::Body::wrap_stream(PacedBody::new(6)))
        .send()
        .await
        .expect_err("a 3 s upload should be cut off by read_timeout(1 s)");
    assert!(err.is_timeout(), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "{:?}",
        started.elapsed()
    );
}

/// A server that accepts and never answers fails the request within the idle limit, instead of
/// hanging until the process ends (the symptom of #3184).
#[tokio::test]
async fn api_client_fails_a_silent_server_within_the_idle_timeout() {
    let url = serve(Reply::Silent).await;
    let started = Instant::now();
    let request = cloud_api_client_with(CONNECT, IDLE).get(&url).send();
    let result = tokio::time::timeout(Duration::from_secs(10), request)
        .await
        .expect("the request should end on its own, not by the test's guard");
    let err = result.expect_err("a silent server should fail the request");
    assert!(err.is_timeout(), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

/// A download whose body keeps arriving for longer than the idle limit is not cut off: the limit
/// is on silence, not on the whole transfer.
#[tokio::test]
async fn api_client_keeps_a_download_that_keeps_receiving() {
    let url = serve(Reply::Trickle {
        len: 6,
        every: Duration::from_millis(500),
    })
    .await;
    let body = cloud_api_client_with(CONNECT, IDLE)
        .get(&url)
        .send()
        .await
        .expect("the headers come at once")
        .bytes()
        .await
        .expect("a body that keeps arriving should not time out");
    assert_eq!(body.len(), 6);
}

/// An upload that keeps sending for longer than the idle limit completes on the upload client,
/// given the deadline of its length.
#[tokio::test]
async fn upload_client_keeps_an_upload_that_keeps_sending() {
    let url = serve(ok_reply()).await;
    let response = cloud_upload_client_with(CONNECT, IDLE)
        .put(&url)
        .timeout(upload_timeout_with(Duration::from_secs(10), 6 * 1024))
        .body(reqwest::Body::wrap_stream(PacedBody::new(6)))
        .send()
        .await
        .expect("an upload that keeps sending should not time out");
    assert_eq!(response.status(), 200);
}

/// A server that takes the whole body and then never answers still ends the upload, by the
/// deadline of its length.
#[tokio::test]
async fn upload_client_ends_a_silent_server_by_the_deadline() {
    let url = serve(Reply::Silent).await;
    let started = Instant::now();
    let request = cloud_upload_client_with(CONNECT, IDLE)
        .put(&url)
        .timeout(upload_timeout_with(IDLE, 1024))
        .body(vec![b'x'; 1024])
        .send();
    let result = tokio::time::timeout(Duration::from_secs(10), request)
        .await
        .expect("the request should end on its own, not by the test's guard");
    let err = result.expect_err("a silent server should fail the upload");
    assert!(err.is_timeout(), "{err:?}");
    // 1 s of idle allowance + 1 s for 1 KiB at the minimum rate.
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}

/// A request on the upload client that forgets the override is still bounded, by the client's
/// default of the idle limit.
#[tokio::test]
async fn upload_client_bounds_a_request_without_a_deadline() {
    let url = serve(Reply::Silent).await;
    let request = cloud_upload_client_with(CONNECT, IDLE).post(&url).send();
    let result = tokio::time::timeout(Duration::from_secs(10), request)
        .await
        .expect("the request should end on its own, not by the test's guard");
    assert!(result.expect_err("should time out").is_timeout());
}

/// The deadline grows with the body, so a large upload at the minimum rate is not cut off.
#[test]
fn upload_timeout_grows_with_the_body() {
    assert_eq!(upload_timeout_with(IDLE, 0), IDLE);
    assert_eq!(upload_timeout_with(IDLE, 1), IDLE + Duration::from_secs(1));
    assert_eq!(
        upload_timeout(4 * 1024 * 1024),
        CLOUD_IDLE_TIMEOUT + Duration::from_secs(4 * 1024 * 1024 / MIN_UPLOAD_RATE)
    );
}
