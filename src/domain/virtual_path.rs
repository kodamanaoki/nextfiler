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
    SharePoint {
        site_url: String,
        drive_id: String,
        item_path: PathBuf,
    },
}

impl VirtualPath {
    /// 文字列から生成（ShellのParsing nameか判断する）
    pub fn from_string(path_str: &str) -> Self {
        if path_str.starts_with("::{") || path_str.starts_with("shell:") {
            Self::Shell(path_str.to_string())
        } else if Self::is_sharepoint_url(path_str) {
            Self::parse_sharepoint_url(path_str)
        } else if let Some(stripped) = path_str.strip_prefix("sp://") {
            // format: sp://site_url/drive_id/item_path
            let mut parts = stripped.split('/');
            let host = parts.next().unwrap_or("");
            let p2 = parts.next().unwrap_or("");

            let (site_url, drive_id, item_path_str) =
                if p2 == "sites" || p2 == "personal" || p2 == "teams" {
                    let p3 = parts.next().unwrap_or("");
                    let site_url = format!("{}/{}/{}", host, p2, p3);
                    let drive_id = parts.next().unwrap_or("").to_string();
                    let item_path = parts.collect::<Vec<_>>().join("/");
                    (site_url, drive_id, item_path)
                } else {
                    let site_url = host.to_string();
                    let drive_id = p2.to_string();
                    let item_path = parts.collect::<Vec<_>>().join("/");
                    (site_url, drive_id, item_path)
                };

            let item_path = if item_path_str.is_empty() {
                PathBuf::new()
            } else {
                PathBuf::from(item_path_str)
            };

            Self::SharePoint {
                site_url,
                drive_id,
                item_path,
            }
        } else {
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

    /// 文字列化されたパスを取得（表示用）
    /// 圧縮ファイル内のパスは "path/to/archive.zip/internal/path" のように連結される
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
            Self::SharePoint {
                site_url,
                drive_id,
                item_path,
            } => {
                let item_str = item_path.to_string_lossy().replace('\\', "/");
                if item_str.is_empty() {
                    format!("sp://{}/{}", site_url, drive_id)
                } else {
                    format!("sp://{}/{}/{}", site_url, drive_id, item_str)
                }
            }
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
            Self::SharePoint {
                site_url,
                drive_id,
                item_path,
            } => {
                // Return none for root, or the parent of the item path
                if item_path.as_os_str().is_empty() {
                    None
                } else {
                    item_path.parent().map(|parent| Self::SharePoint {
                        site_url: site_url.clone(),
                        drive_id: drive_id.clone(),
                        item_path: parent.to_path_buf(),
                    })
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
            Self::SharePoint {
                site_url,
                drive_id,
                item_path,
            } => Self::SharePoint {
                site_url: site_url.clone(),
                drive_id: drive_id.clone(),
                item_path: item_path.join(child),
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
            Self::SharePoint {
                site_url: _,
                drive_id: _,
                item_path,
            } => {
                if item_path.as_os_str().is_empty() {
                    Some("SharePoint Drive".to_string())
                } else {
                    item_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                }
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

    /// 物理パスとして取得できる場合は取得
    pub fn as_physical_path(&self) -> Option<&PathBuf> {
        match self {
            VirtualPath::Physical(p) => Some(p),
            VirtualPath::Archive { .. } => None,
            VirtualPath::Shell(_) => None,
            VirtualPath::SharePoint { .. } => None,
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
            Self::SharePoint {
                site_url,
                drive_id,
                item_path,
            } => Self::SharePoint {
                site_url: site_url.clone(),
                drive_id: drive_id.clone(),
                item_path: normalize_path_buf(item_path),
            },
        }
    }

    fn is_sharepoint_url(s: &str) -> bool {
        s.starts_with("https://") && s.contains(".sharepoint.com")
    }

    /// https://contoso.sharepoint.com/sites/Team/Shared Documents/folder
    /// → SharePoint { site_url, drive_id: "(未解決)", item_path }
    fn parse_sharepoint_url(url_str: &str) -> Self {
        if let Ok(url) = url::Url::parse(url_str) {
            let host = url.host_str().unwrap_or("").to_string();
            let path_segs: Vec<String> = url
                .path_segments()
                .map(|it| {
                    it.map(|s| {
                        urlencoding::decode(s)
                            .unwrap_or(std::borrow::Cow::Borrowed(s))
                            .into_owned()
                    })
                    .collect()
                })
                .unwrap_or_default();

            // /sites/SiteName or /teams/TeamName
            let (site_url, library_name, item_path) = if path_segs.len() >= 2
                && (path_segs[0] == "sites"
                    || path_segs[0] == "teams"
                    || path_segs[0] == "personal")
            {
                let site_url = format!("{}/{}/{}", host, path_segs[0], path_segs[1]);
                let library_name = path_segs.get(2).cloned().unwrap_or_default();
                let item_path = if path_segs.len() > 3 {
                    path_segs[3..].join("/")
                } else {
                    String::new()
                };
                (site_url, library_name, item_path)
            } else if !path_segs.is_empty() && !path_segs[0].is_empty() {
                // ルートサイト直下（/sites/ 等を含まない）のライブラリ
                let site_url = host;
                let library_name = path_segs[0].clone();
                let item_path = if path_segs.len() > 1 {
                    path_segs[1..].join("/")
                } else {
                    String::new()
                };
                (site_url, library_name, item_path)
            } else {
                // その他の場合はパース失敗とする
                return Self::Physical(PathBuf::from(url_str));
            };

            // drive_id はログイン後にGraph APIで解決するため、
            // ライブラリ名を仮IDとして格納
            return Self::SharePoint {
                site_url,
                drive_id: library_name,
                item_path: PathBuf::from(item_path),
            };
        }
        // パース失敗時はPhysicalとして扱う
        Self::Physical(PathBuf::from(url_str))
    }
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
        let sp = VirtualPath::SharePoint {
            site_url: "contoso.sharepoint.com/sites/team".to_string(),
            drive_id: "b!xxx".to_string(),
            item_path: PathBuf::from("folder/file.txt"),
        };
        assert!(sp.is_sharepoint());
        assert_eq!(
            sp.display_path(),
            "sp://contoso.sharepoint.com/sites/team/b!xxx/folder/file.txt"
        );

        let sp_root = VirtualPath::SharePoint {
            site_url: "contoso.sharepoint.com/sites/team".to_string(),
            drive_id: "b!xxx".to_string(),
            item_path: PathBuf::new(),
        };
        assert_eq!(
            sp_root.display_path(),
            "sp://contoso.sharepoint.com/sites/team/b!xxx"
        );
    }

    #[test]
    fn test_sharepoint_path_parent() {
        let sp = VirtualPath::SharePoint {
            site_url: "contoso.sharepoint.com/sites/team".to_string(),
            drive_id: "b!xxx".to_string(),
            item_path: PathBuf::from("folder/file.txt"),
        };
        let parent = sp.parent();
        assert_eq!(
            parent,
            Some(VirtualPath::SharePoint {
                site_url: "contoso.sharepoint.com/sites/team".to_string(),
                drive_id: "b!xxx".to_string(),
                item_path: PathBuf::from("folder"),
            })
        );

        let parent_of_parent = parent.unwrap().parent();
        assert_eq!(
            parent_of_parent,
            Some(VirtualPath::SharePoint {
                site_url: "contoso.sharepoint.com/sites/team".to_string(),
                drive_id: "b!xxx".to_string(),
                item_path: PathBuf::new(),
            })
        );

        // Root has no parent
        let root_parent = parent_of_parent.unwrap().parent();
        assert_eq!(root_parent, None);
    }

    #[test]
    fn test_sharepoint_path_join() {
        let sp_root = VirtualPath::SharePoint {
            site_url: "site".to_string(),
            drive_id: "drive".to_string(),
            item_path: PathBuf::new(),
        };
        let joined = sp_root.join("folder").join("file.txt");
        assert_eq!(
            joined,
            VirtualPath::SharePoint {
                site_url: "site".to_string(),
                drive_id: "drive".to_string(),
                item_path: PathBuf::from("folder/file.txt"),
            }
        );
    }

    #[test]
    fn test_sharepoint_path_file_name() {
        let sp = VirtualPath::SharePoint {
            site_url: "site".to_string(),
            drive_id: "drive".to_string(),
            item_path: PathBuf::from("folder/file.txt"),
        };
        assert_eq!(sp.file_name(), Some("file.txt".to_string()));

        let sp_root = VirtualPath::SharePoint {
            site_url: "site".to_string(),
            drive_id: "drive".to_string(),
            item_path: PathBuf::new(),
        };
        assert_eq!(sp_root.file_name(), Some("SharePoint Drive".to_string()));
    }

    #[test]
    fn test_sharepoint_from_string() {
        let path_str = "sp://contoso.com/sites/test/drive_id/folder/child";
        let parsed = VirtualPath::from_string(path_str);
        assert_eq!(
            parsed,
            VirtualPath::SharePoint {
                site_url: "contoso.com/sites/test".to_string(),
                drive_id: "drive_id".to_string(),
                item_path: PathBuf::from("folder/child"),
            }
        );

        let root_str = "sp://contoso.com/sites/test/drive_id";
        let root_parsed = VirtualPath::from_string(root_str);
        assert_eq!(
            root_parsed,
            VirtualPath::SharePoint {
                site_url: "contoso.com/sites/test".to_string(),
                drive_id: "drive_id".to_string(),
                item_path: PathBuf::new(),
            }
        );
    }

    #[test]
    fn test_parse_sharepoint_https_url() {
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder1";
        let parsed = VirtualPath::from_string(url);
        if let VirtualPath::SharePoint {
            site_url,
            drive_id,
            item_path,
        } = parsed
        {
            assert_eq!(site_url, "contoso.sharepoint.com/sites/Team");
            assert_eq!(drive_id, "Shared Documents"); // URLデコードされるはず
            assert_eq!(item_path, PathBuf::from("Folder1"));
        } else {
            panic!("Should be parsed as SharePoint");
        }
    }
}
