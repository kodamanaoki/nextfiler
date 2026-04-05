use log::debug;
use std::path::{Component, Path, PathBuf};

/// 仮想パスを表す列挙型
/// 物理ファイルシステムのパスと、圧縮ファイル内のパスを統一的に扱う
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualPath {
    /// 通常の物理ファイルシステム上のパス
    Physical(PathBuf),
    /// 圧縮ファイル内のパス
    /// archive_path: 圧縮ファイルの物理パス
    /// internal_path: 圧縮ファイル内の相対パス
    Archive {
        archive_path: PathBuf,
        internal_path: PathBuf,
    },
    /// シェルネームスペース（仮想フォルダ）
    Shell(String),
    /// SharePoint Online のパス
    /// url は RFC 3986 準拠のパーセントエンコード済み https:// URL
    /// 例: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
    SharePoint { url: String },
    /// OneDrive のパス（Consumer / Business 共通、デコード済み）
    /// Consumer 例: "https://onedrive.live.com/Documents/folder"
    /// Business 例: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
    OneDrive { url: String },
}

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
        if Self::is_shell_parsing_name(path_str) {
            debug!("[VirtualPath::from_string] → Shell");
            Self::Shell(path_str.to_string())
        } else if Self::is_onedrive_url(path_str) {
            debug!("[VirtualPath::from_string] → OneDrive branch");
            // 共有リンク（/:f:/g/ 等）は正規化をスキップしてそのまま格納する
            // normalize_https_url_for_input が `:f:` → `%3Af%3A` に壊し is_sharing_url が検出不能になるのを防ぐ
            if Self::is_sharepoint_sharing_url(path_str) {
                debug!("[VirtualPath::from_string] → OneDrive sharing link (skip normalize)");
                return Self::OneDrive {
                    url: path_str.to_string(),
                };
            }
            // ポータルURLの ?id= クエリパラメータを正規のパスに変換する
            // 例: "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
            //     → "https://tenant-my.sharepoint.com/personal/user/Documents/Folder1"
            // まずパスセグメントを正規化（decode→encode の冪等変換）してからクエリを解決する
            let normalized = Self::normalize_https_url_for_input(path_str);
            debug!(
                "[VirtualPath::from_string] normalized (OneDrive): {:?}",
                normalized
            );
            let url = Self::resolve_onedrive_id_query(&normalized).unwrap_or(normalized);
            debug!("[VirtualPath::from_string] stored OneDrive url: {:?}", url);
            Self::OneDrive { url }
        } else if Self::is_sharepoint_url(path_str) {
            if Self::is_sharepoint_sharing_url(path_str) {
                // 共有リンク（/:f:/s/ 等）は正規化をスキップしてそのまま格納する
                // ?e=xxx のクエリ文字列も保持する
                debug!("[VirtualPath::from_string] → SharePoint sharing link (skip normalize)");
                Self::SharePoint {
                    url: path_str.to_string(),
                }
            } else {
                debug!("[VirtualPath::from_string] → SharePoint branch");
                let normalized = Self::normalize_https_url_for_input(path_str);
                debug!(
                    "[VirtualPath::from_string] normalized (SharePoint): {:?}",
                    normalized
                );
                let result = Self::parse_sharepoint_from_https(&normalized);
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
            Self::Physical(PathBuf::from(normalized))
        } else {
            debug!("[VirtualPath::from_string] → Physical");
            Self::Physical(PathBuf::from(path_str))
        }
    }

    /// 物理パスから生成
    pub fn from_physical(path: PathBuf) -> Self {
        Self::Physical(path)
    }

    /// 圧縮ファイル内パスを生成
    pub fn from_archive(archive_path: PathBuf, internal_path: PathBuf) -> Self {
        Self::Archive {
            archive_path,
            internal_path,
        }
    }

    /// シェルパスを生成
    pub fn from_shell(parsing_name: String) -> Self {
        Self::Shell(parsing_name)
    }

    /// 文字列化されたパスを取得（内部表示用）
    /// 圧縮ファイル内のパスは "path/to/archive.zip/internal/path" のように連結される
    /// SharePoint / OneDrive の URL はパーセントエンコード済み形式で返す
    pub fn display_path(&self) -> String {
        match self {
            Self::Physical(p) => p.to_string_lossy().to_string(),
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                let archive_str = archive_path.to_string_lossy();
                let internal_str = internal_path.to_string_lossy();
                if internal_str.is_empty() {
                    archive_str.to_string()
                } else {
                    // Windowsのセパレータを使用
                    format!("{}\\{}", archive_str, internal_str)
                }
            }
            Self::Shell(s) => s.clone(),
            Self::SharePoint { url } => url.clone(),
            Self::OneDrive { url } => url.clone(),
        }
    }

    /// アドレスバー表示用のパス文字列を返す。
    /// SharePoint / OneDrive URL のパスセグメントをデコードして人が読みやすい形式にする。
    /// 例: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents"
    ///    → "https://tenant.sharepoint.com/sites/Team/Shared Documents"
    pub fn address_bar_path(&self) -> String {
        match self {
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
            _ => self.display_path(),
        }
    }

    /// 親パスを取得
    pub fn parent(&self) -> Option<Self> {
        match self {
            Self::Physical(p) => {
                if let Some(parent) = p.parent() {
                    Some(Self::Physical(parent.to_path_buf()))
                } else if p.is_absolute() && p.components().next().is_some() {
                    // ドライブ直下（C:\ 等）の親は「PC」
                    Some(Self::Shell(
                        "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string(),
                    ))
                } else {
                    None
                }
            }
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                let internal_str = internal_path.to_string_lossy();
                if internal_str.is_empty() || internal_str == "." {
                    // ルート（圧縮ファイル自体）の親は、圧縮ファイルのあるディレクトリ（物理パス）
                    archive_path
                        .parent()
                        .map(|p| Self::Physical(p.to_path_buf()))
                } else {
                    // 圧縮ファイル内の親へ移動
                    let parent_internal = internal_path.parent().map(|p| p.to_path_buf());
                    match parent_internal {
                        Some(p) if p.as_os_str().is_empty() => {
                            // 圧縮ファイルのルートへ
                            Some(Self::Archive {
                                archive_path: archive_path.clone(),
                                internal_path: PathBuf::new(),
                            })
                        }
                        Some(p) => Some(Self::Archive {
                            archive_path: archive_path.clone(),
                            internal_path: p,
                        }),
                        None => {
                            // 内部パスが空でないのに親がない場合はルートへ（通常ここには来ないはずだが）
                            Some(Self::Archive {
                                archive_path: archive_path.clone(),
                                internal_path: PathBuf::new(),
                            })
                        }
                    }
                }
            }
            Self::Shell(s) => {
                // Shellパスの階層（バックスラッシュ区切り）がある場合に親を返す
                if let Some(pos) = s.rfind('\\') {
                    if pos > 0 {
                        Some(Self::Shell(s[..pos].to_string()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Self::SharePoint { url } => {
                let (site_url, library, item_path) = Self::parse_sharepoint_url_parts(url)?;
                if item_path.is_empty() {
                    // ライブラリルートからは上に行けない
                    None
                } else if let Some(pos) = item_path.rfind('/') {
                    let parent_item = &item_path[..pos];
                    Some(Self::SharePoint {
                        url: Self::build_sharepoint_url(&site_url, &library, parent_item),
                    })
                } else {
                    // item_path がシングルセグメント → ライブラリルートへ
                    Some(Self::SharePoint {
                        url: Self::build_sharepoint_url(&site_url, &library, ""),
                    })
                }
            }
            Self::OneDrive { url } => {
                let parsed = url::Url::parse(url).ok()?;
                let host = parsed.host_str()?.to_string();
                let segments: Vec<String> = parsed
                    .path_segments()?
                    .map(|s| {
                        urlencoding::decode(s)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| s.to_string())
                    })
                    .filter(|s| !s.is_empty())
                    .collect();

                if host.contains("-my.sharepoint.com") {
                    // Business: /personal/{username}/{item...}
                    // segments[0]="personal", segments[1]=username, segments[2..]=item_path
                    // ルートは segments.len() <= 3（Documents フォルダまで）
                    if segments.len() <= 3 {
                        None
                    } else {
                        // デコード済みセグメントを再エンコードして URL を構築する。
                        // デコード後の値をそのまま使うと `#` や `?` が URL 構造文字として
                        // 誤解釈されるため、セグメント単位でパーセントエンコードする。
                        let parent_path = segments[..segments.len() - 1]
                            .iter()
                            .map(|s| urlencoding::encode(s).into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        Some(Self::OneDrive {
                            url: format!("https://{}/{}", host, parent_path),
                        })
                    }
                } else {
                    // Consumer: /Documents/folder/...
                    // ルートは segments.len() <= 1
                    if segments.len() <= 1 {
                        None
                    } else {
                        // デコード済みセグメントを再エンコードして URL を構築する。
                        let parent_path = segments[..segments.len() - 1]
                            .iter()
                            .map(|s| urlencoding::encode(s).into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        Some(Self::OneDrive {
                            url: format!("https://{}/{}", host, parent_path),
                        })
                    }
                }
            }
        }
    }

    /// 子パスを結合
    pub fn join(&self, child: &str) -> Self {
        match self {
            Self::Physical(p) => Self::Physical(p.join(child)),
            Self::Archive {
                archive_path,
                internal_path,
            } => Self::Archive {
                archive_path: archive_path.clone(),
                internal_path: internal_path.join(child),
            },
            Self::Shell(s) => {
                // Combining strings directly is generally unsafe for Shell parsing names, unless appropriately constructed.
                // Assuming child is a parsing name relative to the current shell item.
                Self::Shell(format!("{}\\{}", s, child))
            }
            Self::SharePoint { url } => Self::SharePoint {
                // SharePoint / OneDrive URL はセグメントがパーセントエンコードされた形で格納されるため、
                // 子名（デコード済みのファイル名）を encode してから連結する。
                url: format!(
                    "{}/{}",
                    url.trim_end_matches('/'),
                    urlencoding::encode(child)
                ),
            },
            Self::OneDrive { url } => Self::OneDrive {
                url: format!(
                    "{}/{}",
                    url.trim_end_matches('/'),
                    urlencoding::encode(child)
                ),
            },
        }
    }

    /// ファイル名（ディレクトリ名）を取得
    pub fn file_name(&self) -> Option<String> {
        match self {
            Self::Physical(p) => p.file_name().map(|s| s.to_string_lossy().to_string()),
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                if internal_path.as_os_str().is_empty() {
                    // ルート（圧縮ファイル自体）の親は、圧縮ファイルのあるディレクトリ（物理パス）
                    // 圧縮ファイル名（xxx.zip）を返す
                    archive_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                } else {
                    internal_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                }
            }
            Self::Shell(s) => {
                // 簡易的に最後のバックスラッシュ以降をファイル名（表示名）として扱う
                // 正確にはCOMが必要
                s.rsplit('\\').next().map(|n| n.to_string())
            }
            Self::SharePoint { url } | Self::OneDrive { url } => {
                url.trim_end_matches('/').rsplit('/').next().map(|s| {
                    // SharePoint / OneDrive URL のセグメントはパーセントエンコードされているため、
                    // 表示用に URL デコードして返す（例: "Shared%20Documents" → "Shared Documents"）。
                    urlencoding::decode(s)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| s.to_string())
                })
            }
        }
    }

    /// 圧縮ファイル内かどうか
    pub fn is_in_archive(&self) -> bool {
        matches!(self, Self::Archive { .. })
    }

    /// Shell関連かどうか
    pub fn is_shell(&self) -> bool {
        matches!(self, Self::Shell(_))
    }

    /// SharePoint関連かどうか
    pub fn is_sharepoint(&self) -> bool {
        matches!(self, Self::SharePoint { .. })
    }

    /// OneDrive関連かどうか
    pub fn is_onedrive(&self) -> bool {
        matches!(self, Self::OneDrive { .. })
    }

    /// SMB/UNCパス（\\server\share 形式）かどうかを返す
    pub fn is_smb(&self) -> bool {
        match self {
            VirtualPath::Physical(p) => {
                use std::path::{Component, Prefix};
                matches!(
                    p.components().next(),
                    Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _))
                )
            }
            _ => false,
        }
    }

    /// 物理パスとして取得できる場合は取得
    pub fn as_physical_path(&self) -> Option<&PathBuf> {
        match self {
            VirtualPath::Physical(p) => Some(p),
            VirtualPath::Archive { .. } => None,
            VirtualPath::Shell(_) => None,
            VirtualPath::SharePoint { .. } => None,
            VirtualPath::OneDrive { .. } => None,
        }
    }

    pub fn to_path_buf(&self) -> PathBuf {
        match self {
            VirtualPath::Physical(p) => p.clone(),
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                // This is a lossy conversion if treated as a physical path.
                // For display or some APIs, we might want the full path string.
                // But for FileSystem operations expecting a physical path, this is dangerous.
                // However, to satisfy compilation where PathBuf is expected (e.g. logging, simple display),
                // we can return a constructed path.
                let mut p = archive_path.clone();
                p.push(internal_path);
                p
            }
            VirtualPath::Shell(s) => PathBuf::from(s),
            VirtualPath::SharePoint { .. } => PathBuf::from(self.display_path()),
            VirtualPath::OneDrive { .. } => PathBuf::from(self.display_path()),
        }
    }

    pub fn to_string_lossy(&self) -> String {
        self.display_path()
    }

    /// パスを正規化して新しいインスタンスを返す
    /// - `.` (カレントディレクトリ) の削除
    /// - `..` (親ディレクトリ) の解決
    pub fn normalize(&self) -> Self {
        match self {
            Self::Physical(p) => Self::Physical(normalize_path_buf(p)),
            Self::Archive {
                archive_path,
                internal_path,
            } => Self::Archive {
                archive_path: normalize_path_buf(archive_path),
                internal_path: normalize_path_buf(internal_path),
            },
            Self::Shell(s) => Self::Shell(s.clone()),
            Self::SharePoint { url } => {
                // 共有リンク（/:f:/s/ 等）は normalize をスキップする
                // parse_sharepoint_url_parts が `:f:` をライブラリ名として誤解釈し、
                // build_sharepoint_url がクエリ文字列を消去するのを防ぐ
                if Self::is_sharepoint_sharing_url(url) {
                    return self.clone();
                }
                if let Some((site_url, library, item_path)) = Self::parse_sharepoint_url_parts(url)
                {
                    Self::SharePoint {
                        url: Self::build_sharepoint_url(
                            &site_url,
                            &library,
                            &normalize_url_path(&item_path),
                        ),
                    }
                } else {
                    self.clone()
                }
            }
            Self::OneDrive { url } => {
                // 共有リンク（/:f:/g/ 等）は normalize をスキップする
                // normalize が `:f:` → `%3Af%3A` に壊し、かつ ?e=xxx を消去するのを防ぐ
                if Self::is_sharepoint_sharing_url(url) {
                    return self.clone();
                }
                if let Ok(parsed) = url::Url::parse(url) {
                    let host = match parsed.host_str() {
                        Some(h) => h.to_string(),
                        None => return self.clone(),
                    };
                    // パスセグメントをデコードして正規化（`.` / `..` 解決）した後、
                    // 再度エンコードして URL を組み立てる。
                    // デコードした値をそのまま URL に埋め込むと `#` や `?` など
                    // URL 構造文字が誤解釈されるため、セグメント単位でエンコードする。
                    let path_segs: Vec<String> = parsed
                        .path_segments()
                        .map(|segs| {
                            segs.map(|s| {
                                urlencoding::decode(s)
                                    .map(|c| c.into_owned())
                                    .unwrap_or_else(|_| s.to_string())
                            })
                            .filter(|s| !s.is_empty())
                            .collect()
                        })
                        .unwrap_or_default();
                    let normalized_decoded = normalize_url_path(&path_segs.join("/"));
                    let normalized_encoded = normalized_decoded
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .map(|s| urlencoding::encode(s).into_owned())
                        .collect::<Vec<_>>()
                        .join("/");
                    if normalized_encoded.is_empty() {
                        Self::OneDrive {
                            url: format!("https://{}", host),
                        }
                    } else {
                        Self::OneDrive {
                            url: format!("https://{}/{}", host, normalized_encoded),
                        }
                    }
                } else {
                    self.clone()
                }
            }
        }
    }

    /// ユーザー入力の https:// URL を正規化する。
    /// エンコード済み・未エンコードのどちらの入力も受け入れ、
    /// 各パスセグメントをデコードしてから再エンコードする（冪等性を保つ）。
    /// クエリ文字列 (? 以降) はそのまま保持する。
    /// `#` はパス内のフォルダ名の一部として扱い、`%23` にエンコードする。
    fn normalize_https_url_for_input(url_str: &str) -> String {
        let rest = match url_str.strip_prefix("https://") {
            Some(r) => r,
            None => return url_str.to_string(),
        };
        // host と path_and_rest を分離（最初の '/' で区切る）
        let (host, path_and_rest) = if let Some(pos) = rest.find('/') {
            (&rest[..pos], &rest[pos..])
        } else {
            // パスなし（ホストのみ）
            return url_str.to_string();
        };
        // path と query を分離（`#` はパスの一部として扱い分割しない）
        let (path_str, query) = if let Some(pos) = path_and_rest.find('?') {
            (&path_and_rest[..pos], &path_and_rest[pos..])
        } else {
            (path_and_rest, "")
        };
        // パスセグメントをデコードして再エンコード（decode→encode で冪等になる）
        let encoded_path = path_str
            .split('/')
            .map(|seg| {
                if seg.is_empty() {
                    String::new()
                } else {
                    let decoded = urlencoding::decode(seg)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| seg.to_string());
                    urlencoding::encode(&decoded).into_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        format!("https://{}{}{}", host, encoded_path, query)
    }

    /// OneDrive/SharePoint ポータルURLの `?id=` / `?viewid=` クエリパラメータを解決して正規のURLを返す。
    ///
    /// onedrive.live.com の場合:
    ///   `viewid` パラメータは Graph API のアイテム ID であるため、
    ///   `https://onedrive.live.com/items/{viewid}` 形式の URL を返す。
    ///   `viewid` がない場合は `id` パラメータからパスを構築する（フォールバック）。
    ///
    /// その他の OneDrive/SharePoint URL:
    ///   `id` パラメータのサーバー相対パスからパス形式 URL を構築する。
    ///   例: "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
    ///       → Some("https://tenant-my.sharepoint.com/personal/user/Documents/Folder1")
    ///
    /// `id` / `viewid` パラメータがない場合は None を返す。
    fn resolve_onedrive_id_query(url_str: &str) -> Option<String> {
        let parsed = url::Url::parse(url_str).ok()?;
        let host = parsed.host_str()?;

        // onedrive.live.com: viewid はアイテム ID → items/{id} 形式で格納する
        if host == "onedrive.live.com" {
            let viewid = parsed
                .query_pairs()
                .find(|(k, _)| k == "viewid")
                .map(|(_, v)| v.into_owned());
            if let Some(vid) = viewid.filter(|v| !v.is_empty()) {
                return Some(format!("https://onedrive.live.com/items/{}", vid));
            }
        }

        // それ以外: id パラメータからパスを構築する
        // query_pairs() は自動的にパーセントデコードする
        let id_value = parsed
            .query_pairs()
            .find(|(k, _)| k == "id")
            .map(|(_, v)| v.into_owned())?;
        // デコードされたパスをセグメント単位で再エンコードして URL を組み立てる。
        // デコードされた値をそのまま URL に埋め込むと、フォルダ名中の `#` や `?`
        // などが URL 構造文字として誤解釈される（例: `#` → フラグメント区切り）。
        let encoded_path = id_value
            .trim_start_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| urlencoding::encode(s).into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if encoded_path.is_empty() {
            Some(format!("https://{}", host))
        } else {
            Some(format!("https://{}/{}", host, encoded_path))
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

    /// SharePoint / OneDrive 共有リンクかどうかを判定する。
    /// - SharePoint: /:X:/s/ または /:X:/g/ のパスセグメントを含む
    /// - 個人用 OneDrive 短縮リンク: 1drv.ms ドメイン
    pub fn is_sharepoint_sharing_url(s: &str) -> bool {
        if s.contains("1drv.ms") {
            return true;
        }
        s.contains("/:") && (s.contains(":/s/") || s.contains(":/g/"))
    }

    /// https:// URL を (site_url_without_scheme, library_name, item_path) に分割する
    /// - site_url: "contoso.sharepoint.com/sites/Team"
    /// - library_name: "Shared Documents" (URLデコード済み)
    /// - item_path: "Reports/Q1.xlsx" (URLデコード済み、"/" 区切り)
    pub fn parse_sharepoint_url_parts(url: &str) -> Option<(String, String, String)> {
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
            let item_path = if path_segs.len() > 3 {
                path_segs[3..].join("/")
            } else {
                String::new()
            };
            Some((site_url, library, item_path))
        } else if !path_segs.is_empty() {
            let library = path_segs[0].clone();
            let item_path = if path_segs.len() > 1 {
                path_segs[1..].join("/")
            } else {
                String::new()
            };
            Some((host, library, item_path))
        } else {
            None
        }
    }

    /// (site_url_without_scheme, library, item_path) から https:// URL を組み立てる。
    /// library と item_path のセグメントはパーセントエンコードされた形で格納する。
    /// - site_url: "host/sites/name" 形式（ホストと構造パスのみ、エンコード不要）
    /// - library: デコード済みライブラリ名（エンコードして格納）
    /// - item_path: デコード済みアイテムパス（"/" 区切り、各セグメントをエンコードして格納）
    pub fn build_sharepoint_url(site_url: &str, library: &str, item_path: &str) -> String {
        let encoded_library = urlencoding::encode(library).into_owned();
        if item_path.is_empty() {
            format!("https://{}/{}", site_url, encoded_library)
        } else {
            let encoded_path = item_path
                .split('/')
                .map(|s| urlencoding::encode(s).into_owned())
                .collect::<Vec<_>>()
                .join("/");
            format!("https://{}/{}/{}", site_url, encoded_library, encoded_path)
        }
    }

    /// https:// SharePoint URL を VirtualPath::SharePoint に変換する
    fn parse_sharepoint_from_https(url_str: &str) -> Self {
        if let Some((site_url, library, item_path)) = Self::parse_sharepoint_url_parts(url_str) {
            if library.is_empty() {
                return Self::SharePoint {
                    url: url_str.to_string(),
                };
            }
            Self::SharePoint {
                url: Self::build_sharepoint_url(&site_url, &library, &item_path),
            }
        } else {
            Self::SharePoint {
                url: url_str.to_string(),
            }
        }
    }
}

/// SharePoint URL の item_path 部分を正規化するヘルパー関数 ("." と ".." を解決)
fn normalize_url_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    segments.join("/")
}

/// PathBuf を正規化するヘルパー関数
pub fn normalize_path_buf(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_display_path() {
        let physical = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
        assert_eq!(physical.display_path(), "C:\\foo\\bar");

        let archive = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("images\\pic.jpg"),
        };
        assert_eq!(archive.display_path(), "C:\\data.zip\\images\\pic.jpg");

        let archive_root = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from(""),
        };
        assert_eq!(archive_root.display_path(), "C:\\data.zip");
    }

    #[test]
    fn test_parent() {
        // Physical path parent
        let p1 = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
        let parent1 = p1.parent();
        assert_eq!(
            parent1,
            Some(VirtualPath::Physical(PathBuf::from("C:\\foo")))
        );

        // Archive internal parent
        let a1 = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("folder\\sub"),
        };
        let ap1 = a1.parent();
        assert_eq!(
            ap1,
            Some(VirtualPath::Archive {
                archive_path: PathBuf::from("C:\\data.zip"),
                internal_path: PathBuf::from("folder"),
            })
        );

        // Archive internal root parent -> Archive root
        let a2 = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("folder"),
        };
        let ap2 = a2.parent();
        assert_eq!(
            ap2,
            Some(VirtualPath::Archive {
                archive_path: PathBuf::from("C:\\data.zip"),
                internal_path: PathBuf::from(""),
            })
        );

        // Archive root parent -> Physical folder
        let a3 = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from(""),
        };
        let ap3 = a3.parent();
        assert_eq!(ap3, Some(VirtualPath::Physical(PathBuf::from("C:\\"))));
    }

    #[test]
    fn test_join() {
        let p = VirtualPath::Physical(PathBuf::from("C:\\foo"));
        let child = p.join("bar");
        assert_eq!(child, VirtualPath::Physical(PathBuf::from("C:\\foo\\bar")));

        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("folder"),
        };
        let child_a = a.join("file.txt");
        assert_eq!(
            child_a,
            VirtualPath::Archive {
                archive_path: PathBuf::from("C:\\data.zip"),
                internal_path: PathBuf::from("folder\\file.txt"),
            }
        );
    }

    #[test]
    fn test_file_name_physical() {
        let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar.txt"));
        assert_eq!(p.file_name(), Some("bar.txt".to_string()));

        let root = VirtualPath::Physical(PathBuf::from("C:\\"));
        // Root usually has no file_name in Rust Path, implementation delegates to file_name()
        assert_eq!(root.file_name(), None);
    }

    #[test]
    fn test_file_name_archive_root() {
        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from(""),
        };
        // Should return archive file name
        assert_eq!(a.file_name(), Some("data.zip".to_string()));
    }

    #[test]
    fn test_file_name_archive_internal() {
        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("folder\\file.txt"),
        };
        assert_eq!(a.file_name(), Some("file.txt".to_string()));
    }

    #[test]
    fn test_is_in_archive() {
        let p = VirtualPath::Physical(PathBuf::from("C:\\foo"));
        assert!(!p.is_in_archive());

        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from(""),
        };
        assert!(a.is_in_archive());
    }

    #[test]
    fn test_as_physical_path() {
        let p_buf = PathBuf::from("C:\\foo");
        let p = VirtualPath::Physical(p_buf.clone());
        assert_eq!(p.as_physical_path(), Some(&p_buf));

        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from(""),
        };
        assert_eq!(a.as_physical_path(), None);
    }

    #[test]
    fn test_to_path_buf_archive() {
        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("inner\\file.txt"),
        };
        let pb = a.to_path_buf();
        let expected = PathBuf::from("C:\\data.zip\\inner\\file.txt");
        assert_eq!(pb, expected);
    }

    #[test]
    fn test_to_string_lossy() {
        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("inner\\file.txt"),
        };
        assert_eq!(a.to_string_lossy(), "C:\\data.zip\\inner\\file.txt");
    }

    #[test]
    fn test_unc_paths() {
        let unc = VirtualPath::Physical(PathBuf::from("\\\\server\\share\\folder\\file.txt"));
        assert_eq!(unc.display_path(), "\\\\server\\share\\folder\\file.txt");
        assert_eq!(
            unc.parent(),
            Some(VirtualPath::Physical(PathBuf::from(
                "\\\\server\\share\\folder"
            )))
        );
        assert_eq!(unc.file_name(), Some("file.txt".to_string()));
    }

    #[test]
    fn test_special_characters() {
        let path_str = "C:\\temp\\!@#$%^&()_+-=[]{};',.~.txt";
        let p = VirtualPath::Physical(PathBuf::from(path_str));
        assert_eq!(p.display_path(), path_str);
        assert_eq!(
            p.file_name(),
            Some("!@#$%^&()_+-=[]{};',.~.txt".to_string())
        );
    }

    #[test]
    fn test_very_long_path() {
        let mut long_str = String::from("C:\\");
        for _ in 0..50 {
            long_str.push_str("very_long_directory_name\\");
        }
        long_str.push_str("final_file.txt");
        let p = VirtualPath::Physical(PathBuf::from(&long_str));
        assert_eq!(p.display_path(), long_str);
        assert_eq!(p.file_name(), Some("final_file.txt".to_string()));
    }

    #[test]
    fn test_archive_internal_normalization() {
        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("a\\b\\..\\c"),
        };
        // Normalize 実行
        let normalized = a.normalize();
        assert_eq!(normalized.display_path(), "C:\\data.zip\\a\\c");

        // joinの挙動確認
        let joined = a.parent().unwrap().join("d").normalize();

        // internal_path: "a\\b" の親は "a"、それに "d" を結合 -> "a\\d"
        // 実際には PathBuf の parent() は Lexical ではないため "a\\b\\.." の親は "a\\b" になる（注意が必要）
        assert_eq!(
            joined,
            VirtualPath::Archive {
                archive_path: PathBuf::from("C:\\data.zip"),
                internal_path: PathBuf::from("a\\d"),
            }
        );
    }

    #[test]
    fn test_normalization_physical() {
        // ".." や "." を含む物理パスの正規化テスト
        let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar\\..\\baz"));
        let normalized = p.normalize();
        assert_eq!(normalized.display_path(), "C:\\foo\\baz");

        let p2 = VirtualPath::Physical(PathBuf::from("C:\\foo\\.\\bar"));
        let normalized2 = p2.normalize();
        assert_eq!(normalized2.display_path(), "C:\\foo\\bar");
    }

    #[test]
    fn test_normalization_archive() {
        // アーカイブ内パスの正規化
        let a = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\data.zip"),
            internal_path: PathBuf::from("foo/bar/../baz"),
        };

        // 正規化を実行
        let normalized = a.normalize();

        // Windows環境では \ に統一されることを期待
        let display = normalized.display_path();
        assert_eq!(display, "C:\\data.zip\\foo\\baz");
    }

    #[test]
    fn test_mixed_separators() {
        // セパレータの混在
        let p = VirtualPath::Physical(PathBuf::from("C:\\foo/bar\\baz"));
        let normalized = p.normalize();
        // 正規化によりセパレータが統一されることを期待
        assert_eq!(normalized.display_path(), "C:\\foo\\bar\\baz");
    }

    #[test]
    fn test_extended_unc_path() {
        // \\?\ プレフィックス
        let path_str = "\\\\?\\C:\\Very\\Long\\Path\\...";
        let p = VirtualPath::Physical(PathBuf::from(path_str));
        assert_eq!(p.display_path(), path_str);
    }

    #[test]
    fn test_complex_relative_paths() {
        // 複雑な相対パス解決
        let p = VirtualPath::Physical(PathBuf::from("C:\\a\\b\\..\\..\\c"));
        let normalized = p.normalize();
        assert_eq!(normalized.display_path(), "C:\\c");

        // ルートを超えて遡ろうとするケース (C:\..\a -> C:\a となるべきかはPathBufの仕様依存だが、通常はルートで止まるかそのまま残る)
        // RustのPathBuf::pushで ".." を処理する場合、ルートを超えるとそのまま ".." が残ることがあるが、
        // 今回の normalize_path_buf 実装では pop() を使っているので、ルートで止まる挙動になるはず。
        let p2 = VirtualPath::Physical(PathBuf::from("C:\\..\\a"));
        let normalized2 = p2.normalize();
        // C:\ から pop しても C:\ のまま等の挙動を確認
        // WindowsのPathBufの挙動: PathBuf::from("C:\\").pop() は false (親がない)
        // C:\.. -> C:\ となることを期待
        assert_eq!(normalized2.display_path(), "C:\\a");
    }

    #[test]
    fn test_boundary_conditions() {
        // 空パスの物理パス
        let p_empty = VirtualPath::Physical(PathBuf::from(""));
        let normalized = p_empty.normalize();
        assert_eq!(normalized.display_path(), "");

        // ドライブレターのみ
        let p_drive = VirtualPath::Physical(PathBuf::from("C:"));
        let normalized_drive = p_drive.normalize();
        assert_eq!(normalized_drive.display_path(), "C:");

        // カレントディレクトリのみ
        let p_dot = VirtualPath::Physical(PathBuf::from("."));
        let normalized_dot = p_dot.normalize();
        assert_eq!(normalized_dot.display_path(), "");
    }
    #[test]
    fn test_shell_path_creation_and_display() {
        let shell_path =
            VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
        assert!(shell_path.is_shell());
        assert_eq!(
            shell_path.display_path(),
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
        );
    }

    #[test]
    fn test_shell_path_parent() {
        let shell_path =
            VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
        assert_eq!(shell_path.parent(), None);
    }

    #[test]
    fn test_shell_path_join() {
        let shell_path = VirtualPath::from_shell("::{20D04FE0}".to_string());
        let joined = shell_path.join("ChildFolder");
        assert_eq!(
            joined,
            VirtualPath::Shell("::{20D04FE0}\\ChildFolder".to_string())
        );
    }

    #[test]
    fn test_shell_path_file_name() {
        let shell_path = VirtualPath::from_shell("::{20D04FE0}\\ChildFolder".to_string());
        assert_eq!(shell_path.file_name(), Some("ChildFolder".to_string()));
    }

    #[test]
    fn test_shell_path_conversion() {
        let shell_path = VirtualPath::from_shell("::{20D04FE0}".to_string());
        assert_eq!(shell_path.as_physical_path(), None);
        assert_eq!(shell_path.to_path_buf(), PathBuf::from("::{20D04FE0}"));
        assert_eq!(shell_path.normalize(), shell_path);
    }

    #[test]
    fn test_from_string() {
        // Physical cases
        assert!(matches!(
            VirtualPath::from_string(""),
            VirtualPath::Physical(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("   "),
            VirtualPath::Physical(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("file.txt"),
            VirtualPath::Physical(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("shellextension"),
            VirtualPath::Physical(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("C:\\Windows"),
            VirtualPath::Physical(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("/usr/bin"),
            VirtualPath::Physical(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("\\\\server\\share"),
            VirtualPath::Physical(_)
        ));

        // Shell cases
        assert!(matches!(
            VirtualPath::from_string("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            VirtualPath::Shell(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("::{"),
            VirtualPath::Shell(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("shell:AppsFolder"),
            VirtualPath::Shell(_)
        ));
        assert!(matches!(
            VirtualPath::from_string("shell:"),
            VirtualPath::Shell(_)
        ));
    }

    #[test]
    fn test_normalize_reserved_names() {
        // Windows 予約デバイス名がパニックせずに正規化されることを確認
        let reserved = vec!["CON", "PRN", "AUX", "NUL", "COM1", "LPT1"];
        for name in reserved {
            let p = VirtualPath::Physical(PathBuf::from(name));
            let normalized = p.normalize();
            // 予約名はそのまま維持されるべき
            assert_eq!(normalized.display_path(), name);
        }

        // 親ディレクトリ解決との組み合わせ
        let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\..\\CON"));
        let normalized = p.normalize();
        assert_eq!(normalized.display_path(), "C:\\CON");
    }

    #[test]
    fn test_sharepoint_path_creation_and_display() {
        // SharePoint URL はエンコード済みで格納・表示される
        let sp = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt"
                .to_string(),
        };
        assert!(sp.is_sharepoint());
        assert_eq!(
            sp.display_path(),
            "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt"
        );

        let sp_root = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents".to_string(),
        };
        assert_eq!(
            sp_root.display_path(),
            "https://contoso.sharepoint.com/sites/team/Shared%20Documents"
        );
    }

    #[test]
    fn test_address_bar_path_decodes_url() {
        // SharePoint: パーセントエンコードされたセグメントがデコードされる
        let sp = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder%23name"
                .to_string(),
        };
        assert_eq!(
            sp.address_bar_path(),
            "https://contoso.sharepoint.com/sites/team/Shared Documents/folder#name"
        );

        // OneDrive: 同様にデコードされる
        let od = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user/Documents/My%20Folder"
                .to_string(),
        };
        assert_eq!(
            od.address_bar_path(),
            "https://contoso-my.sharepoint.com/personal/user/Documents/My Folder"
        );

        // 物理パスはそのまま
        let phys = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
        assert_eq!(phys.address_bar_path(), "C:\\foo\\bar");

        // エンコードなしのURLはそのまま返る（冪等）
        let sp_plain = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/team/Library".to_string(),
        };
        assert_eq!(
            sp_plain.address_bar_path(),
            "https://contoso.sharepoint.com/sites/team/Library"
        );
    }

    #[test]
    fn test_normalize_https_url_for_input() {
        // 未エンコードのスペースをエンコードする
        let result = VirtualPath::normalize_https_url_for_input(
            "https://contoso.sharepoint.com/sites/Team/Shared Documents",
        );
        assert_eq!(
            result,
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents"
        );

        // エンコード済みはそのまま（冪等）
        let result2 = VirtualPath::normalize_https_url_for_input(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
        );
        assert_eq!(
            result2,
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents"
        );

        // # をパス内のフォルダ名として扱い %23 にエンコード
        let result3 = VirtualPath::normalize_https_url_for_input(
            "https://contoso.sharepoint.com/sites/Team/Docs/Q#A",
        );
        assert_eq!(
            result3,
            "https://contoso.sharepoint.com/sites/Team/Docs/Q%23A"
        );

        // クエリ文字列は保持される（OneDrive ポータル URL 用）
        let result4 = VirtualPath::normalize_https_url_for_input(
            "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments",
        );
        assert_eq!(
            result4,
            "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments"
        );
    }

    #[test]
    fn test_from_string_decoded_url() {
        // 未エンコード入力 → 内部はエンコード済み形式
        let sp = VirtualPath::from_string(
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/My Folder",
        );
        assert_eq!(
            sp,
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Folder"
                    .to_string(),
            }
        );

        // # を含む入力 → %23 にエンコード
        let sp2 = VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/Docs/Q#A");
        assert_eq!(
            sp2,
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Docs/Q%23A".to_string(),
            }
        );
    }

    #[test]
    fn test_sharepoint_path_parent() {
        // SharePoint URL はエンコード済みで格納されるため、
        // テスト用 URL も正規形（エンコード済み）で構築する。
        let sp = VirtualPath::from_string(
            "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt",
        );
        let parent = sp.parent();
        assert_eq!(
            parent,
            Some(VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder"
                    .to_string(),
            })
        );

        let parent_of_parent = parent.unwrap().parent();
        assert_eq!(
            parent_of_parent,
            Some(VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents".to_string(),
            })
        );

        // ライブラリルートには親がない
        let root_parent = parent_of_parent.unwrap().parent();
        assert_eq!(root_parent, None);
    }

    #[test]
    fn test_sharepoint_path_join() {
        let sp_root = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Library".to_string(),
        };
        let joined = sp_root.join("folder").join("file.txt");
        assert_eq!(
            joined,
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/test/Library/folder/file.txt"
                    .to_string(),
            }
        );
    }

    #[test]
    fn test_sharepoint_path_file_name() {
        let sp = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Library/folder/file.txt".to_string(),
        };
        assert_eq!(sp.file_name(), Some("file.txt".to_string()));

        // エンコード済みで格納された URL から file_name() はデコードして返す
        let sp_root = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents".to_string(),
        };
        assert_eq!(sp_root.file_name(), Some("Shared Documents".to_string()));
    }

    #[test]
    fn test_sharepoint_from_string() {
        // スペースを含む URL を入力しても、格納時はエンコード済み形式になる
        let path_str = "https://contoso.sharepoint.com/sites/test/Shared Documents/folder/child";
        let parsed = VirtualPath::from_string(path_str);
        assert_eq!(
            parsed,
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents/folder/child"
                    .to_string(),
            }
        );

        let root_str = "https://contoso.sharepoint.com/sites/test/Shared Documents";
        let root_parsed = VirtualPath::from_string(root_str);
        assert_eq!(
            root_parsed,
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents".to_string(),
            }
        );

        // sp:// は Physical として扱われる（旧スキームは非サポート）
        assert!(matches!(
            VirtualPath::from_string("sp://contoso.com/sites/test/drive_id/folder"),
            VirtualPath::Physical(_)
        ));
    }

    #[test]
    fn test_parse_sharepoint_https_url() {
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder1";
        let parsed = VirtualPath::from_string(url);
        if let VirtualPath::SharePoint { url: parsed_url } = parsed {
            // SharePoint URL はエンコード済みで格納される（OneDrive と同じ設計）
            assert_eq!(
                parsed_url,
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder1"
            );
        } else {
            panic!("Should be parsed as SharePoint");
        }
    }

    // ─── OneDrive テスト ───────────────────────────────────────────

    #[test]
    fn test_is_onedrive_url() {
        // Consumer OneDrive
        assert!(matches!(
            VirtualPath::from_string("https://onedrive.live.com/Documents/folder"),
            VirtualPath::OneDrive { .. }
        ));
        // OneDrive for Business
        assert!(matches!(
            VirtualPath::from_string(
                "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
            ),
            VirtualPath::OneDrive { .. }
        ));
        // 通常の SharePoint は OneDrive にならない
        assert!(matches!(
            VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/Shared Documents"),
            VirtualPath::SharePoint { .. }
        ));
        // -my.sharepoint.com でも /sites/ があれば SharePoint
        assert!(matches!(
            VirtualPath::from_string("https://contoso-my.sharepoint.com/sites/Team/Docs"),
            VirtualPath::SharePoint { .. }
        ));
        // -my.sharepoint.com のルートURL は OneDrive として扱う
        assert!(matches!(
            VirtualPath::from_string("https://contoso-my.sharepoint.com/"),
            VirtualPath::OneDrive { .. }
        ));
    }

    #[test]
    fn test_onedrive_display_path() {
        let od = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/folder".to_string(),
        };
        assert_eq!(
            od.display_path(),
            "https://onedrive.live.com/Documents/folder"
        );
    }

    #[test]
    fn test_onedrive_file_name() {
        let od = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/folder/file.txt".to_string(),
        };
        assert_eq!(od.file_name(), Some("file.txt".to_string()));

        let od_root = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        assert_eq!(od_root.file_name(), Some("Documents".to_string()));
    }

    #[test]
    fn test_onedrive_join() {
        let od = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        let joined = od.join("subfolder").join("file.txt");
        assert_eq!(
            joined,
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents/subfolder/file.txt".to_string(),
            }
        );
    }

    #[test]
    fn test_onedrive_parent_consumer() {
        let od = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/folder/file.txt".to_string(),
        };
        assert_eq!(
            od.parent(),
            Some(VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents/folder".to_string(),
            })
        );
        assert_eq!(
            od.parent().unwrap().parent(),
            Some(VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents".to_string(),
            })
        );
        // ルート（1セグメント）からは上に行けない
        assert_eq!(od.parent().unwrap().parent().unwrap().parent(), None);
    }

    #[test]
    fn test_onedrive_parent_business() {
        let od = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder/file.txt"
                .to_string(),
        };
        assert_eq!(
            od.parent(),
            Some(VirtualPath::OneDrive {
                url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
                    .to_string(),
            })
        );
        assert_eq!(
            od.parent().unwrap().parent(),
            Some(VirtualPath::OneDrive {
                url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
                    .to_string(),
            })
        );
        // Documents がルート → None
        assert_eq!(od.parent().unwrap().parent().unwrap().parent(), None);
    }

    #[test]
    fn test_onedrive_normalize() {
        let od = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/a/../b/./c".to_string(),
        };
        assert_eq!(
            od.normalize(),
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents/b/c".to_string(),
            }
        );
    }

    #[test]
    fn test_onedrive_is_onedrive() {
        let od = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        assert!(od.is_onedrive());
        assert!(!od.is_sharepoint());
        assert!(!od.is_in_archive());
        assert!(!od.is_shell());
        assert_eq!(od.as_physical_path(), None);
    }

    #[test]
    fn test_onedrive_from_string_precedence() {
        // -my.sharepoint.com/personal/ は SharePoint ではなく OneDrive として分類される
        let url =
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/report.xlsx";
        let parsed = VirtualPath::from_string(url);
        assert!(
            matches!(parsed, VirtualPath::OneDrive { .. }),
            "OneDrive for Business URL should be classified as OneDrive, not SharePoint"
        );
    }

    // ─── アドレスバー入力フローのテスト（issue #66）────────────────────────

    #[test]
    fn test_address_bar_consumer_onedrive_url() {
        // ユーザーがアドレスバーに Consumer OneDrive URL を入力した場合
        let url = "https://onedrive.live.com/Documents/MyFolder";
        let result = VirtualPath::from_string(url);
        assert!(
            matches!(result, VirtualPath::OneDrive { .. }),
            "Consumer OneDrive URL must resolve to VirtualPath::OneDrive, got: {:?}",
            result
        );
        if let VirtualPath::OneDrive { url: stored } = result {
            assert_eq!(stored, url);
        }
    }

    #[test]
    fn test_address_bar_business_onedrive_url() {
        // ユーザーがアドレスバーに OneDrive for Business URL を入力した場合
        let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
        let result = VirtualPath::from_string(url);
        assert!(
            matches!(result, VirtualPath::OneDrive { .. }),
            "OneDrive for Business URL must resolve to VirtualPath::OneDrive, got: {:?}",
            result
        );
    }

    #[test]
    fn test_onedrive_live_browser_url_uses_viewid_as_item_id() {
        // onedrive.live.com のブラウザ URL は viewid (アイテム ID) で items/{id} 形式に変換される
        let url = "https://onedrive.live.com/?id=%2Fpersonal%2F351b05e83ae50a44%2FDocuments%2FTemp&viewid=ac138648%2D6f91%2D469f%2D943e%2D65bdee723b46&view=0";
        let result = VirtualPath::from_string(url);
        assert!(matches!(result, VirtualPath::OneDrive { .. }));
        if let VirtualPath::OneDrive { ref url } = result {
            assert_eq!(
                url,
                "https://onedrive.live.com/items/ac138648-6f91-469f-943e-65bdee723b46"
            );
        }
    }

    #[test]
    fn test_onedrive_live_browser_url_fallback_to_id_when_no_viewid() {
        // viewid がない場合は id パラメータからパス構築（フォールバック）
        let url = "https://onedrive.live.com/?id=%2Fpersonal%2F351b05e83ae50a44%2FDocuments%2FTemp";
        let result = VirtualPath::from_string(url);
        assert!(matches!(result, VirtualPath::OneDrive { .. }));
        if let VirtualPath::OneDrive { ref url } = result {
            assert_eq!(
                url,
                "https://onedrive.live.com/personal/351b05e83ae50a44/Documents/Temp"
            );
        }
    }

    #[test]
    fn test_onedrive_portal_url_with_id_query() {
        // ブラウザのポータルURL（?id= クエリパラメータ付き）を正規のパスに変換する
        // 例: SharePoint のフォルダを開いたときのURLを L コマンドで貼り付けた場合
        let url = "https://nkodamatest-my.sharepoint.com/my?id=%2Fpersonal%2Fnkodama%5Fnkodamatest%5Fonmicrosoft%5Fcom%2FDocuments%2FFolder1&ga=1";
        let result = VirtualPath::from_string(url);
        assert!(
            matches!(result, VirtualPath::OneDrive { .. }),
            "Portal URL with ?id= must resolve to VirtualPath::OneDrive, got: {:?}",
            result
        );
        if let VirtualPath::OneDrive { ref url } = result {
            // ?id= が展開されて正規のパスになっていること
            assert_eq!(
                url,
                "https://nkodamatest-my.sharepoint.com/personal/nkodama_nkodamatest_onmicrosoft_com/Documents/Folder1"
            );
        }
    }

    #[test]
    fn test_onedrive_portal_url_id_root() {
        // ?id= がルートを指している場合はホストのみのURLになること
        let url = "https://contoso-my.sharepoint.com/my?id=%2F";
        let result = VirtualPath::from_string(url);
        assert!(matches!(result, VirtualPath::OneDrive { .. }));
        if let VirtualPath::OneDrive { ref url } = result {
            assert_eq!(url, "https://contoso-my.sharepoint.com");
        }
    }

    #[test]
    fn test_address_bar_sharepoint_not_classified_as_onedrive() {
        // -my.sharepoint.com でも /personal/ がなければ SharePoint のまま
        let url = "https://contoso-my.sharepoint.com/sites/Team/Shared Documents";
        let result = VirtualPath::from_string(url);
        assert!(
            matches!(result, VirtualPath::SharePoint { .. }),
            "SharePoint URL without /personal/ must not be OneDrive, got: {:?}",
            result
        );
    }

    #[test]
    fn test_address_bar_regular_sharepoint_url() {
        // 通常の SharePoint サイト URL
        let url = "https://contoso.sharepoint.com/sites/Team/Shared Documents";
        let result = VirtualPath::from_string(url);
        assert!(
            matches!(result, VirtualPath::SharePoint { .. }),
            "Regular SharePoint URL must resolve to VirtualPath::SharePoint, got: {:?}",
            result
        );
    }

    #[test]
    fn test_address_bar_onedrive_url_decoded() {
        // URL エンコードされた Consumer OneDrive URL は normalize() 後も
        // パスセグメントが正しくエンコードされた形で保持されること。
        // RFC 3986 に従い、URL 内のパスセグメントは常にパーセントエンコードされた
        // 形で格納する（スペース → %20、# → %23 など）。
        let url = "https://onedrive.live.com/Documents/My%20Folder";
        let result = VirtualPath::from_string(url);
        assert!(
            matches!(result, VirtualPath::OneDrive { .. }),
            "URL-encoded Consumer OneDrive URL must resolve to VirtualPath::OneDrive"
        );
        let normalized = result.normalize();
        if let VirtualPath::OneDrive { url: stored } = normalized {
            assert_eq!(stored, "https://onedrive.live.com/Documents/My%20Folder");
        } else {
            panic!("normalize() must preserve VirtualPath::OneDrive variant");
        }
    }

    #[test]
    fn test_onedrive_portal_url_with_special_chars_in_folder_name() {
        // フォルダ名に URL 構造文字（#, %, スペース等）を含む場合でも正しく処理されること
        // # はフラグメント区切り文字として誤解釈されてはならない
        let url = "https://nkodamatest-my.sharepoint.com/my?id=%2Fpersonal%2Fnkodama%5Fnkodamatest%5Fonmicrosoft%5Fcom%2FDocuments%2FFolder%231&viewid=8a7402a5%2Da843%2D4398%2D8f44%2Dd3d81f8da978";
        let result = VirtualPath::from_string(url);
        assert!(matches!(result, VirtualPath::OneDrive { .. }));
        if let VirtualPath::OneDrive { ref url } = result {
            assert_eq!(
                url,
                "https://nkodamatest-my.sharepoint.com/personal/nkodama_nkodamatest_onmicrosoft_com/Documents/Folder%231"
            );
        }
        // normalize() 後も # が %23 のままであること（フラグメントとして消えないこと）
        let normalized = result.normalize();
        if let VirtualPath::OneDrive { url: stored } = normalized {
            assert!(
                stored.contains("Folder%231"),
                "# in folder name must be preserved as %23, got: {}",
                stored
            );
        } else {
            panic!("normalize() must preserve VirtualPath::OneDrive variant");
        }
    }

    #[test]
    fn test_onedrive_personal_vs_business() {
        // Consumer (個人) は onedrive.live.com を含む
        let consumer_url = "https://onedrive.live.com/Documents/folder";
        let consumer = VirtualPath::from_string(consumer_url);
        assert!(matches!(consumer, VirtualPath::OneDrive { .. }));
        if let VirtualPath::OneDrive { ref url } = consumer {
            assert!(
                url.contains("onedrive.live.com"),
                "Consumer URL must contain onedrive.live.com"
            );
            assert!(
                !url.contains("-my.sharepoint.com"),
                "Consumer URL must not contain -my.sharepoint.com"
            );
        }

        // Business は {tenant}-my.sharepoint.com/personal/ を含む
        let business_url =
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
        let business = VirtualPath::from_string(business_url);
        assert!(matches!(business, VirtualPath::OneDrive { .. }));
        if let VirtualPath::OneDrive { ref url } = business {
            assert!(
                url.contains("-my.sharepoint.com"),
                "Business URL must contain -my.sharepoint.com"
            );
            assert!(
                url.contains("/personal/"),
                "Business URL must contain /personal/"
            );
        }

        // Consumer のルート（1セグメント）は parent() が None を返す
        let consumer_root = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/root".to_string(),
        };
        assert_eq!(
            consumer_root.parent(),
            None,
            "Consumer single-segment path has no parent"
        );

        // Business のルート（/personal/username/Documents まで）は parent() が None を返す
        let business_root = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
                .to_string(),
        };
        assert_eq!(
            business_root.parent(),
            None,
            "Business 3-segment path has no parent"
        );

        // Consumer の深いパスは parent() が正常に機能する
        let consumer_deep = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/root/sub".to_string(),
        };
        assert!(
            consumer_deep.parent().is_some(),
            "Consumer deeper path should have a parent"
        );

        // Business の深いパスは parent() が正常に機能する
        let business_deep = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/sub"
                .to_string(),
        };
        assert!(
            business_deep.parent().is_some(),
            "Business deeper path should have a parent"
        );
    }

    // ─────────────────────────────────────────────────────────────────────
    // OneDrive パス適正化テスト（特殊文字を含むフォルダ名）
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn test_onedrive_parent_preserves_encoding() {
        // parent() はデコード後に再エンコードして URL を構築する。
        // `#` 等の URL 構造文字がフラグメント区切りとして誤解釈されないことを確認する。

        // Consumer: Folder#1/SubFile → parent は Folder%231
        let consumer = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/Folder%231/SubFile.txt".to_string(),
        };
        if let Some(VirtualPath::OneDrive { url: parent_url }) = consumer.parent() {
            assert_eq!(
                parent_url, "https://onedrive.live.com/Documents/Folder%231",
                "Consumer parent() must preserve %23 encoding"
            );
        } else {
            panic!("Consumer parent() must return Some(OneDrive)");
        }

        // Business: Documents/Folder#1/SubFile → parent は Documents/Folder%231
        let business = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder%231/SubFile.txt".to_string(),
        };
        if let Some(VirtualPath::OneDrive { url: parent_url }) = business.parent() {
            assert_eq!(
                parent_url,
                "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder%231",
                "Business parent() must preserve %23 encoding"
            );
        } else {
            panic!("Business parent() must return Some(OneDrive)");
        }
    }

    #[test]
    fn test_onedrive_file_name_decodes_percent_encoding() {
        // file_name() はエンコードされた最終セグメントをデコードして返す（表示用）。

        let path = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/Folder%231".to_string(),
        };
        assert_eq!(
            path.file_name(),
            Some("Folder#1".to_string()),
            "file_name() must decode %23 to #"
        );

        let path_space = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/My%20Report.xlsx".to_string(),
        };
        assert_eq!(
            path_space.file_name(),
            Some("My Report.xlsx".to_string()),
            "file_name() must decode %20 to space"
        );
    }

    #[test]
    fn test_onedrive_join_encodes_child_name() {
        // join() は子名（デコード済みファイル名）をエンコードして URL に連結する。

        let parent = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        let joined = parent.join("Folder#1");
        if let VirtualPath::OneDrive { url } = joined {
            assert_eq!(
                url, "https://onedrive.live.com/Documents/Folder%231",
                "join() must encode # to %23"
            );
        } else {
            panic!("join() must return OneDrive variant");
        }

        let parent2 = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        let joined2 = parent2.join("My Report.xlsx");
        if let VirtualPath::OneDrive { url } = joined2 {
            assert_eq!(
                url, "https://onedrive.live.com/Documents/My%20Report.xlsx",
                "join() must encode space to %20"
            );
        } else {
            panic!("join() must return OneDrive variant");
        }
    }

    // ─────────────────────────────────────────────────────────────────────
    // SharePoint URL 適正化テスト（特殊文字を含むフォルダ名）
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn test_sharepoint_url_with_special_chars_stored_encoded() {
        // SharePoint URL は解析後にエンコードされた形で格納される（OneDrive と同じ設計）。
        // # を含む URL を入力した場合でも、%23 として正しく保持されることを確認する。
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231";
        let result = VirtualPath::from_string(url);
        if let VirtualPath::SharePoint { url: stored } = result {
            assert_eq!(
                stored, "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231",
                "SharePoint URL must be stored encoded"
            );
        } else {
            panic!("Must be SharePoint variant");
        }
    }

    #[test]
    fn test_sharepoint_file_name_is_decoded() {
        // SharePoint URL はエンコード済みで格納されるため、
        // file_name() はデコードして表示名を返す。
        let sp = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231"
                .to_string(),
        };
        assert_eq!(
            sp.file_name(),
            Some("Folder#1".to_string()),
            "SharePoint file_name() must return decoded segment"
        );
    }

    // ─────────────────────────────────────────────────────────────────────
    // display_path → from_string 往復変換テスト
    // RegisteredFolder の保存・復元で使われるシリアライズ経路を保証する
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn test_roundtrip_physical() {
        let vp = VirtualPath::Physical(std::path::PathBuf::from("C:\\Users\\foo\\Documents"));
        assert_eq!(VirtualPath::from_string(&vp.display_path()), vp);
    }

    #[test]
    fn test_roundtrip_sharepoint_normal() {
        let vp = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports".to_string(),
        };
        assert_eq!(VirtualPath::from_string(&vp.display_path()), vp);
    }

    #[test]
    fn test_roundtrip_sharepoint_root() {
        let vp = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        assert_eq!(VirtualPath::from_string(&vp.display_path()), vp);
    }

    #[test]
    fn test_roundtrip_sharepoint_sharing_link() {
        // /:f:/s/ 形式の共有リンクは正規化をスキップして格納される
        let vp = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/:f:/s/Team/AbCdEfGhIj?e=xxxx".to_string(),
        };
        assert_eq!(VirtualPath::from_string(&vp.display_path()), vp);
    }

    #[test]
    fn test_roundtrip_onedrive_consumer() {
        let vp = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/folder".to_string(),
        };
        assert_eq!(VirtualPath::from_string(&vp.display_path()), vp);
    }

    #[test]
    fn test_roundtrip_onedrive_business() {
        let vp = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
                .to_string(),
        };
        assert_eq!(VirtualPath::from_string(&vp.display_path()), vp);
    }

    #[test]
    fn test_is_smb() {
        // UNCパスは is_smb() == true
        let unc = VirtualPath::Physical(PathBuf::from("\\\\server\\share"));
        assert!(unc.is_smb());

        let unc_sub = VirtualPath::Physical(PathBuf::from("\\\\server\\share\\folder"));
        assert!(unc_sub.is_smb());

        // ローカルパスは false
        let local = VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"));
        assert!(!local.is_smb());

        // ローカルルートは false
        let root = VirtualPath::Physical(PathBuf::from("C:\\"));
        assert!(!root.is_smb());

        // Physical 以外は false
        let shell = VirtualPath::Shell("::{GUID}".to_string());
        assert!(!shell.is_smb());

        let sp = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        assert!(!sp.is_smb());
    }
}
