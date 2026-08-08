//! S3 の応答 XML 解析とリクエスト XML 組み立て（#407）。
//!
//! HTTP にも reqwest にも依存せず、文字列 → 構造体（およびその逆）の純粋変換だけを行う
//! （ネットワーク無しで単体テストできる）。WebDAV の
//! [`propfind`](crate::infrastructure::webdav_filesystem::propfind) と同じ方針。
//!
//! 要素は**ローカル名**（接頭辞を除いた名前）で判定する。S3 は既定名前空間
//! （`http://s3.amazonaws.com/doc/2006-03-01/`）を使い接頭辞を付けないのが通例だが、
//! S3 互換実装が接頭辞を付けても壊れないようにしておく。
//!
//! # 同じ名前が階層違いで出てくる
//!
//! `ListObjectsV2` の応答には `<Prefix>` が **2 箇所**現れる——最上位（要求した prefix の
//! エコーバック）と `<CommonPrefixes>` の中（＝サブフォルダー）。前者をサブフォルダーとして
//! 拾うと、フォルダーを開くたびに自分自身が子として現れる。そのため本モジュールは
//! **要素の親子関係**を見て判定する（`<Name>` も `ListBucketResult` 直下ではバケット名、
//! `<Bucket>` の中ではバケット一覧の 1 件で意味が違う）。

use crate::domain::error::AppError;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `ListBuckets` が返すバケット 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BucketEntry {
    pub name: String,
    pub creation_date: Option<SystemTime>,
}

/// `ListObjectsV2` が返すオブジェクト 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObjectEntry {
    /// バケット内の完全なキー（`photos/2026/a.jpg`）。
    pub key: String,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
}

/// `ListObjectsV2` の 1 ページ。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListObjectsPage {
    /// `<CommonPrefixes><Prefix>` ＝ サブフォルダー（末尾に区切り `/` が付いたまま）。
    pub common_prefixes: Vec<String>,
    /// `<Contents>` ＝ オブジェクト。
    pub objects: Vec<ObjectEntry>,
    /// `<NextContinuationToken>`。`<IsTruncated>` が真のときだけ意味を持つ。
    pub next_continuation_token: Option<String>,
}

/// S3 のエラー応答本文（`<Error>`）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct S3ErrorBody {
    /// `NoSuchKey` / `NoSuchBucket` / `AccessDenied` / `SignatureDoesNotMatch` など。
    pub code: String,
    pub message: String,
}

/// 要素のローカル名（接頭辞を除いた名前）を返す。大小はそのまま
/// （S3 の要素名は `PascalCase` で固定されており、畳むと `Key` と `key` の区別が消える）。
fn local_name(raw: &[u8]) -> String {
    let name = String::from_utf8_lossy(raw);
    name.rsplit(':').next().unwrap_or(&name).to_string()
}

/// ISO 8601 / RFC 3339（`2009-10-12T17:50:30.000Z`）を [`SystemTime`] へ変換する。
fn parse_iso8601(text: &str) -> Option<SystemTime> {
    let timestamp = chrono::DateTime::parse_from_rfc3339(text.trim())
        .ok()?
        .timestamp();
    if timestamp >= 0 {
        Some(UNIX_EPOCH + Duration::from_secs(timestamp as u64))
    } else {
        // 1970 年より前は扱わない（WebDAV 側の解析と同じ判断）。
        None
    }
}

/// [`walk`] が呼び出し側へ渡す 1 イベント。
///
/// テキストとレコード確定を**同じクロージャ**へ渡すのは、両者が同じ「組み立て中の
/// レコード」を触るため（2 つのクロージャに分けると同時可変借用になる）。
enum Node<'a> {
    /// 要素のテキスト。`path` は開いている要素のローカル名のスタックで、末尾が
    /// このテキストを持つ要素。
    Text(&'a [String], &'a str),
    /// 要素を閉じた直後。`path` は閉じた要素を含む（レコードの確定に使う）。
    End(&'a [String]),
}

/// XML を読み進めながら、要素パス（ローカル名のスタック）付きのイベントを `visit` へ渡す。
///
/// # テキストは要素ごとに貯めてから 1 度だけ渡す
///
/// quick-xml は実体参照（`&amp;` 等）を [`Event::GeneralRef`] として**テキストとは別の
/// イベント**で返すため、`Event::Text` をそのまま使うと `a &amp; b` が `"a "` と `" b"` に
/// 割れる。1 つずつ渡すと受け手は代入で上書きしてしまい（`a & b/c&lt;d&gt;.txt` が
/// `.txt` になる）、実体参照を含むキーが静かに壊れる。
///
/// そこで要素ごとにバッファを積み、`GeneralRef` を復元しながら連結して、要素を閉じるときに
/// [`Node::Text`] を 1 度だけ渡す。
///
/// # 前後の空白は落とさない
///
/// **S3 のキーは前後に空白を含められる。** `" report.txt"` と `"report.txt"` は別オブジェクト
/// なので、ここで `trim()` すると一覧から得たパスで別のオブジェクトを操作し、本物へは
/// 二度と辿り着けなくなる。よって渡すのは**生のテキスト**で、`trim()` は数値・真偽・日時など
/// 空白が意味を持たない値の側（各 parser）で行う。
///
/// 代わりに「要素の入れ子で生じる整形用の空白」を落とすため、**子要素を持つ要素には
/// [`Node::Text`] を渡さない**（葉要素だけがテキストを持つ、という XML の使い方に依存する）。
/// `trim()` して空なら捨てる形にしないのは、空白だけのキー（S3 では有効）が消えるため。
fn walk<F>(xml: &str, what: &str, mut visit: F) -> Result<(), AppError>
where
    F: FnMut(Node<'_>),
{
    let mut reader = Reader::from_reader(xml.as_bytes());

    let mut path: Vec<String> = Vec::new();
    /// 開いている 1 要素のテキスト蓄積と、子要素を持ったか。
    struct Pending {
        text: String,
        has_child: bool,
    }
    // `path` と同じ深さ。
    let mut texts: Vec<Pending> = Vec::new();
    let mut buf = Vec::new();

    let invalid = |e: &dyn std::fmt::Display| {
        AppError::Io(std::io::Error::other(format!("invalid {what} XML: {e}")))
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
            // 空要素（`<LastModified/>`）は開始と終了が同時に来る。テキストは持たない。
            Event::Empty(e) => {
                if let Some(parent) = texts.last_mut() {
                    parent.has_child = true;
                }
                path.push(local_name(e.name().as_ref()));
                visit(Node::End(&path));
                path.pop();
            }
            Event::Text(t) => {
                let text = t.decode().map_err(|e| invalid(&e))?;
                if let Some(top) = texts.last_mut() {
                    top.text.push_str(text.as_ref());
                }
            }
            // CDATA はそのまま本文として扱う。
            Event::CData(t) => {
                let text = t.decode().map_err(|e| invalid(&e))?;
                if let Some(top) = texts.last_mut() {
                    top.text.push_str(text.as_ref());
                }
            }
            // 実体参照・文字参照。`&name;` の形へ戻してから解決する
            // （数値文字参照 `&#x41;` も同じ経路で扱える）。
            Event::GeneralRef(r) => {
                let name = r.decode().map_err(|e| invalid(&e))?;
                let resolved = quick_xml::escape::unescape(&format!("&{};", name))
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

/// 要素パスの末尾が `parent/child` の並びかを返す。
fn ends_with(path: &[String], parent: &str, child: &str) -> bool {
    path.len() >= 2 && path[path.len() - 1] == child && path[path.len() - 2] == parent
}

/// `ListBuckets` の 1 ページ。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListBucketsPage {
    pub buckets: Vec<BucketEntry>,
    /// `<ContinuationToken>`（**`NextContinuationToken` ではない**。`ListObjectsV2` と
    /// 要素名が違うので取り違えると 1 ページ目で打ち切ってしまう）。
    /// 続きがあるときだけ返る（`IsTruncated` に当たる要素は無い）。
    pub continuation_token: Option<String>,
}

/// `ListAllMyBucketsResult` を解析して 1 ページ分を返す。
pub fn parse_list_buckets(xml: &str) -> Result<ListBucketsPage, AppError> {
    let mut page = ListBucketsPage::default();
    let buckets = &mut page.buckets;
    let mut current = BucketEntry::default();
    let mut token: Option<String> = None;

    walk(xml, "ListBuckets", |node| match node {
        // 最上位の `<ContinuationToken>`。`<Bucket>` の中には現れない。
        Node::Text(path, text)
            if path.last().is_some_and(|n| n == "ContinuationToken")
                && !path.iter().any(|n| n == "Bucket") =>
        {
            token = Some(text.trim().to_string());
        }
        // `<Buckets><Bucket><Name>`。`<Owner><DisplayName>` と取り違えない。
        // バケット名は DNS 規則で空白を含められないので trim してよい。
        Node::Text(path, text) if ends_with(path, "Bucket", "Name") => {
            current.name = text.trim().to_string();
        }
        Node::Text(path, text) if ends_with(path, "Bucket", "CreationDate") => {
            current.creation_date = parse_iso8601(text);
        }
        Node::End(path) if path.last().is_some_and(|n| n == "Bucket") => {
            // 名前の無いバケットは意味を成さないので捨てる。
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

/// `ListBucketResult`（ListObjectsV2）を解析して 1 ページ分を返す。
pub fn parse_list_objects_v2(xml: &str) -> Result<ListObjectsPage, AppError> {
    let mut page = ListObjectsPage::default();
    let mut current = ObjectEntry::default();
    // `<IsTruncated>` が偽なら継続トークンは無視する（返してくるサーバーがあるため）。
    let mut is_truncated = false;
    let mut token: Option<String> = None;

    walk(xml, "ListObjectsV2", |node| match node {
        // **キーは生のまま。** S3 のキーは前後に空白を含められ、`" a.txt"` と `"a.txt"` は
        // 別オブジェクト。trim すると一覧から得たパスで別物を操作することになる。
        Node::Text(path, text) if ends_with(path, "Contents", "Key") => {
            current.key = text.to_string();
        }
        Node::Text(path, text) if ends_with(path, "Contents", "Size") => {
            current.size = text.trim().parse().unwrap_or(0);
        }
        Node::Text(path, text) if ends_with(path, "Contents", "LastModified") => {
            current.last_modified = parse_iso8601(text);
        }
        // 最上位の `<Prefix>`（要求のエコーバック）はここに来ない。
        // キーと同じ理由で生のまま（フォルダー名も前後空白を持ちうる）。
        Node::Text(path, text) if ends_with(path, "CommonPrefixes", "Prefix") => {
            page.common_prefixes.push(text.to_string());
        }
        Node::Text(path, text) if path.last().is_some_and(|n| n == "IsTruncated") => {
            is_truncated = text.trim().eq_ignore_ascii_case("true");
        }
        // 継続トークンは不透明な識別子で空白に意味は無い。整形して返すサーバーに備えて畳む。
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

/// `<Error>` 本文を解析する。`<Error>` を含まなければ `None`。
///
/// **本文が空でも、XML でなくても `None` を返す**（HTML のエラーページを返すプロキシが
/// 間に入ることがあるため、解析失敗を呼び出し側のエラーにしない）。
pub fn parse_error(xml: &str) -> Option<S3ErrorBody> {
    let mut error = S3ErrorBody::default();
    let mut seen = false;

    let result = walk(xml, "Error", |node| match node {
        // コードは `match` の分岐に使うので必ず畳む（空白が混ざると全部が未知コード扱いになる）。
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

/// `InitiateMultipartUploadResult` から `UploadId` を取り出す。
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
        AppError::Io(std::io::Error::other(
            "S3 multipart upload response did not contain an UploadId",
        ))
    })
}

/// `CopyObjectResult` / `CopyPartResult` から `ETag` を取り出す。
///
/// **`ETag` の有無が成功の判定に要る**——S3 はサーバーサイドコピーで
/// `200 OK` を返してから本文にエラーを書くことがあるため（長時間のコピーで接続を
/// 保つ設計上の都合）。ステータスだけを見ると失敗を成功と読む。
pub fn parse_copy_result_etag(xml: &str) -> Option<String> {
    let mut etag: Option<String> = None;
    let result = walk(xml, "CopyResult", |node| {
        if let Node::Text(path, text) = node
            && path.last().is_some_and(|n| n == "ETag")
        {
            // ETag はそのまま `CompleteMultipartUpload` の本文へ載せるので、
            // 整形由来の空白が混じると `InvalidPart` になる。畳んでおく。
            etag = Some(text.trim().to_string());
        }
    });
    result.ok().and(etag)
}

/// XML のテキストとして安全な形へエスケープする。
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

/// `CompleteMultipartUpload` のリクエスト本文を組み立てる。
///
/// `parts` は `(パート番号, ETag)`。**パート番号の昇順**でなければ S3 は
/// `InvalidPartOrder` を返す。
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
