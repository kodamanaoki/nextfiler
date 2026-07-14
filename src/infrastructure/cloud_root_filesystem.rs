//! 「クラウドドライブ」セクション（`cloud://`）疑似ルートのパス定数。
//!
//! `cloud://` 見出しを ListView で開いたとき、設定で有効化されたクラウドサービス
//! （SharePoint / OneDrive / Google Drive / Dropbox / Box）のルートを列挙する（#656）。
//! クラウドサービスの記述子（ラベル/ルートパス/SVG/有効判定/ルート VirtualPath）と、
//! 直下項目を構築する `build_cloud_children` は、セクション定義と統合された
//! [`scheme_registry`](crate::application::navigator) に集約されている（#777）。
//! 本モジュールはセクション疑似ルートのパス定数のみを保持し、`drives_root_filesystem` /
//! `pinned_root_filesystem` と対をなす。

/// `cloud://` 疑似パス本体。
pub const CLOUD_ROOT_PATH: &str = "cloud://";
