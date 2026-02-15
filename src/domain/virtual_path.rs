use std::path::PathBuf;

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
}

impl VirtualPath {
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
        }
    }

    /// 親パスを取得
    pub fn parent(&self) -> Option<Self> {
        match self {
            Self::Physical(p) => p
                .parent()
                .map(|parent| Self::Physical(parent.to_path_buf())),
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
        }
    }

    /// 圧縮ファイル内かどうか
    pub fn is_in_archive(&self) -> bool {
        matches!(self, Self::Archive { .. })
    }

    /// 物理パスとして取得できる場合は取得
    pub fn as_physical_path(&self) -> Option<&PathBuf> {
        match self {
            VirtualPath::Physical(p) => Some(p),
            VirtualPath::Archive { .. } => None,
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
        }
    }

    pub fn to_string_lossy(&self) -> String {
        self.display_path()
    }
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
        // NavigatorやFileSystemクラスで正規化されるべきだが、VirtualPath自体は保持する
        assert_eq!(a.display_path(), "C:\\data.zip\\a\\b\\..\\c");

        // joinの挙動確認
        let joined = a.parent().unwrap().join("d");
        // internal_path: "a\\b" の親は "a"、それに "d" を結合 -> "a\\d"
        // 実際には PathBuf の parent() は Lexical ではないため "a\\b\\.." の親は "a\\b" になる（注意が必要）
        assert_eq!(
            joined,
            VirtualPath::Archive {
                archive_path: PathBuf::from("C:\\data.zip"),
                internal_path: PathBuf::from("a\\b\\..\\d"),
            }
        );
    }
}
