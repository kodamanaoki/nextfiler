//! Parses the PROPFIND multistatus XML (RFC 4918 §14.16) (#870).
//!
//! A WebDAV server can choose its namespace prefix freely (`d:` / `D:` / `lp1:` / none, etc.), so
//! elements are identified by the **local name only** (the prefix is ignored). Also, one
//! `<response>` has several `<propstat>`s, and by convention the properties that were found go in
//! a 200 propstat and those that were not found go in a 404 propstat, so **only the properties of
//! a 2xx propstat** are adopted (to keep them from being overwritten by the empty values on the
//! 404 side).
//!
//! This module depends on neither HTTP nor reqwest and performs only a pure conversion from a
//! string to [`DavEntry`] (it can be unit-tested without a network).

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::filetime_utils::unix_to_system_time;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::time::{SystemTime, UNIX_EPOCH};

/// The metadata of one resource returned by PROPFIND.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DavEntry {
    /// The raw value of `<href>` (percent-encoded; it may be an absolute URL or an absolute
    /// path).
    pub href: String,
    /// `<displayname>` (the server may not return it; the reliable way is to derive the name from
    /// the href).
    pub display_name: Option<String>,
    /// Whether `<resourcetype>` contains `<collection/>` (i.e. a directory).
    pub is_collection: bool,
    /// Whether the server answered `<resourcetype>` at all, in a 2xx propstat. Without it
    /// `is_collection` is `false` for want of an answer, not because the resource is a file (#3423).
    pub has_resource_type: bool,
    /// `<getcontentlength>` (0 for a collection or when not returned).
    pub content_length: u64,
    /// The time parsed from `<getlastmodified>` (RFC 1123 format).
    pub last_modified: Option<SystemTime>,
    /// The time parsed from `<creationdate>` (RFC 4918 §15.1; ISO 8601 format) (#1748).
    ///
    /// **This property is optional**, and a server that does not support it returns it in a 404
    /// propstat (in that case it stays `None`, i.e. the creation-time column is `----`). It has
    /// been confirmed against real servers that adding it to the request does not make the whole
    /// PROPFIND fail (see the "verified servers" in `live_server_test`).
    pub created: Option<SystemTime>,
}

/// The text element being attended to during parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Href,
    DisplayName,
    ContentLength,
    LastModified,
    CreationDate,
    Status,
}

/// The provisional properties collected in one `<propstat>`.
#[derive(Default)]
struct PendingProps {
    display_name: Option<String>,
    is_collection: bool,
    has_resource_type: bool,
    content_length: Option<u64>,
    last_modified: Option<SystemTime>,
    created: Option<SystemTime>,
    /// Whether `<status>` is 2xx (the default is true, so that the values of a server that does
    /// not return `<status>` are not thrown away).
    ok: bool,
}

impl PendingProps {
    fn new() -> Self {
        Self {
            ok: true,
            ..Default::default()
        }
    }
}

/// Returns the local name of an element (the name without the prefix) in lowercase.
fn local_name_lower(name: &str) -> String {
    let local = name.rsplit(':').next().unwrap_or(name);
    local.to_ascii_lowercase()
}

/// Returns whether a status line such as `HTTP/1.1 200 OK` is 2xx. `true` if it cannot be
/// judged (the safe side, which does not throw away properties).
fn status_line_is_ok(line: &str) -> bool {
    line.split_whitespace()
        .find_map(|token| token.parse::<u16>().ok())
        .map(|code| (200..300).contains(&code))
        .unwrap_or(true)
}

/// Converts RFC 1123 (HTTP-date, e.g. `Tue, 01 Jul 2025 10:00:00 GMT`) to [`SystemTime`].
/// It also falls back to ISO 8601 (`2025-07-01T10:00:00Z`; for servers that return the
/// `creationdate` form).
fn parse_http_date(text: &str) -> Option<SystemTime> {
    let trimmed = text.trim();
    let timestamp = chrono::DateTime::parse_from_rfc2822(trimmed)
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(trimmed))
        .ok()?
        .timestamp();
    if timestamp >= 0 {
        unix_to_system_time(timestamp, 0)
    } else {
        // Times before 1970 are not handled (they carry little meaning on display, and this
        // avoids a failure of SystemTime subtraction).
        None
    }
}

/// Converts `<creationdate>` to [`SystemTime`] (#1748).
///
/// **The Unix epoch (`1970-01-01T00:00:00Z`) is thrown away as "no value".** Nextcloud has no
/// creation time for a collection but still returns `creationdate` itself, putting the epoch in
/// the value (measured 2026-08-18, Nextcloud 33: all 4 folders in the listing). Taken as it is,
/// the creation time of every folder would be displayed as "1970/01/01", which looks like a real
/// time. It is a sentinel, not a creation time, so it becomes `None` (the column is `----`).
///
/// The update time (`getlastmodified`) side keeps its previous interpretation. For it, servers
/// that do not return the property at all when they have no value are the norm, and no
/// implementation that stuffs in the epoch has been measured.
fn parse_creation_date(text: &str) -> Option<SystemTime> {
    parse_http_date(text).filter(|t| *t != UNIX_EPOCH)
}

/// Parses multistatus XML into a sequence of [`DavEntry`].
///
/// Elements that cannot be interpreted are skipped (so a server's own extension properties mixed
/// in do not break it).
pub fn parse_multistatus(xml: &str) -> Result<Vec<DavEntry>, AppError> {
    let mut reader = Reader::from_reader(xml.as_bytes());
    reader.config_mut().trim_text(true);

    let mut entries: Vec<DavEntry> = Vec::new();
    let mut buf = Vec::new();

    // The current <response> and <propstat>, and the text element being attended to.
    let mut entry: Option<DavEntry> = None;
    let mut props: Option<PendingProps> = None;
    let mut field: Option<Field> = None;
    let mut in_resourcetype = false;

    loop {
        let event = reader.read_event_into(&mut buf).map_err(|e| {
            AppError::Io(
                ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    format!("PROPFIND XML: {e}"),
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })?;
        match event {
            Event::Eof => {
                // Reaching EOF with a `<response>` still open means the response was cut off
                // partway. Silently returning a partial listing would look like "a directory
                // with few items", so it is made an error and conveyed to the caller.
                if entry.is_some() {
                    return Err(AppError::Io(
                        ErrorDetail::with_diagnostic(
                            "error-detail-server-response-invalid",
                            "truncated PROPFIND XML: unterminated <response>",
                        )
                        .into_io(std::io::ErrorKind::Other),
                    ));
                }
                break;
            }
            Event::Start(e) => {
                let name = local_name_lower(e.name().as_ref());
                match name.as_str() {
                    "response" => {
                        entry = Some(DavEntry::default());
                        props = None;
                    }
                    "propstat" => props = Some(PendingProps::new()),
                    "resourcetype" => {
                        in_resourcetype = true;
                        if let Some(p) = props.as_mut() {
                            p.has_resource_type = true;
                        }
                    }
                    // <collection> is normally an empty element, but some servers send it as a
                    // start tag.
                    "collection" if in_resourcetype => {
                        if let Some(p) = props.as_mut() {
                            p.is_collection = true;
                        }
                    }
                    "href" => field = Some(Field::Href),
                    "displayname" => field = Some(Field::DisplayName),
                    "getcontentlength" => field = Some(Field::ContentLength),
                    "getlastmodified" => field = Some(Field::LastModified),
                    "creationdate" => field = Some(Field::CreationDate),
                    "status" => field = Some(Field::Status),
                    _ => {}
                }
            }
            Event::Empty(e) => {
                let name = local_name_lower(e.name().as_ref());
                // If <collection/> appears under resourcetype, it is a directory.
                if name == "collection"
                    && in_resourcetype
                    && let Some(p) = props.as_mut()
                {
                    p.is_collection = true;
                }
                // `<resourcetype/>` is how a file is answered.
                if name == "resourcetype"
                    && let Some(p) = props.as_mut()
                {
                    p.has_resource_type = true;
                }
            }
            Event::Text(e) => {
                let Some(current) = field else { continue };
                // Since quick-xml 0.42 the content of an event is an already-decoded `str` (the
                // input is a `&str`, so a character-encoding failure cannot occur). Restoring
                // XML entity references is done separately here.
                let raw: &str = &e;
                let text = quick_xml::escape::unescape(raw)
                    .map(|unescaped| unescaped.into_owned())
                    .unwrap_or_else(|_| raw.to_string());
                match current {
                    // href sits directly under <response> (outside propstat).
                    Field::Href => {
                        if let Some(en) = entry.as_mut() {
                            en.href = text;
                        }
                    }
                    Field::DisplayName => {
                        if let Some(p) = props.as_mut() {
                            p.display_name = Some(text);
                        }
                    }
                    Field::ContentLength => {
                        if let Some(p) = props.as_mut() {
                            p.content_length = text.trim().parse::<u64>().ok();
                        }
                    }
                    Field::LastModified => {
                        if let Some(p) = props.as_mut() {
                            p.last_modified = parse_http_date(&text);
                        }
                    }
                    Field::CreationDate => {
                        if let Some(p) = props.as_mut() {
                            p.created = parse_creation_date(&text);
                        }
                    }
                    Field::Status => {
                        if let Some(p) = props.as_mut() {
                            p.ok = status_line_is_ok(&text);
                        }
                    }
                }
            }
            Event::End(e) => {
                let name = local_name_lower(e.name().as_ref());
                match name.as_str() {
                    "resourcetype" => in_resourcetype = false,
                    "propstat" => {
                        // Adopt only the properties of a 2xx propstat (do not clobber them with the
                        // empty values on the 404 side).
                        if let (Some(p), Some(en)) = (props.take(), entry.as_mut())
                            && p.ok
                        {
                            if p.is_collection {
                                en.is_collection = true;
                            }
                            en.has_resource_type |= p.has_resource_type;
                            if let Some(name) = p.display_name {
                                en.display_name = Some(name);
                            }
                            if let Some(len) = p.content_length {
                                en.content_length = len;
                            }
                            if let Some(mtime) = p.last_modified {
                                en.last_modified = Some(mtime);
                            }
                            if let Some(ctime) = p.created {
                                en.created = Some(ctime);
                            }
                        }
                    }
                    "response" => {
                        if let Some(en) = entry.take() {
                            entries.push(en);
                        }
                    }
                    _ => {}
                }
                // When a text element is closed, stop attending to it.
                field = None;
            }
            _ => {}
        }
        buf.clear();
    }

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A Nextcloud-style response (`d:` prefix, two propstats).
    const NEXTCLOUD_XML: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/remote.php/dav/files/alice/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype><d:collection/></d:resourcetype>
        <d:getlastmodified>Tue, 01 Jul 2025 10:00:00 GMT</d:getlastmodified>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
    <d:propstat>
      <d:prop><d:getcontentlength/></d:prop>
      <d:status>HTTP/1.1 404 Not Found</d:status>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/remote.php/dav/files/alice/report.pdf</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype/>
        <d:getcontentlength>52428</d:getcontentlength>
        <d:getlastmodified>Wed, 02 Jul 2025 08:30:00 GMT</d:getlastmodified>
        <d:creationdate>2025-06-01T12:00:00Z</d:creationdate>
        <d:displayname>report.pdf</d:displayname>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;

    #[test]
    fn test_parses_collection_and_file() {
        let entries = parse_multistatus(NEXTCLOUD_XML).unwrap();
        assert_eq!(entries.len(), 2);

        let dir = &entries[0];
        assert_eq!(dir.href, "/remote.php/dav/files/alice/");
        assert!(dir.is_collection);
        assert_eq!(dir.content_length, 0);
        assert!(dir.last_modified.is_some());

        let file = &entries[1];
        assert_eq!(file.href, "/remote.php/dav/files/alice/report.pdf");
        assert!(!file.is_collection);
        assert_eq!(file.content_length, 52428);
        assert_eq!(file.display_name.as_deref(), Some("report.pdf"));
    }

    #[test]
    fn test_parses_creation_date_separately_from_last_modified() {
        // The creation time (#1748). The fixture declares **a time different from the update
        // time** — with equal values, mixing up `created := last_modified` would stay green
        // because the values match.
        let entries = parse_multistatus(NEXTCLOUD_XML).unwrap();
        let file = &entries[1];
        assert_eq!(
            file.created,
            Some(UNIX_EPOCH + Duration::from_secs(1_748_779_200)),
            "creationdate should be taken as the creation time"
        );
        assert_eq!(
            file.last_modified,
            Some(UNIX_EPOCH + Duration::from_secs(1_751_445_000)),
            "the update time is getlastmodified as before"
        );
        assert_ne!(
            file.created, file.last_modified,
            "the creation time and the update time should be resolved separately"
        );
    }

    /// Nextcloud **has no creation time for a collection yet returns `creationdate`**. The value
    /// is the Unix epoch, and taken as it is every folder would be displayed as "1970/01/01"
    /// (measured 2026-08-18, Nextcloud 33). It must be thrown away as a sentinel and become
    /// `----`.
    ///
    /// The body was transcribed from a real server's response (with `oc:` extension properties
    /// mixed in, `d:` prefix).
    #[test]
    fn test_epoch_creationdate_is_treated_as_no_value() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:response>
    <d:href>/remote.php/dav/files/alice/Documents/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype><d:collection/></d:resourcetype>
        <d:getlastmodified>Mon, 21 Jul 2025 12:32:52 GMT</d:getlastmodified>
        <d:creationdate>1970-01-01T00:00:00+00:00</d:creationdate>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/remote.php/dav/files/alice/Readme.md</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype/>
        <d:getcontentlength>136</d:getcontentlength>
        <d:getlastmodified>Mon, 21 Jul 2025 12:32:51 GMT</d:getlastmodified>
        <d:creationdate>2025-07-21T12:32:51+00:00</d:creationdate>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let entries = parse_multistatus(xml).unwrap();
        assert_eq!(
            entries[0].created, None,
            "an epoch creationdate is treated as no value (the column is `----`)"
        );
        assert!(
            entries[0].last_modified.is_some(),
            "the update time is still obtained as before (throwing away the creation time does not take it along)"
        );
        assert!(
            entries[1].created.is_some(),
            "an item that returns a real time is still taken as before"
        );
    }

    /// One second after the epoch is taken as a real time (the sentinel check is not widened too
    /// far).
    #[test]
    fn test_one_second_after_epoch_is_kept() {
        let xml = r#"<multistatus xmlns="DAV:"><response>
            <href>/dav/a.txt</href>
            <propstat><prop><creationdate>1970-01-01T00:00:01Z</creationdate></prop>
            <status>HTTP/1.1 200 OK</status></propstat>
        </response></multistatus>"#;
        let entries = parse_multistatus(xml).unwrap();
        assert_eq!(
            entries[0].created,
            Some(UNIX_EPOCH + Duration::from_secs(1))
        );
    }

    #[test]
    fn test_server_without_creationdate_leaves_created_none() {
        // `creationdate` is an optional property of RFC 4918. A server that does not support it
        // returns just that in a 404 propstat. **The other properties are intact** and only the
        // creation time becomes `None` (i.e. the column is `----`). The listing must not break
        // because of adding it to the request.
        let xml = r#"<multistatus xmlns="DAV:"><response>
            <href>/dav/a.txt</href>
            <propstat><prop>
                <resourcetype/>
                <getcontentlength>9</getcontentlength>
                <getlastmodified>Tue, 01 Jul 2025 10:00:00 GMT</getlastmodified>
            </prop><status>HTTP/1.1 200 OK</status></propstat>
            <propstat><prop><creationdate/></prop>
            <status>HTTP/1.1 404 Not Found</status></propstat>
        </response></multistatus>"#;
        let entries = parse_multistatus(xml).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].created, None,
            "None on a server that does not support it"
        );
        assert_eq!(
            entries[0].content_length, 9,
            "the other properties are intact"
        );
        assert!(
            entries[0].last_modified.is_some(),
            "the update time is intact too"
        );
    }

    #[test]
    fn test_404_propstat_does_not_clobber_200_values() {
        // Even if getcontentlength is in the 404 propstat, the values and kind on the 200 side
        // are kept.
        let entries = parse_multistatus(NEXTCLOUD_XML).unwrap();
        assert!(
            entries[0].is_collection,
            "the kind must not be lost to the 404 propstat"
        );
    }

    #[test]
    fn test_namespace_prefix_is_ignored() {
        // The result is the same whether the prefix is `D:` (uppercase) or there is none.
        let upper = r#"<?xml version="1.0"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/a.txt</D:href>
    <D:propstat><D:prop><D:getcontentlength>7</D:getcontentlength></D:prop>
    <D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;
        let none = r#"<?xml version="1.0"?>
<multistatus xmlns="DAV:">
  <response>
    <href>/dav/a.txt</href>
    <propstat><prop><getcontentlength>7</getcontentlength></prop>
    <status>HTTP/1.1 200 OK</status></propstat>
  </response>
</multistatus>"#;
        for xml in [upper, none] {
            let entries = parse_multistatus(xml).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].href, "/dav/a.txt");
            assert_eq!(entries[0].content_length, 7);
            assert!(!entries[0].is_collection);
        }
    }

    #[test]
    fn test_href_may_be_absolute_url() {
        // IIS and others return an absolute URL in href. It is kept as the raw value
        // (normalization is the caller's responsibility).
        let xml = r#"<multistatus xmlns="DAV:"><response>
            <href>https://nas.local:5006/dav/docs/</href>
            <propstat><prop><resourcetype><collection/></resourcetype></prop>
            <status>HTTP/1.1 200 OK</status></propstat>
        </response></multistatus>"#;
        let entries = parse_multistatus(xml).unwrap();
        assert_eq!(entries[0].href, "https://nas.local:5006/dav/docs/");
        assert!(entries[0].is_collection);
    }

    #[test]
    fn test_percent_encoded_and_multibyte_href_preserved() {
        let xml = r#"<multistatus xmlns="DAV:"><response>
            <href>/dav/My%20Docs/%E8%B3%87%E6%96%99.txt</href>
            <propstat><prop><resourcetype/></prop><status>HTTP/1.1 200 OK</status></propstat>
        </response></multistatus>"#;
        let entries = parse_multistatus(xml).unwrap();
        assert_eq!(entries[0].href, "/dav/My%20Docs/%E8%B3%87%E6%96%99.txt");
    }

    #[test]
    fn test_missing_status_keeps_properties() {
        // Even for a server that does not return <status>, the properties are not thrown away (the
        // default on the safe side).
        let xml = r#"<multistatus xmlns="DAV:"><response>
            <href>/dav/a.txt</href>
            <propstat><prop><getcontentlength>3</getcontentlength></prop></propstat>
        </response></multistatus>"#;
        let entries = parse_multistatus(xml).unwrap();
        assert_eq!(entries[0].content_length, 3);
    }

    #[test]
    fn test_unknown_properties_are_ignored() {
        // A server's own extension properties mixed in do not break it.
        let xml = r#"<multistatus xmlns="DAV:" xmlns:oc="http://owncloud.org/ns"><response>
            <href>/dav/a.txt</href>
            <propstat><prop>
                <oc:fileid>12345</oc:fileid>
                <oc:permissions>RDNVW</oc:permissions>
                <getcontentlength>9</getcontentlength>
            </prop><status>HTTP/1.1 200 OK</status></propstat>
        </response></multistatus>"#;
        let entries = parse_multistatus(xml).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].content_length, 9);
    }

    #[test]
    fn test_empty_multistatus_is_empty_vec() {
        let xml = r#"<multistatus xmlns="DAV:"></multistatus>"#;
        assert!(parse_multistatus(xml).unwrap().is_empty());
    }

    #[test]
    fn test_malformed_xml_is_error() {
        let xml = "<multistatus><response><href>/a</href>";
        assert!(parse_multistatus(xml).is_err());
    }

    #[test]
    fn test_parse_http_date_rfc1123_and_iso8601() {
        // Both RFC 1123 (HTTP-date) and ISO 8601 can be interpreted.
        let rfc = parse_http_date("Tue, 01 Jul 2025 10:00:00 GMT").expect("rfc1123");
        let iso = parse_http_date("2025-07-01T10:00:00Z").expect("iso8601");
        assert_eq!(rfc, iso);
        let epoch_secs = rfc.duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(epoch_secs, 1_751_364_000);
    }

    /// RFC 2822 accepts a year of 5 digits; one past what a `SystemTime` holds is no date (#3415).
    #[test]
    fn http_date_past_system_time_is_no_date() {
        assert_eq!(parse_http_date("Sat, 01 Jan 40000 00:00:00 GMT"), None);
    }

    #[test]
    fn test_parse_http_date_rejects_garbage() {
        assert_eq!(parse_http_date("not a date"), None);
        assert_eq!(parse_http_date(""), None);
    }

    #[test]
    fn test_status_line_is_ok() {
        assert!(status_line_is_ok("HTTP/1.1 200 OK"));
        assert!(status_line_is_ok("HTTP/1.1 207 Multi-Status"));
        assert!(!status_line_is_ok("HTTP/1.1 404 Not Found"));
        assert!(!status_line_is_ok("HTTP/1.1 403 Forbidden"));
        // A string that cannot be judged does not throw away the properties (the safe side).
        assert!(status_line_is_ok("garbage"));
    }
}
