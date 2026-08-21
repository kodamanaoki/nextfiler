//! テストが**実ごみ箱**へ送った項目を、失敗しても中断しても回収できる形で扱う（#1786）。
//!
//! # なぜ集約するか
//!
//! ごみ箱送りは実 API でしか確かめられない（シェルの `IFileOperation` に `FOF_ALLOWUNDO` を
//! 付けて投げた結果が本当にごみ箱へ入るか、`$R` を捕捉できるか＝ Undo が効くか）。だから
//! テストは**開発者の実ごみ箱**を使う。使うこと自体は避けられないが、**送りっぱなしにする**と
//! 実行のたびに 1 件ずつ残る。
//!
//! 実際にそうなっていた。掃除の時点でごみ箱に 9 種 × 10 件が溜まっており、内訳は
//! `reparse_point_tests` 4 か所・`local_filesystem::tests` 4 か所・`tests/local_filesystem_test`
//! 1 か所——**どれも成功経路に後始末が無い**ので、`cargo test` 1 回につき 9 件ずつ単調に増える。
//! これに加えて `shell_action::live_shell_tests` が後始末を**成功経路の最後の 1 行**に置いて
//! いたので、途中の `assert!` で落ちた回だけ残っていた（#1786 の起票はこの 1 か所を指していた）。
//!
//! **この欠陥はテストを赤くしない。** 緑を何回回しても検出できないので、人が実ごみ箱を覗くまで
//! 何か月でも進行する。#1708（`%TEMP%` 直下の設定の兄弟）とまったく同じ形の再発。
//!
//! # 規則
//!
//! **テストがごみ箱へ送るときは [`Recycled`] を通す。** 後始末は戻り値ではなく `Drop` で走るので、
//! 途中の `assert!` で落ちても・`?` で早期に返っても・別のテストが panic しても片付く（#1690 で
//! 「関門を `mpsc::Receiver` にすると panic しても後始末が drop で成立する」と同じ型）。
//!
//! この規則は `tests/recycle_bin_residue_test.rs` が走査で縛っている。
//!
//! # プロセスごと kill された回
//!
//! `Drop` はプロセスの強制終了までは救えない（タイムアウトでの kill 等）。**原理的に片付かない
//! ので、代わりに後から自分の残骸だと判別できるようにする**——[`temp_dir`] が作る一時
//! ディレクトリ名に [`TEMP_DIR_PREFIX`] と PID を入れる。ごみ箱は項目の「元の場所」を保持する
//! ので、ファイル名を fixture ごとに書き換えなくても、この 1 つの目印で全サイトぶんの残骸を
//! 見分けられる。
//!
//! **残骸の掃除そのものはテストからしない。** 利用者のごみ箱には、テストと無関係の項目が
//! 入っている。
//!
//! # 値段
//!
//! 復元は `undelete` verb なので、対象を突き合わせるためにごみ箱を**列挙する**。つまり
//! **1 回あたりの費用は利用者のごみ箱の中身に比例する**——実測（115 件のごみ箱）で 1 件の
//! 復元が 72〜783ms、`cargo test --lib` 全体の壁時計で +1.4 秒ほど（8 か所ぶんが並行に走る）。
//! ごみ箱が大きいほど伸びる（#1571 では 8170 件の列挙が数百 ms〜秒）。
//!
//! この値段は「実ごみ箱を使う」ことの代金であって、ガードが増やしたものではない——送った
//! 分は誰かが必ず戻さなければならない。**ごみ箱送りを増やすときは、その 1 件が毎回この費用を
//! 足すことを意識する。**

use std::path::{Path, PathBuf};

use crate::domain::error::AppError;
use crate::domain::file_system::{
    DeleteOutcome, ShellActionFileSystem, TrashedItem, WritableFileSystem,
};
use crate::infrastructure::local_filesystem::LocalFileSystem;

/// ごみ箱を使うテストの一時ディレクトリ名に入れる目印。
///
/// プロセスごと kill されて `Drop` が走らなかった回の残骸を、ごみ箱の「元の場所」から
/// 判別するためのもの。
pub const TEMP_DIR_PREFIX: &str = "nextfiler_test_";

/// `Drop` が走らなかったときに残骸を探せるよう、目印と PID を名前に入れた一時ディレクトリ。
///
/// ごみ箱へ送る材料は**必ずこの下に作る**こと。素の [`tempfile::TempDir::new`] だと
/// `.tmpXXXXXX` という区別の付かない名前になり、kill で残った回の出所が分からなくなる。
pub fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("{TEMP_DIR_PREFIX}{}_", std::process::id()))
        .tempdir()
        .expect("テスト用一時ディレクトリの作成に失敗しました")
}

/// ごみ箱へ送った項目を握り、`Drop` で必ず回収するガード。
///
/// # 回収の手順
///
/// 1. `restore_items`（`undelete` verb）で**元の場所へ戻す**
/// 2. 戻ってきた実体を素の `std::fs` で消す
///
/// 2 を省いて「戻したあとは `TempDir` の `Drop` に任せる」形にしてはいけない。ローカル変数の
/// `Drop` は宣言と逆順なので、`TempDir` を後から宣言すると**先に**落ちる。そのときシェルの
/// 復元は消えた親フォルダーごと作り直すので、残骸がごみ箱から `%TEMP%` へ移るだけになる
/// （#1708 に戻る）。ここで実体まで消せば、宣言順に依存しない。
///
/// # `Drop` で panic しないこと
///
/// 回収に失敗しても panic させず、[`FAILURE_MARKER`] を付けて `eprintln!` する。`Drop` の中で
/// panic すると、**本来の失敗（テストの assert）を覆い隠す**か二重 panic で abort する。
/// 「回収が本当に効いているか」は別に [`crate::tests::recycle_bin`] のテストが見る。
pub struct Recycled {
    /// 捕捉できた `(元パス, ごみ箱内パス)`。空なら `Drop` は何もしない。
    trashed: Vec<TrashedItem>,
}

/// 回収に失敗したときに標準エラーへ出す目印（人が `cargo test` の出力から拾えるように）。
pub const FAILURE_MARKER: &str = "[recycle-bin-residue]";

impl Recycled {
    /// [`WritableFileSystem::delete_items`] を呼び、**結果に関わらずガードを返す**。
    ///
    /// 戻り値は `(ガード, delete_items の戻り値)`。被テストの契約（`Ok` / `Err` と捕捉件数）を
    /// そのまま見られるよう、結果は畳まずに返す。
    ///
    /// # 限界
    ///
    /// `delete_items` は `Err` のとき**材料を返さない**（`Result` が「成功」と「実績」を同じ枠に
    /// 載せている。#1764）。つまり「エラーで返ったが一部はごみ箱へ入った」場合、このガードは
    /// 握るものが無い。その形を作るテストは [`send_partial`](Self::send_partial) を使うこと。
    pub fn send(
        fs: &LocalFileSystem,
        paths: &[PathBuf],
    ) -> (Self, Result<Vec<TrashedItem>, AppError>) {
        let result = fs.delete_items(paths, None, None, None, None);
        let trashed = result.as_ref().map(Clone::clone).unwrap_or_default();
        (Self { trashed }, result)
    }

    /// [`WritableFileSystem::delete_items_partial`] 版（#1764 の部分失敗を見るテスト用）。
    ///
    /// 戻り値は `(ガード, 実績, 戻り値)`。失敗しても実績（＝復元の材料）が返るので、
    /// ガードは**エラーで終わった回も**ごみ箱に入った側を握れる。
    pub fn send_partial(
        fs: &LocalFileSystem,
        paths: &[PathBuf],
    ) -> (Self, DeleteOutcome, Result<(), AppError>) {
        let (outcome, result) = fs.delete_items_partial(paths, None, None, None, None);
        let guard = Self {
            trashed: outcome.trashed.clone(),
        };
        (guard, outcome, result)
    }

    /// 握っている `(元パス, ごみ箱内パス)`。
    pub fn trashed(&self) -> &[TrashedItem] {
        &self.trashed
    }

    /// 握っているごみ箱内パスだけ。
    pub fn trash_paths(&self) -> Vec<PathBuf> {
        self.trashed.iter().map(|t| t.trash.clone()).collect()
    }
}

impl Drop for Recycled {
    fn drop(&mut self) {
        // **まだごみ箱に在るものだけ**を対象にする。テストが自分で復元した回・`delete` verb を
        // 実行して恒久削除した回にここで復元を試すと、`restore_items` は「見つからない」で
        // `Err` を返す——毎回 [`FAILURE_MARKER`] が出て、本当の残骸と区別が付かなくなる。
        //
        // 在否は `symlink_metadata` で見る（`exists()` はリンクを辿るので、リンク項目の `$R` が
        // 壊れたリンクだと「無い」と答え、残骸を取りこぼす）。
        let remaining: Vec<TrashedItem> = self
            .trashed
            .iter()
            .filter(|t| std::fs::symlink_metadata(&t.trash).is_ok())
            .cloned()
            .collect();
        if remaining.is_empty() {
            return;
        }
        let trash: Vec<PathBuf> = remaining.iter().map(|t| t.trash.clone()).collect();
        // 復元に失敗しても続ける——`restore_items` は 1 件でも見つからなければ `Err` を返すが、
        // 見つかった分は既に戻っている。ここで打ち切ると戻った実体が残る。
        let restored = LocalFileSystem::new().restore_items(&trash, None);
        for item in &remaining {
            remove_restored(&item.src);
        }
        if let Err(e) = restored {
            eprintln!(
                "{FAILURE_MARKER} ごみ箱から復元できなかった（残骸がごみ箱に残る）: {e:?} / {trash:?}"
            );
        }
    }
}

/// 復元されてきた実体を消す。**リンクは辿らない**（辿るとリンク先の実体を巻き込む。#1402）。
///
/// 失敗しても panic しない——`Drop` から呼ばれるため。ここが失敗しても、残るのは自分が所有する
/// 一時ディレクトリの中だけで、ごみ箱は既にきれいになっている。
fn remove_restored(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        // 復元されなかった（＝ごみ箱に残っている）場合はここへ来る。報告は呼び出し側が行う。
        return;
    };
    let removed = if meta.file_type().is_symlink() {
        // ジャンクション / シンボリックリンクは実体の種別で API が分かれる。両方試す。
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
    } else if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    if let Err(e) = removed {
        eprintln!(
            "{FAILURE_MARKER} 復元した実体を消せなかった: {} ({e})",
            path.display()
        );
        return;
    }
    remove_recreated_parent(path);
}

/// 復元が**作り直した**親フォルダーを片付ける。
///
/// `TempDir` が先に落ちていると、シェルの復元は消えた親ごと作り直す。中身を消したあとに空の
/// ディレクトリだけが `%TEMP%` に残るので、空のときに限って消す。
///
/// 対象は**[`temp_dir`] が作った名前のものだけ**。「`%TEMP%` 配下の空ディレクトリ」まで広げると、
/// 他人の一時ディレクトリをたまたま空のときに消しうる。`remove_dir` は中身があれば失敗するので、
/// この 2 段で「自分が作って、いま空」だけに絞れる。
fn remove_recreated_parent(path: &Path) {
    let Some(parent) = path.parent() else {
        return;
    };
    let is_ours = parent
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(TEMP_DIR_PREFIX));
    if !is_ours {
        return;
    }
    let _ = std::fs::remove_dir(parent);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::com_scope::ComScope;

    /// ガードが落ちれば、ごみ箱にも `%TEMP%` にも残らない。
    ///
    /// 走査テスト（`tests/recycle_bin_residue_test.rs`）は「禁じた形が無い」しか言わないので、
    /// このガードの中身を空にしても緑になる。**何も守らないまま緑**にならないよう、
    /// 回収が実際に効くことをここで見る。
    #[test]
    fn the_guard_takes_the_item_back_out_of_the_recycle_bin() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("guard_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let trash = {
            let (guard, result) =
                Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
            result.expect("ごみ箱へ送れる");
            assert!(!file.exists(), "前提: 送った実体は消えている");
            let trash = guard.trash_paths();
            assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない（#563）");
            assert!(trash[0].exists(), "前提: $R がごみ箱にある");
            trash
        };

        assert!(
            !trash[0].exists(),
            "ガードが落ちてもごみ箱に残っている: {:?}",
            trash[0]
        );
        assert!(
            !file.exists(),
            "戻した実体を消していない: {}",
            file.display()
        );
    }

    /// panic で巻き戻っても回収する（後始末を戻り値に置いた形との違いはここ）。
    ///
    /// **意図した panic を 1 回起こすので、`--nocapture` だと panic の行が出力に混ざる。**
    /// 赤ではない（文言でそう名乗らせている）。`set_hook` で黙らせないのは、フックが
    /// プロセス全体で 1 つしかなく、並行して走る他のテストの本当の panic まで飲み込むため。
    #[test]
    fn the_guard_takes_it_back_even_when_the_test_panics() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("panic_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let trash = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&trash);
        let file_in = file.clone();
        let caught = std::panic::catch_unwind(move || {
            let (guard, result) = Recycled::send(&LocalFileSystem::new(), &[file_in]);
            result.expect("ごみ箱へ送れる");
            *seen.lock().expect("lock") = guard.trash_paths();
            panic!("意図した panic（#1786 の後始末が drop で走ることの検査）。赤ではない");
        });
        assert!(caught.is_err(), "前提: panic している");

        let trash = trash.lock().expect("lock").clone();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");
        assert!(
            !trash[0].exists(),
            "panic で巻き戻ったのにごみ箱に残っている: {:?}",
            trash[0]
        );
        assert!(!file.exists(), "戻した実体を消していない");
    }

    /// 一時ディレクトリ名に目印と PID が入る（kill で残った回の出所を辿るため）。
    #[test]
    fn the_temp_dir_carries_the_marker_and_the_pid() {
        let dir = temp_dir();
        let name = dir
            .path()
            .file_name()
            .expect("名前がある")
            .to_string_lossy()
            .to_string();
        assert!(
            name.starts_with(TEMP_DIR_PREFIX),
            "目印が付いていない: {name}"
        );
        assert!(
            name.contains(&std::process::id().to_string()),
            "PID が入っていない: {name}"
        );
    }
}
