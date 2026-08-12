//! ファイル名そのものの分解規則。
//!
//! 「どこからが拡張子か」は一括リネーム（#43）と一覧の名前の切り詰め（#1470）が
//! 別々に判断してはいけない。ルールが割れると、リネームでは拡張子扱いされる末尾が
//! 描画では語幹の一部として省略される、といった食い違いが表に出る。**規則はここ 1 つ**。

/// `name` を（名前部, 拡張子）へ分割する。拡張子は最後の `.` 以降（`.` を含む）。
/// 先頭ドットのみ（`.gitignore`）や末尾ドット（`a.`）は拡張子扱いしない。
pub fn split_stem_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        // 先頭ドットは拡張子ではない（`.gitignore`）。末尾ドットも拡張子扱いしない。
        Some(idx) if idx > 0 && idx + 1 < name.len() => (&name[..idx], &name[idx..]),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_stem_ext_variants() {
        assert_eq!(split_stem_ext("a.txt"), ("a", ".txt"));
        assert_eq!(split_stem_ext("archive.tar.gz"), ("archive.tar", ".gz"));
        assert_eq!(split_stem_ext("noext"), ("noext", ""));
        assert_eq!(split_stem_ext(".gitignore"), (".gitignore", ""));
        assert_eq!(split_stem_ext("trailing."), ("trailing.", ""));
    }
}
