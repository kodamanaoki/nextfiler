//! プレゼンテーション層のユーティリティ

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
