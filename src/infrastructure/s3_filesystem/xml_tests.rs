//! [`xml`](super) の単体テスト。
//!
//! 応答サンプルは AWS S3 API リファレンスの形に合わせてある（要素名・入れ子・
//! 日付書式）。MinIO / Wasabi / R2 も同じ要素名を返す。

use super::*;

/// `SystemTime` を Unix 秒へ（アサーションを読みやすくするため）。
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
    // 続きが無ければトークンも無い。
    assert_eq!(page.continuation_token, None);
}

/// **ページングされた `ListBuckets` の継続トークンを拾うこと。**
///
/// AWS はバケット quota が 10,000 を超えるアカウントで unpaginated 要求を拒否する。
/// 要素名は `<ContinuationToken>` で、`ListObjectsV2` の `<NextContinuationToken>` とは違う。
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

/// `<Owner><DisplayName>` をバケット名として拾わないこと。
/// 拾うとバケット一覧の先頭に所有者名の偽フォルダーが出る。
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

/// **最上位の `<Prefix>` を CommonPrefixes と取り違えないこと。**
///
/// 取り違えると、`photos/` を開いたときに `photos/` 自身が子フォルダーとして現れ、
/// 際限なく潜れてしまう。`<Delimiter>` も最上位にあるので同様。
#[test]
fn test_top_level_prefix_is_not_a_subfolder() {
    let page = parse_list_objects_v2(LIST_OBJECTS_XML).unwrap();
    assert!(
        !page.common_prefixes.contains(&"photos/".to_string()),
        "the echoed request prefix must not become a subfolder: {:?}",
        page.common_prefixes
    );
}

/// バケット名の `<Name>` を、オブジェクトやフォルダーとして拾わないこと。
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

/// `IsTruncated=false` なのにトークンを返すサーバーがある。**続きを取りに行くと
/// 同じページを無限に取り続ける**ため、打ち切りは `IsTruncated` に従う。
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

/// 空要素（`<LastModified/>`）でレコードが壊れないこと。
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

/// キーの `&` `<` は XML エンティティで送られてくる。デコードされること。
#[test]
fn test_parse_list_objects_v2_decodes_entities_in_key() {
    let xml = r#"<ListBucketResult>
        <IsTruncated>false</IsTruncated>
        <Contents><Key>a &amp; b/c&lt;d&gt;.txt</Key><Size>1</Size></Contents>
    </ListBucketResult>"#;
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.objects[0].key, "a & b/c<d>.txt");
}

/// **キーの前後空白を保持すること。** S3 では `" report.txt"` と `"report.txt"` は
/// 別オブジェクト。畳むと一覧から得たパスで別物を操作し、本物へは辿り着けなくなる。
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
        "3 つは別のキーとして区別されること"
    );
    assert_eq!(page.common_prefixes, vec![" spaced/"]);
}

/// 空白だけのキーも消さないこと（S3 では有効）。
#[test]
fn test_whitespace_only_key_is_preserved() {
    let xml = "<ListBucketResult><IsTruncated>false</IsTruncated>\
        <Contents><Key> </Key><Size>1</Size></Contents></ListBucketResult>";
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.objects.len(), 1);
    assert_eq!(page.objects[0].key, " ");
}

/// 一方で、空白に意味が無い値（数値・真偽・トークン・コード）は畳むこと。
/// 整形して返すサーバーでも解釈が壊れないようにするため。
#[test]
fn test_scalars_are_trimmed() {
    let xml = "<ListBucketResult>\n  <IsTruncated>\n  true\n  </IsTruncated>\n  \
        <NextContinuationToken>\n  T2\n  </NextContinuationToken>\n  \
        <Contents><Key>a</Key><Size>\n 42 \n</Size></Contents>\n</ListBucketResult>";
    let page = parse_list_objects_v2(xml).unwrap();
    assert_eq!(page.next_continuation_token.as_deref(), Some("T2"));
    assert_eq!(page.objects[0].size, 42);
}

/// エラーコードは `match` の分岐キーなので必ず畳むこと。
#[test]
fn test_error_code_is_trimmed() {
    let xml =
        "<Error>\n  <Code>\n  NoSuchKey\n  </Code>\n  <Message>\n  gone\n  </Message>\n</Error>";
    let err = parse_error(xml).unwrap();
    assert_eq!(err.code, "NoSuchKey");
    assert_eq!(err.message, "gone");
}

/// 整形された XML で、子要素を持つ要素のインデントが値として拾われないこと。
#[test]
fn test_indentation_is_not_mistaken_for_a_value() {
    let page = parse_list_objects_v2(LIST_OBJECTS_XML).unwrap();
    // `<Contents>` 自身はテキストを持たない扱いになるので、キーは正確に取れる。
    assert_eq!(page.objects[0].key, "photos/a.jpg");
    assert_eq!(page.common_prefixes, vec!["photos/2006/", "photos/2007/"]);
}

/// 接頭辞付きの名前空間でも解析できること（S3 互換実装の保険）。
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

/// 本文が XML でない（プロキシの HTML エラーページ等）ときは `None`。
/// 解析失敗そのものをエラーにすると、本来のステータスコードの情報が失われる。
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

/// **`200 OK` で本文にエラーを書く経路**。ETag が無いので `None` になり、
/// 呼び出し側がコピー失敗と判定できること。ステータスだけを見ると成功と誤読する。
#[test]
fn test_parse_copy_result_etag_absent_on_error_body() {
    let xml = r#"<Error><Code>InternalError</Code><Message>We encountered an internal error</Message></Error>"#;
    assert_eq!(parse_copy_result_etag(xml), None);
    // 同じ本文からエラーの理由は取り出せる。
    assert_eq!(parse_error(xml).unwrap().code, "InternalError");
}

#[test]
fn test_parse_copy_part_result_etag() {
    // UploadPartCopy は要素名が `CopyPartResult` になる（中身は同じ）。
    let xml = r#"<CopyPartResult><ETag>&quot;abc&quot;</ETag></CopyPartResult>"#;
    assert_eq!(parse_copy_result_etag(xml).as_deref(), Some("\"abc\""));
}
