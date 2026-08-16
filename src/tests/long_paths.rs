//! `MAX_PATH`(260) を超えるパスの材料づくり（#1327）。
//!
//! 長パスの検査は 1 モジュールに閉じない——ローカル FS の列挙・属性・日時、監視、書庫、
//! Authenticode の実体照会がそれぞれ別の Win32 呼び出し口を持つ。材料の作り方をここに 1 つ
//! 置いて、検査は**被テスト単位のそばに**置く。

use std::path::{Path, PathBuf};

/// `MAX_PATH` を超えるまで掘った実在ディレクトリを作って返す。
///
/// 返すのは**通常形式**のパス（`\\?\` は付けない）。アプリが持つのはこの形で、変換は Win32 の
/// 呼び出し口の中だけで起きるという前提そのものを材料にしている。
///
/// 1 階層ずつ掘るのは、各段が `MAX_PATH` 内なら通常の API でも作れるから（`std::fs` は内部で
/// verbatim 化するので実際はどちらでも作れるが、材料づくりを検査対象と独立させておく）。
pub fn deep_dir(root: &Path) -> PathBuf {
    let mut deep = root.to_path_buf();
    let seg = "s".repeat(40);
    while deep.as_os_str().len() < 300 {
        deep.push(&seg);
        std::fs::create_dir(&deep).expect("create_dir");
    }
    assert!(
        deep.to_string_lossy().chars().count() > 260,
        "前提: MAX_PATH 超（{} 文字）",
        deep.to_string_lossy().chars().count()
    );
    deep
}
