//! PROPFIND のマルチステータス XML（RFC 4918 §14.16）を解析する（#870）。
//!
//! WebDAV サーバーは名前空間の接頭辞を自由に選べる（`d:` / `D:` / `lp1:` / 無接頭など）ため、
//! **ローカル名のみ**で要素を判定する（接頭辞は無視する）。また 1 つの `<response>` は
//! 複数の `<propstat>` を持ち、見つかったプロパティは 200 の propstat、見つからなかった
//! ものは 404 の propstat に入るのが慣例のため、**2xx の propstat のプロパティだけ**を採用する
//! （404 側の空値で上書きされるのを防ぐ）。
//!
//! 本モジュールは HTTP にも reqwest にも依存せず、文字列 → [`DavEntry`] の純粋変換のみを行う
//! （ネットワーク無しで単体テストできる）。

use crate::domain::error::AppError;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// PROPFIND が返した 1 リソース分のメタデータ。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DavEntry {
    /// `<href>` の生値（パーセントエンコード済み。絶対 URL の場合も、絶対パスの場合もある）。
    pub href: String,
    /// `<displayname>`（サーバーが返さないこともある。名前は href から導くのが確実）。
    pub display_name: Option<String>,
    /// `<resourcetype>` に `<collection/>` を含むか（＝ディレクトリ）。
    pub is_collection: bool,
    /// `<getcontentlength>`（コレクションや未返却時は 0）。
    pub content_length: u64,
    /// `<getlastmodified>`（RFC 1123 形式）を解釈した時刻。
    pub last_modified: Option<SystemTime>,
    /// `<creationdate>`（RFC 4918 §15.1。ISO 8601 形式）を解釈した時刻（#1748）。
    ///
    /// **このプロパティは任意**で、対応していないサーバーは 404 の propstat に入れて返す
    /// （その場合は `None` のまま＝作成日時列が `----`）。要求に足しても PROPFIND 全体が
    /// 失敗しないことは実サーバーで確かめてある（`live_server_test` の「検証済みのサーバー」）。
    pub created: Option<SystemTime>,
}

/// 解析中に注目しているテキスト要素。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Href,
    DisplayName,
    ContentLength,
    LastModified,
    CreationDate,
    Status,
}

/// 1 つの `<propstat>` で集めた暫定プロパティ。
#[derive(Default)]
struct PendingProps {
    display_name: Option<String>,
    is_collection: bool,
    content_length: Option<u64>,
    last_modified: Option<SystemTime>,
    created: Option<SystemTime>,
    /// `<status>` が 2xx か（既定は true。`<status>` を返さないサーバーの値を捨てないため）。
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

/// 要素のローカル名（接頭辞を除いた名前）を小文字で返す。
fn local_name_lower(raw: &[u8]) -> String {
    let name = String::from_utf8_lossy(raw);
    let local = name.rsplit(':').next().unwrap_or(&name);
    local.to_ascii_lowercase()
}

/// `HTTP/1.1 200 OK` のようなステータス行が 2xx かを返す。判定できなければ `true`
/// （プロパティを捨てない安全側）。
fn status_line_is_ok(line: &str) -> bool {
    line.split_whitespace()
        .find_map(|token| token.parse::<u16>().ok())
        .map(|code| (200..300).contains(&code))
        .unwrap_or(true)
}

/// RFC 1123（HTTP-date、例: `Tue, 01 Jul 2025 10:00:00 GMT`）を [`SystemTime`] へ変換する。
/// ISO 8601（`2025-07-01T10:00:00Z`。`creationdate` 形式を返すサーバー向け）にもフォールバックする。
fn parse_http_date(text: &str) -> Option<SystemTime> {
    let trimmed = text.trim();
    let timestamp = chrono::DateTime::parse_from_rfc2822(trimmed)
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(trimmed))
        .ok()?
        .timestamp();
    if timestamp >= 0 {
        Some(UNIX_EPOCH + Duration::from_secs(timestamp as u64))
    } else {
        // 1970 年より前は扱わない（表示上の意味が薄く、SystemTime 減算の失敗を避ける）。
        None
    }
}

/// `<creationdate>` を [`SystemTime`] へ変換する（#1748）。
///
/// **Unix エポック（`1970-01-01T00:00:00Z`）は「値なし」として捨てる。** Nextcloud は
/// コレクションの作成日時を持たないが `creationdate` 自体は返し、値にエポックを入れてくる
/// （実測 2026-08-18、Nextcloud 33: 一覧のフォルダー 4 件すべて）。そのまま採ると全フォルダーの
/// 作成日時が「1970/01/01」と表示され、実際の日時のように見えてしまう。番兵であって作成日時では
/// ないので `None`（列は `----`）にする。
///
/// 更新日時（`getlastmodified`）側は従来の解釈のままにしてある。こちらは値を持たないときに
/// プロパティごと返さないサーバーが普通で、エポックを詰める実装を実測していない。
fn parse_creation_date(text: &str) -> Option<SystemTime> {
    parse_http_date(text).filter(|t| *t != UNIX_EPOCH)
}

/// マルチステータス XML を [`DavEntry`] の並びへ解析する。
///
/// 解釈できない要素は読み飛ばす（サーバー独自の拡張プロパティが混ざっても壊れない）。
pub fn parse_multistatus(xml: &str) -> Result<Vec<DavEntry>, AppError> {
    let mut reader = Reader::from_reader(xml.as_bytes());
    reader.config_mut().trim_text(true);

    let mut entries: Vec<DavEntry> = Vec::new();
    let mut buf = Vec::new();

    // 現在の <response> と <propstat>、および注目中のテキスト要素。
    let mut entry: Option<DavEntry> = None;
    let mut props: Option<PendingProps> = None;
    let mut field: Option<Field> = None;
    let mut in_resourcetype = false;

    loop {
        let event = reader.read_event_into(&mut buf).map_err(|e| {
            AppError::Io(std::io::Error::other(format!("invalid PROPFIND XML: {e}")))
        })?;
        match event {
            Event::Eof => {
                // `<response>` を開いたまま EOF に達した＝応答が途中で切れている。
                // 黙って部分的な一覧を返すと「項目が少ないディレクトリ」に見えてしまうため、
                // エラーにして呼び出し側へ伝える。
                if entry.is_some() {
                    return Err(AppError::Io(std::io::Error::other(
                        "truncated PROPFIND XML: unterminated <response>",
                    )));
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
                    "resourcetype" => in_resourcetype = true,
                    // <collection> は空要素が普通だが、開始タグで来るサーバーもある。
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
                // <collection/> が resourcetype 配下に現れたらディレクトリ。
                if name == "collection"
                    && in_resourcetype
                    && let Some(p) = props.as_mut()
                {
                    p.is_collection = true;
                }
            }
            Event::Text(e) => {
                let Some(current) = field else { continue };
                // 文字コードのデコードと XML 実体参照の復元は別段階（quick-xml 0.38）。
                let Ok(decoded) = e.decode() else { continue };
                let text = quick_xml::escape::unescape(&decoded)
                    .map(|unescaped| unescaped.into_owned())
                    .unwrap_or_else(|_| decoded.to_string());
                match current {
                    // href は <response> 直下（propstat の外）。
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
                        // 2xx の propstat のプロパティだけを採用する（404 側の空値で潰さない）。
                        if let (Some(p), Some(en)) = (props.take(), entry.as_mut())
                            && p.ok
                        {
                            if p.is_collection {
                                en.is_collection = true;
                            }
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
                // テキスト要素を閉じたら注目を外す。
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

    /// Nextcloud 風（`d:` 接頭・propstat 2 つ）の応答。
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
        // 作成日時（#1748）。**更新日時とは別の時刻**を申告するフィクスチャにしてある——
        // 同値だと `created := last_modified` の取り違えが値の一致で緑になる。
        let entries = parse_multistatus(NEXTCLOUD_XML).unwrap();
        let file = &entries[1];
        assert_eq!(
            file.created,
            Some(UNIX_EPOCH + Duration::from_secs(1_748_779_200)),
            "creationdate を作成日時として採るべき"
        );
        assert_eq!(
            file.last_modified,
            Some(UNIX_EPOCH + Duration::from_secs(1_751_445_000)),
            "更新日時は従来どおり getlastmodified"
        );
        assert_ne!(
            file.created, file.last_modified,
            "作成日時と更新日時は別々に解決すべき"
        );
    }

    /// Nextcloud は**コレクションの作成日時を持たないのに `creationdate` は返す**。値は
    /// Unix エポックで、そのまま採ると全フォルダーが「1970/01/01」と表示される（実測
    /// 2026-08-18、Nextcloud 33）。番兵として捨て、`----` になること。
    ///
    /// 本文は実サーバーの応答から起こしてある（`oc:` 拡張プロパティ混じり・`d:` 接頭）。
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
            "エポックの creationdate は値なし扱い（列は `----`）"
        );
        assert!(
            entries[0].last_modified.is_some(),
            "更新日時は従来どおり取れる（作成日時を捨てても巻き添えにしない）"
        );
        assert!(
            entries[1].created.is_some(),
            "実日時を返す項目は従来どおり採る"
        );
    }

    /// エポックの 1 秒後は実際の日時として採る（番兵の判定を広げすぎない）。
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
        // `creationdate` は RFC 4918 の任意プロパティ。対応していないサーバーはそれだけを
        // 404 の propstat へ入れて返す。**他のプロパティは無傷**で、作成日時だけが `None`
        // （＝列が `----`）になること。要求に足したせいで一覧が壊れてはならない。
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
        assert_eq!(entries[0].created, None, "未対応サーバーでは None");
        assert_eq!(entries[0].content_length, 9, "他のプロパティは無傷");
        assert!(entries[0].last_modified.is_some(), "更新日時も無傷");
    }

    #[test]
    fn test_404_propstat_does_not_clobber_200_values() {
        // getcontentlength が 404 propstat にあっても、200 側の値・種別は保たれる。
        let entries = parse_multistatus(NEXTCLOUD_XML).unwrap();
        assert!(
            entries[0].is_collection,
            "404 propstat で種別が消えないこと"
        );
    }

    #[test]
    fn test_namespace_prefix_is_ignored() {
        // 接頭辞が `D:`（大文字）でも、無接頭でも同じ結果になること。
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
        // IIS 等は href に絶対 URL を返す。生値のまま保持する（正規化は呼び出し側の責務）。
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
        // <status> を返さないサーバーでもプロパティを捨てない（安全側の既定）。
        let xml = r#"<multistatus xmlns="DAV:"><response>
            <href>/dav/a.txt</href>
            <propstat><prop><getcontentlength>3</getcontentlength></prop></propstat>
        </response></multistatus>"#;
        let entries = parse_multistatus(xml).unwrap();
        assert_eq!(entries[0].content_length, 3);
    }

    #[test]
    fn test_unknown_properties_are_ignored() {
        // サーバー独自の拡張プロパティが混ざっても壊れない。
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
        // RFC 1123（HTTP-date）と ISO 8601 のどちらも解釈できる。
        let rfc = parse_http_date("Tue, 01 Jul 2025 10:00:00 GMT").expect("rfc1123");
        let iso = parse_http_date("2025-07-01T10:00:00Z").expect("iso8601");
        assert_eq!(rfc, iso);
        let epoch_secs = rfc.duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(epoch_secs, 1_751_364_000);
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
        // 判定できない文字列はプロパティを捨てない（安全側）。
        assert!(status_line_is_ok("garbage"));
    }
}
