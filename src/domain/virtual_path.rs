use std::path::PathBuf;

mod display;
mod ops;
mod parser;
mod url_normalizer;

pub use display::VirtualPathDisplay;
pub use ops::VirtualPathOps;
pub use url_normalizer::normalize_path_buf;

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
    /// Google Drive のパス（ファイル ID ベース）
    /// ルート例: GoogleDrive { file_id: "root" }
    /// フォルダー例: GoogleDrive { file_id: "1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgVE2upms" }
    GoogleDrive { file_id: String },
}

impl VirtualPath {
    // ─── コンストラクタ ───────────────────────────────────────────────────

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

    // ─── 型チェック ───────────────────────────────────────────────────────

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

    /// Google Drive 関連かどうか
    pub fn is_google_drive(&self) -> bool {
        matches!(self, Self::GoogleDrive { .. })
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

    // ─── 変換 ─────────────────────────────────────────────────────────────

    /// 物理パスとして取得できる場合は取得
    pub fn as_physical_path(&self) -> Option<&PathBuf> {
        match self {
            VirtualPath::Physical(p) => Some(p),
            VirtualPath::Archive { .. } => None,
            VirtualPath::Shell(_) => None,
            VirtualPath::SharePoint { .. } => None,
            VirtualPath::OneDrive { .. } => None,
            VirtualPath::GoogleDrive { .. } => None,
        }
    }

    /// FileSystem トレイトの各操作（list_directory 等）に渡すパスを返す。
    /// Archive の場合は internal_path のみを返す点が to_path_buf() と異なる。
    pub fn to_fs_path(&self) -> PathBuf {
        match self {
            VirtualPath::Physical(p) => p.clone(),
            VirtualPath::Archive { internal_path, .. } => internal_path.clone(),
            VirtualPath::Shell(s) => PathBuf::from(s),
            VirtualPath::SharePoint { url } | VirtualPath::OneDrive { url } => PathBuf::from(url),
            VirtualPath::GoogleDrive { file_id } => PathBuf::from(file_id),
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
            VirtualPath::GoogleDrive { file_id } => PathBuf::from(file_id),
        }
    }

    pub fn to_string_lossy(&self) -> String {
        self.display_path()
    }

    // ─── 後方互換ラッパー（display trait） ───────────────────────────────
    // これらのメソッドは VirtualPathDisplay trait の実装に委譲する。
    // 既存の呼び出し元がトレイトをインポートせずに使えるようにするため残す。

    /// 文字列化されたパスを取得（内部表示用）
    /// 圧縮ファイル内のパスは "path/to/archive.zip/internal/path" のように連結される
    /// SharePoint / OneDrive の URL はパーセントエンコード済み形式で返す
    pub fn display_path(&self) -> String {
        display::VirtualPathDisplay::display_path(self)
    }

    /// アドレスバー表示用のパス文字列を返す。
    /// SharePoint / OneDrive URL のパスセグメントをデコードして人が読みやすい形式にする。
    /// 例: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents"
    ///    → "https://tenant.sharepoint.com/sites/Team/Shared Documents"
    pub fn address_bar_path(&self) -> String {
        display::VirtualPathDisplay::address_bar_path(self)
    }

    // ─── 後方互換ラッパー（ops trait） ───────────────────────────────────
    // これらのメソッドは VirtualPathOps trait の実装に委譲する。

    /// 親パスを取得
    pub fn parent(&self) -> Option<Self> {
        ops::VirtualPathOps::parent(self)
    }

    /// 子パスを結合
    pub fn join(&self, child: &str) -> Self {
        ops::VirtualPathOps::join(self, child)
    }

    /// ファイル名（ディレクトリ名）を取得
    pub fn file_name(&self) -> Option<String> {
        ops::VirtualPathOps::file_name(self)
    }

    /// パスを正規化して新しいインスタンスを返す
    /// - `.` (カレントディレクトリ) の削除
    /// - `..` (親ディレクトリ) の解決
    pub fn normalize(&self) -> Self {
        ops::VirtualPathOps::normalize(self)
    }
}

#[cfg(test)]
mod tests;
