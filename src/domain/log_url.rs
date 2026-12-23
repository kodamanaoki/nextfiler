//! Shortening URLs for the log (#3487).
//!
//! A sharing link can be enough to open what it points to, and the log is never trimmed and is
//! attached to bug reports. A URL reaches it from many places: a location, the text of an error, an
//! address handed to the browser. So the URLs are shortened where the log is written
//! ([`shorten_urls_in`], used by `logging.rs`), not in each line.
//!
//! What is kept is the scheme and the host. The path is kept too **only when the form of the URL
//! shows an ordinary folder or file** of SharePoint, OneDrive or Dropbox ([`is_ordinary_location`]):
//! opening it needs a sign-in, and it tells which folder failed. The query is always dropped. An
//! unknown form is treated as a sharing link.
//!
//! Only `http` and `https` are looked at. The other locations (`gdrive://`, `sftp://`, …) are not
//! links that open by themselves.

use std::borrow::Cow;

/// What stands for the dropped part.
const ELLIPSIS: &str = "…";

/// Shortens one URL whose whole extent is known, so nothing after a space is left behind.
///
/// The prefix of an Office URI (`ms-excel:ofe|u|https://…`) is kept. A value without an `http(s)`
/// URL, such as a Windows path, is returned as it is.
pub fn shorten_url(url: &str) -> Cow<'_, str> {
    match find_url(url) {
        None => Cow::Borrowed(url),
        Some(found) => Cow::Owned(format!(
            "{}{}",
            &url[..found.start],
            shortened(&url[found.start..], &found)
        )),
    }
}

/// Shortens every `http(s)` URL in a text.
///
/// A URL ends at white space, at `"`, or at `<` / `>`. When a `"` stands right before it (the
/// `{:?}` form of a path or a string), it ends only at the closing one, so a space in it does not
/// matter. **Without quotes, what follows a space inside a URL is left in the text.**
///
/// A percent-encoded URL (`https%3A%2F%2F…`, the start folder of a search) and one with the
/// slashes escaped (`https:\/\/…`, JSON) are found too.
pub fn shorten_urls_in(text: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(found) = find_url(rest) {
        let (before, from_url) = rest.split_at(found.start);
        let end = url_end(before.ends_with('"'), from_url);
        // Punctuation of the sentence (`{url}: {error}`, `({url})`) is not part of the URL.
        let url = from_url[..end].trim_end_matches([':', ',', ';', '.', ')', ']', '}', '\'', '\\']);
        // Never cut into what `find_url` matched (`https://` alone).
        let url = &from_url[..url.len().max(found.host_start)];
        out.push_str(before);
        out.push_str(&shortened(url, &found));
        rest = &from_url[url.len()..];
    }
    if out.is_empty() {
        return Cow::Borrowed(text);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Where a URL begins in a text.
struct Found {
    /// The offset of its scheme in the text.
    start: usize,
    scheme: &'static str,
    /// The length of the scheme and the separator, that is the offset of the host from `start`.
    host_start: usize,
    /// Whether the separator is spelled `://`. If not, the URL is encoded or escaped.
    plain: bool,
}

fn find_url(text: &str) -> Option<Found> {
    let bytes = text.as_bytes();
    (0..bytes.len()).find_map(|start| {
        let from = &bytes[start..];
        if !starts_with_ignore_case(from, b"http") {
            return None;
        }
        let (scheme, scheme_len) = match from.get(4) {
            Some(b's' | b'S') => ("https", 5),
            _ => ("http", 4),
        };
        let colon = separator_len(&from[scheme_len..], b':', b"3a")?;
        let slashes = scheme_len + colon;
        let first = separator_len(&from[slashes..], b'/', b"2f")?;
        let second = separator_len(&from[slashes + first..], b'/', b"2f")?;
        Some(Found {
            start,
            scheme,
            host_start: slashes + first + second,
            plain: colon + first + second == 3,
        })
    })
}

/// The length of `symbol` at the head of `bytes`: as it is, after backslashes, or percent-encoded
/// any number of times (`%3A`, `%253A`).
fn separator_len(bytes: &[u8], symbol: u8, hex: &[u8]) -> Option<usize> {
    if bytes.first() == Some(&b'%') {
        let mut at = 1;
        while bytes[at..].starts_with(b"25") {
            at += 2;
        }
        return starts_with_ignore_case(&bytes[at..], hex).then_some(at + hex.len());
    }
    let escapes = bytes.iter().take_while(|b| **b == b'\\').count();
    (bytes.get(escapes) == Some(&symbol)).then_some(escapes + 1)
}

fn starts_with_ignore_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn url_end(quoted: bool, from_url: &str) -> usize {
    let closing_quote = quoted.then(|| from_url.find('"')).flatten();
    closing_quote
        .or_else(|| from_url.find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>')))
        .unwrap_or(from_url.len())
}

/// The short form of `url`, which starts at the scheme.
fn shortened(url: &str, found: &Found) -> String {
    let scheme = found.scheme;
    if !found.plain {
        return match encoded_host(&url[found.host_start..]) {
            Some(host) => format!("{scheme}://{host}/{ELLIPSIS}"),
            None => format!("{scheme}://{ELLIPSIS}"),
        };
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return format!("{scheme}://{ELLIPSIS}");
    };
    let Some(host) = parsed.host_str() else {
        return format!("{scheme}://{ELLIPSIS}");
    };
    let has_credentials = !parsed.username().is_empty() || parsed.password().is_some();
    if !has_credentials {
        let without_query = url.split(['?', '#']).next().unwrap_or(url);
        let is_host_only = parsed.path() == "/";
        if (is_host_only && without_query.len() == url.len()) || is_ordinary_location(&parsed) {
            return without_query.to_string();
        }
    }
    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    format!("{scheme}://{host}{port}/{ELLIPSIS}")
}

/// The host at the head of an encoded or escaped URL. `None` when what follows it could mean that
/// it is not the host but a user name (`user:password@host`).
fn encoded_host(from_host: &str) -> Option<&str> {
    let len = from_host
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-')))
        .unwrap_or(from_host.len());
    let (host, after) = from_host.split_at(len);
    let ends_here = after.is_empty()
        || after.starts_with(['?', '#'])
        || separator_len(after.as_bytes(), b'/', b"2f").is_some();
    (!host.is_empty() && ends_here).then_some(host)
}

/// Whether the form of the URL shows an ordinary folder or file of SharePoint, OneDrive or Dropbox,
/// which only a signed-in user can open. When in doubt, `false`.
///
/// A sharing link of SharePoint and OneDrive has a segment such as `:f:`, and `:` cannot be part of
/// a name there. `_api` and `_layouts` are entrances of the server, and `u!…` / `s!…` are encoded
/// sharing links. Dropbox has its folders only under `/home`.
fn is_ordinary_location(url: &url::Url) -> bool {
    if url.scheme() != "https" || url.port().is_some() {
        return false;
    }
    let (Some(host), Some(segments)) = (url.host_str(), url.path_segments()) else {
        return false;
    };
    let segments: Vec<Cow<'_, str>> = segments
        .map(|s| urlencoding::decode(s).unwrap_or(Cow::Borrowed(":")))
        .collect();
    let is_doubtful = segments.iter().any(|s| {
        let s = s.to_ascii_lowercase();
        s.contains(':')
            || matches!(s.as_str(), "_api" | "_layouts" | "_vti_bin")
            || s.starts_with("u!")
            || s.starts_with("s!")
    });
    if is_doubtful {
        return false;
    }
    match host {
        "www.dropbox.com" => segments.first().is_some_and(|s| s == "home"),
        "onedrive.live.com" => true,
        _ => host.ends_with(".sharepoint.com"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The part of the test links that identifies what is shared.
    const SECRET: &str = "EXAMPLE";

    /// Fails when a part that identifies the link is left, or when the host is lost.
    #[test]
    fn sharing_links_keep_only_the_host() {
        for (link, expected) in [
            (
                "https://contoso.sharepoint.com/:f:/s/Team/EXAMPLE?e=EXAMPLE",
                "https://contoso.sharepoint.com/…",
            ),
            (
                "https://contoso.sharepoint.com/:w:/p/user/EXAMPLE",
                "https://contoso.sharepoint.com/…",
            ),
            (
                "https://contoso.sharepoint.com/%3Af%3A/s/Team/EXAMPLE",
                "https://contoso.sharepoint.com/…",
            ),
            (
                "https://contoso-my.sharepoint.com/:x:/g/personal/user/EXAMPLE?e=1",
                "https://contoso-my.sharepoint.com/…",
            ),
            (
                "https://contoso.sharepoint.com/_api/v2.0/shares/u!EXAMPLE/driveItem",
                "https://contoso.sharepoint.com/…",
            ),
            (
                "https://onedrive.live.com/:f:/g/personal/0/EXAMPLE",
                "https://onedrive.live.com/…",
            ),
            ("https://1drv.ms/f/c/0/EXAMPLE?e=1", "https://1drv.ms/…"),
            ("https://1drv.ms/f/s!EXAMPLE", "https://1drv.ms/…"),
            (
                "https://www.dropbox.com/scl/fo/EXAMPLE/x?rlkey=EXAMPLE&dl=0",
                "https://www.dropbox.com/…",
            ),
            (
                "https://www.dropbox.com/sh/EXAMPLE",
                "https://www.dropbox.com/…",
            ),
            (
                "https://drive.google.com/drive/folders/EXAMPLE?usp=sharing",
                "https://drive.google.com/…",
            ),
            (
                "https://docs.google.com/document/d/EXAMPLE/edit",
                "https://docs.google.com/…",
            ),
            ("https://app.box.com/s/EXAMPLE", "https://app.box.com/…"),
            (
                "https://graph.microsoft.com/v1.0/shares/u!EXAMPLE/driveItem",
                "https://graph.microsoft.com/…",
            ),
            ("HTTPS://Example.com/EXAMPLE", "https://example.com/…"),
            ("http://127.0.0.1:8080/EXAMPLE", "http://127.0.0.1:8080/…"),
            ("https://example.com?key=EXAMPLE", "https://example.com/…"),
            ("https://example.com/a b EXAMPLE", "https://example.com/…"),
        ] {
            assert_eq!(shorten_url(link), expected, "{link}");
            assert!(!shorten_url(link).contains(SECRET));
        }
    }

    /// Fails when the folder of an ordinary location is lost, or when its query is kept.
    #[test]
    fn ordinary_cloud_locations_keep_the_path_without_the_query() {
        for location in [
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports",
            "https://contoso.sharepoint.com/Shared Documents/a.xlsx",
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents",
            "https://onedrive.live.com/Documents/folder",
            "https://www.dropbox.com/home/Reports/日本語",
            "https://contoso.sharepoint.com",
        ] {
            assert_eq!(shorten_url(location), location);
            assert_eq!(shorten_url(&format!("{location}#EXAMPLE")), location);
        }
        assert_eq!(
            shorten_url("https://onedrive.live.com/redir?resid=1&authkey=EXAMPLE"),
            "https://onedrive.live.com/redir"
        );
    }

    /// Fails when the link behind the prefix is kept, or when the prefix is lost.
    #[test]
    fn an_office_uri_keeps_its_scheme() {
        assert_eq!(
            shorten_url("ms-excel:ofe|u|https://contoso.sharepoint.com/:x:/s/Team/EXAMPLE"),
            "ms-excel:ofe|u|https://contoso.sharepoint.com/…"
        );
        let ordinary = "ms-word:ofe|u|https://contoso.sharepoint.com/sites/Team/Docs/a.docx";
        assert_eq!(shorten_url(ordinary), ordinary);
    }

    /// Fails when a URL that cannot be parsed is written as it is.
    #[test]
    fn an_unparsable_url_is_not_quoted() {
        for url in ["https://", "https://[EXAMPLE", "https://a:EXAMPLE/x"] {
            assert_eq!(shorten_url(url), "https://…", "{url}");
            assert_eq!(shorten_urls_in(url), "https://…", "{url}");
        }
    }

    /// Fails when a user name or a password is left, on an ordinary location too.
    #[test]
    fn credentials_in_a_url_are_dropped() {
        for url in [
            "https://EXAMPLE:EXAMPLE@contoso.sharepoint.com/sites/Team",
            "https://EXAMPLE@contoso.sharepoint.com",
        ] {
            assert_eq!(shorten_url(url), "https://contoso.sharepoint.com/…");
        }
        assert_eq!(
            shorten_urls_in("https%3A%2F%2FEXAMPLE%3Aa%40example.com%2Fa"),
            "https://…"
        );
    }

    /// Fails when a value that is not an `http(s)` URL is changed (the toast of a settings backup
    /// hands a folder to `open_uri`).
    #[test]
    fn other_values_are_unchanged() {
        for value in [
            r"C:\Users\user\nextfiler",
            r"\\server\share\http\a",
            "gdrive://root/abc",
            "sftp://user@host/https",
            "the HTTP status is 404: http:/ and https",
            "日本語 %3A%2F%2F",
            "",
        ] {
            assert_eq!(shorten_url(value), value);
            assert!(matches!(shorten_urls_in(value), Cow::Borrowed(v) if v == value));
        }
    }

    /// Fails when a URL inside a text is missed, or when the text around it is damaged.
    #[test]
    fn urls_inside_a_message_are_shortened() {
        for (text, expected) in [
            (
                "failed \"https://1drv.ms/f/EXAMPLE\": Unsupported URL: https://a.example/EXAMPLE",
                "failed \"https://1drv.ms/…\": Unsupported URL: https://a.example/…",
            ),
            // Spaces inside the quotes of `{:?}`.
            (
                "OneDrive { url: \"https://a.example/x EXAMPLE y\" } done",
                "OneDrive { url: \"https://a.example/…\" } done",
            ),
            (
                "https://contoso.sharepoint.com/sites/Team/Docs: not found",
                "https://contoso.sharepoint.com/sites/Team/Docs: not found",
            ),
            (
                "(https://a.example/EXAMPLE), next",
                "(https://a.example/…), next",
            ),
            (
                "GET https://graph.microsoft.com/v1.0/search(q='EXAMPLE')?$top=1",
                "GET https://graph.microsoft.com/…",
            ),
            // One token with two links: the first one swallows the second.
            (
                "https://contoso.sharepoint.com/sites/a,https://1drv.ms/EXAMPLE",
                "https://contoso.sharepoint.com/…",
            ),
            (
                "search://https%3A%2F%2F1drv.ms%2Ff%2FEXAMPLE?q=a",
                "search://https://1drv.ms/…",
            ),
            (
                "https%253a%252f%252f1drv.ms%252fEXAMPLE",
                "https://1drv.ms/…",
            ),
            (
                r#"{"url":"https:\/\/a.example\/EXAMPLE"}"#,
                r#"{"url":"https://a.example/…"}"#,
            ),
            (
                r#""{\"url\":\"https://a.example/EXAMPLE\"}""#,
                r#""{\"url\":\"https://a.example/…\"}""#,
            ),
            (
                "https://a.example/EXAMPLE\nnext line",
                "https://a.example/…\nnext line",
            ),
        ] {
            assert_eq!(shorten_urls_in(text), expected, "{text}");
        }
    }
}
