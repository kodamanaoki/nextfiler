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
//! # 走査で縛れないところ（#1920 / #1929）
//!
//! **ごみ箱送りがテストの外——被テストの内部で起きる形には、この規則も走査も届かない。**
//! FS 跨ぎの move は「コピーしてから出所を削除」で、その削除は `JobManager` の内部
//! （`jobs.rs`）の `delete_items` ＝ ごみ箱送りである。プロダクションコードなので走査の対象に
//! できないし（対象にすれば製品の実装そのものが違反になる）、捕捉した `$R` パスはそこで
//! 捨てられるので [`Recycled`] に渡す材料も無い。実測では、更新日時保持のテスト 2 本が
//! この経路で `top` と `a.txt` を 63 個ずつ実ごみ箱に残していた。
//!
//! そちらは [`SweptTempDir`] が受け持つ——握る材料の代わりに、ごみ箱側の「元の場所」が
//! 自分の一時ディレクトリ配下かで突き合わせる。**入口を数えて塞ぐのではなく、出口
//! （＝残骸の在り処）で塞ぐ**形なので、同じ抜け道が別の経路に増えても同じ 1 つで拾える。
//!
//! **そして掃き出しは選べない**（#1929）。#1920 では掃き出す一時ディレクトリを別の関数で
//! 配っていたが、それは**書き手が正しい方を選ぶことに賭けた**形だった——新しく実 FS を
//! 2 つ渡す move のテストを書いた人が素の一時ディレクトリを選べば、走査も
//! `the_sanctioned_guard_is_alive` も反応しないまま残骸がまた単調に増える。#1920 自身が
//! まさにその形で 149 件まで進んでいたのだから、同じ賭けをもう一度する理由が無い。
//! **このモジュールが配る入口は [`temp_dir`] 1 つ**で、返るのは常に掃き出す型である。
//!
//! （残骸は実行のたびに増えるので、この doc に出てくる件数——126 / 127 / 149——は**どれも
//! 別の時点で数えた値**である。大小に意味は無い。）
//!
//! # それでも残る穴
//!
//! **縛れているのは「このモジュールが配る入口」だけ。** 素の [`tempfile::tempdir`] を呼べば
//! 掃き出しは付かず、`tests/recycle_bin_residue_test.rs` の走査も
//! `tests/temp_file_ownership_test.rs`（禁じているのは `NamedTempFile::new(` だけ）も反応しない
//! ——#1929 が塞いだのと同じ失敗が、選ぶ相手の名前を変えれば作れる。しかも
//! `docs/dev/development/testing_strategy.md` は infra テストに `tempfile::tempdir()` を
//! 勧めているので、**書き手が自然に選ぶのはそちらである**（同じ節にごみ箱の但し書きを足した）。
//!
//! ここを機械で塞ぐには、リポジトリ全体に 456 か所ある素の一時ディレクトリを相手にすることに
//! なる。「実 FS を作るファイルの中の `tempfile::tempdir()`」で絞る形は #1682 の偽陽性へ戻るので
//! 採らなかった。**在ることを書いておくのが今できる正直な扱い**である。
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
//!
//! **掃き出しはそう言い切れない。** [`temp_dir`] は何も送っていない回でも列挙を 1 回払う
//! （#1929 で opt-in をやめた代金）。同じごみ箱に 0 / 40 / 120 / 280 件を入れて測ると、
//! 当たり 0 件の掃き出しは **1 件あたり約 0.10ms・切片はほぼ 0**——ごみ箱が空なら 40〜100µs、
//! 280 件なら 26〜30ms。`cargo test --lib` が一時ディレクトリを作る回数（ヘルパー経由を含めて
//! 41）ぶん掛かるので、**費用は利用者のごみ箱の件数に正比例する**。
//!
//! **ごみ箱が空なら壁時計には出ない。** `cargo test --lib` を 3 回ずつ測って 5.00 / 5.03 /
//! 4.72 秒（#1929 の変更前）に対し 5.32 / 4.86 / 5.09 秒（変更後）で、差は実行ごとのばらつきに
//! 埋もれる。**目に見えるのはごみ箱が数百件を超えてから**で、そのときも直し方は
//! 「ごみ箱を空にする」であって「ガードを opt-in へ戻す」ではない。
//!
//! 「数えるだけにして復元はしない」形なら安くなる、とは**ならない**。掛かっているのは列挙と
//! 全件のプロパティ読み出しで、それは数えるだけでも同額である。復元が足す費用は**当たった
//! 件にしか掛からない**（#1929 の実測で 85ms/件。上の 72〜783ms は 115 件のごみ箱で 1 件ずつ
//! 測った範囲で、こちらは 280 件を続けて戻したときの平均）ので、案として比べた時点で消える。

use std::path::{Path, PathBuf};

use crate::domain::error::AppError;
use crate::domain::file_system::{
    DeleteOutcome, ShellActionFileSystem, TrashedItem, WritableFileSystem,
};
use crate::infrastructure::local_filesystem::{LocalFileSystem, shell_action};

/// ごみ箱を使うテストの一時ディレクトリ名に入れる目印。
///
/// プロセスごと kill されて `Drop` が走らなかった回の残骸を、ごみ箱の「元の場所」から
/// 判別するためのもの。
pub const TEMP_DIR_PREFIX: &str = "nextfiler_test_";

/// 目印と PID を名前に入れた素の一時ディレクトリ。**掃き出しは付かない。**
///
/// 公開しない。掃き出さない一時ディレクトリを配る入口が在ること自体が #1929 の欠陥で、
/// それは `tests/recycle_bin_residue_test.rs` の `the_sanctioned_guard_is_alive` が縛っている。
fn marked_temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("{TEMP_DIR_PREFIX}{}_", std::process::id()))
        .tempdir()
        .expect("テスト用一時ディレクトリの作成に失敗しました")
}

/// ごみ箱を使うテストの一時ディレクトリ。**このモジュールが配る唯一の入口**（#1929）。
///
/// 名前に [`TEMP_DIR_PREFIX`] と PID が入り（#1786）、落ちるときに**この下から**ごみ箱へ
/// 入った項目を掃き出す（#1920）。ごみ箱へ送る材料は**必ずこの下に作る**こと——素の
/// [`tempfile::TempDir::new`] だと `.tmpXXXXXX` という区別の付かない名前になり、kill で
/// 残った回の出所が分からなくなるうえ、掃き出しも付かない。
///
/// # 掃き出しを選ばせない
///
/// #1920 では掃き出す型を別の関数（`swept_temp_dir`）で配っていた。だが**どちらを選ぶかを
/// 書き手に委ねた時点で、選び損ねた回は黙って残骸を増やす**——ジョブ内部のごみ箱送りは
/// 走査で縛れないので、赤にもならない。だから入口を 1 つにして、選択肢を消した。
///
/// 代金（何も送っていない回でも列挙 1 回）はモジュール doc の「値段」節にある。
///
/// テストが自分でごみ箱へ送る分は [`Recycled`] が握る。両方が起きてよい——掃き出しは
/// 「まだごみ箱に在るもの」しか動かさないので、先に落ちた [`Recycled`] が戻した分は
/// 対象にならない。
///
/// # COM 初期化が要る
///
/// 掃き出しはごみ箱の列挙とプロパティ読み出しを通るので、**`ComScope` を張ったテストで
/// 使うこと**（プロパティキーの解決からして `CO_E_NOTINITIALIZED` で落ちる。実測）。
/// 張り忘れは**構築の時点で panic** させる——`Drop` の中まで持ち越すと報告できるのは
/// [`FAILURE_MARKER`] の `eprintln!` だけで、**残骸が黙って増える**側へ倒れる。それは
/// #1786 / #1920 とまったく同じ結末なので、赤くできる場所で赤くする。
pub fn temp_dir() -> SweptTempDir {
    // COM を張り忘れた回を**ここで**落とす。`Drop` まで持ち越すと `eprintln!` しか出せない。
    shell_action::deleted_from_key()
        .expect("掃き出しの下準備に失敗しました（`ComScope` を張っていますか）");
    SweptTempDir {
        temp: marked_temp_dir(),
    }
}

/// [`temp_dir`] が返す一時ディレクトリ。落ちるときに**この下から**ごみ箱へ入った項目を
/// 掃き出す（#1920）。
///
/// 作る入口は [`temp_dir`] だけで、このモジュールは掃き出さない一時ディレクトリを配らない
/// （#1929）。素の [`tempfile::tempdir`] を直に呼ぶ経路までは縛れない（モジュール doc の
/// 「それでも残る穴」）。
///
/// # なぜ [`Recycled`] では足りないのか
///
/// [`Recycled`] は**テスト自身が呼んだ** `delete_items` の戻り値（`$R` パス）を握る。だが
/// FS 跨ぎの move は「コピーしてから出所を削除」で、その削除は `JobManager` の内部
/// （`jobs.rs`）で起きる——しかもコメントのとおり「ごみ箱内パスは Undo に使わない」ので
/// **捕捉結果はそこで捨てられる**。テストの側には握るものが何も渡ってこない。
///
/// `tests/recycle_bin_residue_test.rs` の走査も届かない。あれは「テストが素の `delete_items` を
/// 書いていない」ことを見るもので、プロダクションコードの中の呼び出しは対象外である
/// （対象にすれば製品の実装そのものが違反になる）。**#1786 の網の、既知でなかった抜け道**で、
/// 実測では `top` と `a.txt` が 63 個ずつ実ごみ箱に溜まっていた。
///
/// # 突き合わせは「元の場所」
///
/// 握る材料が無いので、代わりにごみ箱側の「元の場所」（`System.Recycle.DeletedFrom`）が
/// この一時ディレクトリの配下かで選ぶ。名前に [`TEMP_DIR_PREFIX`] と PID が入っている
/// （#1786）ので、**利用者の項目を巻き込む余地は無い**——実測でも、同じごみ箱に入っていた
/// 利用者自身の 48 件は範囲の外だった。
///
/// # 順序は構造で決める
///
/// 掃き出しは**復元**なので、戻ってきた実体を誰かが消さなければ残骸が `%TEMP%` へ移るだけに
/// なる（#1708 に戻る）。[`Recycled`] はそれを自前の削除で解いたが、こちらは
/// **`TempDir` を自分のフィールドに持つ**ことで解く——自分の `Drop::drop` はフィールドより
/// 先に走るので、「掃き出す → `TempDir` が中身ごと消す」の順序が言語規則で決まる。
/// ローカル変数の宣言順（逆順に落ちる）に依存しないので、使う側が並べ方を間違えられない。
///
/// # COM 初期化が要る
///
/// [`temp_dir`] の doc を見ること（張り忘れは構築の時点で panic する）。
///
/// # `Drop` で panic しないこと
///
/// [`Recycled`] と同じ。失敗しても [`FAILURE_MARKER`] を付けて `eprintln!` するだけにする。
pub struct SweptTempDir {
    temp: tempfile::TempDir,
}

impl SweptTempDir {
    /// 一時ディレクトリのパス。[`tempfile::TempDir::path`] と同じもの。
    pub fn path(&self) -> &Path {
        self.temp.path()
    }
}

impl Drop for SweptTempDir {
    fn drop(&mut self) {
        let root = self.temp.path();
        let (tried, result) = shell_action::restore_items_deleted_under(root, None);
        if let Err(e) = result {
            eprintln!(
                "{FAILURE_MARKER} ごみ箱から掃き出せなかった（残骸がごみ箱に残る）: {e:?} / \
                 {tried} 件中 / {}",
                root.display()
            );
        }
        // 戻ってきた実体はここでは消さない。この直後に `temp` フィールドが落ちて丸ごと消える。
    }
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

    /// 握っているごみ箱内パス。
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
        let (_, restored) = LocalFileSystem::new().restore_items(&trash, None);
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

    /// **ガードを渡さずに**送られた項目も、一時ディレクトリの側が掃き出す（#1920）。
    ///
    /// ここでの素の `delete_items` は違反の再現ではなく、**被テストの内部で起きるごみ箱送り**
    /// （`jobs.rs` の FS 跨ぎ move の出所削除）の再現である。テスト側に `$R` パスが渡って
    /// こない形を、このファイルの中だけで作れる最小の形にした。
    ///
    /// 直下と入れ子の両方を送る。`is_under` は「同じ」と「配下」の 2 つの枝を持つので、
    /// 片方だけだともう片方を落とした実装が緑のまま通る。
    ///
    /// **一時ディレクトリが残っていないことも見る。** 復元は元の場所を作り直すので、掃き出しが
    /// `TempDir` より**後**に走る形（＝順序を構造で決めていない形）だと、残骸はごみ箱から
    /// `%TEMP%` へ移るだけになる（#1708 に戻る）。ごみ箱側しか見ないと、その付け替えが緑で通る。
    #[test]
    fn the_sweep_takes_back_what_the_code_under_test_recycled() {
        let _com = ComScope::new();
        let root;
        let trash = {
            let swept = temp_dir();
            root = swept.path().to_path_buf();
            let nested = swept.path().join("src");
            std::fs::create_dir(&nested).expect("create_dir");
            let at_root = swept.path().join("sweep_probe.txt");
            let in_nested = nested.join("sweep_probe.txt");
            std::fs::write(&at_root, b"x").expect("write");
            std::fs::write(&in_nested, b"x").expect("write");

            let trashed = LocalFileSystem::new()
                .delete_items(&[at_root, in_nested], None, None, None, None)
                .expect("ごみ箱へ送れる");
            assert_eq!(trashed.len(), 2, "ごみ箱内パスを捕捉できていない（#563）");
            let trash: Vec<PathBuf> = trashed.iter().map(|t| t.trash.clone()).collect();
            assert!(
                trash.iter().all(|p| p.exists()),
                "前提: $R がごみ箱にある: {trash:?}"
            );
            trash
        };

        let left: Vec<&PathBuf> = trash.iter().filter(|p| p.exists()).collect();
        assert!(
            left.is_empty(),
            "掃き出しが落ちてもごみ箱に残っている: {left:?}"
        );
        assert!(
            !root.exists(),
            "戻した実体が %TEMP% に残っている（掃き出しが TempDir より後に走った）: {}",
            root.display()
        );
    }

    /// panic で巻き戻っても掃き出す（[`Recycled`] と同じ理由・同じ形）。
    ///
    /// **意図した panic を 1 回起こすので、`--nocapture` だと panic の行が出力に混ざる。**
    #[test]
    fn the_sweep_runs_even_when_the_test_panics() {
        let _com = ComScope::new();
        let trash = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&trash);
        let caught = std::panic::catch_unwind(move || {
            let swept = temp_dir();
            let file = swept.path().join("sweep_panic_probe.txt");
            std::fs::write(&file, b"x").expect("write");
            let trashed = LocalFileSystem::new()
                .delete_items(std::slice::from_ref(&file), None, None, None, None)
                .expect("ごみ箱へ送れる");
            *seen.lock().expect("lock") = trashed.iter().map(|t| t.trash.clone()).collect();
            panic!("意図した panic（#1920 の掃き出しが drop で走ることの検査）。赤ではない");
        });
        assert!(caught.is_err(), "前提: panic している");

        let trash = trash.lock().expect("lock").clone();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");
        assert!(
            !trash[0].exists(),
            "panic で巻き戻ったのにごみ箱に残っている: {:?}",
            trash[0]
        );
    }

    /// **範囲の外には触らない。**
    ///
    /// 掃き出しは利用者の実ごみ箱を相手にする。実測でも、テスト残骸 127 件と同じごみ箱に
    /// 利用者自身の項目が 48 件入っていた。**フィルターが効かず全件掃く**型の変異
    /// （`is_under` を握り潰す・`root` を無視する）は、他の 2 本では捕まらない——あちらは
    /// 掃き出しが効きすぎても緑になる。
    ///
    /// 一方、接頭辞の取り違えのような**範囲の境界**の変異はここでは捕まらない
    /// （`temp_dir` の兄弟同士は名前の長さが揃うので接頭辞関係にならない）。そちらは
    /// `shell_action` の `sweep_tests::the_scope_is_the_directory_itself_and_below_it_only` が持つ。
    #[test]
    fn the_sweep_leaves_everything_outside_its_own_directory() {
        let _com = ComScope::new();
        // 別の一時ディレクトリから送る。後始末は [`Recycled`] が持つので、掃き出しが
        // 何もしなくても残骸にはならない。
        let outside = temp_dir();
        let file = outside.path().join("outsider.txt");
        std::fs::write(&file, b"x").expect("write");
        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");

        drop(temp_dir());

        assert!(
            trash[0].exists(),
            "自分の一時ディレクトリの外の項目を掃き出した: {:?}",
            trash[0]
        );
    }

    /// 一時ディレクトリ名に目印と PID が入る（kill で残った回の出所を辿るため）。
    ///
    /// **`ComScope` が要る。** 掃き出しが opt-in でなくなった（#1929）ので、名前しか見ない
    /// このテストでも構築の時点で COM を引く。
    #[test]
    fn the_temp_dir_carries_the_marker_and_the_pid() {
        let _com = ComScope::new();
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
