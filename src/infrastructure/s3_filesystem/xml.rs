//! Parsing of S3 response XML and assembling of request XML (#407).
//!
//! It depends neither on HTTP nor on reqwest and performs only pure conversions of string →
//! struct (and the reverse), so it can be unit-tested without a network. The same policy as
//! WebDAV's [`propfind`](crate::infrastructure::webdav_filesystem::propfind).
//!
//! Elements are identified by their **local name** (the name without the prefix). S3 normally uses
//! the default namespace (`http://s3.amazonaws.com/doc/2006-03-01/`) and attaches no prefix, but
//! it is arranged not to break even if an S3-compatible implementation attaches one.
//!
//! # The same name appears at different levels
//!
//! A `ListObjectsV2` response contains `<Prefix>` in **two places** — at the top level (an echo of
//! the requested prefix) and inside `<CommonPrefixes>` (= a subfolder). If the former were picked
//! up as a subfolder, the folder itself would appear as its own child every time it is opened. So
//! this module decides by the **parent-child relationship of the elements** (`<Name>` too has
//! different meanings: directly under `ListBucketResult` it is the bucket name, and inside
//! `<Bucket>` it is one entry of the bucket list).

use crate::domain::error::{AppError, ErrorDetail};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One bucket returned by `ListBuckets`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BucketEntry {
    pub name: String,
    pub creation_date: Option<SystemTime>,
}

/// One object returned by `ListObjectsV2`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObjectEntry {
    /// The full key inside the bucket (`photos/2026/a.jpg`).
    pub key: String,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
}

/// One page of `ListObjectsV2`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListObjectsPage {
    /// `<CommonPrefixes><Prefix>` = a subfolder (with the separator `/` still at the end).
    pub common_prefixes: Vec<String>,
    /// `<Contents>` = an object.
    pub objects: Vec<ObjectEntry>,
    /// `<NextContinuationToken>`. It is meaningful only when `<IsTruncated>` is true.
    pub next_continuation_token: Option<String>,
}

/// The body of an S3 error response (`<Error>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct S3ErrorBody {
    /// `NoSuchKey` / `NoSuchBucket` / `AccessDenied` / `SignatureDoesNotMatch`, etc.
    pub code: String,
    pub message: String,
}

/// Returns the local name of an element (the name without the prefix). The case is left as it is
/// (S3's element names are fixed in `PascalCase`, and folding would erase the distinction between
/// `Key` and `key`).
fn local_name(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_string()
}

/// Converts ISO 8601 / RFC 3339 (`2009-10-12T17:50:30.000Z`) to a [`SystemTime`].
fn parse_iso8601(text: &str) -> Option<SystemTime> {
    let timestamp = chrono::DateTime::parse_from_rfc3339(text.trim())
        .ok()?
        .timestamp();
    if timestamp >= 0 {
        Some(UNIX_EPOCH + Duration::from_secs(timestamp as u64))
    } else {
        // Dates before 1970 are not handled (the same decision as the WebDAV-side parsing).
        None
    }
}

/// One event that [`walk`] hands to the caller.
///
/// Text and the finalization of a record are passed to the **same closure** because both touch the
/// same "record under assembly" (splitting them into two closures would make simultaneous mutable
/// borrows).
enum Node<'a> {
    /// The text of an element. `path` is the stack of the local names of the open elements, and
    /// its last entry is the element that holds this text.
    Text(&'a [String], &'a str),
    /// Right after an element is closed. `path` includes the closed element (used to finalize a
    /// record).
    End(&'a [String]),
}

/// Reads through the XML and passes events with the element path (a stack of local names) to
/// `visit`.
///
/// # Text is accumulated per element and passed only once
///
/// quick-xml returns entity references (`&amp;` etc.) as [`Event::GeneralRef`], **an event
/// separate from the text**, so using `Event::Text` as it is would split `a &amp; b` into `"a "`
/// and `" b"`. If they were passed one by one, the receiver would overwrite by assignment (`a &
/// b/c&lt;d&gt;.txt` would become `.txt`), and a key containing an entity reference would break
/// silently.
///
/// So a buffer is accumulated per element, concatenated while restoring the `GeneralRef`, and
/// [`Node::Text`] is passed only once when the element is closed.
///
/// # Leading and trailing whitespace is not dropped
///
/// **An S3 key can contain leading and trailing whitespace.** `" report.txt"` and `"report.txt"`
/// are different objects, so if `trim()` were done here, the path obtained from a listing would
/// operate on a different object, and the real one could never be reached again. So what is
/// passed is the **raw text**, and `trim()` is done on the side of values where whitespace has no
/// meaning, such as numbers, booleans and dates (each parser).
///
/// Instead, to drop "the formatting whitespace produced by the nesting of elements", **no
/// [`Node::Text`] is passed for an element that has child elements** (this depends on the way XML
/// is used where only leaf elements hold text). The reason it is not done by "trim and discard if
/// empty" is that a key consisting only of whitespace (valid in S3) would disappear.
fn walk<F>(xml: &str, what: &str, mut visit: F) -> Result<(), AppError>
where
    F: FnMut(Node<'_>),
{
    let mut reader = Reader::from_reader(xml.as_bytes());

    let mut path: Vec<String> = Vec::new();
    /// The accumulated text of one open element, and whether it has had a child.
    struct Pending {
        text: String,
        has_child: bool,
    }
    // The same depth as `path`.
    let mut texts: Vec<Pending> = Vec::new();
    let mut buf = Vec::new();

    let invalid = |e: &dyn std::fmt::Display| {
        AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("{what} XML: {e}"),
            )
            .into_io(std::io::ErrorKind::Other),
        )
    };

    loop {
        let event = reader.read_event_into(&mut buf).map_err(|e| invalid(&e))?;
        match event {
            Event::Start(e) => {
                if let Some(parent) = texts.last_mut() {
                    parent.has_child = true;
                }
                path.push(local_name(e.name().as_ref()));
                texts.push(Pending {
                    text: String::new(),
                    has_child: false,
                });
            }
            Event::End(_) => {
                if let Some(pending) = texts.pop()
                    && !pending.has_child
                {
                    visit(Node::Text(&path, &pending.text));
                }
                visit(Node::End(&path));
                path.pop();
            }
            // An empty element (`<LastModified/>`) delivers its start and end at the same time. It
            // holds no text.
            Event::Empty(e) => {
                if let Some(parent) = texts.last_mut() {
                    parent.has_child = true;
                }
                path.push(local_name(e.name().as_ref()));
                visit(Node::End(&path));
                path.pop();
            }
            Event::Text(t) => {
                if let Some(top) = texts.last_mut() {
                    top.text.push_str(&t);
                }
            }
            // CDATA is treated as body text as it is.
            Event::CData(t) => {
                if let Some(top) = texts.last_mut() {
                    top.text.push_str(&t);
                }
            }
            // Entity references and character references. Restore them to the form `&name;` and
            // then resolve (a numeric character reference `&#x41;` can be handled by the same
            // route).
            Event::GeneralRef(r) => {
                let resolved = quick_xml::escape::unescape(&format!("&{};", &*r))
                    .map_err(|e| invalid(&e))?
                    .into_owned();
                if let Some(top) = texts.last_mut() {
                    top.text.push_str(&resolved);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

/// Returns whether the end of the element path is the sequence `parent/child`.
fn ends_with(path: &[String], parent: &str, child: &str) -> bool {
    path.len() >= 2 && path[path.len() - 1] == child && path[path.len() - 2] == parent
}

/// One page of `ListBuckets`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListBucketsPage {
    pub buckets: Vec<BucketEntry>,
    /// `<ContinuationToken>` (**not `NextContinuationToken`**. The element name differs from
    /// `ListObjectsV2`, and mixing them up cuts the listing off at the first page). It is returned
    /// only when there is more (there is no element corresponding to `IsTruncated`).
    pub continuation_token: Option<String>,
}

/// Parses `ListAllMyBucketsResult` and returns one page.
pub fn parse_list_buckets(xml: &str) -> Result<ListBucketsPage, AppError> {
    let mut page = ListBucketsPage::default();
    let buckets = &mut page.buckets;
    let mut current = BucketEntry::default();
    let mut token: Option<String> = None;

    walk(xml, "ListBuckets", |node| match node {
        // The top-level `<ContinuationToken>`. It does not appear inside `<Bucket>`.
        Node::Text(path, text)
            if path.last().is_some_and(|n| n == "ContinuationToken")
                && !path.iter().any(|n| n == "Bucket") =>
        {
            token = Some(text.trim().to_string());
        }
        // `<Buckets><Bucket><Name>`. Do not mix it up with `<Owner><DisplayName>`. A bucket name
        // cannot contain whitespace under the DNS rules, so trimming is fine.
        Node::Text(path, text) if ends_with(path, "Bucket", "Name") => {
            current.name = text.trim().to_string();
        }
        Node::Text(path, text) if ends_with(path, "Bucket", "CreationDate") => {
            current.creation_date = parse_iso8601(text);
        }
        Node::End(path) if path.last().is_some_and(|n| n == "Bucket") => {
            // A bucket without a name is meaningless, so discard it.
            if current.name.is_empty() {
                current = BucketEntry::default();
            } else {
                buckets.push(std::mem::take(&mut current));
            }
        }
        _ => {}
    })?;

    page.continuation_token = token.filter(|t| !t.is_empty());
    Ok(page)
}

/// Parses `ListBucketResult` (ListObjectsV2) and returns one page.
pub fn parse_list_objects_v2(xml: &str) -> Result<ListObjectsPage, AppError> {
    let mut page = ListObjectsPage::default();
    let mut current = ObjectEntry::default();
    // If `<IsTruncated>` is false, the continuation token is ignored (because some servers return
    // one anyway).
    let mut is_truncated = false;
    let mut token: Option<String> = None;

    walk(xml, "ListObjectsV2", |node| match node {
        // **The key stays raw.** An S3 key can contain leading and trailing whitespace, and
        // `" a.txt"` and `"a.txt"` are different objects. Trimming would make the path obtained
        // from a listing operate on a different object.
        Node::Text(path, text) if ends_with(path, "Contents", "Key") => {
            current.key = text.to_string();
        }
        Node::Text(path, text) if ends_with(path, "Contents", "Size") => {
            current.size = text.trim().parse().unwrap_or(0);
        }
        Node::Text(path, text) if ends_with(path, "Contents", "LastModified") => {
            current.last_modified = parse_iso8601(text);
        }
        // The top-level `<Prefix>` (the echo of the request) does not come here. It stays raw for
        // the same reason as the key (a folder name can also have leading and trailing
        // whitespace).
        Node::Text(path, text) if ends_with(path, "CommonPrefixes", "Prefix") => {
            page.common_prefixes.push(text.to_string());
        }
        Node::Text(path, text) if path.last().is_some_and(|n| n == "IsTruncated") => {
            is_truncated = text.trim().eq_ignore_ascii_case("true");
        }
        // The continuation token is an opaque identifier and whitespace has no meaning in it. Trim
        // it to prepare for servers that return formatted output.
        Node::Text(path, text) if path.last().is_some_and(|n| n == "NextContinuationToken") => {
            token = Some(text.trim().to_string());
        }
        Node::End(path) if path.last().is_some_and(|n| n == "Contents") => {
            if current.key.is_empty() {
                current = ObjectEntry::default();
            } else {
                page.objects.push(std::mem::take(&mut current));
            }
        }
        _ => {}
    })?;

    page.next_continuation_token = if is_truncated { token } else { None };
    Ok(page)
}

/// Parses an `<Error>` body. `None` if it does not contain `<Error>`.
///
/// **It returns `None` even when the body is empty or is not XML** (a proxy that returns an HTML
/// error page may sit in between, so a parse failure is not made an error for the caller).
pub fn parse_error(xml: &str) -> Option<S3ErrorBody> {
    let mut error = S3ErrorBody::default();
    let mut seen = false;

    let result = walk(xml, "Error", |node| match node {
        // The code is used for the branches of a `match`, so always trim it (if whitespace got in,
        // everything would be treated as an unknown code).
        Node::Text(path, text) if ends_with(path, "Error", "Code") => {
            error.code = text.trim().to_string();
            seen = true;
        }
        Node::Text(path, text) if ends_with(path, "Error", "Message") => {
            error.message = text.trim().to_string();
            seen = true;
        }
        _ => {}
    });

    if result.is_ok() && seen {
        Some(error)
    } else {
        None
    }
}

/// Extracts the `UploadId` from `InitiateMultipartUploadResult`.
pub fn parse_upload_id(xml: &str) -> Result<String, AppError> {
    let mut upload_id: Option<String> = None;
    walk(xml, "InitiateMultipartUpload", |node| {
        if let Node::Text(path, text) = node
            && path.last().is_some_and(|n| n == "UploadId")
        {
            upload_id = Some(text.trim().to_string());
        }
    })?;
    upload_id.ok_or_else(|| {
        AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "S3 multipart upload response did not contain an UploadId",
            )
            .into_io(std::io::ErrorKind::Other),
        )
    })
}

/// Extracts the `ETag` from `CopyObjectResult` / `CopyPartResult`.
///
/// **The presence of the `ETag` is needed to judge success** — S3 may return `200 OK` for a
/// server-side copy and then write an error into the body (a design necessity to keep the
/// connection alive during a long copy). Looking only at the status reads a failure as a success.
pub fn parse_copy_result_etag(xml: &str) -> Option<String> {
    let mut etag: Option<String> = None;
    let result = walk(xml, "CopyResult", |node| {
        if let Node::Text(path, text) = node
            && path.last().is_some_and(|n| n == "ETag")
        {
            // The ETag is put into the body of `CompleteMultipartUpload` as it is, so formatting
            // whitespace getting in would give `InvalidPart`. Trim it.
            etag = Some(text.trim().to_string());
        }
    });
    result.ok().and(etag)
}

/// Escapes into a form that is safe as XML text.
fn escape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Builds the request body of `CompleteMultipartUpload`.
///
/// `parts` is `(part number, ETag)`. S3 returns `InvalidPartOrder` unless it is in **ascending
/// order of part number**.
pub fn build_complete_multipart_upload(parts: &[(u32, String)]) -> String {
    let mut xml = String::from("<CompleteMultipartUpload>");
    for (number, etag) in parts {
        xml.push_str(&format!(
            "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
            number,
            escape_text(etag)
        ));
    }
    xml.push_str("</CompleteMultipartUpload>");
    xml
}

#[cfg(test)]
#[path = "xml_tests.rs"]
mod tests;
