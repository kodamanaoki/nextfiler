use log::debug;

use super::url_normalizer;
use super::{REMOTE_SCHEMES, RemoteFamily, VirtualPath};

impl VirtualPath {
    /// 文字列がシェルパーシング名（`::{GUID}` または `shell:` 形式）かどうかを判定する。
    /// `from_string` および FS 振り分けロジックと判定条件を統一するために使用する。
    pub fn is_shell_parsing_name(s: &str) -> bool {
        s.starts_with("::{") || s.starts_with("shell:")
    }

    /// 文字列から生成（ShellのParsing nameか判断する）
    /// ユーザー入力のエンコード済み・未エンコードのどちらの https:// URL も受け入れる。
    pub fn from_string(path_str: &str) -> Self {
        debug!("[VirtualPath::from_string] input: {:?}", path_str);
        if let Some(path_part) = path_str.strip_prefix("gdrive://") {
            debug!("[VirtualPath::from_string] → GoogleDrive branch");
            let ids: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
            if ids.is_empty() {
                return Self::GoogleDrive {
                    segments: vec![("root".into(), "Google Drive".into())],
                };
            }
            let segments = ids
                .iter()
                .map(|seg| {
                    if let Some(colon_pos) = seg.find(':') {
                        let id = seg[..colon_pos].to_string();
                        let name = urlencoding::decode(&seg[colon_pos + 1..])
                            .map(|s| s.into_owned())
                            .unwrap_or_default();
                        (id, name)
                    } else {
                        // 後方互換: id のみ（display_name なし）
                        let name = if *seg == "root" {
                            "Google Drive".to_string()
                        } else {
                            String::new()
                        };
                        (seg.to_string(), name)
                    }
                })
                .collect();
            return Self::GoogleDrive { segments };
        }
        if let Some(path_part) = path_str.strip_prefix("box://") {
            debug!("[VirtualPath::from_string] → Box branch");
            let ids: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
            if ids.is_empty() {
                return Self::Box {
                    segments: vec![("0".into(), "Box".into())],
                };
            }
            let segments = ids
                .iter()
                .map(|seg| {
                    if let Some(colon_pos) = seg.find(':') {
                        let id = seg[..colon_pos].to_string();
                        let name = urlencoding::decode(&seg[colon_pos + 1..])
                            .map(|s| s.into_owned())
                            .unwrap_or_default();
                        (id, name)
                    } else {
                        // 後方互換: id のみ（display_name なし）
                        let name = if *seg == "0" {
                            "Box".to_string()
                        } else {
                            String::new()
                        };
                        (seg.to_string(), name)
                    }
                })
                .collect();
            return Self::Box { segments };
        }
        if let Some(path_part) = path_str.strip_prefix("pcloud://") {
            debug!("[VirtualPath::from_string] → PCloud branch");
            let ids: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
            if ids.is_empty() {
                return Self::PCloud {
                    segments: vec![("d0".into(), "pCloud".into())],
                };
            }
            let segments = ids
                .iter()
                .map(|seg| {
                    if let Some(colon_pos) = seg.find(':') {
                        let id = seg[..colon_pos].to_string();
                        let name = urlencoding::decode(&seg[colon_pos + 1..])
                            .map(|s| s.into_owned())
                            .unwrap_or_default();
                        (id, name)
                    } else {
                        // 後方互換: id のみ（display_name なし）
                        let name = if *seg == "d0" {
                            "pCloud".to_string()
                        } else {
                            String::new()
                        };
                        (seg.to_string(), name)
                    }
                })
                .collect();
            return Self::PCloud { segments };
        }
        // WPD（MTP/PTP デバイス、#1401）。ポートも認証も無く `RemoteFamily` の形に合わないため、
        // `REMOTE_SCHEMES` には入れず独自の接頭辞として扱う。綴りは大文字小文字を区別しない。
        if let Some(rest) = strip_prefix_ignore_ascii_case(path_str, "wpd://")
            && let Some(vp) = parse_wpd(rest)
        {
            debug!("[VirtualPath::from_string] → Wpd branch");
            return vp;
        }
        // 接続型スキーム（SFTP / FTP / WebDAV / S3 / Seafile / MEGA）。綴りと系統の対応は
        // `REMOTE_SCHEMES` が単一ソース。`://` まで含めて比較するため、`ftp` と `ftps` のように
        // 一方が他方の接頭になる綴りでも互いに一致せず、表の順序に依存しない。
        for s in REMOTE_SCHEMES {
            let Some(rest) = path_str
                .strip_prefix(s.name)
                .and_then(|r| r.strip_prefix("://"))
            else {
                continue;
            };
            debug!(
                "[VirtualPath::from_string] → remote scheme {}:// ({:?})",
                s.name, s.family
            );
            return match s.family {
                RemoteFamily::Sftp => parse_sftp(rest),
                RemoteFamily::Ftp => parse_ftp(rest, s.secure),
                RemoteFamily::WebDav => parse_webdav(rest, s.secure),
                RemoteFamily::S3 => parse_s3(rest, s.secure),
                RemoteFamily::Seafile => parse_seafile(rest, s.secure),
                RemoteFamily::Mega => parse_mega(rest),
            };
        }
        if let Some(body) = path_str.strip_prefix("file://") {
            debug!("[VirtualPath::from_string] → file:// (Physical)");
            return Self::Physical(url_body_to_physical(body));
        }
        if let Some(rest) = path_str.strip_prefix(super::ARCHIVE_URL_PREFIX) {
            debug!("[VirtualPath::from_string] → archive://");
            // セグメントは percent-encode 済みで `!` を含まないため、`!/` が必ず階層境界になる。
            // 多段ネスト: 先頭が最外物理パス、以降は浅い順に各階層の internal_path。
            // 例: "/C:/outer.zip!/dir/inner.zip!/foo"
            //     → Archive{ Archive{ Physical(outer.zip), "dir\inner.zip" }, "foo" }
            let mut parts = rest.split("!/");
            let body = parts.next().unwrap_or("");
            let mut vp = Self::Physical(url_body_to_physical(body));
            for internal in parts {
                let internal_decoded = internal
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .map(decode_segment)
                    .collect::<Vec<_>>()
                    .join("\\");
                vp = Self::Archive {
                    archive_path: Box::new(vp),
                    internal_path: std::path::PathBuf::from(internal_decoded),
                };
            }
            return vp;
        }
        if let Some(rest) = path_str.strip_prefix("shell://") {
            debug!("[VirtualPath::from_string] → shell://");
            return Self::Shell(rest.to_string());
        }
        // タグの横断集約（#1318）。**id が非空のときだけ**このバリアントになる。
        // `tag://` そのものはツリーの「タグ」セクション見出しで、`pinned://` と同じく
        // 末尾の fallback で `Physical("tag://")` へ落ちる（そちらを `TagQuery { id: "" }`
        // にすると、見出しの疑似 FS が受けるべきパスを集約 FS が受けてしまう）。
        if let Some(rest) = path_str.strip_prefix(super::TAG_URL_PREFIX)
            && !rest.is_empty()
        {
            debug!("[VirtualPath::from_string] → tag://");
            return Self::TagQuery {
                id: rest.to_string(),
            };
        }
        if let Some(rest) = path_str.strip_prefix("search://") {
            debug!("[VirtualPath::from_string] → search://");
            // 形式: search://{base}?q={term}[&type={種類}][&modified_since={YYYY-MM-DD}]
            //       [&modified_before={YYYY-MM-DD}][&size={サイズ}][&attr={属性,...}]
            //       [&content={内容語}][&empty=folders][&in={起点}...][&exclude={除外パターン}]
            //       [&flatten=1][&width=..][&height=..][&pages=..][&taken=..]
            //       [&title=..][&artist=..][&album=..]（メタデータ条件、#2572）
            //       または search://?base={エンコード済み base}&q={term}[&...]（#1026）
            // base は任意の正規 URL / ネイティブパス（再帰的に from_string で復元）。
            // 最初の `?` をクエリ境界とする。ほとんどの base はセグメントがパーセント
            // エンコード済みで生の `?` を含まないが、共有リンク（`?e=xxxx` を保持する
            // SharePoint / OneDrive）・クエリ付き Dropbox URL・入れ子の search:// は
            // 例外で、生の `?` がこの境界と衝突する。そのため書き出し側（display.rs）は
            // それらの base を `base=` キーへエンコードして退避する。
            let (base_str, query_str) = match rest.find('?') {
                Some(pos) => (&rest[..pos], &rest[pos + 1..]),
                None => (rest, ""),
            };
            // 未知のキーと不正な値は黙って捨てる（手打ち URL でも解決を止めない）。
            let mut query = super::SearchQuery::default();
            // `base=` は位置指定の base が空のときだけ採用する。手打ちの
            // `search://file:///C:/foo?base=x&q=a` を誤って乗っ取らないための条件。
            let mut encoded_base: Option<String> = None;
            for kv in query_str.split('&') {
                let Some((key, value)) = kv.split_once('=') else {
                    continue;
                };
                match key {
                    "q" => query.term = decode_segment(value),
                    "type" => query.file_type = super::TypeFilter::parse(&decode_segment(value)),
                    "modified_since" => {
                        query.modified_since =
                            super::search_query::parse_date(&decode_segment(value))
                    }
                    "modified_before" => {
                        query.modified_before =
                            super::search_query::parse_date(&decode_segment(value))
                    }
                    "size" => query.size = super::SizeFilter::parse(&decode_segment(value)),
                    // 属性（#1356）は tag と同じく**同じキーを繰り返して** AND を表す。
                    // 群の中はカンマ区切りの OR。
                    "attr" => {
                        if let Some(group) =
                            super::search_query::parse_attr_group(&decode_segment(value))
                        {
                            query.attributes.push(group);
                        }
                    }
                    "content" => query.content = decode_segment(value),
                    "empty" => {
                        query.empty_folders =
                            super::search_query::parse_empty(&decode_segment(value))
                    }
                    // タグ（#1319）は**同じキーを繰り返して** AND を表す（`&tag=a,b&tag=c`）。
                    // 群の中はカンマ区切りの OR。
                    "tag" => {
                        if let Some(group) =
                            super::search_query::parse_tag_group(&decode_segment(value))
                        {
                            query.tags.push(group);
                        }
                    }
                    // 複数フォルダー基点（#1400）は**同じキーを繰り返して**追加する（tag と同じ形）。
                    // 空は捨てる。
                    "in" => {
                        query
                            .roots
                            .extend(super::search_query::parse_root_group(&decode_segment(
                                value,
                            )));
                    }
                    // 除外パターン（#1400）は 1 つの値（コピー / 移動の exclude と同一文法、#1406）。
                    // 読めない値（`Err` / 空値の `Ok(None)`）は条件なし扱い。
                    "exclude" => {
                        let decoded = decode_segment(value);
                        if let Ok(Some(_)) =
                            crate::domain::exclude_patterns::ExcludePatterns::parse(&decoded)
                        {
                            query.exclude = decoded;
                        }
                    }
                    // サブフォルダー平坦化（#1424）。値が `1` のときだけ真、それ以外は
                    // 未指定と同じ（偽）。
                    "flatten" => query.flatten = decode_segment(value) == "1",
                    "base" if base_str.is_empty() => encoded_base = Some(decode_segment(value)),
                    // メタデータ条件（#2572）。キー名は Omnibar のトークンと同一。
                    other => {
                        query.metadata.apply_token(other, &decode_segment(value));
                    }
                }
            }
            let base = encoded_base.as_deref().unwrap_or(base_str);
            return Self::Search {
                base: Box::new(Self::from_string(base)),
                query: Box::new(query),
            };
        }
        // `/home` 配下（とルートの別綴り）だけが Dropbox の場所（#1800）。共有リンクや
        // その他の dropbox.com のページはここを通らず、末尾の fallback で `Physical` になり
        // `UnsupportedSchemeProvider` が「この URL は開けません」で止める（#1302）。
        // 共有リンクは**貼られた綴りのまま**格納する（#1806）。`rlkey` はリンクの一部で、
        // 落とすとリンク自体が機能しなくなるので、`/home` 配下のクエリを落とす
        // `dropbox_location_url` の経路（#1788）へ通してはいけない。SharePoint / OneDrive の
        // 共有リンクを `normalize_https_url_for_input` に通さないのと同じ理由で、表示側
        // （`display.rs`）も対で恒等写像にしてある。
        if Self::is_dropbox_sharing_url(path_str) {
            debug!("[VirtualPath::from_string] → Dropbox sharing link (verbatim)");
            return Self::Dropbox {
                url: path_str.to_string(),
            };
        }
        if let Some(url) = dropbox_location_url(path_str) {
            debug!("[VirtualPath::from_string] → Dropbox branch: {:?}", url);
            return Self::Dropbox { url };
        }
        if Self::is_shell_parsing_name(path_str) {
            debug!("[VirtualPath::from_string] → Shell");
            Self::Shell(path_str.to_string())
        } else if is_onedrive_url(path_str) {
            debug!("[VirtualPath::from_string] → OneDrive branch");
            // 共有リンク（/:f:/g/ 等）は正規化をスキップしてそのまま格納する
            // normalize_https_url_for_input が `:f:` → `%3Af%3A` に壊し is_sharing_url が検出不能になるのを防ぐ
            if Self::is_sharepoint_sharing_url(path_str) {
                debug!("[VirtualPath::from_string] → OneDrive sharing link (skip normalize)");
                return Self::OneDrive {
                    url: path_str.to_string(),
                };
            }
            // ポータルURLの ?id= クエリパラメーターを正規のパスに変換する
            // 例: "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
            //     → "https://tenant-my.sharepoint.com/personal/user/Documents/Folder1"
            // まずパスセグメントを正規化（decode→encode の冪等変換）してからクエリを解決する
            let normalized = url_normalizer::normalize_https_url_for_input(path_str);
            debug!(
                "[VirtualPath::from_string] normalized (OneDrive): {:?}",
                normalized
            );
            let url = url_normalizer::resolve_onedrive_id_query(&normalized).unwrap_or(normalized);
            debug!("[VirtualPath::from_string] stored OneDrive url: {:?}", url);
            Self::OneDrive { url }
        } else if is_sharepoint_url(path_str) {
            if Self::is_sharepoint_sharing_url(path_str) {
                // 共有リンク（/:f:/s/ 等）は正規化をスキップしてそのまま格納する
                // ?e=xxx のクエリ文字列も保持する
                debug!("[VirtualPath::from_string] → SharePoint sharing link (skip normalize)");
                Self::SharePoint {
                    url: path_str.to_string(),
                }
            } else {
                debug!("[VirtualPath::from_string] → SharePoint branch");
                let normalized = url_normalizer::normalize_https_url_for_input(path_str);
                debug!(
                    "[VirtualPath::from_string] normalized (SharePoint): {:?}",
                    normalized
                );
                let result = parse_sharepoint_from_https(&normalized);
                debug!("[VirtualPath::from_string] stored SharePoint: {:?}", result);
                result
            }
        } else if path_str.starts_with("//") && !path_str.starts_with("///") {
            // //server/share 形式を \\server\share に正規化する
            let normalized = path_str.replace('/', "\\");
            debug!(
                "[VirtualPath::from_string] → UNC (normalized): {:?}",
                normalized
            );
            Self::Physical(std::path::PathBuf::from(normalized))
        } else {
            debug!("[VirtualPath::from_string] → Physical");
            Self::Physical(std::path::PathBuf::from(path_str))
        }
    }

    /// 個人用 OneDrive の短縮共有リンク（`https://1drv.ms/…`）か。**ホストで判定する**
    /// （PR #1814 レビュー P2）。
    ///
    /// `contains("1drv.ms")` では、`1drv.ms` という名前のフォルダー
    /// （`…/Documents/1drv.ms/Sub`）やクエリの値（`?src=1drv.ms`）まで共有リンク扱いになる。
    /// **`1drv.ms` は OneDrive / SharePoint の項目名として実在しうる綴り**なので、これは
    /// 構造マーカー側（`/:f:/s/`）には無い穴——あちらの `:` は項目名に使えない文字なので、
    /// 名前と衝突しない。
    ///
    /// この 1 本を**ドメインと FS 境界の両方**が引く（`onedrive_filesystem` の
    /// `is_sharing_url`）。片方だけ直すと、ドメインが「通常の項目」と読む綴りを FS が
    /// `/shares/` へ投げる食い違いになる。
    pub fn is_onedrive_short_link(s: &str) -> bool {
        url::Url::parse(s)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.eq_ignore_ascii_case("1drv.ms")))
            .unwrap_or(false)
    }

    /// SharePoint / OneDrive 共有リンクかどうかを判定する。
    /// - SharePoint: /:X:/s/ または /:X:/g/ のパスセグメントを含む
    /// - 個人用 OneDrive 短縮リンク: 1drv.ms ホスト（[`Self::is_onedrive_short_link`]）
    pub fn is_sharepoint_sharing_url(s: &str) -> bool {
        if Self::is_onedrive_short_link(s) {
            return true;
        }
        s.contains("/:") && (s.contains(":/s/") || s.contains(":/g/"))
    }

    /// Dropbox の共有リンクか（#1806）。
    ///
    /// 受けるのは `www.dropbox.com` の**先頭セグメント**が次のいずれかのもの——
    /// `s`（旧形式のファイル）・`sh`（旧形式のフォルダー）・`scl/fi`（ファイル）・
    /// `scl/fo`（フォルダー）。それ以外の dropbox.com のページ（Paper・設定画面など）は
    /// 共有リンクではないので受けない。[`Self::from_string`] の fallback で `Physical` に
    /// なり「この URL は開けません」で止まる（#1302）。
    ///
    /// **この 1 本をドメインと FS 境界の両方が引く。** 片方だけ綴りを足すと、ドメインが
    /// 「通常の項目」と読む URL を FS が共有リンク解決へ投げる（あるいはその逆の）食い違いに
    /// なる（OneDrive の [`Self::is_onedrive_short_link`] と同じ理由・PR #1814 レビュー P2）。
    ///
    /// # 名前と衝突しない
    ///
    /// 判定を**ホスト直下の位置**で行うので、`s` や `scl` という名前のフォルダーが実在しても
    /// 衝突しない——利用者のフォルダーは必ず `…/home/` の下に来る（#1800）。
    pub fn is_dropbox_sharing_url(s: &str) -> bool {
        Self::dropbox_sharing_link_is_folder(s).is_some()
    }

    /// Dropbox の共有リンクなら「フォルダーを指すか」を返す。共有リンクでなければ `None`
    /// （#1806）。
    ///
    /// 綴りの解析はここ 1 本きりで、[`Self::is_dropbox_sharing_url`] はこれの
    /// `is_some()` として定義されている。**「共有リンクか」と「ファイルかフォルダーか」を
    /// 別々に解析させない**——`.url` ショートカットの種別判定（`internet_shortcut` の
    /// `is_definitely_file`）が独自にセグメントを割っていると、新しい綴りを片方だけに足した
    /// 時点で「共有リンクだが種別不明」になり、ファイルのリンクが遷移対象へ回る（#1873 で
    /// 2 経路を分かれない形へ寄せたのと同じ理由）。
    pub fn dropbox_sharing_link_is_folder(s: &str) -> Option<bool> {
        let path = s.strip_prefix(super::DROPBOX_HOST_URL)?.strip_prefix('/')?;
        // クエリ（`?rlkey=…`）も区切りとして割る。`…/scl/fo?x` のような短い綴りでも
        // 先頭セグメントを取り違えない。
        let mut segments = path.split(['/', '?']);
        match segments.next() {
            // 旧形式。`s` がファイル、`sh` がフォルダー。
            Some("s") => Some(false),
            Some("sh") => Some(true),
            Some("scl") => match segments.next() {
                Some("fi") => Some(false),
                Some("fo") => Some(true),
                // Paper（`/scl/pr/…`）等は開ける場所ではない。
                _ => None,
            },
            _ => None,
        }
    }

    /// この場所が**不透明な共有リンク**か（[`Self::is_sharepoint_sharing_url`] /
    /// [`Self::is_dropbox_sharing_url`] のバリアント持ち上げ）。
    ///
    /// 共有リンクは「その 1 個の項目へのリンク」であって、階層のあるパスではない。綴りを
    /// 構造として割ると `:f:` がライブラリ名／パスセグメントと誤解釈され、書き戻しで
    /// `%3Af%3A` に壊れて**以後この判定自体が効かなくなる**（`?e=…` トークンも落ちる）。
    /// そのため構造を読む動詞は、その合流点でこの述語を 1 回だけ引いて素通しする。
    ///
    /// 判定の中身（どの綴りが共有リンクか）はサービスごとの述語が唯一のソースで、ここはそれを
    /// 「SharePoint / OneDrive / Dropbox バリアントの URL」へ当てるだけ。**動詞ごとに
    /// 3 腕へ書き写さない**ための入れ物（#1753 / #1796 / #1806）。
    pub fn is_opaque_sharing_location(&self) -> bool {
        match self {
            Self::SharePoint { url } | Self::OneDrive { url } => {
                Self::is_sharepoint_sharing_url(url)
            }
            Self::Dropbox { url } => Self::is_dropbox_sharing_url(url),
            _ => false,
        }
    }

    /// https:// URL を (site_url_without_scheme, library_name, item_segments) に分割する
    /// - site_url: "contoso.sharepoint.com/sites/Team"
    /// - library_name: "Shared Documents" (URLデコード済み)
    /// - item_segments: `["Reports", "Q1.xlsx"]`（URLデコード済み、**1 セグメント 1 要素**）
    ///
    /// # 所在は「セグメント列が正」（#1794）
    ///
    /// アイテム側を `/` 連結の 1 本の文字列で返してはいけない。各セグメントは既にデコード
    /// 済みなので、`a/b` という**1 つの名前**と `a` + `b` の**2 段**が同じ文字列に潰れ、
    /// 書き戻す [`Self::build_sharepoint_url`] は割り戻せない。実測では
    /// `…/Shared%20Documents/a%2Fb` が `…/Shared%20Documents/a/b` として格納され、
    /// `file_name()` が `"b"`、`parent()` が実在しない中間フォルダーになっていた。
    ///
    /// library が単一の値として渡るぶん `a%2Fb` のまま保たれていたのが対照で、欠陥が
    /// 「連結」そのものにあることを示している。#1645（Google Drive のフォルダー名に含まれる
    /// `/` が階層に化ける）と同型。
    ///
    /// 連結表記が要るのは **FS 境界だけ**で、そこは
    /// [`Self::join_sharepoint_item_path`] / [`Self::split_sharepoint_item_path`] を通す。
    pub fn parse_sharepoint_url_parts(url: &str) -> Option<(String, String, Vec<String>)> {
        let parsed = url::Url::parse(url).ok()?;
        let host = parsed.host_str()?.to_string();
        let path_segs: Vec<String> = parsed
            .path_segments()?
            .map(|s| {
                urlencoding::decode(s)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| s.to_string())
            })
            .filter(|s| !s.is_empty())
            .collect();

        if path_segs.len() >= 2
            && (path_segs[0] == "sites" || path_segs[0] == "teams" || path_segs[0] == "personal")
        {
            let site_url = format!("{}/{}/{}", host, path_segs[0], path_segs[1]);
            let library = path_segs.get(2).cloned().unwrap_or_default();
            let item_segments = path_segs.get(3..).unwrap_or_default().to_vec();
            Some((site_url, library, item_segments))
        } else if !path_segs.is_empty() {
            let library = path_segs[0].clone();
            let item_segments = path_segs[1..].to_vec();
            Some((host, library, item_segments))
        } else {
            None
        }
    }

    /// (site_url_without_scheme, library, item_segments) から https:// URL を組み立てる。
    /// library と各アイテムセグメントはパーセントエンコードされた形で格納する。
    /// - site_url: "host/sites/name" 形式（ホストと構造パスのみ、エンコード不要）
    /// - library: デコード済みライブラリ名（エンコードして格納）
    /// - item_segments: デコード済みのセグメント列（[`Self::parse_sharepoint_url_parts`] の逆）
    ///
    /// セグメント列を受け取るので、名前に含まれる `/` は `%2F` として 1 セグメントの中に
    /// 収まり、階層に化けない（#1794）。
    pub fn build_sharepoint_url(site_url: &str, library: &str, item_segments: &[String]) -> String {
        let encoded_library = urlencoding::encode(library).into_owned();
        if item_segments.is_empty() {
            format!("https://{}/{}", site_url, encoded_library)
        } else {
            let encoded_path = item_segments
                .iter()
                .map(|s| urlencoding::encode(s).into_owned())
                .collect::<Vec<_>>()
                .join("/");
            format!("https://{}/{}/{}", site_url, encoded_library, encoded_path)
        }
    }

    /// アイテムのセグメント列を、**FS 境界で使う `/` 連結の 1 本の文字列**へ均す（#1794）。
    ///
    /// # なぜ境界だけ連結表記なのか
    ///
    /// Graph の API パス（`/drives/{id}/root:/{item_path}:`）がそもそも `/` 区切りで、
    /// セグメント列を受け取る口が無い。
    ///
    /// **この連結が情報を落とさないのは、`/` を含む名前が境界の入口で拒否されているから。**
    /// サーバーが `/` を含む名前を返せないことは根拠にならない——衝突するのは*入力側の綴り*
    /// であって、`…/a%2Fb` は実在する `a/b` 階層の別名になりうる（PR #1816 レビュー P1）。
    /// 関門は
    /// [`reject_name_containing_a_separator`](crate::infrastructure::graph_filesystem::reject_name_containing_a_separator)
    /// 1 本で、`Ctx` を得る唯一の入口に置いてある。
    ///
    /// **ドメイン側（表示・`parent()`・`normalize()`）はセグメント列が正**で、そちらへ
    /// 連結表記を持ち込んではいけない。
    ///
    /// [`Self::split_sharepoint_item_path`] と対。境界の各所で素の `.join("/")` /
    /// `.split('/')` を書かず、この 1 対を通すことで「どこで連結表記になるか」を数えられる
    /// 状態に保つ。
    pub fn join_sharepoint_item_path(item_segments: &[String]) -> String {
        item_segments.join("/")
    }

    /// FS 境界の `/` 連結アイテムパスをセグメント列へ戻す
    /// （[`Self::join_sharepoint_item_path`] の逆、#1794）。
    ///
    /// 空セグメントは落とす——`parse_sharepoint_url_parts` が URL のパスから空を落とすのと
    /// 揃え、`format!("{}/{}", "", name)` のような連結が先頭に空を作っても同じ列になるように
    /// する。
    pub fn split_sharepoint_item_path(item_path: &str) -> Vec<String> {
        item_path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect()
    }
}

/// `sftp://` を除いた本体 `[user@]host[:port][/path]` を `VirtualPath::Sftp` へ解析する。
/// `to_canonical_url()`（`sftp://user@host:port/path`）の逆変換。
/// - `user@` は省略可（省略時は空ユーザー。接続時にプロファイル／ダイアログで補完する）
/// - `:port` は省略可（省略時は既定 22）
/// - `/path` は省略可（省略時はサーバールート `/`）。各セグメントはパーセントデコードする
fn parse_sftp(rest: &str) -> VirtualPath {
    // authority（最初の `/` まで）と path を分割する。
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // `user@` を分離する（`@` は最後のものを境界とし、ユーザー名中の `@` は非対応）。
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // `host:port` を分離する（最後の `:` を境界とする。IPv6 角括弧表記は非対応）。
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(22)),
        None => (host_port.to_string(), 22u16),
    };
    // path の各セグメントをデコードして格納する（絶対パスの先頭 `/` を保つ）。
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::Sftp {
        host,
        port,
        user,
        path: decoded_path,
    }
}

/// `ftp://` / `ftps://` を除いた本体 `[user@]host[:port][/path]` を `VirtualPath::Ftp` へ解析する。
/// `secure` は `ftps://`（TLS）か `ftp://`（平文）かを表す。`parse_sftp` と同じ規則:
/// - `user@` は省略可（省略時は空ユーザー。接続時にプロファイル／ダイアログで補完する）
/// - `:port` は省略可（省略時は FTP 既定 21）
/// - `/path` は省略可（省略時はサーバールート `/`）。各セグメントはパーセントデコードする
fn parse_ftp(rest: &str, secure: bool) -> VirtualPath {
    // authority（最初の `/` まで）と path を分割する。
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // `user@` を分離する（`@` は最後のものを境界とし、ユーザー名中の `@` は非対応）。
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // `host:port` を分離する（最後の `:` を境界とする。IPv6 角括弧表記は非対応）。
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(21)),
        None => (host_port.to_string(), 21u16),
    };
    // path の各セグメントをデコードして格納する（絶対パスの先頭 `/` を保つ）。
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::Ftp {
        host,
        port,
        user,
        path: decoded_path,
        secure,
    }
}

/// WebDAV の既定ポート。`davs://`（HTTPS）は 443、`webdav://`（平文 HTTP）は 80。
fn webdav_default_port(secure: bool) -> u16 {
    if secure { 443 } else { 80 }
}

/// `webdav://` / `davs://` を除いた本体 `[user@]host[:port][/path]` を `VirtualPath::WebDav`
/// へ解析する。`secure` は `davs://`（HTTPS）か `webdav://`（平文 HTTP）かを表す。
/// `parse_ftp` と同じ規則:
/// - `user@` は省略可（省略時は空ユーザー。接続はプロファイル／ダイアログで解決し、匿名接続なら空のまま）
/// - `:port` は省略可（省略時は HTTPS 443 / HTTP 80）
/// - `/path` は省略可（省略時はサーバールート `/`）。各セグメントはパーセントデコードする
///
/// Nextcloud/ownCloud の `/remote.php/dav/files/USER` のような深いベースパスも、そのまま
/// `path` として保持する（サーバー上の絶対パスモデル）。
fn parse_webdav(rest: &str, secure: bool) -> VirtualPath {
    let default_port = webdav_default_port(secure);
    // authority（最初の `/` まで）と path を分割する。
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // `user@` を分離する（`@` は最後のものを境界とし、ユーザー名中の `@` は非対応）。
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // `host:port` を分離する（最後の `:` を境界とする。IPv6 角括弧表記は非対応）。
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(default_port)),
        None => (host_port.to_string(), default_port),
    };
    // path の各セグメントをデコードして格納する（絶対パスの先頭 `/` を保つ）。
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::WebDav {
        host,
        port,
        user,
        path: decoded_path,
        secure,
    }
}

/// S3 の既定ポート。`s3://`（HTTPS）は 443、`s3http://`（平文 HTTP）は 80。
///
/// MinIO の 9000 のような非既定ポートは URL に明示する（`s3http://localhost:9000/...`）。
fn s3_default_port(secure: bool) -> u16 {
    if secure { 443 } else { 80 }
}

/// `s3://` / `s3http://` を除いた本体 `[access_key_id@]host[:port][/bucket[/key]]` を
/// `VirtualPath::S3` へ解析する。`secure` は `s3://`（HTTPS）か `s3http://`（平文 HTTP）かを表す。
///
/// [`parse_webdav`] と同じ規則:
/// - `access_key_id@` は省略可（省略時は空。接続時にプロファイル／ダイアログで補完する）
/// - `:port` は省略可（省略時は HTTPS 443 / HTTP 80）
/// - `/path` は省略可（省略時はルート `/` ＝ バケット一覧）。各セグメントはパーセントデコードする
fn parse_s3(rest: &str, secure: bool) -> VirtualPath {
    let default_port = s3_default_port(secure);
    // authority（最初の `/` まで）と path を分割する。
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // `access_key_id@` を分離する（`@` は最後のものを境界とする）。
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // `host:port` を分離する（最後の `:` を境界とする。IPv6 角括弧表記は非対応）。
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(default_port)),
        None => (host_port.to_string(), default_port),
    };
    // path の各セグメントをデコードして格納する（絶対パスの先頭 `/` を保つ）。
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::S3 {
        host,
        port,
        user,
        path: decoded_path,
        secure,
    }
}

/// Seafile の既定ポート。`seafile://`（HTTPS）は 443、`seafilehttp://`（平文 HTTP）は 80。
///
/// 非既定ポートは URL に明示する（`seafilehttp://localhost:8000/...`）。
fn seafile_default_port(secure: bool) -> u16 {
    if secure { 443 } else { 80 }
}

/// `seafile://` / `seafilehttp://` を除いた本体 `[user@]host[:port][/repo_id[/path]]` を
/// `VirtualPath::Seafile` へ解析する。`secure` は `seafile://`（HTTPS）か `seafilehttp://`（平文 HTTP）かを表す。
///
/// [`parse_webdav`] と同じ規則:
/// - `user@` は省略可（user はメールアドレスで `@` を含みうるため、`rsplit_once('@')` で
///   **最後の `@`** を境界にする。`tester@example.com@host` は user=`tester@example.com`）
///   省略時は空（接続時にプロファイル／ダイアログで補完する）。S3 と同じく user は
///   パーセントデコードしない（正規 URL も user を生のまま書く）
/// - `:port` は省略可（省略時は HTTPS 443 / HTTP 80）
/// - `/path` は省略可（省略時はルート `/` ＝ ライブラリ一覧）。各セグメントはパーセントデコードする
fn parse_seafile(rest: &str, secure: bool) -> VirtualPath {
    let default_port = seafile_default_port(secure);
    // authority（最初の `/` まで）と path を分割する。
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // `user@` を分離する（`@` は最後のものを境界とする）。
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // `host:port` を分離する（最後の `:` を境界とする。IPv6 角括弧表記は非対応）。
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(default_port)),
        None => (host_port.to_string(), default_port),
    };
    // path の各セグメントをデコードして格納する（絶対パスの先頭 `/` を保つ）。
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::Seafile {
        host,
        port,
        user,
        path: decoded_path,
        secure,
    }
}

/// `mega://` を除いた本体 `<ログイン名>[/<h>[/<h>…]]` を `VirtualPath::Mega` へ解析する（#2536）。
///
/// - **authority 全体がログイン名**（`@` を含むメールアドレスをそのまま書く。host:port は無い）。
///   前後の空白を除いて小文字にする（`MegaConnections::endpoint_profile` と同じ正規形。MEGA は
///   ログイン名の大小を区別しない）。パーセントデコードはしない（Seafile / S3 の user と同じ）
/// - ログイン名が空（`mega://` / `mega:///…`）なら user は空（登録が 1 つならそれ、複数なら曖昧
///   として扱う。Seafile の「user 空」と同じ）
/// - `/path` は省略可（省略時と末尾 `/` のみはルート `/`）。区間はノードハンドル（base64url
///   8 文字）なので符号化は不要だが、他の接続型と揃えて各区間をデコードする。空の区間
///   （`//`・末尾 `/`）は落として、往復で正規形に揃える
fn parse_mega(rest: &str) -> VirtualPath {
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    let segments: Vec<String> = path
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(decode_segment)
        .collect();
    VirtualPath::Mega {
        user: authority.trim().to_lowercase(),
        path: format!("/{}", segments.join("/")),
    }
}

/// 先頭が `prefix`（ASCII。大文字小文字を区別しない）なら、その後ろを返す。
fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// `wpd://` を除いた本体 `<デバイス名>[/パス]` を `VirtualPath::Wpd` へ解析する（#1401）。
///
/// - デバイス名は最初の `/` か `\` まで。パーセントデコードする（空白は生でも `%20` でもよい）。
///   空なら `None`（`wpd://` だけの入力は不正な URL として他の分岐に任せる）
/// - パスは `\` を `/` に直し、空の区間を捨てて `/` を前置する。`wpd://dev` と `wpd://dev/` は
///   どちらもルート `/`
fn parse_wpd(rest: &str) -> Option<VirtualPath> {
    let (device_raw, path_raw) = match rest.find(['/', '\\']) {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, ""),
    };
    let device = decode_segment(device_raw);
    if device.is_empty() {
        return None;
    }
    let segments: Vec<String> = path_raw
        .split(['/', '\\'])
        .filter(|seg| !seg.is_empty())
        .map(decode_segment)
        .collect();
    let path = if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    };
    Some(VirtualPath::Wpd { device, path })
}

/// URL パスセグメントをパーセントデコードする。`%21`→`!`、`%20`→スペース等。
fn decode_segment(seg: &str) -> String {
    urlencoding::decode(seg)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| seg.to_string())
}

/// `scheme://` を除いた URL ボディを物理パスへ復元する。
/// `physical_to_url_body()`（display.rs）の逆変換。各セグメントを percent-decode する。
/// - `/C:/Users/My%20Docs` → `C:\Users\My Docs`（ドライブ/ローカル形式）
/// - `server/share/folder` → `\\server\share\folder`（UNC authority 形式）
fn url_body_to_physical(body: &str) -> std::path::PathBuf {
    if let Some(rest) = body.strip_prefix('/') {
        let decoded = rest
            .split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("\\");
        std::path::PathBuf::from(decoded)
    } else {
        let decoded = body
            .split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("\\");
        std::path::PathBuf::from(format!(r"\\{}", decoded))
    }
}

/// dropbox.com の URL のうち **NextFiler がブラウズできる場所**を表すものだけを受け、
/// その格納形（クエリを落とし、綴りを 1 通りへ揃えた URL）を返す（#1800）。
///
/// | 入力 | 戻り値 |
/// | --- | --- |
/// | `…/home`・`…/home/`・ホストのみ（`https://www.dropbox.com[/]`） | ルート（`…/home`） |
/// | `…/home/{パス}` | 正規化した URL |
/// | 共有リンク（`/scl/fi/…` `/scl/fo/…` `/s/…`）・その他のページ | `None` |
///
/// # `https://www.dropbox.com/` を無条件に受けてはいけない
///
/// 以前は前方一致だけで受けていた。FS 側の
/// [`url_to_api_path`](crate::infrastructure::dropbox_filesystem::models::url_to_api_path) は
/// `/home` を剥がせないと**空文字列＝ Dropbox API のルート指定**を返していたので、共有リンクを
/// 貼るとエラーも警告も出ずに**アカウントのルートの中身**が一覧に出た。
///
/// **実機で測った修正前の挙動**（PR #1803 の対照ビルド）: `…/scl/fi/…` も `…/scl/fo/…` も、
/// アカウントのルートを開いたのと**区別が付かない**——一覧は 17 件のルート、パンくずは
/// 「クラウドドライブ > Dropbox」、タブ名も「Dropbox」になり、警告は一切出ない。つまり
/// 利用者からは「共有リンクの中身が開けた」ようにしか見えない。子も全部ルートを指し、
/// ルート判定（#1164）も外れて転送元ガードを素通りした。
///
/// 共有リンクを**解決して**開くには `sharing/get_shared_link_metadata` 等の別経路が要る
/// （OneDrive の `list_sharing_url` に相当するもの）。他人のアカウントの共有リンクには自分の
/// パスが無いので、その場合はどのみちここで `None` になる。
///
/// # ルートの綴りをここで 1 つへ潰す
///
/// `…/home/`（末尾スラッシュ）とホストのみの URL は「ルートを指しているのに `…/home` と
/// 一致しない」値で、値として読む側が軒並み外れる——API パスが `/`（Dropbox はルートを空文字列
/// でしか受けない）、`file_name()` が `"home"`、`is_root_location()` が偽。読む側を個別に直すと
/// 入口の数だけ取りこぼしが再発するので、#1788 のクエリ落としと同じく**格納時に 1 点で**潰す。
fn dropbox_location_url(s: &str) -> Option<String> {
    // クエリ（`?role=…` / `?preview=…`）は場所を表さないので先に落とす（#1788）。
    let rest = strip_dropbox_query(s).strip_prefix(super::DROPBOX_HOST_URL)?;
    // ホストのみ（`https://www.dropbox.com` / 同 `/`）はルートの別綴り。
    if rest.is_empty() || rest == "/" {
        return Some(super::DROPBOX_HOME_URL.to_string());
    }
    let after_home = rest.strip_prefix("/home")?;
    // `/homework/…` のような**「`/home` の隣」**を弾く。ここに境界が無いと、前置を剥がした
    // 残り（`work/…`）が先頭スラッシュを欠いた API パスとして送られる。
    if !after_home.is_empty() && !after_home.starts_with('/') {
        return None;
    }
    let item = after_home.trim_end_matches('/');
    if item.is_empty() {
        return Some(super::DROPBOX_HOME_URL.to_string());
    }
    // SharePoint / OneDrive と同じく decode→encode の冪等変換を通し、綴りを 1 通りへ
    // 揃える（#1779）。
    //
    // **アドレスバーの表示は復号済み**（`url_normalizer::decode_https_url_path_for_display`）で、
    // 無変更の Enter はその復号形を打ち直すのと同じ経路を通る。ここで正規化しないと
    // `Dropbox { "…/My Work" }` という**別の値**になり、タブ合流（#1712）・履歴の
    // 重複排除・現在パスとの一致判定が揃って外れる。表示と入力は対で塞ぐ。
    Some(url_normalizer::normalize_https_url_for_input(&format!(
        "{}{}",
        super::DROPBOX_HOME_URL,
        item
    )))
}

/// Dropbox URL からクエリ（`?role=…` / `?preview=…`）を落とす（#1788）。
///
/// クエリは Dropbox Web UI の表示切り替えであって**場所を表さない**。保持すると名前の一部
/// として読まれ、`file_name()` が `Work?role=personal`、API パスが `/Work?role=personal`、
/// `join()` がクエリの後ろへ子を付け、`…/home?role=…` がルートと判定されなくなる。
/// ブラウザーで開く URL（`file_preview_url`）も `?` が 2 個ある形に壊れる。
///
/// **格納時に 1 点で落とす**のは、名前を読む側（`file_name` / `url_to_api_path` /
/// `is_root_location` / `join` / `file_preview_url`）を個別に直すと入口の数だけ取りこぼしが
/// 再発するため。`VirtualPath::Dropbox` は「クエリを持たない」を不変条件にする。構築点は
/// この `from_string` と `scheme_registry` のルート（`DROPBOX_HOME` そのもの）だけで、
/// 永続化された値も読み込み時にここを通るので自己修復する。
///
/// # 落としても打ち直しは壊れない
///
/// #1779 が「クエリを落とすと表示値の打ち直しが別の場所を指す」としたのは、**表示側だけ**
/// 落とす非対称な形のこと。格納時に落とせば、表示を組む
/// [`decode_https_url_path_for_display`](super::url_normalizer::decode_https_url_path_for_display)
/// が見る URL に最初からクエリが無く、その綴りを打ち直しても同じ値へ戻る。
///
/// # 保持する必要が無いことの根拠
///
/// - Dropbox API に渡るのは `path` だけで、クエリの居場所が無い。personal / work スペースの
///   切り替えは `Dropbox-API-Path-Root` ヘッダーの仕事だが、これは実装していない——つまり
///   `?role=` は原理的に尊重できない。
/// - 一覧の子項目 URL は `path_display_to_url` が組むのでクエリを持たない。クエリが生き延びる
///   のは貼り付けた当の 1 件だけで、そこだけが壊れていた。
///
/// # 最初の生の `?` で切ってよい理由
///
/// 名前の中の `?` は格納形でも表示形でも `%3F` のまま残る（#1779 / PR #1792 レビュー P2）。
/// **裸の `?` は必ずクエリ境界**であり、`normalize_https_url_for_input` も同じ切り方をする。
fn strip_dropbox_query(s: &str) -> &str {
    match s.find('?') {
        Some(pos) => &s[..pos],
        None => s,
    }
}

fn is_onedrive_url(s: &str) -> bool {
    if !s.starts_with("https://") {
        return false;
    }
    // Consumer OneDrive
    if s.contains("onedrive.live.com") {
        return true;
    }
    // 個人用 OneDrive 短縮共有リンク（例: https://1drv.ms/f/c/...）
    if s.contains("1drv.ms") {
        return true;
    }
    // OneDrive for Business: -my.sharepoint.com かつ /sites/ や /teams/ を含まないもの
    // （/personal/ パスも含むが、ルートURLも OneDrive として扱う）
    s.contains("-my.sharepoint.com") && !s.contains("/sites/") && !s.contains("/teams/")
}

fn is_sharepoint_url(s: &str) -> bool {
    s.starts_with("https://") && s.contains(".sharepoint.com")
}

/// https:// SharePoint URL を VirtualPath::SharePoint に変換する
fn parse_sharepoint_from_https(url_str: &str) -> VirtualPath {
    if let Some((site_url, library, item_segments)) =
        VirtualPath::parse_sharepoint_url_parts(url_str)
    {
        if library.is_empty() {
            return VirtualPath::SharePoint {
                url: url_str.to_string(),
            };
        }
        VirtualPath::SharePoint {
            url: VirtualPath::build_sharepoint_url(&site_url, &library, &item_segments),
        }
    } else {
        VirtualPath::SharePoint {
            url: url_str.to_string(),
        }
    }
}
