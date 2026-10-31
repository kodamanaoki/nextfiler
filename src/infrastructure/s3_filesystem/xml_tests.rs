//! Unit tests of [`xml`](super).
//!
//! The response samples follow the shape of the AWS S3 API reference (element names, nesting, date
//! format). MinIO / Wasabi / R2 return the same element names too.

use super::*;

/// Converts a `SystemTime` to Unix seconds (to make the assertions easier to read).
fn epoch_secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

// ─── ListBuckets ─────────────────────────────────────────────────────

const LIST_BUCKETS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Owner>
    <ID>75aa57f09aa0c8caeab4f8c24e99d10f8e7faeebf76c078efc7c6caea54ba06a</ID>
    <DisplayName>webfile</DisplayName>
  </Owner>
  <Buckets>
    <Bucket>
      <Name>my-bucket</Name>
      <CreationDate>2019-12-11T23:32:47.000Z</CreationDate>
    </Bucket>
    <Bucket>
      <Name>backup-2026</Name>
      <CreationDate>2026-01-05T09:00:00.000Z</CreationDate>
    </Bucket>
  </Buckets>
</ListAllMyBucketsResult>"#;

#[test]
fn test_parse_list_buckets() {
    let page = parse_list_buckets(LIST_BUCKETS_XML).unwrap();
    let buckets = page.buckets;
    assert_eq!(buckets.len(), 2);
    assert_eq!(buckets[0].name, "my-bucket");
    assert_eq!(buckets[1].name, "backup-2026");
    assert_eq!(epoch_secs(buckets[0].creation_date.unwrap()), 1_576_107_167);
    // If there is no more, there is no token either.
    assert_eq!(page.continuation_token, None);
}

/// **The continuation token of a paginated `ListBuckets` is picked up.**
///
/// AWS rejects unpaginated requests for an account whose bucket quota exceeds 10,000. The element
/// name is `<ContinuationToken>`, which differs from `<NextContinuationToken>` of
/// `ListObjectsV2`.
#[test]
fn test_parse_list_buckets_continuation_token() {
    let xml = r#"<ListAllMyBucketsResult>
      <Buckets><Bucket><Name>a</Name></Bucket></Buckets>
      <Owner><ID>x</ID></Owner>
      <ContinuationToken>eyJNYXJrZXIiOiBudWxs</ContinuationToken>
    </ListAllMyBucketsResult>"#;
    let page = parse_list_buckets(xml).unwrap();
    assert_eq!(
        page.continuation_token.as_deref(),
        Some("eyJNYXJrZXIiOiBudWxs")
    );
    assert_eq!(page.buckets.len(), 1);
}

/// `<Owner><DisplayName>` is not picked up as a bucket name. If it were, a fake folder with the
/// owner's name would appear at the top of the bucket list.
#[test]
fn test_parse_list_buckets_ignores_owner_display_name() {
    let buckets = parse_list_buckets(LIST_BUCKETS_XML).unwrap().buckets;
    assert!(
        buckets.iter().all(|b| b.name != "webfile"),
        "owner display name must not be listed as a bucket: {buckets:?}"
    );
}

#[test]
fn test_parse_list_buckets_empty_account() {
    let xml =
        r#"<ListAllMyBucketsResult><Owner><ID>x</ID></Owner><Buckets/></ListAllMyBucketsResult>"#;
    assert_eq!(parse_list_buckets(xml).unwrap().buckets, Vec::new());
}

// ─── ListObjectsV2 ───────────────────────────────────────────────────

const LIST_OBJECTS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>my-bucket</Name>
  <Prefix>photos/</Prefix>
  <Delimiter>/</Delimiter>
  <KeyCount>3</KeyCount>
  <MaxKeys>1000</MaxKeys>
  <IsTruncated>false</IsTruncated>
  <Contents>
    <Key>photos/a.jpg</Key>
    <LastModified>2009-10-12T17:50:30.000Z</LastModified>
    <ETag>&quot;fba9dede5f27731c9771645a39863328&quot;</ETag>
    <Size>434234</Size>
    <StorageClass>STANDARD</StorageClass>
  </Contents>
  <Contents>
    <Key>photos/b.jpg</Key>
    <LastModified>2010-01-02T03:04:05.000Z</LastModified>
    <Size>17</Size>
    <StorageClass>STANDARD</StorageClass>
  </Contents>
  <CommonPrefixes>
    <Prefix>photos/2006/</Prefix>
  </CommonPrefixes>
  <CommonPrefixes>
    <Prefix>photos/2007/</Prefix>
  </CommonPrefixes>
</ListBucketResult>"#;

#[test]
fn test_parse_list_objects_v2() {
    let page = parse_list_objects_v2(LIST_OBJECTS_XML).unwrap();

    assert_eq!(page.objects.len(), 2);
    assert_eq!(page.objects[0].key, "photos/a.jpg");
    assert_eq!(page.objects[0].size, 434_234);
    assert_eq!(
        epoch_secs(page.objects[0].last_modified.unwrap()),
        1_255_369_830
    );
    assert_eq!(page.objects[1].key, "photos/b.jpg");
    assert_eq!(page.objects[1].size, 17);

    assert_eq!(page.common_prefixes, vec!["photos/2006/", "photos/2007/"]);
}

/// **The top-level `<Prefix>` is not mixed up with CommonPrefixes.**
///
/// If it were, opening `photos/` would make `photos/` itself appear as a child folder, and one
/// could descend endlessly. The same goes for `<Delimiter>`, which is also at the top level.
#[test]
fn test_top_level_prefix_is_not_a_subfolder() {
    let page = parse_list_objects_v2(LIST_OBJECTS_XML).unwrap();
    assert!(
        !page.common_prefixes.contains(&"photos/".to_string()),
        "the echoed request prefix must not become a subfolder: {:?}",
        page.common_prefixes
    );
}

/// The `<Name>` of the bucket name is not picked up as an object or a folder.
#[test]
fn test_bucket_name_is_not_an_object() {
    let page = parse_list_objects_v2(LIST_OBJECTS_XML).unwrap();
    assert!(page.objects.iter().all(|o| o.key != "my-bucket"));
}

#[test]
fn test_parse_list_objects_v2_truncated_returns_token() {
    let xml = r#"<ListBucketResult>
        <IsTruncated>true</IsTruncated>
        <NextContinuationToken>1ueGcxLPRx1Tr</NextContinuationToken>
        <Contents><Key>a</Key><Size>1</Size></Contents>
    </ListBucketResult>"#;
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(
        page.next_continuation_token.as_deref(),
        Some("1ueGcxLPRx1Tr")
    );
}

/// Some servers return a token even with `IsTruncated=false`. **Going to fetch the continuation
/// would keep fetching the same page forever**, so the cutoff follows `IsTruncated`.
#[test]
fn test_parse_list_objects_v2_ignores_token_when_not_truncated() {
    let xml = r#"<ListBucketResult>
        <IsTruncated>false</IsTruncated>
        <NextContinuationToken>stale</NextContinuationToken>
        <Contents><Key>a</Key><Size>1</Size></Contents>
    </ListBucketResult>"#;
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.next_continuation_token, None);
}

#[test]
fn test_parse_list_objects_v2_empty_folder() {
    let xml = r#"<ListBucketResult>
        <Name>b</Name><Prefix>empty/</Prefix><KeyCount>0</KeyCount>
        <IsTruncated>false</IsTruncated>
    </ListBucketResult>"#;
    let page = parse_list_objects_v2(xml).unwrap();
    assert!(page.objects.is_empty());
    assert!(page.common_prefixes.is_empty());
}

/// An empty element (`<LastModified/>`) does not break the record.
#[test]
fn test_parse_list_objects_v2_tolerates_empty_elements() {
    let xml = r#"<ListBucketResult>
        <IsTruncated>false</IsTruncated>
        <Contents><Key>a.txt</Key><LastModified/><Size>5</Size></Contents>
    </ListBucketResult>"#;
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.objects.len(), 1);
    assert_eq!(page.objects[0].key, "a.txt");
    assert_eq!(page.objects[0].last_modified, None);
}

/// `&` and `<` in a key arrive as XML entities. They must be decoded.
#[test]
fn test_parse_list_objects_v2_decodes_entities_in_key() {
    let xml = r#"<ListBucketResult>
        <IsTruncated>false</IsTruncated>
        <Contents><Key>a &amp; b/c&lt;d&gt;.txt</Key><Size>1</Size></Contents>
    </ListBucketResult>"#;
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.objects[0].key, "a & b/c<d>.txt");
}

/// **Leading and trailing whitespace of a key is preserved.** In S3, `" report.txt"` and
/// `"report.txt"` are different objects. Trimming would make the path obtained from a listing
/// operate on a different object, and the real one could no longer be reached.
#[test]
fn test_leading_and_trailing_spaces_in_keys_are_preserved() {
    let xml = "<ListBucketResult>\
        <IsTruncated>false</IsTruncated>\
        <Contents><Key> report.txt</Key><Size>1</Size></Contents>\
        <Contents><Key>report.txt </Key><Size>2</Size></Contents>\
        <Contents><Key>report.txt</Key><Size>3</Size></Contents>\
        <CommonPrefixes><Prefix> spaced/</Prefix></CommonPrefixes>\
        </ListBucketResult>";
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(
        page.objects
            .iter()
            .map(|o| o.key.as_str())
            .collect::<Vec<_>>(),
        vec![" report.txt", "report.txt ", "report.txt"],
        "the three must be distinguished as different keys"
    );
    assert_eq!(page.common_prefixes, vec![" spaced/"]);
}

/// A key consisting only of whitespace is not erased either (valid in S3).
#[test]
fn test_whitespace_only_key_is_preserved() {
    let xml = "<ListBucketResult><IsTruncated>false</IsTruncated>\
        <Contents><Key> </Key><Size>1</Size></Contents></ListBucketResult>";
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.objects.len(), 1);
    assert_eq!(page.objects[0].key, " ");
}

/// On the other hand, values where whitespace has no meaning (numbers, booleans, tokens, codes)
/// are trimmed, so that the interpretation does not break even with servers that return formatted
/// output.
#[test]
fn test_scalars_are_trimmed() {
    let xml = "<ListBucketResult>\n  <IsTruncated>\n  true\n  </IsTruncated>\n  \
        <NextContinuationToken>\n  T2\n  </NextContinuationToken>\n  \
        <Contents><Key>a</Key><Size>\n 42 \n</Size></Contents>\n</ListBucketResult>";
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.next_continuation_token.as_deref(), Some("T2"));
    assert_eq!(page.objects[0].size, 42);
}

/// The error code is the branch key of a `match`, so it is always trimmed.
#[test]
fn test_error_code_is_trimmed() {
    let xml =
        "<Error>\n  <Code>\n  NoSuchKey\n  </Code>\n  <Message>\n  gone\n  </Message>\n</Error>";
    let err = parse_error(xml).unwrap();
    assert_eq!(err.code, "NoSuchKey");
    assert_eq!(err.message, "gone");
}

/// In formatted XML, the indentation of an element that has child elements is not picked up as a
/// value.
#[test]
fn test_indentation_is_not_mistaken_for_a_value() {
    let page = parse_list_objects_v2(LIST_OBJECTS_XML).unwrap();
    // `<Contents>` itself is treated as holding no text, so the key is taken accurately.
    assert_eq!(page.objects[0].key, "photos/a.jpg");
    assert_eq!(page.common_prefixes, vec!["photos/2006/", "photos/2007/"]);
}

/// Parsing also works with a prefixed namespace (insurance for S3-compatible implementations).
#[test]
fn test_parse_list_objects_v2_with_namespace_prefix() {
    let xml = r#"<s3:ListBucketResult xmlns:s3="http://s3.amazonaws.com/doc/2006-03-01/">
        <s3:IsTruncated>false</s3:IsTruncated>
        <s3:Contents><s3:Key>a.txt</s3:Key><s3:Size>9</s3:Size></s3:Contents>
    </s3:ListBucketResult>"#;
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.objects.len(), 1);
    assert_eq!(page.objects[0].key, "a.txt");
    assert_eq!(page.objects[0].size, 9);
}

// ─── Error ───────────────────────────────────────────────────────────

#[test]
fn test_parse_error() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Error>
  <Code>NoSuchKey</Code>
  <Message>The resource you requested does not exist</Message>
  <Resource>/mybucket/myfoto.jpg</Resource>
  <RequestId>4442587FB7D0A2F9</RequestId>
</Error>"#;
    let err = parse_error(xml).unwrap();
    assert_eq!(err.code, "NoSuchKey");
    assert_eq!(err.message, "The resource you requested does not exist");
}

/// When the body is not XML (an HTML error page from a proxy, etc.) the result is `None`. If the
/// parse failure itself were made an error, the information of the original status code would be
/// lost.
#[test]
fn test_parse_error_returns_none_for_non_xml() {
    assert_eq!(
        parse_error("<html><body>502 Bad Gateway</body></html>"),
        None
    );
    assert_eq!(parse_error(""), None);
    assert_eq!(parse_error("not xml at all"), None);
}

// ─── Multipart ───────────────────────────────────────────────────────

#[test]
fn test_parse_upload_id() {
    let xml = r#"<InitiateMultipartUploadResult>
        <Bucket>b</Bucket><Key>k</Key><UploadId>VXBsb2FkIElEIGZvcg</UploadId>
    </InitiateMultipartUploadResult>"#;
    assert_eq!(parse_upload_id(xml).unwrap(), "VXBsb2FkIElEIGZvcg");
}

#[test]
fn test_parse_upload_id_missing_is_error() {
    let xml =
        r#"<InitiateMultipartUploadResult><Bucket>b</Bucket></InitiateMultipartUploadResult>"#;
    assert!(parse_upload_id(xml).is_err());
}

#[test]
fn test_build_complete_multipart_upload() {
    let parts = vec![(1, "\"aaa\"".to_string()), (2, "\"bbb\"".to_string())];
    assert_eq!(
        build_complete_multipart_upload(&parts),
        "<CompleteMultipartUpload>\
         <Part><PartNumber>1</PartNumber><ETag>&quot;aaa&quot;</ETag></Part>\
         <Part><PartNumber>2</PartNumber><ETag>&quot;bbb&quot;</ETag></Part>\
         </CompleteMultipartUpload>"
    );
}

// ─── Copy ────────────────────────────────────────────────────────────

#[test]
fn test_parse_copy_result_etag() {
    let xml = r#"<CopyObjectResult>
        <LastModified>2026-01-01T00:00:00.000Z</LastModified>
        <ETag>&quot;9b2cf535f27731c974343645a3985328&quot;</ETag>
    </CopyObjectResult>"#;
    assert_eq!(
        parse_copy_result_etag(xml).as_deref(),
        Some("\"9b2cf535f27731c974343645a3985328\"")
    );
}

/// **The route where an error is written into the body of a `200 OK`.** There is no ETag, so the
/// result is `None` and the caller can judge it a copy failure. Looking only at the status
/// misreads it as a success.
#[test]
fn test_parse_copy_result_etag_absent_on_error_body() {
    let xml = r#"<Error><Code>InternalError</Code><Message>We encountered an internal error</Message></Error>"#;
    assert_eq!(parse_copy_result_etag(xml), None);
    // The reason for the error can be extracted from the same body.
    assert_eq!(parse_error(xml).unwrap().code, "InternalError");
}

#[test]
fn test_parse_copy_part_result_etag() {
    // For UploadPartCopy the element name is `CopyPartResult` (the contents are the same).
    let xml = r#"<CopyPartResult><ETag>&quot;abc&quot;</ETag></CopyPartResult>"#;
    assert_eq!(parse_copy_result_etag(xml).as_deref(), Some("\"abc\""));
}
