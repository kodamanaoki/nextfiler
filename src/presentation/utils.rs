//! プレゼンテーション層のユーティリティ

use crate::domain::virtual_path::VirtualPath;

/// ホームノードに流用する UsersFiles シェルフォルダーの parsing name（#656）。
pub const HOME_PARSING_NAME: &str = "::{59031a47-3f72-44a7-89c5-5595fe6b30ee}";

/// ツリーのホーム/セクションノード（#656）の固定ローカライズ表示名。
///
/// ツリー・タブ・アドレスバーで同じ名前を出すための単一ソース。ホームはシェルの
/// 表示名（ユーザー名）ではなく固定で「ホーム」を使う。該当しないパスは `None`。
pub fn section_display_name(vpath: &VirtualPath) -> Option<String> {
    match vpath {
        VirtualPath::Shell(s) if s == HOME_PARSING_NAME => Some(crate::fl!("tree-home")),
        VirtualPath::Physical(p) => match p.to_string_lossy().as_ref() {
            "drives://" => Some(crate::fl!("tree-section-drives")),
            "cloud://" => Some(crate::fl!("tree-section-cloud")),
            _ => None,
        },
        _ => None,
    }
}

/// 履歴ドロップダウン等でロケーションを表示する名前（#656）。
/// ホーム/セクションノードは固定ローカライズ名、それ以外は `address_bar_path()`。
pub fn display_path(vpath: &VirtualPath) -> String {
    section_display_name(vpath).unwrap_or_else(|| vpath.address_bar_path())
}

/// 「ドライブ」セクション見出し（`drives://`, #656）か。
pub fn is_drives_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH
    )
}

/// 「クラウドドライブ」セクション見出し（`cloud://`, #656）か。
pub fn is_cloud_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH
    )
}

/// 数値を3桁ごとにカンマ区切りでフォーマットする
pub fn format_with_commas(n: u64) -> String {
    let mut s = n.to_string();
    let mut i = s.len() as isize - 3;
    while i > 0 {
        s.insert(i as usize, ',');
        i -= 3;
    }
    s
}
