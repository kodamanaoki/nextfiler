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
