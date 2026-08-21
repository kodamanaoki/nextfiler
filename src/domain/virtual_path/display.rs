use super::VirtualPath;
use std::path::Path;

/// 表示文字列生成の責務を定義するtrait
pub trait VirtualPathDisplay {
    /// 永続化・シリアライズ用の正規 URL 文字列を返す。
    /// すべてのバリアントを `scheme://path` 形式で表現する。
    /// `to_canonical_url()` → `from_string()` の往復で元と同じ `VirtualPath` が復元できる。
    fn to_canonical_url(&self) -> String;

    /// アドレスバー表示用のパス文字列を返す。
    /// ローカル/アーカイブ/シェルはネイティブ表記、リモートは人間が読める URL を返す。
    fn address_bar_path(&self) -> String;
}

/// パスセグメントをパーセントエンコードする（スペースや `!` など URL/区切りで
/// 問題になる文字を `%XX` 化する）。
fn encode_segment(seg: &str) -> String {
    urlencoding::encode(seg).into_owned()
}

/// `https://…` URL の**パスセグメントだけ**を復号して人間可読にする（#1779）。
/// オリジン（`https://host`）とクエリ（`?role=…` / `?preview=…`）は一字も触らない。
///
/// SharePoint / OneDrive の枝は [`url::Url`] で組み直すためクエリが落ちるが、ここでは
/// 割らずに付け直す。アドレスバーの編集初期値はこの戻り値そのもの（`status_ui_controller`）で、
/// 無変更の Enter は**表示値の打ち直し**になる。クエリを落とすと同じ場所へ戻れない。
///
/// 復号の逆向き——打ち直された表示値を正規形（セグメントがエンコードされた URL）へ戻す
/// 変換——は `url_normalizer::normalize_https_url_for_input` が担う。**表示と入力は対で塞ぐ。**
/// 片方だけだと綴りが 2 通りに増え、同じ場所が別物として扱われる。
fn decode_url_path_segments(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let body_start = scheme_end + 3;
    // オリジン（`https://host`）とそれ以降を分ける。パスが無ければ触るものが無い。
    let Some(path_start) = url[body_start..].find('/').map(|pos| body_start + pos) else {
        return url.to_string();
    };
    let (origin, path_and_query) = url.split_at(path_start);
    let (path, query) = match path_and_query.find('?') {
        Some(pos) => path_and_query.split_at(pos),
        None => (path_and_query, ""),
    };
    let decoded = path
        .split('/')
        .map(|seg| {
            urlencoding::decode(seg)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| seg.to_string())
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("{}{}{}", origin, decoded, query)
}

/// `C:` のようなドライブレター（英字 + `:`）かどうか。
fn is_drive_letter(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// 物理パスを `scheme://` の後ろに置く URL ボディへ変換する。
/// 各セグメントをパーセントエンコードし、ドライブレターのコロンのみ保持する。
/// - ドライブパス: `C:\Users\My Docs` → `/C:/Users/My%20Docs`
/// - UNC パス: `\\server\share\folder` → `server/share/folder`（authority 形式）
fn physical_to_url_body(p: &Path) -> String {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\") {
        rest.split('\\')
            .map(encode_segment)
            .collect::<Vec<_>>()
            .join("/")
    } else {
        let encoded = s
            .split('\\')
            .enumerate()
            .map(|(i, seg)| {
                if i == 0 && is_drive_letter(seg) {
                    seg.to_string()
                } else {
                    encode_segment(seg)
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        format!("/{}", encoded)
    }
}

/// `Archive` の archive_path チェーンを最外物理パスまで辿り、
/// `(物理パスの URL ボディ, 浅い順に並べた各階層 internal のリスト)` を返す。
/// 各 internal はセグメント単位でパーセントエンコード済み（`!`→`%21`）。
fn archive_url_parts(vp: &VirtualPath) -> (String, Vec<String>) {
    match vp {
        VirtualPath::Archive {
            archive_path,
            internal_path,
        } => {
            let (body, mut internals) = archive_url_parts(archive_path);
            let internal = internal_path
                .to_string_lossy()
                .split(['\\', '/'])
                .filter(|s| !s.is_empty())
                .map(encode_segment)
                .collect::<Vec<_>>()
                .join("/");
            internals.push(internal);
            (body, internals)
        }
        // archive_path チェーンの末端は必ず Physical。
        other => (physical_to_url_body(&other.to_path_buf()), Vec::new()),
    }
}

impl VirtualPathDisplay for VirtualPath {
    fn to_canonical_url(&self) -> String {
        match self {
            Self::Physical(p) => {
                // クラウド疑似ルート（`onedrive-root://` 等）は `file://` 化せず、
                // そのまま保持して `from_string` で復元できるようにする（履歴の
                // 永続化・アドレスバー履歴で round-trip させるため）。
                let s = p.to_string_lossy();
                if s.contains("://") {
                    return s.to_string();
                }
                format!("file://{}", physical_to_url_body(p))
            }
            Self::Archive { .. } => {
                // ネストチェーンを最外物理パスまで辿り、各階層の internal を `!/` で連結する。
                // 例: outer.zip 内 dir/inner.zip 内 foo
                //     → archive:///C:/outer.zip!/dir/inner.zip!/foo
                let (body, internals) = archive_url_parts(self);
                format!("archive://{}!/{}", body, internals.join("!/"))
            }
            Self::Shell(s) => format!("shell://{}", s),
            Self::SharePoint { url } => url.clone(),
            Self::OneDrive { url } => url.clone(),
            Self::Dropbox { url } => url.clone(),
            Self::GoogleDrive { segments } => {
                let parts: Vec<String> = segments
                    .iter()
                    .map(|(id, name)| {
                        if name.is_empty() {
                            id.clone()
                        } else {
                            format!("{}:{}", id, urlencoding::encode(name))
                        }
                    })
                    .collect();
                format!("gdrive://{}", parts.join("/"))
            }
            Self::Box { segments } => {
                let parts: Vec<String> = segments
                    .iter()
                    .map(|(id, name)| {
                        if name.is_empty() {
                            id.clone()
                        } else {
                            format!("{}:{}", id, urlencoding::encode(name))
                        }
                    })
                    .collect();
                format!("box://{}", parts.join("/"))
            }
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                // path の各セグメントをパーセントエンコードする（スペース等に備える）。
                // 先頭の空セグメント（絶対パスの `/`）は空のまま保ち、`/foo/bar` を維持する。
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                // user@ 省略時（匿名接続の入口）は `@` を出さない。FTP / WebDAV の
                // canonical、および同バリアントの `address_bar_path` と揃える（#1232）。
                if user.is_empty() {
                    format!("sftp://{}:{}{}", host, port, encoded_path)
                } else {
                    format!("sftp://{}@{}:{}{}", user, host, port, encoded_path)
                }
            }
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // SFTP と同じくセグメントをパーセントエンコードする。scheme は secure で分岐。
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let scheme = if *secure { "ftps" } else { "ftp" };
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // FTP と同じくセグメントをパーセントエンコードする。scheme は secure で分岐
                // （HTTPS が `davs`、平文 HTTP が `webdav`）。
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let scheme = if *secure { "davs" } else { "webdav" };
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // WebDAV と同じくセグメントをパーセントエンコードする。scheme は secure で
                // 分岐するが割り当ては逆で、**短い `s3://` が HTTPS**（AWS のツール群での
                // 綴りに合わせる）、平文 HTTP が `s3http://`。
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let scheme = if *secure { "s3" } else { "s3http" };
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::Search { base, query } => {
                // base 自身がクエリを持つ（`?e=xxxx` を保持する SharePoint / OneDrive の
                // 共有リンク、クエリ付き Dropbox URL、入れ子の search://）と、生の `?` が
                // クエリ境界と衝突して往復が壊れる（#1026）。その場合だけ base を丸ごと
                // パーセントエンコードして `base=` キーへ退避し、URL 中の `?` を 1 個に保つ。
                // base に `?` が無い通常のケースは従来の位置指定形式のままにする（後述）。
                let base_url = base.to_canonical_url();
                // 未指定のフィルターはキーごと省く。条件が term だけなら #482 当時の
                // URL と一字一句同じになり、保存済みの search:// がそのまま通る。
                let mut url = if base_url.contains('?') {
                    format!(
                        "search://?base={}&q={}",
                        urlencoding::encode(&base_url),
                        urlencoding::encode(&query.term)
                    )
                } else {
                    format!(
                        "search://{}?q={}",
                        base_url,
                        urlencoding::encode(&query.term)
                    )
                };
                if let Some(filter) = &query.file_type {
                    url.push_str(&format!("&type={}", urlencoding::encode(filter.as_value())));
                }
                if let Some(date) = query.modified_since {
                    url.push_str(&format!(
                        "&modified_since={}",
                        super::search_query::format_date(date)
                    ));
                }
                if !query.content.is_empty() {
                    url.push_str(&format!("&content={}", urlencoding::encode(&query.content)));
                }
                if query.empty_folders {
                    url.push_str("&empty=folders");
                }
                // タグ（#1319）は群ごとに同じキーを繰り返す。カンマまで含めてエンコードし、
                // 読む側は復号してから割る（名前に `&` や `=` が入っても境界が壊れない）。
                for group in &query.tags {
                    url.push_str(&format!("&tag={}", urlencoding::encode(&group.join(","))));
                }
                url
            }
            // タグ集約（#1318）。id は `t1` 形式の ASCII なのでエンコードは要らないが、
            // 手編集された `tags.toml` 由来の任意の文字列も id になり得るため通しておく
            // （`from_string` 側は生の rest をそのまま id にするので、ここでエンコードすると
            // 往復が壊れる——だから**エンコードしない**のが正しい）。
            Self::TagQuery { id } => format!("{}{}", super::TAG_URL_PREFIX, id),
        }
    }

    fn address_bar_path(&self) -> String {
        match self {
            Self::Physical(p) => {
                let s = p.to_string_lossy().to_string();
                // クラウド疑似ルートはフレンドリ名を表示する（生の `onedrive-root://`
                // をアドレスバーに出さない）。
                if s == "onedrive-root://" {
                    return "OneDrive".to_string();
                }
                // SharePoint 疑似ルート／サイトノード（#609）も同様にフレンドリ名を表示する。
                if s == "sharepoint-root://" {
                    return "SharePoint".to_string();
                }
                if let Some(site_url) = s.strip_prefix("sharepoint-site://") {
                    return site_url.rsplit('/').next().unwrap_or(site_url).to_string();
                }
                // セクション疑似ルート（#656 / #657）。presentation 層がローカライズ名で
                // 上書きするため、ここは英語フォールバックのみ返す。層をまたぐ section_spec
                // レジストリは domain から参照できないため、対応はここに集約する（#664）。
                let section_english = match s.as_str() {
                    "pinned://" => Some("Pinned"),
                    "drives://" => Some("Drives"),
                    "cloud://" => Some("Cloud Drives"),
                    "wsl://" => Some("WSL"),
                    "tag://" => Some("Tags"),
                    _ => None,
                };
                if let Some(name) = section_english {
                    return name.to_string();
                }
                // ドライブルート "C:\" (len==3) は末尾 \ を保持する
                if s.len() > 3 && s.ends_with('\\') {
                    s.trim_end_matches('\\').to_string()
                } else {
                    s
                }
            }
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                // ネストしたアーカイブも再帰的にネイティブ表記で連結する。
                let archive_str = archive_path.address_bar_path();
                let internal_str = internal_path.to_string_lossy();
                if internal_str.is_empty() {
                    archive_str
                } else {
                    format!("{}\\{}", archive_str, internal_str)
                }
            }
            Self::Shell(s) => s.clone(),
            Self::GoogleDrive { segments } => {
                let names: Vec<&str> = segments.iter().map(|(_, name)| name.as_str()).collect();
                let joined = names.join("/");
                if joined.is_empty() {
                    "Google Drive".to_string()
                } else {
                    joined
                }
            }
            Self::Box { segments } => {
                let names: Vec<&str> = segments.iter().map(|(_, name)| name.as_str()).collect();
                let joined = names.join("/");
                if joined.is_empty() {
                    "Box".to_string()
                } else {
                    joined
                }
            }
            Self::SharePoint { url } | Self::OneDrive { url } => {
                if let Ok(parsed) = url::Url::parse(url) {
                    let host = match parsed.host_str() {
                        Some(h) => h.to_string(),
                        None => return url.clone(),
                    };
                    let decoded_path = parsed
                        .path_segments()
                        .map(|segs| {
                            segs.map(|s| {
                                urlencoding::decode(s)
                                    .map(|c| c.into_owned())
                                    .unwrap_or_else(|_| s.to_string())
                            })
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("/")
                        })
                        .unwrap_or_default();
                    if decoded_path.is_empty() {
                        format!("https://{}", host)
                    } else {
                        format!("https://{}/{}", host, decoded_path)
                    }
                } else {
                    url.clone()
                }
            }
            // Dropbox も SharePoint / OneDrive と同じく**セグメントを復号して**表示する（#1779）。
            // 符号化のまま出すと同じ場所の綴りが 2 通りになる——`file_name()` は復号済みの名前を
            // 返すので、パンくずが `My Work` でアドレスバーだけ `My%20Work` になっていた。
            // 日本語のフォルダーはほぼ全部が `%E6%…` として出る。
            Self::Dropbox { url } => decode_url_path_segments(url),
            // SFTP は path が既にデコード済みのため、そのまま人間可読の URL を表示する。
            // アドレスバーで Enter したとき from_string が同じ VirtualPath を復元する。
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                if user.is_empty() {
                    format!("sftp://{}:{}{}", host, port, path)
                } else {
                    format!("sftp://{}@{}:{}{}", user, host, port, path)
                }
            }
            // FTP / FTPS も path はデコード済みのため人間可読の URL をそのまま表示する。
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let scheme = if *secure { "ftps" } else { "ftp" };
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // WebDAV も path はデコード済みのため人間可読の URL をそのまま表示する。
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let scheme = if *secure { "davs" } else { "webdav" };
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // S3 も path（`/バケット/キー`）はデコード済みのためそのまま表示する。
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let scheme = if *secure { "s3" } else { "s3http" };
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // 検索ロケーションは正規 URL をそのまま表示する。アドレスバーで Enter
            // したとき from_string で復元して同じ検索を再実行できる（round-trip 保証）。
            Self::Search { .. } => self.to_canonical_url(),
            // タグ集約も同じ扱い（`tag://t1` をそのまま出す）。**タグ名へは置き換えない**——
            // 名前は改名で変わるので、アドレスバーの表示から `from_string` で戻したときに
            // 同じ場所へ行けなくなる。名前で見せるのはタブ名（FS の `get_display_name`）と
            // ツリーのノードで、そちらは復元の経路に載っていない（#1318）。
            Self::TagQuery { .. } => self.to_canonical_url(),
        }
    }
}
