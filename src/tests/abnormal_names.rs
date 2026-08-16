//! 異常名（末尾ピリオド / スペース・裸の予約デバイス名）の材料づくり（#1706）。
//!
//! # `std::fs` に通常形式のパスを渡して作ってはいけない
//!
//! `File::create(r"C:\dir\dot.")` は**成功する**が、できるのは `dot.` ではなく `dot` である
//! （実測。通常名前空間が末尾のピリオドを落とす）。同じ形で「作った」つもりのテストは、
//! 異常名を 1 つも扱わないまま緑になる。ここで作るときは必ず
//! [`win32_path::exact_path`](crate::infrastructure::win32_path::exact_path) を通し、
//! **できた名前が実表記でその名前であること**を作成直後に確かめる。
//!
//! 予約デバイス名（`CON` など）だけは通常形式でも実体が作られる（フルパスならデバイスに
//! 化けない。実測）が、経路を 2 通り持つ理由が無いので同じ入口に揃えてある。
//!
//! # 後始末は `TempDir` に任せてよい
//!
//! 親ディレクトリへの `remove_dir_all` は、中に `dot.` や `space ` が居ても丸ごと消せる
//! （実測。std の再帰削除は親のハンドルからの相対名で降りるため、通常名前空間の正規化を
//! 経由しない）。材料を作ったテストが `%TEMP%` に残骸を残すことはない（#1708）。

use crate::infrastructure::win32_path;
use std::path::{Path, PathBuf};

/// 異常名のファイルを作り、**通常形式の**パスを返す。
///
/// 返すのはアプリが一覧（`FindFirstFileW`）から受け取るのと同じ形。`\\?\` は
/// Win32 の呼び出し口の中だけで付く、というアプリの前提をそのまま材料にする。
pub fn create_file(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::File::create(win32_path::exact_path(&path))
        .unwrap_or_else(|e| panic!("{path:?} を作れない: {e}"));
    assert_named(dir, name);
    path
}

/// 異常名のディレクトリを作り、**通常形式の**パスを返す。
pub fn create_dir(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir(win32_path::exact_path(&path))
        .unwrap_or_else(|e| panic!("{path:?} を作れない: {e}"));
    assert_named(dir, name);
    path
}

/// その名前の実体が在るか。名前そのものを指す形で照会する。
///
/// `Path::exists()` / `std::fs::metadata` は通常名前空間で解決するので使えない——`dot.` の
/// 照会が `dot` に化け、**別の項目の有無**を答えてしまう。
pub fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(win32_path::exact_path(path)).is_ok()
}

/// ディレクトリに実在する名前を（実表記のまま）並べる。
pub fn real_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(win32_path::exact_path(dir))
        .unwrap_or_else(|e| panic!("{dir:?} を列挙できない: {e}"))
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// 作ったものが**その名前で**在ることを確かめる（正規化に黙って化けていないこと）。
fn assert_named(dir: &Path, name: &str) {
    let names = real_names(dir);
    assert!(
        names.iter().any(|n| n == name),
        "{name:?} という名前で作れていない（実在するのは {names:?}）"
    );
}
