use super::{RemoteFamily, VirtualPath, remote_scheme_name};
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
///
/// URL 型のパス（SFTP / FTP / WebDAV / S3）へ名前を 1 つ継ぎ足す側（#1377 のパス補完）も、
/// 表示形の書き出しと同じ規則で符号化するためにこれを使う。
pub fn encode_segment(seg: &str) -> String {
    urlencoding::encode(seg).into_owned()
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
            Self::PCloud { segments } => {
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
                format!("pcloud://{}", parts.join("/"))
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
                // user@ 省略時（ユーザー名を書かない入口。匿名を意味しない）は `@` を出さない。FTP / WebDAV の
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
                let scheme = remote_scheme_name(RemoteFamily::Ftp, *secure);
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
                let scheme = remote_scheme_name(RemoteFamily::WebDav, *secure);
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
                let scheme = remote_scheme_name(RemoteFamily::S3, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // WebDAV と同じくセグメントをパーセントエンコードする。scheme は secure で
                // 分岐し、S3 と同じく**短い `seafile://` が HTTPS**、平文 HTTP が `seafilehttp://`。
                // user（メールアドレス）の `@` は生のまま書く——parser が最後の `@` で分けるので往復する。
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
                let scheme = remote_scheme_name(RemoteFamily::Seafile, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::Mega { user, path } => {
                // 正規 URL は `mega://<ログイン名>/<h>/<h>`。ホスト・ポートは無く、authority
                // 全体がログイン名（`@` は生のまま書く。parser が authority を丸ごとログイン名に
                // するので往復する）。区間はノードハンドル（base64url）なので符号化しても
                // 変わらないが、他の接続型と揃えて区間エンコードを通す。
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
                let scheme = remote_scheme_name(RemoteFamily::Mega, true);
                format!("{}://{}{}", scheme, user, encoded_path)
            }
            Self::Wpd { device, path } => {
                // デバイス名もセグメントとして符号化する（空白・日本語・括弧を含みうる）。
                // パスは WebDAV / Seafile と同じくセグメントごとにエンコードする。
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
                format!("wpd://{}{}", encode_segment(device), encoded_path)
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
                if let Some(date) = query.modified_before {
                    url.push_str(&format!(
                        "&modified_before={}",
                        super::search_query::format_date(date)
                    ));
                }
                if let Some(size) = &query.size {
                    url.push_str(&format!("&size={}", urlencoding::encode(&size.as_value())));
                }
                // メタデータ条件（#2572）。
                query.metadata.write_query(&mut url);
                // 属性（#1356）はタグと同じく群ごとに同じキーを繰り返す。
                for group in &query.attributes {
                    let value = group
                        .iter()
                        .map(super::FileAttribute::as_str)
                        .collect::<Vec<_>>()
                        .join(",");
                    url.push_str(&format!("&attr={}", urlencoding::encode(&value)));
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
                // 複数フォルダー基点（#1400）は要素ごとに同じキーを繰り返す（タグと同じ形）。
                for root in &query.roots {
                    url.push_str(&format!("&in={}", urlencoding::encode(root)));
                }
                if !query.exclude.is_empty() {
                    url.push_str(&format!("&exclude={}", urlencoding::encode(&query.exclude)));
                }
                if query.flatten {
                    url.push_str("&flatten=1");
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
                    "sync://" => Some("Synced folders"),
                    "wsl://" => Some("WSL"),
                    "devices://" => Some("Devices"),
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
            Self::PCloud { segments } => {
                let names: Vec<&str> = segments.iter().map(|(_, name)| name.as_str()).collect();
                let joined = names.join("/");
                if joined.is_empty() {
                    "pCloud".to_string()
                } else {
                    joined
                }
            }
            // SharePoint / OneDrive も Dropbox と**同じ関数**で復号する（#1793）。
            //
            // 以前はここだけ [`url::Url`] で組み直しており、2 つの欠陥を持っていた。
            //
            // 1. 復号が素通しで、名前の中の `%` / `/` / `?` を裸にしていた。読み手
            //    （`normalize_https_url_for_input`）はこの 3 文字を構造の区切りとして読むので、
            //    **表示値を打ち直すと別の場所を指す**（`What%3Fnext` → `next` がクエリ /
            //    `a%2541b` → `aAb` / `a%2Fb` → 階層が 1 段増える）。`path_segments()` は `%2F`
            //    でセグメントを割らないが、**割らないだけで復号は裸にする**ので `/` も対象。
            // 2. `url::Url` で組み直すと**クエリが落ちる**。共有リンク（`/:f:/s/…?e=…`・
            //    `1drv.ms/f/s!…?e=…`）はトークンをクエリに持つため、表示値の打ち直しで
            //    トークンごと失われていた。
            //
            // ホストの小文字化・`..` の解決・空セグメントの畳み込みという `url::Url` 由来の
            // 暗黙の書き換えもここで消える。格納値（`from_string` が決める綴り）と表示を
            // 1 対 1 にするのが目的なので、表示側だけが勝手に整えてはいけない。
            Self::SharePoint { url } | Self::OneDrive { url } => {
                // 共有リンク（`/:f:/s/…`・`1drv.ms/…`）だけは**何も変換せず生のまま出す**
                // （PR #1797 レビュー P2）。`from_string` はこれらを
                // `normalize_https_url_for_input` に通さず**貼られた綴りのまま格納する**
                // （通すと `:f:` が `%3Af%3A` に壊れて共有リンクと判別できなくなる）。
                // 入力側が恒等写像なのだから、対になる表示側も恒等写像でなければ往復しない
                // ——3 文字を戻すだけでは足りず、`A%23B` が `A#B` として表示され、打ち直すと
                // 別の値になる（さらに URL として読み直すと `#` がフラグメント境界になり
                // `?e=` トークンがクエリでなくなる）。
                //
                // 復号で失うものも無い。共有リンクの末尾は不透明なトークン（`Ec12345`）で、
                // 人間可読なフォルダー名ではないため、読みやすさの目的がそもそも無い。
                // 判定は `parent()` / `normalize()` と同じ合流点の述語 1 本（#1796）。
                if self.is_opaque_sharing_location() {
                    return url.clone();
                }
                super::url_normalizer::decode_https_url_path_for_display(url)
            }
            // Dropbox も SharePoint / OneDrive と同じく**セグメントを復号して**表示する（#1779）。
            // 符号化のまま出すと同じ場所の綴りが 2 通りになる——`file_name()` は復号済みの名前を
            // 返すので、パンくずが `My Work` でアドレスバーだけ `My%20Work` になっていた。
            // 日本語のフォルダーはほぼ全部が `%E6%…` として出る。
            //
            // 共有リンク（`…/scl/fo/…?rlkey=…`）だけは SharePoint / OneDrive と同じく
            // **何も変換せず生のまま出す**（#1806）。`from_string` が貼られた綴りのまま
            // 格納する以上、対になる表示側も恒等写像でなければ往復しない——復号は
            // `A%23B` を `A#B` にし、打ち直すと `#` がフラグメント境界になって `rlkey`
            // ごとクエリでなくなる。判定は `parent()` と同じ合流点の述語 1 本。
            Self::Dropbox { url } if self.is_opaque_sharing_location() => url.clone(),
            Self::Dropbox { url } => super::url_normalizer::decode_https_url_path_for_display(url),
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
                let scheme = remote_scheme_name(RemoteFamily::Ftp, *secure);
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
                let scheme = remote_scheme_name(RemoteFamily::WebDav, *secure);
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
                let scheme = remote_scheme_name(RemoteFamily::S3, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // Seafile も path（`/repo_id/パス`）はデコード済みのためそのまま表示する。
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let scheme = remote_scheme_name(RemoteFamily::Seafile, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // MEGA も path（`/<h>/<h>`）はデコード済みのためそのまま表示する。
            Self::Mega { user, path } => {
                let scheme = remote_scheme_name(RemoteFamily::Mega, true);
                format!("{}://{}{}", scheme, user, path)
            }
            // WPD も path はデコード済みのためそのまま表示する（デバイス名も生のまま）。
            Self::Wpd { device, path } => format!("wpd://{}{}", device, path),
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
