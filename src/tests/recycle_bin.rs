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
//! # プロセスごと kill された回（#1935）
//!
//! `Drop` はプロセスの強制終了までは救えない（タイムアウトでの kill、二重 panic の abort）。
//! だから [`temp_dir`] が作る一時ディレクトリ名に [`TEMP_DIR_PREFIX`] と PID を入れて、
//! **後から自分の残骸だと判別できる**ようにしてある。ごみ箱は項目の「元の場所」を保持するので、
//! ファイル名を fixture ごとに書き換えなくても、この 1 つの目印で全サイトぶんの残骸が分かる。
//!
//! #1786 の時点では判別できるところで止めていたが、**判別できるなら回収もできる**。
//! [`temp_dir`] はプロセスにつき 1 回、`%TEMP%` から「目印が付いていて・自分ではなく・
//! プロセスがもう存在しない PID」の一時ディレクトリを探し、ごみ箱ごと片付ける
//! （[`reap_orphans`]）。**居ないと言い切れるときだけ掃除する**ので、他のセッションで走って
//! いる `cargo test` の一時ディレクトリは対象にならない。
//!
//! **利用者の項目は依然として対象外。** 戻すのは「目印の付いた場所から送られた」ものだけで、
//! 判定材料はごみ箱側の「元の場所」である。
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
use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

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
    reap_orphans_once();
    SweptTempDir {
        temp: marked_temp_dir(),
    }
}

/// 落ちた回の残骸を回収する（#1935）。**プロセスにつき 1 回**だけ走る。
///
/// 一時ディレクトリを作るたびに走らせても拾えるものは増えない（対象は自分より前の回の
/// 残骸で、この実行中に増えることはない）。費用は下の [`reap_orphans`] のとおり。
fn reap_orphans_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(reap_orphans);
}

/// **もう走っていない回**が残した一時ディレクトリを、ごみ箱ごと片付ける（#1935）。
///
/// # なぜ 3 段目が要るのか
///
/// [`Recycled`] も [`SweptTempDir`] も `Drop` で走るので、**プロセスごと落ちた回には
/// どちらも届かない**（タイムアウトでの kill、二重 panic の abort）。#1786 の時点では
/// 「原理的に片付かないので、代わりに後から自分の残骸だと判別できるようにする」として
/// 名前に目印と PID を入れるところで止めていた——だが**判別できるなら回収もできる**。
///
/// #1935 で報告された状態（一時ディレクトリが実体ごと残り、送った 3 件のうち 1 件だけが
/// ごみ箱に居る）は、この形——[`Recycled::drop`] が「全件戻す → 戻った実体を消す」の
/// **戻す途中**で落ちた回——にちょうど一致する。負荷を掛けた 1,136 巡でも再現しなかった
/// ので断定はできないが、**落ちた回を拾える段が無いこと自体が穴**である。
///
/// # 誰の残骸かを 3 条件で決める
///
/// 1. 名前が `<TEMP_DIR_PREFIX><pid>_…`（[`marked_temp_dir`] が作る形）
/// 2. `<pid>` が自分ではない
/// 3. `<pid>` の**プロセスが存在しないと確かめられた**（[`process_exists`]）
///
/// 3 が要る——他のセッションの `cargo test` が**いま走っている**一時ディレクトリを消すと、
/// 相手のテストを壊す。判定は「居ないと言い切れるときだけ掃除する」側へ倒してあるので、
/// PID が再利用されていた場合も掃除を見送るだけで済む。
///
/// 利用者の項目を巻き込む余地は無い（1 の目印が付いた場所から送られたものだけを戻す）。
///
/// # 値段
///
/// 通常は `%TEMP%` の列挙 1 回だけ。**ごみ箱を列挙するのは残骸が見つかったときだけ**
/// なので、片付いている限り追加の費用は掛からない（ごみ箱の列挙は中身に比例する。#1571）。
fn reap_orphans() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(orphan_pid) else {
            continue;
        };
        if pid == std::process::id() || process_exists(pid) {
            continue;
        }
        reap_one(&entry.path());
    }
}

/// 残骸 1 つぶんの回収——**中身を空にしてから**ごみ箱の分を戻し、ディレクトリごと消す。
///
/// [`SweptTempDir::drop`] と同じ「戻す → 消す」だが、あちらは自分が持つ `TempDir` を相手に
/// するのに対し、こちらは**落ちた回が残した任意の状態**を相手にする。その違いが 2 つの
/// 手当てを要求する。
///
/// # 先に空にするのは、確認ダイアログを出さないため
///
/// `restore_items_deleted_under` の doc が名指ししているとおり、**元の場所に同名が
/// 再作成されていると、シェルの上書き確認がデスクトップ所有のモーダルとして出る**。
/// あちらは「一時ディレクトリごと消える前提」で成り立っていたが、こちらにその前提は無い
/// ——落ちた回は「送ったあと同じ名前を作り直した」状態でも止まりうる。そこで**復元より前に
/// 中身を空にして、衝突する相手を消しておく**。誰も操作しないダイアログの前で `cargo test`
/// が止まる（#1922 と同じ形）のを、順序だけで防げる。
///
/// **ディレクトリ自体は残す。** [`reap_orphans`] が `$R` を名指しする材料は「`%TEMP%` に在る
/// 目印付きディレクトリ」なので、先に消すと次の段が突き合わせる相手を失う。
///
/// **空にできなかった回は復元へ進まない。** 消し残しがあるまま `undelete` すると、防ごうと
/// していたモーダルがそのまま出る（アクセス拒否、別プロセスの非共有ハンドル）。しかも
/// 止まるのは `temp_dir()` を呼んだテスト実行なので、後段の [`remove_dir_complaint`] にも
/// 到達しない。**残骸を 1 回見送るほうが、誰も操作しないダイアログで CI を止めるより軽い。**
///
/// # 戻せなかった回はディレクトリを残す
///
/// 上と同じ理由で、復元が `Err` のときに撤去してしまうと、ごみ箱に残った `$R` を
/// **次回以降どの段からも拾えなくなる**（[`FAILURE_MARKER`] の 1 行だけが残る）。シェルが
/// 一時的に忙しかっただけの回もあるので、名指しする材料は次の実行のために置いていく。
///
/// 失敗しても panic しない（呼ばれるのは `temp_dir()` の中＝テスト本体の途中）。
fn reap_one(dir: &Path) {
    if let Some(complaint) = clear_dir_complaint(dir) {
        eprintln!(
            "{FAILURE_MARKER} 落ちた回の残骸を空にできなかったので復元を見送った\
             （次の実行で再試行する）: {complaint}"
        );
        return;
    }
    let (tried, result) = shell_action::restore_items_deleted_under(dir, None);
    if let Err(e) = result {
        eprintln!(
            "{FAILURE_MARKER} 落ちた回の残骸をごみ箱から戻せなかった（次の実行で再試行する）: \
             {e:?} / {tried} 件中 / {}",
            dir.display()
        );
        return;
    }
    if let Some(complaint) = remove_dir_complaint(dir) {
        eprintln!("{FAILURE_MARKER} 落ちた回の{complaint}");
    }
}

/// ディレクトリの**中身だけ**を消す（ディレクトリ自身は残す）。**空にできなければ苦情を返す。**
///
/// # 消した結果は読み直して確かめる
///
/// 各 `remove_*` の戻り値ではなく、**もう一度列挙して残りが無いこと**で測る。呼び出し側が
/// この答えに賭けているのは「同名の実体がもう無い」という一点で、それは削除が成功したかでは
/// なく**いま在るか**である（[`in_bin`] や `shell_action::vanished` と同じ規則）。
///
/// 「もう無い」（`NotFound`）は空と同じに扱う。列挙そのものに失敗した回は**空だと言い切れない**
/// ので苦情にする——測れなかったことを「大丈夫」へ畳まない。
fn clear_dir_complaint(dir: &Path) -> Option<String> {
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries.flatten() {
                remove_entry(&entry.path());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(format!("中身を列挙できなかった: {} ({e})", dir.display())),
    }
    match std::fs::read_dir(dir) {
        Ok(rest) => leftover_complaint(dir, rest.map(|e| e.map(|e| e.path()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(format!(
            "空になったか確かめられなかった: {} ({e})",
            dir.display()
        )),
    }
}

/// 読み直した中身から苦情を決める（FS を起こさない純粋部分）。
///
/// **entry ごとの `Err` を捨てない。** `flatten()` で畳むと、列挙の開始には成功したが途中の
/// entry で失敗した回が「0 件だった」＝空になったと読まれ、**同名の実体が残ったまま復元へ
/// 進む**——[`reap_one`] が避けようとしている上書き確認モーダルがそのまま出る。ここも
/// 「測れなかった」を「大丈夫」へ畳まない側に倒す。
fn leftover_complaint(
    dir: &Path,
    entries: impl Iterator<Item = std::io::Result<PathBuf>>,
) -> Option<String> {
    let mut left = Vec::new();
    for entry in entries {
        match entry {
            Ok(path) => left.push(path),
            Err(e) => {
                return Some(format!(
                    "中身を最後まで列挙できなかった: {} ({e})",
                    dir.display()
                ));
            }
        }
    }
    (!left.is_empty())
        .then(|| format!("消せなかった中身が残っている: {left:?} / {}", dir.display()))
}

/// 1 項目を種別に応じて消す。失敗は握る——空になったかは [`clear_dir_complaint`] が読み直す。
///
/// 種別は `symlink_metadata` で見る（リンクを辿ると実体を巻き込む。#1402）。
fn remove_entry(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let _ = if meta.file_type().is_symlink() {
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
    } else if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
}

/// `<TEMP_DIR_PREFIX><pid>_<乱数>` から PID を取り出す。この形でなければ `None`。
///
/// 末尾の `_` まで含めて要求する——[`marked_temp_dir`] が渡す接頭辞がその形なので、
/// `_` が無いものは `tempfile` が付ける乱数と PID の境目が決まらない。**境目が決まらない
/// ものは自分の残骸ではない**として扱う（曖昧なまま消しにいかない）。
fn orphan_pid(name: &str) -> Option<u32> {
    let (pid, _) = name.strip_prefix(TEMP_DIR_PREFIX)?.split_once('_')?;
    pid.parse().ok()
}

/// その PID のプロセスがまだ走っているか。**居ないと言い切れるときだけ `false`**（#1935）。
///
/// # 開けたことは走っている証拠にならない
///
/// 終了したプロセスでも、その**プロセスオブジェクトへのハンドルが誰かに残っている**間は
/// `OpenProcess` が成功する（実測。`cmd /c exit` を `wait` したあとでも開けた）。開けた
/// だけで「居る」と読むと、落ちた回の残骸が永久に掃除されない。だから終了コードまで見て、
/// `STILL_ACTIVE` のときだけ走っていると答える。
///
/// # 迷ったら「居る」
///
/// `OpenProcess` が失敗する理由は「居ない」だけではない（権限・保護プロセス）。存在しない
/// PID だけが `ERROR_INVALID_PARAMETER` を返すので、それ以外の失敗も、終了コードを引けなかった
/// 場合も「居る」と読む——掃除を**見送る**側へ倒しておけば、判定を外しても他人の実行中の
/// テストを壊さない。
fn process_exists(pid: u32) -> bool {
    // SAFETY: `OpenProcess` は失敗を `Result` で返す。成功したハンドルはその場で閉じる。
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => {
            let mut code = 0u32;
            // SAFETY: 直前に `OpenProcess` が返した有効なハンドル。`code` は有効な書き込み先。
            //         `PROCESS_QUERY_LIMITED_INFORMATION` で `GetExitCodeProcess` は引ける。
            let running = match unsafe { GetExitCodeProcess(handle, &mut code) } {
                Ok(()) => code == STILL_ACTIVE.0 as u32,
                Err(_) => true,
            };
            // SAFETY: 直前まで使っていた有効なハンドル。
            unsafe {
                let _ = CloseHandle(handle);
            }
            running
        }
        Err(e) => e.code() != windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0),
    }
}

/// 一時ディレクトリを撤去する。**残ったら苦情の文言を返す**（`None` なら片付いた）。
///
/// `tempfile::TempDir` の `Drop` も `remove_dir_all` を呼ぶが、**その失敗は握り潰される**ので、
/// 戻ってきた実体が `%TEMP%` に残っても誰も気付かない（#1708 と同じ形）。撤去を自分で行って
/// 結果を返すことで、報告するかどうかを呼び出し側が決められるようにする。
///
/// 文言を返して `eprintln!` は呼び出し側に任せるのは、**赤くできる場所でテストするため**——
/// `Drop` の中から標準エラーへ出してしまうと、出たかどうかを assert できない。
fn remove_dir_complaint(root: &Path) -> Option<String> {
    match std::fs::remove_dir_all(root) {
        Ok(()) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(format!(
            "一時ディレクトリを撤去できなかった（残骸が %TEMP% に残る）: {} ({e})",
            root.display()
        )),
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
/// なる（#1708 に戻る）。**`TempDir` を自分のフィールドに持つ**ことでその順序を言語規則に
/// させている——自分の `Drop::drop` はフィールドより先に走るので、ローカル変数の宣言順
/// （逆順に落ちる）に依存せず、使う側が並べ方を間違えられない。
///
/// ただし**撤去そのものは自分で行う**（#1935）。`TempDir` に任せると `remove_dir_all` の
/// 失敗を `tempfile` が握り潰し、残骸が `%TEMP%` に残っても誰も気付かない。フィールドは
/// 順序と所有（名前・kill された回の目印）のために持ち続ける。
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
        let root = self.temp.path().to_path_buf();
        let (tried, result) = shell_action::restore_items_deleted_under(&root, None);
        if let Err(e) = result {
            eprintln!(
                "{FAILURE_MARKER} ごみ箱から掃き出せなかった（残骸がごみ箱に残る）: {e:?} / \
                 {tried} 件中 / {}",
                root.display()
            );
        }
        // 戻ってきた実体は**ここで消して、残ったら報告する**（#1935）。この直後に `temp` が
        // 落ちて同じ `remove_dir_all` を呼ぶが、`tempfile` は**その失敗を握り潰す**ので、
        // 任せきりにすると残骸がごみ箱から `%TEMP%` へ移っただけの状態が黙って通る
        // （#1708 に戻る）。二重に消すことにはならない——消えていれば `NotFound` で
        // どちらも何もしない。
        if let Some(complaint) = remove_dir_complaint(&root) {
            eprintln!("{FAILURE_MARKER} {complaint}");
        }
    }
}

/// ごみ箱へ送った項目を握り、`Drop` で必ず回収するガード。
///
/// # 回収の手順
///
/// 1. `restore_items`（`undelete` verb）で**元の場所へ戻す**
/// 2. 戻ってきた実体を素の `std::fs` で消す
/// 3. **`$R` が本当にごみ箱から消えたかを実体で確かめ**、残っていれば [`FAILURE_MARKER`] を出す
///
/// 3 が要る（#1935）。シェルは復元を握り潰しても `S_OK` を返すので、`Result` だけを見ていると
/// ごみ箱に残ったまま「成功」を名乗る。掃き出しの側（`restore_items_deleted_under`）は
/// #1920 の時点から実体で測っていたが、こちらには入っていなかった。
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
        // 在否は [`in_bin`] で見る。**測れなかった回は対象に残す**——取りこぼすと残骸になる。
        let remaining: Vec<TrashedItem> = self
            .trashed
            .iter()
            .filter(|t| in_bin(&t.trash) != Some(false))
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
        // **`Ok` を実績にしない**（#1935）。シェルは復元を握り潰しても `S_OK` を返すので、
        // 戻り値だけを見ていると「ごみ箱に残ったまま無言で通る」——[`remove_restored`] も
        // 実体が無ければ黙って返るので、**どこにも目印が出ない**。掃き出しの側は初めから
        // 実体で測っていた（`restore_items_deleted_under`）が、こちらには入っていなかった。
        //
        // 報告するかは「確かに在る」ときだけ（`== Some(true)`）。測れなかっただけの回に
        // 目印を出すと、本当の残骸と区別が付かなくなる——上の絞り込みとは**逆向きに畳む**。
        let left: Vec<&PathBuf> = trash.iter().filter(|p| in_bin(p) == Some(true)).collect();
        if !left.is_empty() {
            eprintln!(
                "{FAILURE_MARKER} ごみ箱から戻らなかった（残骸がごみ箱に残る）: {left:?} / \
                 復元の戻り値={restored:?}"
            );
        }
    }
}

/// この `$R` がまだごみ箱に在るか。確認そのものに失敗したら `None`（#1935）。
///
/// 在否は `symlink_metadata` で見る（`exists()` はリンクを辿るので、リンク項目の `$R` が
/// 壊れたリンクだと「無い」と答え、残骸を取りこぼす）。
///
/// # 「測れなかった」を畳む向きは、問いによって逆になる
///
/// - **何を戻すか**を決めるときは「在る」側へ倒す（`!= Some(false)`）。余分に戻しても
///   `restore_items` が「見つからない」と答えるだけだが、取りこぼすと残骸が残る。
/// - **残骸を報告するか**を決めるときは「無い」側へ倒す（`== Some(true)`）。測れなかった
///   だけの回に目印を出すと、本当の残骸と区別が付かなくなる。
///
/// `is_ok()` の 1 つの述語に畳むと、この 2 つの向きを同時には表せない
/// （`shell_action::vanished` が `Option<bool>` を返すのと同じ理由）。
fn in_bin(trash: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(trash) {
        Ok(_) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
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

    /// `$R` の在否は 3 値で答える——**「無い」と「測れなかった」を同じ枠に載せない**（#1935）。
    ///
    /// `is_ok()` の 1 つに畳むと、`Drop` の絞り込み（測れない回も戻しにいく）と残骸の報告
    /// （測れない回は報告しない）を**逆向きに畳めなくなる**。
    #[test]
    fn presence_in_the_bin_tells_absent_apart_from_unmeasurable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let there = dir.path().join("there.txt");
        std::fs::write(&there, b"x").expect("write");

        assert_eq!(in_bin(&there), Some(true), "在るものは在る");
        assert_eq!(
            in_bin(&dir.path().join("missing.txt")),
            Some(false),
            "無いものは無い"
        );
        // 「無い」ではなく「問い合わせが成立しなかった」——Win32 へ渡せない綴り（NUL 入り）は
        // `NotFound` ではない `Err` になる。ここを `Some(false)` へ畳む変異は、上の 2 つでは
        // 捕まらない。
        assert_eq!(
            in_bin(Path::new("C:\\nextfiler_\0_probe")),
            None,
            "測れなかったのを「無い」と答えている"
        );
    }

    /// 撤去できなければ**苦情を返す**（黙って `%TEMP%` に残さない）。
    ///
    /// `tempfile::TempDir` の `Drop` は `remove_dir_all` の失敗を握り潰すので、任せきりだと
    /// 残骸が黙って残る（#1708 の形）。共有を許さないハンドルを開いたまま撤去させて、
    /// 失敗が言葉になることを見る。
    #[test]
    fn a_directory_that_cannot_be_removed_comes_back_as_a_complaint() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let locked = dir.path().join("locked.txt");
        std::fs::write(&locked, b"x").expect("write");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .expect("共有なしで開ける");

        let complaint = remove_dir_complaint(dir.path());
        assert!(
            complaint.is_some_and(|c| c.contains(&dir.path().display().to_string())),
            "撤去できなかったのに苦情が出ていない"
        );

        drop(held);
        assert_eq!(
            remove_dir_complaint(dir.path()),
            None,
            "撤去できたのに苦情が出ている"
        );
        assert_eq!(
            remove_dir_complaint(dir.path()),
            None,
            "既に無いのは失敗ではない（2 回消しても苦情にならない）"
        );
    }

    /// 中身を空にできなければ**苦情を返す**（復元へ進ませないため）。
    ///
    /// 消し残しがあるまま `undelete` すると、防ごうとしていた上書き確認モーダルがそのまま
    /// 出て `cargo test` が止まる。**各 `remove_*` の戻り値ではなく読み直しで測る**ので、
    /// 「消したつもり」で通す形にはならない。
    #[test]
    fn a_directory_that_cannot_be_emptied_comes_back_as_a_complaint() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let nested = dir.path().join("sub");
        std::fs::create_dir(&nested).expect("create_dir");
        std::fs::write(nested.join("deep.txt"), b"x").expect("write");
        let locked = dir.path().join("locked.txt");
        std::fs::write(&locked, b"x").expect("write");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .expect("共有なしで開ける");

        let complaint = clear_dir_complaint(dir.path()).expect("空にできないのに苦情が出ていない");
        assert!(
            complaint.contains("locked.txt"),
            "残ったものを名指ししていない: {complaint}"
        );
        assert!(
            !nested.exists(),
            "消せるものまで諦めている（1 件の失敗で打ち切っている）"
        );

        drop(held);
        assert_eq!(
            clear_dir_complaint(dir.path()),
            None,
            "空にできたのに苦情が出ている"
        );
        assert!(dir.path().exists(), "ディレクトリ自体を消している");
        assert_eq!(
            clear_dir_complaint(&dir.path().join("gone")),
            None,
            "もう無いのは失敗ではない"
        );
    }

    /// **列挙の途中で失敗した回を「空だった」と読まない。**
    ///
    /// `read_dir` の開始が成功しても、各 entry の取得は失敗しうる。`flatten()` で畳むと
    /// その回は 0 件＝空と読まれ、同名の実体が残ったまま復元へ進んで上書き確認モーダルが
    /// 出る。ロックされたファイルのテストが固定しているのは**削除の失敗**の枝なので、
    /// この枝はここで固定する（実 FS で entry ごとの失敗を作り出せないため、判定だけを
    /// 純粋部分に切り出してある）。
    #[test]
    fn a_listing_that_breaks_midway_is_not_read_as_empty() {
        let dir = Path::new("C:\\probe");
        let err = || std::io::Error::other("列挙に失敗");

        assert_eq!(leftover_complaint(dir, std::iter::empty()), None, "空は空");
        assert!(
            leftover_complaint(dir, [Ok(dir.join("a.txt"))].into_iter())
                .is_some_and(|c| c.contains("a.txt")),
            "残ったものを名指ししていない"
        );
        // **失敗だけの回**——`flatten()` に畳む変異はここで `None` を返して落ちる。
        assert!(
            leftover_complaint(dir, [Err(err())].into_iter()).is_some(),
            "列挙に失敗したのを「空」と読んでいる"
        );
        assert!(
            leftover_complaint(dir, [Ok(dir.join("a.txt")), Err(err())].into_iter()).is_some(),
            "途中で失敗したのに苦情が出ていない"
        );
    }

    /// 一時ディレクトリ名から PID を取り出す。**境目が決まらない名前は自分の残骸と読まない。**
    #[test]
    fn only_a_marked_name_with_a_pid_names_an_orphan() {
        assert_eq!(
            orphan_pid(&format!("{TEMP_DIR_PREFIX}4242_aBcDeF")),
            Some(4242)
        );
        assert_eq!(orphan_pid("nextfiler_4242_aBcDeF"), None, "目印が違う");
        assert_eq!(
            orphan_pid(&format!("{TEMP_DIR_PREFIX}4242")),
            None,
            "区切りが無いと乱数との境目が決まらない"
        );
        assert_eq!(
            orphan_pid(&format!("{TEMP_DIR_PREFIX}abc_aBcDeF")),
            None,
            "PID が数でない"
        );
        assert_eq!(orphan_pid(".tmpAbCdEf"), None, "素の一時ディレクトリ");
    }

    /// 掃除役を直接呼ぶテストを直列化する関門。
    ///
    /// [`reap_orphans`] は `%TEMP%` **全域**を相手に「死んだ PID のディレクトリ」を消す。
    /// 掃除役を呼ぶテストと、掃除役に見せるための残骸を組み立てるテストが並行に走ると、
    /// **組み立ての途中で相手に消される**（`write` が `NotFound` で落ちる）。共有資源を
    /// 握る側を数える形にはできない（`%TEMP%` は誰のものでもない）ので、呼ぶ側を並べない。
    fn reaper_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// **開けたことは走っている証拠にならない**（#1935）。
    ///
    /// 終了したプロセスでも、プロセスオブジェクトへのハンドルが誰かに残っている間は
    /// `OpenProcess` が成功する。`Child` を**落とさずに握ったまま**測ることで、その状態を
    /// 確定的に作る——`Ok(handle) => true`（終了コードを見ない）という変異はここで落ちる。
    ///
    /// **`0` を使わない**——`OpenProcess(0)` は `ERROR_INVALID_PARAMETER` を返すが、それは
    /// 「PID 0 は不正」であって「居ない PID の答え」の標本にならない。
    #[test]
    fn a_finished_process_is_not_reported_as_running() {
        assert!(process_exists(std::process::id()), "自分が居ない");

        let (finished, pid) = finished_process();
        assert!(
            !process_exists(pid),
            "終了したプロセスが居ることになっている"
        );
        drop(finished);
    }

    /// 終了済みのプロセスと、その PID。
    ///
    /// **返した `Child` を握っている間はプロセスオブジェクトが解放されない。** 落とすまでは
    /// 「ハンドルは開けるが走っていない」標本であり続ける。PID の再利用も、握っている間は
    /// 起きない。
    fn finished_process() -> (std::process::Child, u32) {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .expect("cmd を起動できる");
        let pid = child.id();
        child.wait().expect("終了を待てる");
        (child, pid)
    }

    /// 走り続けるプロセスと、その PID。標本を使い終えたら [`std::process::Child::kill`]。
    ///
    /// `pause` は標準入力を待つので、パイプを繋いだまま握っていれば終わらない。
    fn running_process() -> (std::process::Child, u32) {
        let child = std::process::Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("cmd を起動できる");
        let pid = child.id();
        (child, pid)
    }

    /// **落ちた回の残骸を、次の実行が回収する**（#1935）。
    ///
    /// `Drop` はプロセスごと落ちた回には届かない。ここでは「もう居ない PID の名前を持つ
    /// 一時ディレクトリから項目がごみ箱へ入っている」状態を作り、掃除役がごみ箱と `%TEMP%`
    /// の両方を片付けることを見る。
    ///
    /// 送るのに [`Recycled`] を通すのは**保険**である——掃除役が取りこぼしても、テストの
    /// 終わりにガードが戻すので実ごみ箱に残骸を積まない。
    #[test]
    fn the_reaper_takes_back_what_a_run_that_died_left_behind() {
        let _com = ComScope::new();
        // 組み立てる前に `Once` を撃たせる。掃除役はプロセスにつき 1 回、最初の `temp_dir()`
        // で走るので、残骸を置いてから撃たれると組み立ての途中で消される。
        drop(temp_dir());
        let _serial = reaper_lock();

        let (finished, dead) = finished_process();
        let orphan = std::env::temp_dir().join(format!("{TEMP_DIR_PREFIX}{dead}_reapprobe"));
        std::fs::create_dir_all(&orphan).expect("create_dir_all");
        let file = orphan.join("reap_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");

        // ここで手放す。掃除役は「居ない」と確かめられて初めて拾う。
        drop(finished);
        reap_orphans();

        assert_eq!(
            in_bin(&trash[0]),
            Some(false),
            "落ちた回の残骸がごみ箱に残っている: {:?}",
            trash[0]
        );
        assert!(
            !orphan.exists(),
            "戻した実体が %TEMP% に残っている: {}",
            orphan.display()
        );
    }

    /// **走っている回には触らない**——判定材料は PID の生死である。
    ///
    /// 他のセッションの `cargo test` と同じごみ箱・同じ `%TEMP%` を共有するので、生死を
    /// 見ずに目印だけで掃除すると**実行中のテストを壊す**。守っているのは
    /// [`process_exists`] なので、**自分以外で・生きている** PID で測る——自分の PID だと
    /// 手前の `pid == std::process::id()` で短絡し、生死判定を丸ごと外す変異が素通りする。
    #[test]
    fn the_reaper_leaves_a_running_run_alone() {
        let _com = ComScope::new();
        drop(temp_dir());
        let _serial = reaper_lock();

        let (mut running, alive) = running_process();
        assert_ne!(alive, std::process::id(), "前提: 自分ではない PID");
        let theirs = std::env::temp_dir().join(format!("{TEMP_DIR_PREFIX}{alive}_aliveprobe"));
        std::fs::create_dir_all(&theirs).expect("create_dir_all");
        let file = theirs.join("alive_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        reap_orphans();

        let survived = file.exists();
        let _ = running.kill();
        let _ = running.wait();
        let _ = std::fs::remove_dir_all(&theirs);
        assert!(
            survived,
            "走っている回の一時ディレクトリを消した: {}",
            file.display()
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
