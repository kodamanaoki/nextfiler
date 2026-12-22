//! [`error_text`] on real reqwest errors (#3486): a `reqwest::Error` cannot be built from outside
//! the crate, so each one is caused against a loopback endpoint.

use super::test_servers::{Reply, serve};
use super::*;
use crate::domain::error::ErrorDetail;

/// Stands for the part of a transfer URL that lets anyone in.
const SECRET: &str = "sig=not-a-real-signature";

/// The text must not name the URL, and must say more than the bare "error sending request".
fn assert_clean(error: &reqwest::Error, cause: &str) {
    let text = error_text(error);
    assert!(!text.contains("http://"), "{text}");
    assert!(!text.contains("not-a-real-signature"), "{text}");
    assert!(!text.contains("for url"), "{text}");
    assert!(text.contains(cause), "no {cause:?} in {text:?}");
}

async fn send(reply: Reply) -> reqwest::Result<reqwest::Response> {
    let url = serve(reply).await;
    new_client()
        .get(format!("{url}/up?{SECRET}"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
}

/// The premise: reqwest itself does put the URL in. If an upgrade stops that, [`error_text`] may
/// become unnecessary.
#[tokio::test]
async fn reqwest_itself_names_the_url() {
    let error = send(Reply::Raw(Vec::new())).await.unwrap_err();
    assert!(error.to_string().contains(SECRET), "{error}");
}

#[tokio::test]
async fn a_dropped_connection_is_named_without_the_url() {
    let error = send(Reply::Raw(Vec::new())).await.unwrap_err();
    assert_clean(&error, "connection closed");
}

#[tokio::test]
async fn a_refused_connection_is_named_without_the_url() {
    let addr = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let error = new_client()
        .get(format!("http://{addr}/up?{SECRET}"))
        .send()
        .await
        .unwrap_err();
    assert_clean(&error, "connect error");
}

#[tokio::test]
async fn a_timeout_is_named_without_the_url() {
    let url = serve(Reply::Silent).await;
    let error = new_client()
        .get(format!("{url}/up?{SECRET}"))
        .timeout(Duration::from_millis(200))
        .send()
        .await
        .unwrap_err();
    assert_clean(&error, "timed out");
}

#[tokio::test]
async fn a_body_cut_short_is_named_without_the_url() {
    let response = send(Reply::ShortBody {
        status: 200,
        announced: 100,
        body: "{".to_string(),
    })
    .await
    .unwrap();
    assert_clean(&response.bytes().await.unwrap_err(), "end of file");
}

#[tokio::test]
async fn an_answer_that_is_not_json_is_named_without_the_url() {
    let response = send(Reply::After {
        delay: Duration::ZERO,
        status: 200,
        body: "not json".to_string(),
    })
    .await
    .unwrap();
    let error = response.json::<serde_json::Value>().await.unwrap_err();
    assert!(error.to_string().contains(SECRET), "{error}");
    assert_clean(&error, "line 1");
}

/// The redirect target is a URL of its own, inside the error.
#[tokio::test]
async fn a_refused_redirect_does_not_name_its_target() {
    let head = format!("HTTP/1.1 302 X\r\nlocation: ftp://x/pre?{SECRET}\r\n\r\n");
    let error = send(Reply::Raw(head.into_bytes())).await.unwrap_err();
    assert!(error.to_string().contains(SECRET), "{error}");
    let text = error_text(&error);
    assert!(!text.contains("ftp://"), "{text}");
    assert_clean(&error, "scheme");
}

struct FailingBody;

impl futures_core::Stream for FailingBody {
    type Item = std::io::Result<Vec<u8>>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(Some(Err(
            ErrorDetail::key("error-detail-upload-cancelled").into_io(std::io::ErrorKind::Other)
        )))
    }
}

/// Our own body streams fail with a catalog key, which is not a text to show.
#[tokio::test]
async fn the_catalog_key_of_our_own_body_stream_is_left_out() {
    let url = serve(Reply::Silent).await;
    let error = new_client()
        .put(format!("{url}/up?{SECRET}"))
        .body(reqwest::Body::wrap_stream(FailingBody))
        .send()
        .await
        .unwrap_err();
    let text = error_text(&error);
    assert!(!text.contains("error-detail"), "{text}");
    assert_clean(&error, "error sending request");
}

/// serde quotes the value it rejects, and a value of a response can be a transfer link itself.
#[tokio::test]
async fn a_json_value_of_the_wrong_type_is_not_quoted() {
    #[derive(Debug, serde::Deserialize)]
    struct Monitor {
        #[serde(rename = "status")]
        _status: Option<u64>,
    }
    let link = format!("https://example.invalid/m?{SECRET}");
    for body in [format!("\"{link}\""), format!("{{\"status\":\"{link}\"}}")] {
        let response = send(Reply::After {
            delay: Duration::ZERO,
            status: 200,
            body,
        })
        .await
        .unwrap();
        let error = response.json::<Monitor>().await.unwrap_err();
        assert!(!error_text(&error).contains("example.invalid"), "{error:?}");
        assert_clean(&error, "unexpected data at line 1 column");
    }
}
