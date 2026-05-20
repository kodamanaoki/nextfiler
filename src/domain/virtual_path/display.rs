use super::VirtualPath;

/// 表示文字列生成の責務を定義するtrait
pub trait VirtualPathDisplay {
    /// 内部表示用のパス文字列を返す。
    /// SharePoint / OneDrive の URL はパーセントエンコード済み形式で返す。
    fn display_path(&self) -> String;

    /// アドレスバー表示用のパス文字列を返す。
    /// SharePoint / OneDrive URL のパスセグメントをデコードして人が読みやすい形式にする。
    fn address_bar_path(&self) -> String;
}

impl VirtualPathDisplay for VirtualPath {
    fn display_path(&self) -> String {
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
        }
    }

    fn address_bar_path(&self) -> String {
        match self {
            Self::GoogleDrive { segments } => {
                let names: Vec<&str> = segments.iter().map(|(_, name)| name.as_str()).collect();
                let joined = names.join("/");
                if joined.is_empty() {
                    "Google Drive".to_string()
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
            Self::Physical(_) => {
                let s = VirtualPathDisplay::display_path(self);
                // ドライブルート "C:\" (len==3) は末尾 \ を保持する
                if s.len() > 3 && s.ends_with('\\') {
                    s.trim_end_matches('\\').to_string()
                } else {
                    s
                }
            }
            _ => VirtualPathDisplay::display_path(self),
        }
    }
}
