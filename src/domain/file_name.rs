//! ファイル名そのものの分解規則。
//!
//! 「どこからが拡張子か」は一括リネーム（#43）と一覧の名前の切り詰め（#1470）が
//! 別々に判断してはいけない。ルールが割れると、リネームでは拡張子扱いされる末尾が
//! 描画では語幹の一部として省略される、といった食い違いが表に出る。**規則はここ 1 つ**。

/// 集中複写 / 集中移動（#1479）で所在を名前へ畳むときの**既定の区切り文字**。
///
/// あふw の「集中複写」も既定は `_`。設定 `file_operations.flatten_separator` で変えられる。
pub const DEFAULT_FLATTEN_SEPARATOR: char = '_';

/// `c` を**ファイル名の 1 文字として**使えるか（#1479）。
///
/// 弾くのは Windows がファイル名に許さない文字（`\ / : * ? " < > |`）と制御文字。
/// [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name) より狭い
/// ——あちらは「境界パスの 1 段を指せるか」で、`*` や `?` を通す（実際にそういう名前を持つ
/// FS がある）。区切り文字は**こちらが作る**綴りなので、宛先で必ず名前になるほうへ倒す。
///
/// 名前全体の妥当性はこれでは決まらない（末尾のドット・予約デバイス名は 1 文字ずつ見ても
/// 判らない）。それはローカル FS の `validate_new_file_name` の担当で、ここは**設定として
/// 受け取った 1 文字**を落とすためだけにある。
pub fn is_usable_in_name(c: char) -> bool {
    !c.is_control() && !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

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
