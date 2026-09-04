//! ファイル名そのものの分解規則。
//!
//! 「どこからが拡張子か」は一括リネーム（#43）と一覧の名前の切り詰め（#1470）が
//! 別々に判断してはいけない。ルールが割れると、リネームでは拡張子扱いされる末尾が
//! 描画では語幹の一部として省略される、といった食い違いが表に出る。**規則はここ 1 つ**。

/// 集中複写 / 集中移動（#1479）で所在を名前へ畳むときの**既定の区切り文字**。
///
/// あふw の「集中複写」も既定は `_`。設定 `file_operations.flatten_separator` で変えられる。
pub const DEFAULT_FLATTEN_SEPARATOR: char = '_';

/// ファイル名 1 成分の長さの上限（UTF-16 単位）。
///
/// NTFS / FAT / ReFS のいずれも 255。**これを超える名前は宛先で必ず拒否される**ので、
/// 組み立てた名前がここを越えたら組み立てなかったことにする（[`is_generatable_name`]）。
pub const MAX_NAME_UTF16_UNITS: usize = 255;

/// `c` を**ファイル名の 1 文字として**使えるか（#1479）。
///
/// 弾くのは Windows がファイル名に許さない文字（`\ / : * ? " < > |`）と制御文字。
/// [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name) より狭い
/// ——あちらは「境界パスの 1 段を指せるか」で、`*` や `?` を通す（実際にそういう名前を持つ
/// FS がある）。**こちらが作る綴り**は、宛先で必ず名前になるほうへ倒す。
///
/// 1 文字ずつの判定なので、名前全体の妥当性はこれでは決まらない（末尾のドット・空・`..` は
/// 並びを見ないと判らない）。全体を見るのは [`is_generatable_name`]。
pub fn is_usable_in_name(c: char) -> bool {
    !c.is_control() && !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

/// Windows のシステム予約デバイス名。この綴りは拡張子を付けてもファイル名にできない。
const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// `name` が予約デバイス名か（`CON` そのもの、または `CON.txt` のように拡張子が付いた形）。
///
/// **規則はここ 1 つ**。ローカル FS の入力検査（`validate_new_file_name`）と、NextFiler が
/// 組み立てた名前の検査（[`is_generatable_name`]）が別々に判断すると、**片方だけが通す綴りが
/// できる**——実際 #1479 の集中複写は、区切りを `.` にすると所在 `CON` から `CON.txt` を作り、
/// それが生成側の検査を通ってローカルの検査で落ちていた（レビュー P2 の再指摘）。
///
/// 見るのは最初のドットより前（末尾の空白は落とす）。`CON` も `CON.txt` も `CON .txt` も
/// 予約名として扱う Windows の挙動に合わせてある。
pub fn is_reserved_device_name(name: &str) -> bool {
    let stem = match name.find('.') {
        Some(dot) => name[..dot].trim_end(),
        None => name.trim_end(),
    };
    RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// **NextFiler が組み立てた名前**を宛先へ渡してよいか（#1479 レビュー P2）。
///
/// # なぜ [`is_plain_child_name`] では足りないのか
///
/// あちらが弾くのは空・`.`・`..`・`/` `\` `:` だけで、Windows が許さない `* ? " < > |`・制御
/// 文字・長すぎる名前を**通してしまう**。所在のセグメントは列挙した FS の実名で、Google Drive
/// はフォルダー名に `*` を置けるので、`a*b` に在る `x.txt` を畳むと `a*b_x.txt` になる——
/// これを「検証済みの宛先名」として渡すと、ローカルへの集中複写が
/// `IFileOperation::CopyItem` の新名で転送失敗する。「実名にならないなら出所の名前のまま」
/// という規約は、**弾く条件がこの綴りを含んでいて初めて成り立つ**。
///
/// # 既にある名前ではなく、これから作る名前の規則
///
/// 判定を厳しい側（Windows の規則）へ固定するのは、宛先 FS ごとに緩め直す価値が無いから。
/// 宛先が Google Drive なら `a*b_x.txt` を受け付けるが、**受け付ける宛先のために作る**と
/// 「同じ操作が宛先の種類で別の名前になる」ことになり、利用者から見て予測できない。作らずに
/// 出所の名前へ倒せば、衝突は上書き確認へ落ちるだけで失われるものが無い。
///
/// **予約デバイス名も見る**（レビュー P2 の再指摘）。「区切りとセグメントが必ず前に入るから
/// `CON.txt` は生まれない」は成立しない——区切り文字は設定で変えられ、`.` は有効な 1 文字
/// なので、所在 `CON` と名前 `txt` から `CON.txt` がそのまま出る。生成側で見ないと、元名への
/// フォールバックではなく**転送失敗**が残る。
///
/// [`is_plain_child_name`]: crate::domain::fs_boundary_path::is_plain_child_name
pub fn is_generatable_name(name: &str) -> bool {
    crate::domain::fs_boundary_path::is_plain_child_name(name)
        && name.chars().all(is_usable_in_name)
        // 末尾のドット / スペースは通常名前空間が黙って落とす（#1719 / #1720）。落とされた
        // 名前は隣の項目を指しうるので、作る側では最初から避ける。
        && !name.ends_with('.')
        && !name.ends_with(' ')
        && !is_reserved_device_name(name)
        && name.encode_utf16().count() <= MAX_NAME_UTF16_UNITS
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
