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
//! **利用者の項目は依然として対象外。** 消すのは「目印の付いた場所から送られた」ものだけで、
//! 判定材料はごみ箱側の「元の場所」である。書き留めからの再試行（下の #1969 の節）だけは
//! 「元の場所」を持たないので、代わりに**書き留めた当時と同じ実体か**を見る（[`Noted`]）。
//!
//! # 消し切れなかった `$I` は書き留める（#1969）
//!
//! `$R` を消したあとで対の `$I` を消せなかった回（別プロセスが削除共有なしで開いている）、
//! **その孤立 `$I` はどの列挙にも出ない**——シェルは `$I` と `$R` が対で揃って初めて項目に
//! するので、[`sweep_bin_complaint`] も利用者のごみ箱も `SHQueryRecycleBin` も見つけられない
//! （#1964 の実測）。[`reap_orphans`] は `$R` を名指しする形なのでこちらも届かない。
//!
//! だから**消せなかった時点でパスを書き留める**。置き場は [`orphan_note_dir`]——名前が
//! [`reap_orphans`] の拾う形（目印 + PID）なので、次の実行がそのまま拾い、[`reap_one`] の
//! 1 段目（[`retry_noted_metadata`]）が消し直す。記録が空になれば書き留め先ごと片付く。
//!
//! **#1935 と同じ形である**——「判別できるなら回収もできる」。あちらは kill された回、
//! こちらは共有違反で消せなかった `$I` で、どちらも**次の実行に名指しの材料を渡す**。
//!
//! 書き留めは**生の UTF-16LE を NUL 区切り**で持つ（[`encode_notes`]）。`$I` 名は元の名前から
//! 拡張子だけを引き継ぐので、テキストとして書くと未対サロゲートが潰れて**別のファイル**を
//! 指す（#1563 / #1785）。読み戻した記録は毎回 [`metadata_is_purgeable`]（形）と
//! [`noted_identity`]（同一性）の 2 段を通す——安全弁は [`recycled_metadata_path`] 1 か所の
//! ままで、そこに「書き留めた当人か」を足した形である。
//!
//! # 回収は `undelete` verb を使わない（#1922）
//!
//! 回収は「元の場所へ戻す」ではなく、**`$R` と対の `$I` を素の `std::fs` で消す**。
//! シェルの verb 実行は進捗集約（class `OperationStatusWindow`）へ登録され、それを抑止する
//! 手段が無いため——`cargo test` の最中に「N 件の実行中のアクション」が開発者の画面へ出て
//! いた（フル `--lib` 1 回で実測 8 個）。`IFileOperation` の側は `FOF_SILENT` で抑止できるが、
//! verb にはそれに当たるフラグが無い（実測は
//! [`shell_action::items_deleted_under`] の doc）。
//!
//! **回収の観点では等価である。** 戻した実体はどのみち直後に消していたので、戻す行程は
//! 検査に何も足していなかった。
//!
//! **既定の `cargo test` で verb を叩くテストは 0 本**（#2683）。#1922 の後も、自分で
//! `restore_items` を呼ぶ 4 本が実行のたびに進捗窓を 1 つずつ作っていた。実 `undelete` の
//! 検査は手動実行（`#[ignore]`）の 2 本へ移してある——`shell_action::live_shell_tests` の
//! `the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row` と、復元で対の `$I` が残る
//! という Windows の挙動を固定する `tests::the_undelete_verb_leaves_the_pair_metadata_behind`。
//! `shell_action_delete_probe` で verb を叩く 3 本も同じく `#[ignore]`。**この 0 本は
//! `tests/shell_verb_test_ignored_test.rs` が守る**——verb を叩くテストを `#[ignore]` 無しで
//! 足すとそこが赤くなる。
//!
//! **ごみ箱直下を直接消すので、安全弁は [`recycled_metadata_path`] 1 か所に置く。**
//!
//! # 値段
//!
//! 対象を選ぶためにごみ箱を**列挙する**。つまり**1 回あたりの費用は利用者のごみ箱の中身に
//! 比例する**——ごみ箱が大きいほど伸びる（#1571 では 8170 件の列挙が数百 ms〜秒）。
//!
//! この値段は「実ごみ箱を使う」ことの代金であって、ガードが増やしたものではない——送った
//! 分は誰かが必ず片付けなければならない。**ごみ箱送りを増やすときは、その 1 件が毎回この費用を
//! 足すことを意識する。**
//!
//! ただし [`Recycled`] 側は列挙を**払わなくなった**（#1922）。握っている `$R` パスをそのまま
//! 消せるので、突き合わせのための列挙が要らない——以前の実測（115 件のごみ箱）で 1 件の復元が
//! 72〜783ms、`cargo test --lib` 全体の壁時計で +1.4 秒ほど掛かっていた分である。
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
//! **掃き出しの側は当たり 0 件でも列挙を払う**のがこの費用の主で、当たった件に掛かる分
//! （#1929 の実測で復元 85ms/件）は #1922 で消えた。掛かっているのは列挙と全件のプロパティ
//! 読み出しで、そこは対象を選ぶ以上どうやっても同額である。
//!
//! #1953 で `$Recycle.Bin\<SID>` の `read_dir` が**列挙を挟んで 2 回**乗った。こちらも件数に
//! 比例するが、シェルの列挙とプロパティ読み出しに比べれば桁が違う（開発機の 510 エントリで
//! 1 回 1〜3ms）。ごみ箱が列挙の間に動いた回だけ、揃うまで最大
//! [`STABLE_COUNT_ATTEMPTS`] 回まで測り直す（[`sweep_bin_complaint`] の doc）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::domain::error::AppError;
use crate::domain::file_system::{DeleteOutcome, TrashedItem, WritableFileSystem};
use crate::infrastructure::local_filesystem::{LocalFileSystem, shell_action};
use crate::infrastructure::user_sid::current_user_sid;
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
    try_marked_temp_dir().expect("テスト用一時ディレクトリの作成に失敗しました")
}

/// [`marked_temp_dir`] の**落ちない版**。名前の形はここ 1 か所で決める。
///
/// 分けてあるのは [`orphan_note_dir`] のためである——あちらは `Drop` の中から呼ばれるので
/// panic できない（[`Recycled::drop`] の doc）。名前の形（[`orphan_pid`] が拾える綴り）を
/// 2 か所に書くと、片方だけを直したときに次の実行が残骸を拾えなくなる。
fn try_marked_temp_dir() -> Option<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(&format!("{TEMP_DIR_PREFIX}{}_", std::process::id()))
        .tempdir()
        .ok()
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
        temp: Some(marked_temp_dir()),
    }
}

/// 落ちた回の残骸を回収する（#1935）。**プロセスにつき 1 回**だけ走る。
///
/// 一時ディレクトリを作るたびに走らせても拾えるものは増えない（対象は自分より前の回の
/// 残骸で、この実行中に増えることはない）。費用は下の [`reap_orphans`] のとおり。
fn reap_orphans_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    once_behind_the_gate(&ONCE, reap_orphans);
}

/// `once` を [`ENUM_GATE`] の**内側で**走らせる（#1980）。
///
/// # ロックの順は `ENUM_GATE` → `Once` の一方向にする
///
/// [`reap_orphans`] は [`sweep_bin_complaint`] を通るので [`ENUM_GATE`] が要る。素直に
/// `ONCE.call_once(reap_orphans)` と書くと、経路によって取る順が逆になる:
///
/// - `Once` を握ったまま `ENUM_GATE` の `read` を待つ側（最初に [`temp_dir`] を呼んだスレッド）
/// - `ENUM_GATE` の `write` を握ったまま `Once` を待つ側（[`EnumGateExclusive`] を取ったあとに
///   [`temp_dir`] を呼ぶテスト）
///
/// この 2 本が噛み合うと**すべての [`temp_dir`] が止まる**（実測: 死んだ PID の目印 4 個で
/// 3 回中 2 回ハング。`--test-threads=1` なら緑、目印なしでも緑——[`reap_orphans`] が
/// [`reap_one`] を呼ぶのは残骸が見つかったときだけなので、**落ちた回の次にだけ**出る）。
///
/// そこで**`Once` に入るには関門を握っていること**を条件にする。こうすると
/// 「`Once` の中に居る」ためには `read` を握っているか（＝`write` は取れない）、
/// 自分が `write` を握っているか（＝待つ相手が居ない）のどちらかしかない——
/// **`Once` を待つ側が関門を握ったままになる状態が構造上つくれない**。
///
/// `write` を握っているスレッドは [`enum_gate_shared`] が素通りするので、待つのではなく
/// **自分で `once` を走らせる**。その中の掃き出しも同じ印で素通りする。
///
/// # 済んだ回は関門に触らない
///
/// [`std::sync::Once::is_completed`] の短絡は**費用のため**である（正しさには要らない）。
/// これが無いと、`write` を長く握るテスト（[`a_sweep_that_cannot_see_every_item_keeps_its_temp_dir`]）
/// の間じゅう、並行する [`temp_dir`] が構築の時点で全部待たされる。
///
/// [`a_sweep_that_cannot_see_every_item_keeps_its_temp_dir`]: tests::a_sweep_that_cannot_see_every_item_keeps_its_temp_dir
/// [`EnumGateExclusive`]: tests::EnumGateExclusive
fn once_behind_the_gate(once: &std::sync::Once, body: impl FnOnce()) {
    if once.is_completed() {
        return;
    }
    let _gate = enum_gate_shared();
    once.call_once(body);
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
/// ごみ箱に居る）は、この形——[`Recycled::drop`] が握っている `$R` を消していく**途中**で
/// 落ちた回——にちょうど一致する。負荷を掛けた 1,136 巡でも再現しなかった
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
/// 利用者の項目を巻き込む余地は無い（1 の目印が付いた場所から送られたものだけを消す）。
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
        if let Some(complaint) = reap_one(&entry.path()) {
            eprintln!("{FAILURE_MARKER} 落ちた回の{complaint}（次の実行で再試行する）");
        }
    }
}

/// 残骸 1 つぶんの回収——書き留めた `$I` を消し直し、ごみ箱の分を消してから、一時ディレクトリ
/// ごと撤去する。
///
/// 呼び出し側は 2 つ——[`reap_orphans`]（落ちた回が残した任意の状態）と
/// [`SweptTempDir::drop`]（自分が持つ `TempDir`）。相手が違うだけで手順は同じなので、
/// **1 か所に置く**（#1952）。以前は `SweptTempDir::drop` が同じ 2 段を自前で書いていたが、
/// あちらは下の「残す」判断だけを落としていた——フィールドの `TempDir` が直後に撤去して
/// しまう形だったので、書きようが無かった。
///
/// # 元の場所の状態に依存しない（#1922）
///
/// 以前は**復元より前に中身を空にして**いた。復元（`undelete` verb）は元の場所に同名が
/// 再作成されているとシェルの上書き確認をモーダルで出すので、衝突する相手を先に消して
/// おく必要があったからである。掃き出しが `$R`/`$I` の直接削除になった今、ごみ箱側の処理は
/// 元の場所を一切見ない——空にする段も、空にできなかった回に見送る段も要らなくなった。
///
/// **ごみ箱側を先に消す。** 撤去（[`remove_dir_complaint`]）が失敗しても、ごみ箱の残骸は
/// もう消えている。順序を逆にすると、撤去できなかった回にごみ箱側が丸ごと残る。
///
/// # 回収し切れなかった回はディレクトリを残す
///
/// ごみ箱側を消し切れなかったとき（`$R` が別プロセスに削除共有なしで開かれている・ごみ箱の
/// 列挙が一時的に失敗した）に撤去へ進んではならない。[`reap_orphans`] が `$R` を名指しする
/// 材料は「`%TEMP%` に在る目印付きディレクトリ」だけなので、**先に目印を消すと、ロックが
/// 解けても次回以降どの段からも拾えなくなる**（[`FAILURE_MARKER`] の 1 行だけが残る）。
/// シェルが一時的に忙しかっただけの回もあるので、名指しする材料は次の実行のために置いていく。
///
/// # 文言を返して `eprintln!` は呼び出し側に任せる
///
/// [`remove_dir_complaint`] と同じ理由——**赤くできる場所でテストするため**。`Drop` や
/// `Once` の中から標準エラーへ出してしまうと、上の「残す」判断を assert できない
/// （目印を出すこと自体が正しい回なので、テストのたびに [`FAILURE_MARKER`] が混ざる）。
///
/// 失敗しても panic しない。呼ばれるのは `temp_dir()` の中（＝テスト本体の途中）と
/// [`SweptTempDir::drop`] の中で、後者で panic すると本来の失敗を覆い隠すか二重 panic で
/// abort する。
fn reap_one(dir: &Path) -> Option<String> {
    // **どちらも走らせる**（#1969）。前回が消し切れなかった `$I` の再試行と、ごみ箱の
    // 掃き出しは相手が別なので、片方の失敗でもう片方を飛ばす理由が無い——飛ばすと後続の
    // 消せる残骸が巻き添えになる（[`sweep_bin_complaint`] の「1 件の失敗で打ち切らない」と
    // 同じ理由を、段の粒度で言ったもの）。
    let complaints: Vec<String> = [retry_noted_metadata(dir), sweep_bin_complaint(dir)]
        .into_iter()
        .flatten()
        .collect();
    if !complaints.is_empty() {
        // **撤去へ進まない。** 目印を残して次の実行に託す（上の節）。
        return Some(complaints.join(" / "));
    }
    remove_dir_complaint(dir)
}

/// `$R…` の対になる `$I…`（元のパスと削除日時のメタデータ）。**消してよい形でなければ `None`**。
///
/// # これが唯一の安全弁である（#1922）
///
/// 掃き出しは `undelete` verb をやめて `$R`/`$I` を素の `std::fs` で消す形になった
/// （[`shell_action::items_deleted_under`] の doc）。相手は**利用者の実ごみ箱**なので、
/// 「消してよい形か」をここ 1 か所で決め、`None` を返したら呼び出し側は**何もしない**。
/// 要求は 3 つとも満たすこと:
///
/// 1. 親の親が `$Recycle.Bin` であること（＝ `…\$Recycle.Bin\<SID>\$R…` の形）。
/// 2. その `$Recycle.Bin` が**ボリュームのルート直下**にあること。
/// 3. ファイル名が `$R` で始まること。
///
/// 1 と 3 のどちらか一方だけだと素通りする形がある——「ごみ箱の中の `$R` フォルダーの**配下**」
/// （復元できない削除フォルダーの中身。`shell_filesystem` の doc）は 1 だけを、利用者が
/// たまたま `$R…` と名付けたファイルは 3 だけを満たす。2 が要るのは、名前だけを見ると
/// `C:\Temp\$Recycle.Bin\work\$RA.txt` のような**偽装が通る**ため。
///
/// 現在の入力（[`TrashedItem::trash`] と `shell_action` の列挙）はどれも実ごみ箱由来なので
/// 2 に届く経路は無いが、**唯一の安全弁を名乗る以上は形で閉じておく**。ここが厳しすぎて
/// 実ごみ箱を弾くようになれば、`$R` が残って [`the_guard_takes_the_item_back_out_of_the_recycle_bin`]
/// が即座に赤くなる（黙って掃除をやめる形にはならない）。
///
/// [`TrashedItem::trash`]: crate::domain::file_system::TrashedItem::trash
/// [`the_guard_takes_the_item_back_out_of_the_recycle_bin`]: tests::the_guard_takes_the_item_back_out_of_the_recycle_bin
///
/// # 綴りは生の UTF-16 で扱う（#1563 / #1785）
///
/// `$R` 名は元の名前から**拡張子だけ**を引き継ぐので、妥当な UTF-16 でない拡張子はここへ
/// 入ってくる。`String` へ畳むと綴りが変わり、**別のファイルを指す `$I` を組み立てうる**。
fn recycled_metadata_path(trash: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let parent = trash.parent()?;
    let bin = parent.parent()?;
    if !bin
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("$Recycle.Bin"))
    {
        return None;
    }
    // ボリュームのルート直下であること。`C:\` の親は `None` なので、そこまで辿れるかで見る。
    if bin.parent()?.parent().is_some() {
        return None;
    }
    let mut name: Vec<u16> = trash.file_name()?.encode_wide().collect();
    if name.first() != Some(&(b'$' as u16)) || name.get(1) != Some(&(b'R' as u16)) {
        return None;
    }
    name[1] = b'I' as u16;
    Some(parent.join(std::ffi::OsString::from_wide(&name)))
}

/// ごみ箱の実体（`$R…`）と対の `$I…` を**シェルを通さず**消す（#1922）。
///
/// 消してよい形かは [`recycled_metadata_path`] が決める——`None` なら**触らない**。
///
/// 戻り値は**この対で在否を確かめるべきパス**。呼び出し側が [`in_bin`] で読み直し、
/// **自分の畳み方**で判断する（[`in_bin`] の doc「問いによって逆になる」）——判定を
/// ここで済ませてしまうと、`!= Some(false)` で畳みたい [`sweep_bin_complaint`] と
/// `== Some(true)` で畳みたい [`Recycled::drop`] のどちらかに合わなくなる。
///
/// **`$R` と `$I` のどちらが返るかは、どこまで進めたかで決まる**:
///
/// - 形が違って触らなかった → `$R`（そのまま残っている）
/// - `$R` を消し切れなかった → `$R`（`$I` は下の節のとおり残すので、報告は対で 1 つ）
/// - `$R` は確かに消えた → `$I`（**ここが漏れると「戻せない項目」が恒久的に残る**）
///
/// # `$I` を消すのは `$R` が確かに消えたときだけ
///
/// **`$I` の無い `$R` はシェルの列挙に出てこない**（列挙が読むのは `$I` の側）。だから順序を
/// 逆にすると、`$R` の削除が失敗した回（別プロセスの非共有ハンドル・アクセス拒否）に
/// **どの段からも二度と拾えない残骸**ができる——[`sweep_bin_complaint`] の再試行も、次の実行の
/// [`reap_orphans`] も、利用者がごみ箱を開いても届かない。復元だった頃は失敗しても対が
/// 揃って残ったので、次の掃き出しが拾い直せた。**回収可能性を落とさない向きに倒す。**
///
/// # 逆向きの残骸も拾い直せない（#1964 で反証）
///
/// ここにはかつて「逆向き（`$R` が消えて `$I` だけ残る）は拾い直せる。列挙は `$I` を読むので
/// 項目は見え続け、次の掃き出しがこの関数へ同じ `$R` パスを渡す」と書いてあったが、**誤りで
/// ある**。**シェルの列挙は `$I` と `$R` が対で揃って初めて項目にする**——上の節の裏返しで、
/// 孤立 `$I` の側も出ない。実測（開発機・非昇格）: ごみ箱に `$I` が 40 個ある状態で
/// `Shell.NameSpace(0xa).Items()` は **0 件**、`SHQueryRecycleBin("C:\")` は
/// **`items=0 size=0`**。[`sweep_bin_complaint`] は二度とその `$R` パスを組み立てられない。
///
/// **それでも順序は上のままでよい。** 上の向き（`$R` を消せなかったので `$I` を残す）は失敗
/// しても**対が揃って残る**ので列挙に出続け、次の掃き出しが拾い直せる——**回収可能性が残るのは
/// こちらだけ**である。逆向きで残るのは 193 バイト程度の `$I` 1 個で、`$R`（実体そのもの）が
/// 残るより害も小さい。
///
/// 逆向きの残骸は自動では消えないので、**呼び出し側へ返して人が拾える形にする**（この判定を
/// 落としたのが PR#1950 のレビュー指摘）——[`reap_one`] は目印のディレクトリを残し、
/// [`Recycled::drop`] は [`FAILURE_MARKER`] にそのパスを載せる。
///
/// **そのうえで再試行できる**（#1969）。呼ぶのは [`purge_and_note`] のほうで、返った `$I` が
/// 残っていれば書き留め、次の実行の [`retry_noted_metadata`] が消し直す。**この関数の契約は
/// 変えない**——順序の不変条件を持つのはここ 1 か所のままにする（#1952 と同型）。
fn purge_recycled(trash: &Path) -> PathBuf {
    let Some(meta) = recycled_metadata_path(trash) else {
        return trash.to_path_buf();
    };
    remove_entry(trash);
    if in_bin(trash) != Some(false) {
        // 消えたと言い切れないなら `$I` は残す（上の節）。
        return trash.to_path_buf();
    }
    remove_entry(&meta);
    meta
}

/// [`purge_recycled`] に**消せなかった `$I` の書き留め**を足したもの（#1969）。
///
/// 呼ぶ側は 2 つ（[`Recycled::drop`] と [`sweep_bin_complaint`]）で、**どちらもこちらを通す**
/// ——書き留めるかの判断を [`purge_recycled`] の順序と同じく 1 か所に置く（#1952 と同型）。
/// 手写しにすると、規則を変える人が片方だけを直せる形になる。
///
/// # 書き留める条件
///
/// 戻り値が `$I` へ移っていて（＝ `$R` は確かに消えた）、かつ**消えたと言い切れない**とき。
/// 「言い切れない」側（`!= Some(false)`）へ倒すのは [`in_bin`] の規則どおりで、余分に
/// 書き留めても次の実行の [`retry_noted_metadata`] が `NotFound` を見て記録から落とすだけ
/// だが、取りこぼすと**どの段からも二度と拾えない**（#1964 の実測）。
///
/// # 掃き出し側の呼び出しはテストで縛れない
///
/// 失敗を注入できるのは [`Recycled`] の経路だけである——`$I` を掴むとシェルの列挙が項目ごと
/// 見失うので、[`sweep_bin_complaint`] からは [`purge_recycled`] へ届かない
/// （[`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`] の実測）。あちらの
/// 1 行を [`purge_recycled`] へ戻しても**テストは全部緑のまま**なので、
/// `tests/recycle_bin_residue_test.rs` が**本数で**縛る（`purge_recycled` は定義とここからの
/// 1 回・`purge_and_note` は定義と呼び出し 2 か所）。テストで測れないところは走査で押さえる。
///
/// [`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`]: tests::once_the_data_file_is_gone_the_readback_moves_to_the_metadata
///
/// # 書き留めそのものに失敗した回
///
/// 文言を [`FAILURE_MARKER`] で出すだけにする。残骸そのものは呼び出し側が別に報告している
/// （[`Recycled::drop`] の `eprintln!` と [`sweep_bin_complaint`] の苦情）ので、ここで出るのは
/// 「**再試行の経路まで使えない**」という 2 段目の知らせである。起こるのは `%TEMP%` に
/// ディレクトリも作れない環境だけで、そのときは掃き出しの側も先に倒れている。
fn purge_and_note(trash: &Path) -> PathBuf {
    let check = purge_recycled(trash);
    if check != trash
        && in_bin(&check) != Some(false)
        && let Some(complaint) = note_orphan_metadata(&check)
    {
        eprintln!("{FAILURE_MARKER} {complaint}");
    }
    check
}

/// 消せなかった `$I` を書き留めるファイルの名前（[`orphan_note_dir`] の直下）。
const ORPHAN_NOTE_FILE: &str = "orphan-metadata";

/// 置き換えの下書き（[`write_notes`] の「どちらかが必ず残る」節）。**同じディレクトリに置く**
/// ——ボリュームを跨ぐと [`std::fs::rename`] がコピーになり、原子性が消える。
const ORPHAN_NOTE_STAGE: &str = "orphan-metadata.new";

/// 書き留めの読み書きを直列化する。
///
/// [`Recycled::drop`] は**同じプロセスの別スレッド**から並行に走るので、書き込みが重なると
/// 1 件の綴りが途中で割れる。書き足す側は追記なので**足し合う分には壊れない**が、
/// [`retry_noted_metadata`] の書き戻しとは重ねられない（あちらは置換である）。
static NOTE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 書き留め 1 件——`$I` のパスと、**書き留めた時点の同一性**。
///
/// # なぜパスだけでは足りないのか
///
/// 記録は次の実行まで（＝何日でも）`%TEMP%` に残る。その間に孤立 `$I` が別経路で消え
/// （利用者の手作業・管理者権限の掃除）、**同じ綴りの `$I` が利用者の削除で作り直される**と、
/// パスだけを頼りにした再試行は利用者の `$I` を消す——結果は #1964 で測ったそのもので、
/// 利用者の `$R` が孤立し、シェルにも `SHQueryRecycleBin` にも出ず、「元に戻す」も
/// 「ごみ箱を空にする」も効かない項目が恒久的に残る。`$R`/`$I` の名前は 6 文字 + 拡張子
/// しかないので、**名前が空けば綴りは取り得る**。
///
/// モジュール doc の「利用者の項目は依然として対象外」を再試行の経路でも成り立たせるため、
/// **消してよいのは「書き留めた当人と同じ実体」だけ**にする。判定材料は作成時刻で、
/// [`noted_identity`] が採る——`$I` の中身（元パス）を解析する道は採らない（v1/v2 で
/// レイアウトが違い、#1953 が意図して避けた側である）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Noted {
    path: PathBuf,
    /// UNIX epoch からのナノ秒。作成時刻を引けない相手は書き留めない（[`noted_identity`]）。
    created: u128,
}

/// その `$I` の同一性（作成時刻）。**引けなければ `None`**。
///
/// 引けない回に「同一性なし」で書き留めてはいけない——再試行の側が同一性を確かめられず、
/// 上の危険がそのまま戻る。書き留めを見送るほうへ倒す（残骸そのものは呼び出し側が別に
/// 報告している）。
fn noted_identity(meta: &Path) -> Option<u128> {
    std::fs::symlink_metadata(meta)
        .ok()
        .filter(std::fs::Metadata::is_file)?
        .created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

/// 書き留め先のディレクトリ。**必要になった回にだけ**作る（#1969）。
///
/// # なぜ一時ディレクトリの中ではないのか
///
/// 孤立 `$I` を作る経路の主は [`Recycled::drop`] で、**ガードは一時ディレクトリを知らない**
/// ——握っているのは `(元パス, ごみ箱内パス)` だけである。しかも失敗注入が効くのはこちらの
/// 経路だけで（[`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`] の実測の節）、
/// [`sweep_bin_complaint`] の側は `$I` を掴まれた項目をシェルが列挙から落とすため
/// [`purge_recycled`] へ届かない。**両方が到達できる置き場は 1 つに決める**。
///
/// 名前は [`try_marked_temp_dir`] が作る形（`<TEMP_DIR_PREFIX><pid>_…`）なので、
/// **次の実行の [`reap_orphans`] がそのまま拾う**——「目印が付いていて・自分ではなく・
/// プロセスがもう存在しない PID」の 3 条件は書き留め先にもそのまま当てはまり、拾った先の
/// [`reap_one`] が [`retry_noted_metadata`] で再試行する。新しい段は要らない。
///
/// [`tempfile::TempDir::keep`] で手放すのは、`Drop` で消えては困るからである（消えると
/// 記録ごと失われ、#1969 の穴がそのまま戻る）。**片付けるのは記録が空になった回の
/// [`reap_one`]** で、そこは他の目印ディレクトリと同じ扱いになる。
///
/// [`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`]: tests::once_the_data_file_is_gone_the_readback_moves_to_the_metadata
fn orphan_note_dir() -> Option<&'static Path> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| try_marked_temp_dir().map(tempfile::TempDir::keep))
        .as_deref()
}

/// 孤立した `$I` を書き留める。**文言を返す**（`None` なら書けた）。
///
/// # 読まずに**書き足す**
///
/// 読んで足して書き戻す形にしてはいけない。「読めなければ空」を
/// 挟むと、**読みに一度失敗しただけでそれまでの書き留めが全部消える**——相手はどの列挙にも
/// 出ない `$I` なので、消えた記録は二度と拾えない。追記なら既存の記録を触らないので、
/// その事故の余地が構造から消える。
///
/// 重複はここでは見ない（読む側の [`retry_noted_metadata`] が畳む）。同じ `$I` を 2 回
/// 書き留めるのは、消し切れなかった回が続いたときだけである。
fn note_orphan_metadata(meta: &Path) -> Option<String> {
    let Some(created) = noted_identity(meta) else {
        return Some(format!(
            "孤立した `$I` の同一性を引けなかった（次の実行が再試行できない）: {}",
            meta.display()
        ));
    };
    let Some(dir) = orphan_note_dir() else {
        return Some(format!(
            "孤立した `$I` の書き留め先を作れなかった（次の実行が再試行できない）: {}",
            meta.display()
        ));
    };
    let note = Noted {
        path: meta.to_path_buf(),
        created,
    };
    let _lock = NOTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    append_note(dir, &note)
}

/// 書き留めを 1 件**書き足す**。**文言を返す**（`None` なら書けた）。
///
/// ディレクトリが無ければ作り直す——記録が空になった回に [`reap_one`] が
/// [`orphan_note_dir`] ごと撤去するので、同じプロセスで次の失敗が来たときには消えている。
fn append_note(dir: &Path, note: &Noted) -> Option<String> {
    use std::io::Write;

    let file = dir.join(ORPHAN_NOTE_FILE);
    if let Err(e) = std::fs::create_dir_all(dir) {
        return Some(format!(
            "書き留め先を作れなかった（次の実行が再試行できない）: {} ({e})",
            dir.display()
        ));
    }
    let write = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&file)
        .and_then(|mut f| f.write_all(&encode_notes(std::slice::from_ref(note))));
    write.err().map(|e| {
        format!(
            "孤立した `$I` を書き留められなかった（次の実行が再試行できない）: {} ({e})",
            file.display()
        )
    })
}

/// 書き留めてある `$I` を消し直す（#1969）。**消し切れなければ文言を返す。**
///
/// [`reap_one`] の 1 段目。相手は「前回の実行が [`purge_recycled`] で消せなかった `$I`」で、
/// **どの列挙にも出てこない**（[`purge_recycled`] の「逆向きの残骸も拾い直せない」節）ので、
/// 書き留めた側から名指しする以外に拾う手が無い。
///
/// # 消してよい相手かは 2 段で決める
///
/// 記録は前回の実行が書いたものだが、置き場は `%TEMP%` のただのファイルである。書いた側を
/// 信じる形にすると、壊れた記録や細工された記録がそのまま `remove_entry` の入力になる。
///
/// 1. **形**——[`metadata_is_purgeable`] へ通す（安全弁は [`recycled_metadata_path`] 1 か所）
/// 2. **同一性**——[`noted_identity`] が書き留めた当時と一致すること（[`Noted`] の doc）
///
/// 2 が要るのは、記録が残っている間に**同じ綴りの `$I` が利用者の削除で作り直されうる**
/// からである。形だけで消すと、モジュール doc の「利用者の項目は依然として対象外」が
/// この経路でだけ成り立たなくなる。
///
/// # 二度と当てない記録は落とす
///
/// 形が違う記録（1 で弾かれた）と、別物になっていた記録（2 で弾かれた）は**触らないうえに
/// 記録からも落とす**。当てにいく先が無い以上、残しても次の実行がやることは同じ苦情を出す
/// ことだけで、**書き留め先が `%TEMP%` から永久に消えなくなる**——それは #1708 / #1920 が
/// 防ぐために在るものそのものである。人へ知らせる役は [`FAILURE_MARKER`] の 1 行が持つ
/// （パスもそこに載る）。
///
/// # 消えた分も記録から落とす
///
/// 落とさないと記録が単調に増え、**片付いても目印のディレクトリが残り続ける**。全部消えた
/// 回は記録ファイルごと撤去するので、[`reap_one`] の残り 2 段が通れば書き留め先も片付く。
fn retry_noted_metadata(dir: &Path) -> Option<String> {
    let _lock = NOTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let file = dir.join(ORPHAN_NOTE_FILE);
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        // 書き留めが無いのが通常である（失敗した回にしか作られない）。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            return Some(format!(
                "書き留めた `$I` を読めなかった（孤立した `$I` がごみ箱に残る）: {} ({e})",
                file.display()
            ));
        }
    };

    let mut left: Vec<Noted> = Vec::new();
    let mut refused: Vec<PathBuf> = Vec::new();
    let mut stale: Vec<PathBuf> = Vec::new();
    for note in dedup_notes(decode_notes(&bytes)) {
        if !metadata_is_purgeable(&note.path) {
            refused.push(note.path);
            continue;
        }
        match in_bin(&note.path) {
            // もう無い＝片付いている。記録から落とすだけでよい。
            Some(false) => continue,
            // 測れなかった。当てにいかず、次の実行へ残す。
            None => {
                left.push(note);
                continue;
            }
            Some(true) => {}
        }
        if noted_identity(&note.path) != Some(note.created) {
            stale.push(note.path);
            continue;
        }
        remove_entry(&note.path);
        if in_bin(&note.path) != Some(false) {
            left.push(note);
        }
    }

    let mut reasons: Vec<String> = Vec::new();
    if !left.is_empty() {
        let paths: Vec<&PathBuf> = left.iter().map(|n| &n.path).collect();
        reasons.push(format!("書き留めた `$I` を消せなかった: 残り {paths:?}"));
    }
    if !refused.is_empty() {
        reasons.push(format!(
            "ごみ箱の `$I` でない書き留めがある（触らずに落とす）: {refused:?}"
        ));
    }
    if !stale.is_empty() {
        reasons.push(format!(
            "書き留めた当時と別物になっている `$I` がある（触らずに落とす）: {stale:?}"
        ));
    }
    if let Some(why) = write_notes(dir, &left) {
        reasons.push(why);
    }
    (!reasons.is_empty()).then(|| reasons.join(" / "))
}

/// 同じ `$I` の重複を畳む。**残すのは最初の 1 件**。
///
/// 書き足す側（[`note_orphan_metadata`]）は重複を見ない（読まずに追記するため）ので、
/// 消し切れなかった回が続けば同じパスが並ぶ。同一性まで含めて畳むと、同じパスの新旧が
/// 両方残って**片方が必ず `stale` になる**——先に書かれたほうが当人なので、パスで畳む。
fn dedup_notes(notes: Vec<Noted>) -> Vec<Noted> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    notes
        .into_iter()
        .filter(|note| seen.insert(note.path.clone()))
        .collect()
}

/// その `$I` を [`remove_entry`] に渡してよいか（#1969）。
///
/// **安全弁は [`recycled_metadata_path`] のまま 1 か所である。** ここは判定を自前で書かず、
/// `$I` の 2 コードユニット目を `R` へ戻したパスをあちらへ通し、**往復で同じ綴りに戻るか**で
/// 見る。あちらの 3 要求（親の親が `$Recycle.Bin` / それがボリュームのルート直下 /
/// 名前が `$R` 始まり）がそのまま効くので、緩めたときに片方だけが緩む形にならない。
///
/// 往復で見るのは綴りのためでもある（#1563 / #1785）——`$I` 名は元の名前から拡張子だけを
/// 引き継ぐので未対サロゲートが入る。`String` を経由する実装だと往復で綴りが変わり、
/// **別のファイルを指すパス**を消してよいと答えてしまう。
fn metadata_is_purgeable(meta: &Path) -> bool {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let Some(parent) = meta.parent() else {
        return false;
    };
    let Some(name) = meta.file_name() else {
        return false;
    };
    let mut name: Vec<u16> = name.encode_wide().collect();
    if name.first() != Some(&(b'$' as u16)) || name.get(1) != Some(&(b'I' as u16)) {
        return false;
    }
    name[1] = b'R' as u16;
    let data = parent.join(std::ffi::OsString::from_wide(&name));
    recycled_metadata_path(&data).as_deref() == Some(meta)
}

/// 書き留めを**置き換える**。空なら記録ファイルごと消す。**文言を返す**（`None` なら書けた）。
///
/// 呼ぶのは [`retry_noted_metadata`] だけである——書き足す側は
/// [`append_note`] を通る（読んで書き戻す形にしない理由は
/// [`note_orphan_metadata`] の doc）。
///
/// ディレクトリが無ければ作り直す——記録が空になった回に [`reap_one`] が
/// [`orphan_note_dir`] ごと撤去するので、同じプロセスで次の失敗が来たときには消えている。
///
/// # 旧記録か新記録の**どちらかが必ず残る**形で置き換える（PR#1979 のレビュー指摘）
///
/// [`std::fs::write`] を宛先へ直に当ててはいけない——**truncate してから書く**ので、途中の
/// I/O エラーやプロセス終了で「まだ消せていない `$I`」の一部または全部が落ちる。落ちた記録の
/// 相手はどの列挙にも出ないので、**二度と拾えない**（この関数が在る理由そのものが失われる）。
/// しかも回収は kill された回も相手にするので、その窓は現実に踏まれうる。
///
/// だから同じディレクトリへ [`ORPHAN_NOTE_STAGE`] として書き切ってから
/// [`std::fs::rename`] で被せる（Windows では `MOVEFILE_REPLACE_EXISTING` になるので、
/// 宛先は**旧いままか新しくなったかのどちらか**にしかならない）。同じディレクトリに置くのは
/// ボリュームを跨がせないためで、跨ぐと `rename` はコピーになり原子性が消える。
///
/// 書き足す側（[`append_note`]）にこの手当ては要らない。追記は既存の記録を触らず、途中で
/// 落ちた末尾は [`decode_notes`] が捨てる。
fn write_notes(dir: &Path, notes: &[Noted]) -> Option<String> {
    let file = dir.join(ORPHAN_NOTE_FILE);
    if notes.is_empty() {
        return match std::fs::remove_file(&file) {
            Ok(()) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(format!(
                "空になった書き留めを消せなかった: {} ({e})",
                file.display()
            )),
        };
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        return Some(format!(
            "書き留め先を作れなかった（次の実行が再試行できない）: {} ({e})",
            dir.display()
        ));
    }
    let staged = dir.join(ORPHAN_NOTE_STAGE);
    let replaced =
        std::fs::write(&staged, encode_notes(notes)).and_then(|()| std::fs::rename(&staged, &file));
    if let Err(e) = replaced {
        // 書き切れなかった下書きは残さない。**宛先は触っていない**ので旧記録はそのまま。
        let _ = std::fs::remove_file(&staged);
        return Some(format!(
            "孤立した `$I` を書き留められなかった（次の実行が再試行できない）: {} ({e})",
            file.display()
        ));
    }
    None
}

/// 書き留めの綴り——**生の UTF-16LE を NUL 区切りで並べる**（#1563 / #1785）。
///
/// 1 件は `パス` `NUL` `作成時刻の 10 進` `NUL` の 2 欄で、これを連ねる。
///
/// `$I` 名は元の名前から拡張子だけを引き継ぐので、妥当な UTF-16 でない綴りがそのまま入る。
/// テキストとして書く（＝ `String` を経由する）と `U+FFFD` へ潰れ、読み戻した先は**別の
/// ファイル**を指す。区切りに NUL を選ぶのは、パスに現れないと言い切れる唯一のコード
/// ユニットだからである（改行はファイル名に入らないが、区切りに使う理由が「入らない」で
/// 揃うなら強いほうを採る）。
fn encode_notes(notes: &[Noted]) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;

    let mut out: Vec<u8> = Vec::new();
    for note in notes {
        let created = note.created.to_string();
        let fields = note
            .path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .chain(created.encode_utf16())
            .chain(std::iter::once(0));
        for unit in fields {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    out
}

/// [`encode_notes`] の逆。**書き切れなかった末尾は捨てる。**
///
/// 途中で落ちた回の記録は最後の NUL が無いことがある。そのまま読むと**元のパスの前半**を
/// 指す項目ができるので、終端が揃っているところまでで切る。**欄が片方しか無い末尾も捨てる**
/// ——同一性を欠いた記録を作ると、[`retry_noted_metadata`] の 2 段目が意味を失う。
///
/// 作成時刻として読めない欄は**その 1 件を落とす**（形の検査は [`metadata_is_purgeable`] が
/// 別に持つが、ここで落とせるものは落とす）。
fn decode_notes(bytes: &[u8]) -> Vec<Noted> {
    use std::os::windows::ffi::OsStringExt;

    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let end = units
        .iter()
        .rposition(|unit| *unit == 0)
        .map_or(0, |i| i + 1);
    let fields: Vec<&[u16]> = units[..end].split(|unit| *unit == 0).collect();
    fields
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|pair| {
            let path = PathBuf::from(std::ffi::OsString::from_wide(pair[0]));
            if path.as_os_str().is_empty() {
                return None;
            }
            let created = String::from_utf16(pair[1]).ok()?.parse().ok()?;
            Some(Noted { path, created })
        })
        .collect()
}

/// ボリュームのルート直下に在るごみ箱ディレクトリの名前。
///
/// 綴りそのものは [`recycled_metadata_path`] の安全弁も見ているが、**あちらは判定・こちらは
/// 組み立て**で向きが逆なので定数は共有しない（片方を緩めたときにもう片方が一緒に緩む形に
/// しない）。
const RECYCLE_BIN_DIR: &str = "$Recycle.Bin";

/// `root` が在るボリュームのルート（`C:\`）。決められなければ `None`。
///
/// **`root` のボリュームを決めるのはここ 1 か所**（#1953）。シェル列挙の母数
/// （[`shell_action::DeletedUnder::on_volume`]）と素の `read_dir` が別のボリュームを見ていたら
/// 突き合わせは意味を成さないので、[`shell_action::items_deleted_under`] にも導かせず渡す。
fn volume_root(root: &Path) -> Option<&Path> {
    root.ancestors()
        .last()
        .filter(|p| !p.as_os_str().is_empty())
}

/// `volume` のごみ箱のうち**このユーザーのぶん**（`<volume>\$Recycle.Bin\<SID>`）。
///
/// SID で絞るのが要点である。`$Recycle.Bin` の直下には利用者ごとのディレクトリが並ぶが、
/// シェルの列挙が返すのは自分のぶんだけなので、他人のぶんまで数えると突き合わせが常に
/// 食い違う（＝掃き出しが毎回「覗けなかった」と読む）。
fn user_recycle_bin(volume: &Path) -> Option<PathBuf> {
    Some(volume.join(RECYCLE_BIN_DIR).join(current_user_sid()?))
}

/// `dir`（＝このユーザーのごみ箱）で、`$R…` と対になっている `$I…` の名前（#1953）。
///
/// # なぜ「対になっているもの」だけを数えるのか
///
/// シェルの列挙に出るのは `$I` と `$R` が**両方**揃った項目だけである。開発機の実測では
/// `$I` が 506 個・`$R` が 3 個で、シェルが返したのは 3 件——`$R` を伴わない `$I` が 503 個
/// 残っていた（`$R` を消したあとで `$I` の削除に失敗した回の残骸。[`purge_recycled`] の
/// 順序の節）。素の `$I` を数えて突き合わせると、**平常時から 500 件ずれる**。
///
/// # 綴りは生の UTF-16 で持つ（#1563 / #1785）
///
/// `$R`/`$I` 名は元の名前から**拡張子だけ**を引き継ぐので、妥当な UTF-16 でない拡張子が
/// ここへ入ってくる。`String` へ畳むと別々の項目が同じ名前に見え、対の数を取り違える。
fn paired_metadata_names(dir: &Path) -> std::io::Result<HashSet<Vec<u16>>> {
    use std::os::windows::ffi::OsStrExt;

    let entries = match std::fs::read_dir(dir) {
        Ok(it) => it,
        // ごみ箱ディレクトリは、そのボリュームへ最初に何かを送ったときに作られる。無いなら
        // 送られた項目も無い＝対は 0 件で、これは**測れなかったのではない**。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(e),
    };
    let names: Vec<Vec<u16>> = entries
        .flatten()
        .map(|e| e.file_name().encode_wide().collect())
        .collect();
    Ok(paired_metadata(&names))
}

/// [`paired_metadata_names`] の判定そのもの。`$I…` のうち、対の `$R…` が一覧に在るものを返す。
///
/// 先頭 2 コードユニットが `$I`（`I` の大文字小文字は問わない）で、2 つ目を `R` / `r` に
/// 差し替えた名前が一覧に在れば対である。**差し替える以外は 1 コードユニットも変えない**
/// ——対の 2 つは OS が同時に作るので残りは同じ綴りで、そこを畳むと別の項目と取り違える。
fn paired_metadata(names: &[Vec<u16>]) -> HashSet<Vec<u16>> {
    const DOLLAR: u16 = b'$' as u16;
    let all: HashSet<&[u16]> = names.iter().map(Vec::as_slice).collect();
    names
        .iter()
        .filter(|name| {
            name.len() >= 2
                && name[0] == DOLLAR
                && (name[1] == b'I' as u16 || name[1] == b'i' as u16)
        })
        .filter(|name| {
            b"Rr".iter().any(|marker| {
                let mut mate = (*name).clone();
                mate[1] = u16::from(*marker);
                all.contains(mate.as_slice())
            })
        })
        .cloned()
        .collect()
}

/// [`paired_metadata_names`] を呼び、失敗した理由を `error` へ**上書きで**置く。
///
/// 1 回の掃き出しで最大 [`STABLE_COUNT_ATTEMPTS`] 回 × 2 回呼ばれるので、`Vec` へ積むと同じ
/// 理由が並ぶ。理由は 1 つあれば足りる（読めない相手も原因も毎回同じ）。
fn count_pairs(bin: Option<&Path>, error: &mut Option<String>) -> Option<HashSet<Vec<u16>>> {
    match paired_metadata_names(bin?) {
        Ok(names) => Some(names),
        Err(e) => {
            *error = Some(format!("ごみ箱を素で数えられなかった: {e}"));
            None
        }
    }
}

/// 「列挙の前後で対の数が同じ」回を探す試行回数（#1953）。
///
/// 1 回ごとにごみ箱を列挙し直すので**空振りは高くつく**（列挙は中身に比例する。#1571）。
/// ごみ箱が動くのは他スレッドがちょうどその窓で送った／消したときだけなので、数回で足りる。
/// 使い切っても揃わなかった回は突き合わせを見送る——「覗けなかった」と読んで毎回目印を
/// 残すより、次の実行に託すほうが安い。
const STABLE_COUNT_ATTEMPTS: usize = 3;

/// 掃き出しと「列挙から項目を隠すテスト」を排他にする関門（#1953）。
///
/// 「覗けなかった項目がある」判定は**ボリューム全体**を見る（どの一時ディレクトリのものかは
/// 特定できないので、そう作ってある。[`sweep_bin_complaint`] の doc）。つまり `$I` を掴んで
/// いるテストが 1 本走っているだけで、**同時に落ちた無関係な掃き出しまで一様に目印を残す**
/// ——`%TEMP%` に残骸が散り、[`FAILURE_MARKER`] が出力に混ざって「この目印が出たら残骸が
/// 在る」という診断の意味が壊れる。`temp_dir()` の呼び出しはテストバイナリ全体で 30 か所ある
/// ので、並行実行ではほぼ毎回どれかが当たる。
///
/// **掃き出し同士は並べてよい**（互いの判定を壊さない）ので `RwLock` にして、掃き出しが
/// `read`・隠す側が `write` を取る。
///
/// # 止めるのは掃き出しだけで、ごみ箱は止めない（#2443）
///
/// `write` を握っていても、**ごみ箱を動かす側**——[`Recycled`] の送り・回収、ジョブ内部の
/// ごみ箱送り、別プロセスの `cargo test`——は走り続ける。だから隠す側の掃き出しも
/// [`sweep_bin_complaint`] の「前後が揃わなければ見送る」に当たりうる（フル `--lib` の実測で
/// 掃き出し 61 回中、前後の不一致は 1 実行あたり 11〜32 回、3 連続で揃わず見送った回も
/// 出た）。関門へ送り手まで入れても、ジョブ内部と別プロセスには届かない——**見送った回を
/// 判別できるようにして**（[`UNSETTLED_SWEEPS`]）、隠す側のテストがその回だけやり直す。
static ENUM_GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());

thread_local! {
    /// このスレッドが [`ENUM_GATE`] を——**`read` / `write` のどちら側であれ**——握っているか。
    ///
    /// 片側だけを数えては足りない（#1980）。`read` を握ったまま [`reap_orphans`] へ入ると、
    /// その中の [`sweep_bin_complaint`] が同じスレッドで `read` を取り直す——`std` の
    /// `RwLock` は書き手を優先するので、待っている `write` が 1 本あるだけで**自分で止まる**。
    static ENUM_GATE_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// このスレッドの [`sweep_bin_complaint`] が、前後の数えが揃わず**突き合わせを見送った**
    /// 回数（#2443）。数えるのは [`settle`] が [`Settlement::Moved`] で終えた回だけ。
    ///
    /// 見送った回は「覗けなかった項目は無い」と読む設計なので、項目を隠しておいても目印は
    /// 残らない。それは正しい振る舞いで、隠す側のテストが**判定の結果と取り違えない**ために
    /// ここで数える。スレッドローカルにするのは、隠す側の `drop(swept)` が自スレッドで走り、
    /// 並行する他テストの掃き出しを混ぜずに済むからである。
    static UNSETTLED_SWEEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`ENUM_GATE`] の共有側。**既に握っているスレッドでは取らない**（[`ENUM_GATE_HELD`]）。
///
/// 隠す側のテストは `$I` を掴んだまま自分の [`SweptTempDir`] を落とす——そこで `read` を
/// 取りにいくと `RwLock` は自己デッドロックする。[`once_behind_the_gate`] から入った側も同じで、
/// 外側で握った `read` の内側でもう一度取ってはならない。
struct SharedGate(Option<std::sync::RwLockReadGuard<'static, ()>>);

impl Drop for SharedGate {
    fn drop(&mut self) {
        if self.0.is_none() {
            // 取らなかった回（外側が握っている）。印は外側のものなので触らない。
            return;
        }
        // 印を先に下ろす（[`EnumGateExclusive::drop`] と同じ理由）。
        ENUM_GATE_HELD.with(|held| held.set(false));
        self.0 = None;
    }
}

/// 掃き出し 1 回ぶんの共有ロック。
fn enum_gate_shared() -> SharedGate {
    if ENUM_GATE_HELD.with(std::cell::Cell::get) {
        return SharedGate(None);
    }
    let guard = ENUM_GATE.read().unwrap_or_else(|e| e.into_inner());
    ENUM_GATE_HELD.with(|held| held.set(true));
    SharedGate(Some(guard))
}

/// 列挙を挟んだ前後の数えが揃ったか（[`settle`] の答え）。
#[derive(Debug, PartialEq, Eq)]
enum Settlement {
    /// 前後が一致した。値は対の数（突き合わせの母数）。
    Settled(usize),
    /// [`STABLE_COUNT_ATTEMPTS`] 回とも前後が食い違った（ごみ箱が動き続けた）。
    Moved,
    /// どちらかを数えられなかった（苦情は呼び出し側が別に積む）。
    Uncounted,
}

/// `measure`（前を数える → 列挙する → 後を数える 1 回ぶん）を、前後が揃うまで最大
/// [`STABLE_COUNT_ATTEMPTS`] 回繰り返す（#1953）。`measure` の `Err` はそのまま返す。
///
/// **[`Settlement::Moved`] で終えた回だけ [`UNSETTLED_SWEEPS`] を数える**（#2443）。
/// 数えられなかった回（[`Settlement::Uncounted`]）は苦情を出して目印を残す側なので、
/// 「見送って撤去した」とは別物である。判定と計数を同じ関数に置くのは、計数の条件を
/// 単体で縛るため（[`tests::settling_counts_only_the_attempts_that_ran_out`]）。
fn settle<E>(
    mut measure: impl FnMut() -> Result<(Option<HashSet<Vec<u16>>>, Option<HashSet<Vec<u16>>>), E>,
) -> Result<Settlement, E> {
    for _ in 0..STABLE_COUNT_ATTEMPTS {
        match measure()? {
            (Some(b), Some(a)) if b == a => return Ok(Settlement::Settled(b.len())),
            // 数えられなかった回は打ち切る——同じ理由で失敗し続ける。
            (None, _) | (_, None) => return Ok(Settlement::Uncounted),
            // 列挙の間にごみ箱が動いた。**その差は「覗けなかった」ではない**ので測り直す。
            (Some(_), Some(_)) => {}
        }
    }
    UNSETTLED_SWEEPS.with(|n| n.set(n.get() + 1));
    Ok(Settlement::Moved)
}

/// 「元の場所」が `root` 配下にあるごみ箱項目を消す（#1920 / #1922）。**回収し切れなければ
/// 苦情を返す。**
///
/// 選ぶのは [`shell_action::items_deleted_under`]、消すのは [`purge_recycled`]。
///
/// **1 件の失敗で打ち切らない**（[`purge_recycled`] は失敗を握る）。打ち切ると後続の消せる
/// 項目まで巻き添えになり、残骸が減らない。
///
/// **消えたかは戻り値ではなく実体で読み直す**（#1935 / #1920）。ここを省くと、残骸が
/// ごみ箱に残ったまま掃き出しが「成功」を名乗り、テストは緑のまま 1 件ずつ増える。
///
/// # 「測れなかった」を畳む向きは、問いによって逆になる
///
/// 苦情を返すかは **`!= Some(false)`**（＝「消えたと言い切れない」側）で決める。呼び出し側の
/// [`reap_one`] はこの答えに「目印のディレクトリを残すか」を賭けており、**取りこぼすと
/// 残骸が二度と拾えなくなる**。一方 [`Recycled::drop`] の報告は `== Some(true)` で畳む
/// （測れなかっただけの回に目印を出すと本当の残骸と区別が付かない）。同じ [`in_bin`] を
/// 逆向きに使う——この規則は [`in_bin`] の doc にある。
///
/// # 0 件を「掃くものが無かった」と読んではいけない（#1953）
///
/// `$I` を他プロセスに開かれている項目は、シェルの列挙から**項目ごと消える**
/// （`share_mode(0)` はもちろん `FILE_SHARE_READ` を許しても消える。実測）。当たり 0 件が
/// 返るだけなので、そのまま読むと掃き出しは何もせず `None` を返し、[`reap_one`] が目印の
/// 一時ディレクトリを撤去する——[`reap_orphans`] が `$R` を名指しする材料はその目印だけ
/// なので、**ロックが解けても二度と拾えない**。
///
/// **列挙に出ない相手の不在は証明できない**ので、シェルに聞くのをやめて `$Recycle.Bin\<SID>`
/// を素の `read_dir` で数え、シェルが返した件数と突き合わせる。差があれば「覗けなかった項目が
/// ある」と分かる——**どの一時ディレクトリのものかは特定できなくても、目印を落とさない判断は
/// できる**。利用者の項目に誤って触ることはない（消す相手は従来どおり `root` 配下だけ）。
///
/// 数えるのは「`$R` と対になっている `$I`」だけである（[`paired_metadata_names`]）。
///
/// ## 判定はボリューム全体なので、止まるのも全部である
///
/// 覗けない項目が 1 件在る間、**その項目と無関係な掃き出しまで**撤去を見送る。掴んでいる
/// 相手が去れば次の実行が全部拾い直すので通常は自己修復するが、**恒久的に掴まれた場合は
/// `%TEMP%` の残骸が実行ごとに増え、[`reap_orphans`] もそれを拾えない**（残骸 1 個につき
/// シェル列挙を最大 [`STABLE_COUNT_ATTEMPTS`] 回払うので、起動も重くなる）。「目印が残るだけ」
/// で済む話ではない、というのがこの判定の代金である。
///
/// テストが自分で `$I` を掴む回は [`ENUM_GATE`] が他の掃き出しを止めるので、この巻き添えは
/// `cargo test` の中では起きない。
///
/// ## 数えるのは列挙の前と後の 2 回で、**揃った回だけ**を採る
///
/// `cargo test --lib` は**同じプロセスの別スレッド**が並行してごみ箱へ送り・消す。片側 1 回
/// だけ数えると、列挙している間に足された／消された項目がそのまま差になる:
///
/// - 先に数えて後で列挙 → その間に**消えた**項目が「覗けなかった」に化ける（偽陽性）。
/// - 先に列挙して後で数える → その間に**足された**項目が同じく化ける。
///
/// **前後の交わりを採るだけでは足りない。** 交わりは「途中で現れた項目」を母数から落とすが、
/// シェルの側（[`shell_action::DeletedUnder::on_volume`]）はその項目を数えている——差が
/// 1 つ相殺され、**本当に覗けなかった項目を見落とす**。左右で数える集合を揃えられない以上、
/// 動いた回は答えを出さないのが正しい。
///
/// だから列挙を挟んで 2 回数え、**前後が一致した回だけ**を突き合わせに使う（一致しなければ
/// [`STABLE_COUNT_ATTEMPTS`] 回まで測り直す）。一致した回は列挙の間ごみ箱が動いていない
/// ということなので、差はそのまま「在るのに列挙へ出てこなかった」件数になる。
///
/// ## 消すのは数え終えてから
///
/// [`purge_recycled`] はごみ箱から対を消すので、先に消すと 2 回目の数えから自分の項目が
/// 落ち、差が生まれる。
fn sweep_bin_complaint(root: &Path) -> Option<String> {
    // 隠す側が走っている間は待つ（[`ENUM_GATE`]）。判定はボリューム全体を見るので、
    // 並べると無関係な掃き出しまで目印を残す。
    let _gate = enum_gate_shared();
    let Some(volume) = volume_root(root) else {
        return Some(format!(
            "残骸を数えるボリュームを決められなかった（残骸がごみ箱に残る）: {}",
            root.display()
        ));
    };

    let mut reasons: Vec<String> = Vec::new();
    // 突き合わせる相手。SID を引けない環境では突き合わせを諦めるが、**苦情は出す**——
    // 「測れなかった」を「大丈夫」へ畳まない（[`in_bin`] の規則と同じ向き）。項目ごとに
    // 起こりうる「元の場所が読めない」（[`shell_action::items_deleted_under`]）とは違い、
    // これはプロセス全体で一度きり・環境が壊れているときにしか起きない。
    let bin = match user_recycle_bin(volume) {
        Some(dir) => Some(dir),
        None => {
            reasons.push("このユーザーの SID を引けなかった".to_string());
            None
        }
    };

    // 列挙を挟んで前後で数え、**前後が一致した回**だけを突き合わせに使う（上の節）。
    let mut count_error: Option<String> = None;
    let mut found: Option<shell_action::DeletedUnder> = None;
    let settlement = settle(|| {
        let before = count_pairs(bin.as_deref(), &mut count_error);
        let got = shell_action::items_deleted_under(root, volume).map_err(|e| {
            format!(
                "残骸をごみ箱から選べなかった（残骸がごみ箱に残る）: {e:?} / {}",
                root.display()
            )
        })?;
        let after = count_pairs(bin.as_deref(), &mut count_error);
        // 列挙をやり直した回もあるので、**消す相手は最後に測った回**のものを使う。
        found = Some(got);
        Ok((before, after))
    });
    let settlement = match settlement {
        Ok(s) => s,
        Err(complaint) => return Some(complaint),
    };
    let found = found.expect("試行回数は 1 以上なのでループは必ず 1 回は回る");
    if let Some(why) = count_error {
        reasons.push(why);
    }
    // **揃わなかった回は突き合わせを見送る**（0 件＝覗けなかった項目は無い、と読む）。
    //
    // このモジュールは「測れなかったを大丈夫へ畳まない」を繰り返し規則にしているが、ここは
    // **逆へ倒す**。揃わないのはごみ箱が動いているときで、それは列挙が長いほど（＝利用者の
    // ごみ箱が大きいほど）起きやすい——苦情側へ倒すと、そういうマシンでは**毎回すべての
    // 掃き出しが目印を残す**ことになり、`%TEMP%` の残骸が単調に増える。それは掃き出しが
    // 防ぐために在るもの（#1708 / #1920）そのものである。見送る側の代償は「その回だけ
    // 見落とす」で、次の実行が拾い直す。
    let blind = match settlement {
        Settlement::Settled(pairs) => pairs.saturating_sub(found.on_volume),
        Settlement::Moved | Settlement::Uncounted => 0,
    };

    // 読み直す相手は [`purge_recycled`] が返す——`$R` が消えた対は `$I` の側が残骸になる。
    // 消せなかった `$I` は [`purge_and_note`] が書き留めるので、次の実行が再試行できる（#1969）。
    let checks: Vec<PathBuf> = found.paths.iter().map(|p| purge_and_note(p)).collect();
    let left: Vec<&PathBuf> = checks.iter().filter(|p| in_bin(p) != Some(false)).collect();

    if !left.is_empty() {
        reasons.push(format!("ごみ箱から消せなかった: 残り {left:?}"));
    }
    if found.unresolved > 0 {
        reasons.push(format!(
            "実体パスを解決できなかった {} 件",
            found.unresolved
        ));
    }
    if blind > 0 {
        reasons.push(format!(
            "シェルの列挙が覗けなかった項目が {blind} 件在る（`$I` を掴まれている）"
        ));
    }
    (!reasons.is_empty()).then(|| {
        format!(
            "残骸を回収し切れなかった（{}）: {}",
            reasons.join(" / "),
            root.display()
        )
    })
}

/// 1 項目を種別に応じて消す。失敗は握る——消えたかは呼び出し側が読み直す。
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
/// # なぜフィールドが `Option` なのか（#1952）
///
/// **回収し切れなかった回に、撤去を止められなければならない。** [`reap_orphans`] が `$R` を
/// 名指しする材料は「`%TEMP%` に在る目印付きディレクトリ」だけなので、消し切れていないのに
/// 撤去すると、ロックが解けても次回以降どの段からも拾えなくなる（[`reap_one`] の doc）。
///
/// 素の `TempDir` をフィールドに持つ形では、それができなかった——自分の `Drop::drop` が
/// 終わるとフィールドが落ちて同じ場所を `remove_dir_all` し、しかも `tempfile` はその失敗を
/// 握り潰す。`&mut self` からは止めようが無い。だから `Option` にして、`take()` した
/// `TempDir` を苦情が出た回だけ [`tempfile::TempDir::keep`] で手放す（`keep` は `TempDir` を
/// 消費してパスを返し、**削除しない**）。
///
/// # 順序は `drop` の手続きで決める
///
/// 「ごみ箱側を消してから一時ディレクトリを撤去する」順序は、`take()` したあとの手続きが
/// 持つ——それを `Drop` の中の 1 か所（[`reap_one`]）に閉じ込めてあるので、使う側が並べ方を
/// 間違えられないのは以前と変わらない。順序が要るのは、逆にすると撤去できなかった回に
/// ごみ箱側が丸ごと残るからである（掃き出しが `$R`/`$I` の直接削除になった #1922 以降、
/// 逆順でも**残骸が `%TEMP%` へ移る**ことはもう無い。復元だった頃はそれが #1708 への
/// 逆戻りだった）。
///
/// **撤去そのものは自分で行う**（#1935）。`TempDir` に任せると `remove_dir_all` の失敗を
/// `tempfile` が握り潰し、残骸が `%TEMP%` に残っても誰も気付かない。フィールドは所有
/// （名前・kill された回の目印）と、上の「撤去を止める」ために持ち続ける。
///
/// # COM 初期化が要る
///
/// [`temp_dir`] の doc を見ること（張り忘れは構築の時点で panic する）。
///
/// # `Drop` で panic しないこと
///
/// [`Recycled`] と同じ。失敗しても [`FAILURE_MARKER`] を付けて `eprintln!` するだけにする。
pub struct SweptTempDir {
    /// `Drop` で `take()` するので `Option`。理由は型の doc「なぜフィールドが `Option` なのか」。
    temp: Option<tempfile::TempDir>,
}

impl SweptTempDir {
    /// 一時ディレクトリのパス。[`tempfile::TempDir::path`] と同じもの。
    pub fn path(&self) -> &Path {
        self.temp
            .as_ref()
            .expect("`Drop` の外で中身が抜けている（`take` するのは `drop` だけ）")
            .path()
    }
}

impl Drop for SweptTempDir {
    fn drop(&mut self) {
        let Some(temp) = self.temp.take() else {
            return;
        };
        let root = temp.path().to_path_buf();
        // 回収の手順そのものは [`reap_one`] と同じ（ごみ箱側を消す → 一時ディレクトリを撤去
        // する）なので、そちらを呼ぶ。違うのは相手だけ——あちらは落ちた回が残した任意の状態、
        // こちらは自分が持つ `TempDir` である。
        if let Some(complaint) = reap_one(&root) {
            eprintln!("{FAILURE_MARKER} {complaint}（目印を残して次の実行に託す）");
            // **撤去を止める**（#1952）。ここで `temp` を落とすと `remove_dir_all` が走り、
            // [`reap_orphans`] が `$R` を名指しする唯一の材料が消える。`keep` は `TempDir` を
            // 消費してパスを返し、削除しない。
            let _ = temp.keep();
        }
    }
}

/// ごみ箱へ送った項目を握り、`Drop` で必ず回収するガード。
///
/// # 回収の手順
///
/// 1. 握っている `$R` を**在否で絞らず全部** [`purge_recycled`] で対の `$I` ごと消す
/// 2. **本当にごみ箱から消えたかを実体で確かめ**、残っていれば [`FAILURE_MARKER`] を出す
///
/// 2 が要る（#1935）。1 は失敗を握るので、戻り値だけを見ていると**ごみ箱に残ったまま無言で
/// 通る**。掃き出しの側（[`sweep_bin_under`]）は #1920 の時点から実体で測っていたが、
/// こちらには入っていなかった。
///
/// # 復元された項目を対象外にしない（#1964）
///
/// 1 はかつて「まだごみ箱に在るもの」だけに絞っていた。**復元が消すのは `$R` だけ**で
/// ——Explorer の「元に戻す」でも同じ Windows の挙動——対の `$I` はごみ箱に残るので、
/// テストが自分で `restore_items` を呼んだ回はその絞りから丸ごと落ちていた。孤立 `$I` は
/// シェルの列挙に出ないため [`sweep_bin_complaint`] からも利用者からも見えず、
/// `SHQueryRecycleBin` にも数えられない ⇒ **人が手で消すまで単調に増える**。`$R` パスを
/// 握っているこのガードだけが対を求められる。
///
/// 絞りを落として済むのは [`purge_recycled`] が `$R` の無い入力をそのまま正しく扱うから
/// ——**順序の不変条件はあちら 1 か所に置いたままにする**（#1952 と同型）。
///
/// # `undelete` verb は通らない（#1922）
///
/// 以前は「`restore_items` で元の場所へ戻す → 戻ってきた実体を消す」だった。戻す行程は
/// **どのみち直後に消すので検査に何も足しておらず**、代わりにシェルの進捗窓を毎回 1 つ
/// 作っていた（モジュール doc「回収は `undelete` verb を使わない」）。直接消す形にしたので、
/// `TempDir` の宣言順に依存する余地（#1708 への逆戻り）も一緒に消えている。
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
        // **握ったものは在否で絞らず全部当てる**（#1964）。以前は「まだごみ箱に在るもの」
        // だけに絞って早期 return していたが、`$R` が消えている回——テストが自分で復元した
        // 回・`delete` verb で恒久削除した回——にも [`purge_recycled`] は要る。**復元が消す
        // のは `$R` だけで、対の `$I` はごみ箱に残る**（Explorer の「元に戻す」でも同じ
        // Windows の挙動）。
        //
        // **その残骸はどの段からも拾えない。** シェルの列挙は `$I` と `$R` が対で揃って初めて
        // 項目にするので、孤立 `$I` は [`sweep_bin_complaint`] にも利用者のごみ箱にも出ず、
        // `SHQueryRecycleBin` の件数・容量にも入らない ⇒ 容量上限による自動削除も「ごみ箱を
        // 空にする」も効かない（実測）。[`reap_orphans`] は `$R` を名指しする形なのでこちらも
        // 届かない。**`$R` パスを握っているこのガードだけが対を求められる。**
        //
        // 絞りを落とせるのは [`purge_recycled`] が `$R` の無い入力をそのまま正しく扱うから
        // ——`remove_entry` は不在を握って進み、`in_bin($R) == Some(false)` で `$I` の削除へ
        // 落ちる。**順序の不変条件（「`$I` を消すのは `$R` が確かに消えたときだけ」）はあちら
        // 1 か所に置いたままにする**。ここへ手写しすると、規則を変える人が片方だけを直せる
        // 形になる（#1952 と同型）。[`sweep_bin_complaint`] も同じく絞らずに渡している。
        //
        // 1 件の失敗で打ち切らない。[`purge_recycled`] は失敗を握るので、残りも必ず当たる。
        // 読み直す相手はその戻り値——`$R` が消えた対は `$I` の側が残骸になる。
        //
        // 消せなかった `$I` は [`purge_and_note`] が書き留める（#1969）。**孤立 `$I` を作る
        // 経路の主はここ**——列挙を通らないので、`$I` を掴まれていても [`purge_recycled`] へ
        // 届く。次の実行の [`reap_orphans`] が書き留め先を拾い、[`retry_noted_metadata`] が
        // 消し直す。
        let checks: Vec<PathBuf> = self
            .trashed
            .iter()
            .map(|t| purge_and_note(&t.trash))
            .collect();
        // **戻り値を実績にしない**（#1935）。消えたかは実体で読み直す——[`purge_recycled`] は
        // 失敗を握るので、ここを省くと残骸が残ったまま無言で通る。
        //
        // 報告するかは「確かに在る」ときだけ（`== Some(true)`）。測れなかっただけの回に
        // 目印を出すと、本当の残骸と区別が付かなくなる——上の絞り込みとは**逆向きに畳む**。
        let left: Vec<&PathBuf> = checks.iter().filter(|p| in_bin(p) == Some(true)).collect();
        if !left.is_empty() {
            eprintln!("{FAILURE_MARKER} ごみ箱から消せなかった（残骸がごみ箱に残る）: {left:?}");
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
/// - **どの `$R` に当てるか**は在否で決めない。[`Recycled::drop`] も
///   [`sweep_bin_complaint`] も握った分を絞らず [`purge_recycled`] へ渡す——余分に当てても
///   `remove_entry` が `NotFound` で黙って返るだけだが、取りこぼすと残骸が残る。かつて
///   `Drop` だけが `!= Some(false)` で絞っており、そこから復元済み項目（`$R` が消えて対の
///   `$I` だけが残る）が丸ごと落ちていた（#1964）。
/// - **`$I` を消してよいか**を決めるときは「在る」側へ倒す（[`purge_recycled`] の
///   `!= Some(false)`）。`$R` が消えたと言い切れないうちは `$I` を残す——順序が逆になると
///   どの段からも拾えない残骸ができる。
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
        // **対の `$I` まで見る**（#1922）。`$R` しか見ないと、`$I` を消す行を落とした変異が
        // 緑のまま通り、利用者の実ごみ箱に「開いても戻せない項目」が実行のたびに 1 件ずつ
        // 増える——#1786 / #1920 が名指しした「テストを赤くしない欠陥」と同じ形になる。
        let meta = recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");
        assert_eq!(
            in_bin(&meta),
            Some(false),
            "対の `$I` がごみ箱に残っている: {}",
            meta.display()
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
        // 復元は通らないので元の場所へは戻らない。ここで見るのは `$R` と `$I` の側。
        let meta = recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");
        assert_eq!(
            in_bin(&meta),
            Some(false),
            "対の `$I` が残っている: {}",
            meta.display()
        );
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
    /// **一時ディレクトリが残っていないことも見る。** ごみ箱側だけを見ると、撤去を落とした
    /// 形（`remove_dir_complaint` を呼ばない・`TempDir` に任せて失敗を握り潰す）が緑で通る
    /// ——残骸が `%TEMP%` に残ったままになる（#1708 に戻る）。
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
            "一時ディレクトリが %TEMP% に残っている（撤去を落としている）: {}",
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

    /// 消してよい形の判定（#1922）。**要求は 2 つで、片方だけでは通さない。**
    ///
    /// 相手は利用者の実ごみ箱なので、ここが緩むと掃き出しが範囲外を消す。範囲の側
    /// （`is_under`）は `shell_action` の `sweep_tests` が持っているので、ここは**形**を見る。
    #[test]
    fn only_a_recycle_bin_entry_named_dollar_r_can_be_purged() {
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");

        assert_eq!(
            recycled_metadata_path(&bin.join("$RABCDEF.txt")),
            Some(bin.join("$IABCDEF.txt")),
            "`$R` → `$I` は名前の 2 文字目だけを差し替える"
        );

        // 1 だけ満たす形。ごみ箱の中の `$R` フォルダーの**配下**（削除フォルダーの中身）は
        // これに当たる——`undelete` verb を持たないのと同じ理由で、対の `$I` も持たない。
        assert_eq!(
            recycled_metadata_path(&bin.join("$RABCDEF").join("inner.txt")),
            None,
            "ごみ箱の中でも `$R` 直下でない項目を消してはならない"
        );
        assert_eq!(
            recycled_metadata_path(&bin.join("desktop.ini")),
            None,
            "`$R` で始まらない項目を消してはならない"
        );

        // 2 だけ満たす形。名前だけで判断すると、利用者が作った `$R…` を消しにいく。
        assert_eq!(
            recycled_metadata_path(Path::new(r"C:\Temp\work\$RABCDEF.txt")),
            None,
            "ごみ箱の外の `$R…` を消してはならない"
        );
        assert_eq!(
            recycled_metadata_path(Path::new(r"C:\$RABCDEF.txt")),
            None,
            "親の親が無い形（ドライブ直下）も通さない"
        );
        assert_eq!(
            recycled_metadata_path(Path::new(r"C:\Temp\$Recycle.Bin\work\$RABCDEF.txt")),
            None,
            "名前だけ `$Recycle.Bin` の偽装（ルート直下でない）を通してはならない"
        );

        assert_eq!(
            recycled_metadata_path(&Path::new(r"C:\$RECYCLE.BIN\S-1-5-21-1").join("$RA.txt")),
            Some(Path::new(r"C:\$RECYCLE.BIN\S-1-5-21-1").join("$IA.txt")),
            "ごみ箱の綴りは大文字小文字を区別しない（シェルが返す綴りは揃わない）"
        );
    }

    /// **安全弁が配線されていること**（#1922）。
    ///
    /// 上の 2 本は純粋関数 [`recycled_metadata_path`] だけを見るので、[`purge_recycled`] から
    /// 関門を外して `remove_entry` を無条件に呼ぶ変異は**全部緑のまま通る**——`Drop` の中から
    /// ごみ箱の外を消しにいく形で、実害は利用者のファイル削除である。走査
    /// （`tests/recycle_bin_residue_test.rs`）も綴りが在ることしか見ない。
    ///
    /// だから**実際に呼んで、消えないことを見る**。`$R…` という紛らわしい名前にするのは、
    /// 名前だけで判断する変異（要求 1 と 2 を落とす形）もここで落とすため。
    #[test]
    fn purging_refuses_a_path_that_is_not_a_recycle_bin_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outsider = dir.path().join("$RLOOKALIKE.txt");
        std::fs::write(&outsider, b"x").expect("write");

        let check = purge_recycled(&outsider);

        assert!(
            outsider.exists(),
            "ごみ箱の外のファイルを消した: {}",
            outsider.display()
        );
        assert_eq!(
            check, outsider,
            "触らなかった項目を読み直しの対象から外している（残骸として拾えなくなる）"
        );
    }

    /// 妥当な UTF-16 でない拡張子でも `$I` を組み立てられる（#1563 / #1785）。
    ///
    /// `$R` 名が元の名前から引き継ぐのは**拡張子だけ**なので、未対サロゲートはここへ入る。
    /// `String` へ畳む実装だと綴りが変わり、**別のファイルを指す `$I`** ができる。
    #[test]
    fn a_lone_surrogate_extension_keeps_its_spelling_in_the_metadata_name() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");
        let mut wide: Vec<u16> = "$RABCDEF.".encode_utf16().collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let trash = bin.join(std::ffi::OsString::from_wide(&wide));

        let meta = recycled_metadata_path(&trash).expect("`$R` 直下なので組み立てられる");
        let got: Vec<u16> = meta.file_name().expect("file_name").encode_wide().collect();
        let mut want = wide.clone();
        want[1] = b'I' as u16;
        assert_eq!(got, want, "綴りが変わっている（別のファイルを指す `$I`）");
        assert!(
            got.contains(&0xD83D),
            "未対サロゲートが落ちている（`String` へ畳んだ実装）"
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
    ///
    /// ごみ箱のほうは別の関門が持つ（[`ENUM_GATE`]）——あちらは掃き出し同士を並べたまま
    /// 隠す側とだけ排他にするので、こちらとは粒度が違う。
    fn reaper_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 書き留め（[`orphan_note_dir`]）を触るテストを直列化する関門（#1969）。
    ///
    /// 置き場はプロセスに 1 つなので、**組み立てと回収が重なると相手の記録を消す**。
    /// [`reaper_lock`] と分けてあるのは相手が別だからで（あちらは `%TEMP%` 全域）、
    /// 兼ねると無関係なテスト同士が待ち合う。
    ///
    /// # [`ENUM_GATE`] より**先に**取ること
    ///
    /// この関門を握るテストは [`temp_dir`] を使う——その [`SweptTempDir::drop`] は
    /// [`sweep_bin_complaint`] を通り、そこで [`ENUM_GATE`] の共有ロックを取る。だから
    /// 「[`ENUM_GATE`] を握ってからこれを待つ」テストと「これを握ってから
    /// [`ENUM_GATE`] を待つ」テストが並ぶと**順序が逆転して両方止まる**（実測。
    /// `cargo test` が 20 分帰ってこなかった）。**取る順はここが先**で固定する。
    fn note_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 書き留めを読む（試験用）。**本番に「読めなければ空」を置かない**ためにここに在る
    /// ——書き足す側がその形を通ると、読みに一度失敗しただけで記録が全部消える
    /// （[`note_orphan_metadata`] の doc）。
    fn noted(dir: &Path) -> Vec<Noted> {
        std::fs::read(dir.join(ORPHAN_NOTE_FILE)).map_or_else(|_| Vec::new(), |b| decode_notes(&b))
    }

    /// 書き留めてあるパスだけ。
    fn noted_paths(dir: &Path) -> Vec<PathBuf> {
        noted(dir).into_iter().map(|n| n.path).collect()
    }

    /// [`ENUM_GATE`] の排他側。握っている間、**他のスレッドの掃き出しは待つ**。
    ///
    /// 自スレッドの掃き出し（隠す側テスト自身の [`SweptTempDir`] の `Drop`）だけは通す
    /// ——通さないと自己デッドロックする。その判定は [`enum_gate_shared`] が持つ。
    ///
    /// # これを握ったまま [`temp_dir`] を呼んでよい（#1980）
    ///
    /// 掃除役の `Once` は [`once_behind_the_gate`] が**関門の内側でしか**走らせないので、
    /// 「`write` を握ったまま `Once` を待つ」状態は起きない——このスレッドは待たずに
    /// 自分で走らせる。順は関門が先で固定してあるので、取る順を気にせず書ける。
    struct EnumGateExclusive(Option<std::sync::RwLockWriteGuard<'static, ()>>);

    impl EnumGateExclusive {
        fn acquire() -> Self {
            let guard = ENUM_GATE.write().unwrap_or_else(|e| e.into_inner());
            ENUM_GATE_HELD.with(|held| held.set(true));
            Self(Some(guard))
        }
    }

    impl Drop for EnumGateExclusive {
        fn drop(&mut self) {
            // 印を先に下ろす。逆にすると、ロックを手放した直後から自スレッドの掃き出しが
            // 関門を素通りする窓ができる。
            ENUM_GATE_HELD.with(|held| held.set(false));
            self.0.take();
        }
    }

    /// **掃除役は [`ENUM_GATE`] の内側で走る**（#1980）。
    ///
    /// 逆——`Once` を握ってから関門を待つ形——だと、`write` を握って `Once` を待つ側と
    /// 噛み合って**すべての [`temp_dir`] が止まる**（[`once_behind_the_gate`] の doc）。
    ///
    /// # 本物の循環を組み立てず、順序そのものを測る
    ///
    /// 循環を再現するには「掃除役が走っている最中」を捕まえる必要があるが、`Once` は
    /// プロセスで最初の [`temp_dir`] ——どのテストが 1 番目に走るかは決まらない——で焼かれる。
    /// 締切つきの 2 スレッドで待ち合わせても、**外した回は緑**になるうえ、外した変異は
    /// テストバイナリごとハングして残りの試験を巻き添えにする。
    ///
    /// だから自前の `Once` を渡し、**本体が走っている時点で関門を握っているか**を見る。
    /// `call_once` を関門の外へ出す変異も、関門を取るのをやめる変異も、ここで落ちる。
    ///
    /// 印（[`ENUM_GATE_HELD`]）と実ロックの両方を見る——印だけだと「印は立てるが
    /// ロックは取らない」形が素通りし、掃き出しの再入（`read` の取り直し）は止まるのに
    /// 隠す側との排他が消える。`try_write` は自分が `read` を握っていれば必ず失敗するので、
    /// 他のスレッドの都合で**赤くなることはない**（緑へ倒れるだけ）。
    #[test]
    fn the_reaper_runs_behind_the_shared_gate() {
        let once = std::sync::Once::new();
        let mut held_mark = false;
        let mut locked = false;
        once_behind_the_gate(&once, || {
            held_mark = ENUM_GATE_HELD.with(std::cell::Cell::get);
            locked = ENUM_GATE.try_write().is_err();
        });

        assert!(once.is_completed(), "前提: 本体が走っていない");
        assert!(
            held_mark,
            "掃除役の本体が走る時点で関門の印が立っていない（掃き出しが `read` を取り直して自分で止まる）"
        );
        assert!(
            locked,
            "印は立っているのに関門を握っていない（隠す側との排他が消えている）"
        );
        assert!(
            !ENUM_GATE_HELD.with(std::cell::Cell::get),
            "関門を手放したのに印が残っている（以後このスレッドの掃き出しが関門を素通りする）"
        );
    }

    /// **素通りした [`SharedGate`] は外側の印を下ろさない**（#1980）。
    ///
    /// 印を [`Drop`] で下ろすようにした結果、**取らなかった回にも `Drop` が走る**ようになった
    /// ——`Option<RwLockReadGuard>` を返していた頃には無かった分岐である。ここを素通りさせずに
    /// 印を下ろすと、外側（[`EnumGateExclusive`]）の印が消える:
    ///
    /// 1. [`EnumGateExclusive`] が `write` を握って印を立てる
    /// 2. 同じスレッドの [`temp_dir`] が [`enum_gate_shared`] を素通りし、その `Drop` が印を下ろす
    /// 3. 後続の [`SweptTempDir::drop`] が印を読めないまま `read` を取りにいって**自分で止まる**
    ///
    /// **落ちるのではなくハングする**ので、この分岐は上の
    /// [`the_reaper_runs_behind_the_shared_gate`] では捕まらない（あちらが通るのは取った側だけ）。
    /// 走査（`tests/recycle_bin_residue_test.rs`）も本数しか数えないので届かない。
    ///
    /// 待たない・締切を置かない形で測れる——**印そのものを見ればよい**。
    #[test]
    fn a_pass_through_gate_leaves_the_outer_mark_alone() {
        let _hidden = EnumGateExclusive::acquire();
        {
            let inner = enum_gate_shared();
            assert!(
                inner.0.is_none(),
                "外側が握っているのに `read` を取り直している（`RwLock` は自己デッドロックする）"
            );
        }
        assert!(
            ENUM_GATE_HELD.with(std::cell::Cell::get),
            "素通りした関門が外側の印を下ろした（以後このスレッドの掃き出しが `read` を取りにいって止まる）"
        );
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
            "落ちた回の一時ディレクトリが %TEMP% に残っている: {}",
            orphan.display()
        );
    }

    /// **回収し切れなかった回は目印のディレクトリを残す**（#1922 / #1935）。
    ///
    /// [`reap_orphans`] が `$R` を名指しする材料は「`%TEMP%` に在る目印付きディレクトリ」だけ
    /// なので、消し切れていないのに撤去すると、**ロックが解けても次回以降どの段からも
    /// 拾えなくなる**——ごみ箱に恒久的な残骸が残り、しかもテストは緑のまま。
    ///
    /// `$R` を**削除共有なし**で開いて掃き出しを失敗させる。`std::fs` の既定は
    /// `FILE_SHARE_DELETE` を含むので、`share_mode(0)` を明示しないと削除は普通に通る。
    ///
    /// [`reap_one`] を直に呼ぶ（[`reap_orphans`] 経由にしない）のは、苦情を**返り値で**
    /// 受け取って assert するため。`eprintln!` にしてしまうと、正しい回にも
    /// [`FAILURE_MARKER`] が出て本当の残骸と区別が付かなくなる。
    #[test]
    fn a_run_whose_bin_residue_survives_keeps_its_directory() {
        use std::os::windows::fs::OpenOptionsExt;

        let _com = ComScope::new();
        drop(temp_dir());
        let _serial = reaper_lock();

        let orphan =
            std::env::temp_dir().join(format!("{TEMP_DIR_PREFIX}{}_keepprobe", std::process::id()));
        std::fs::create_dir_all(&orphan).expect("create_dir_all");
        let file = orphan.join("keep_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        // ガードを先に宣言する——`locked` より**後**に落ちるので、ロックが外れてから回収される。
        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");

        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&trash[0])
            .expect("`$R` を削除共有なしで開ける");

        let complaint = reap_one(&orphan);

        assert!(
            complaint.is_some(),
            "消せていないのに掃き出しが成功を名乗っている（`$R` はごみ箱に在る）"
        );
        assert_eq!(
            in_bin(&trash[0]),
            Some(true),
            "前提: ロックしている `$R` はまだごみ箱に在る"
        );
        assert!(
            orphan.exists(),
            "回収し切れていないのに目印のディレクトリを消した（次の実行が拾えなくなる）: {}",
            orphan.display()
        );

        drop(locked);
        let _ = std::fs::remove_dir_all(&orphan);
    }

    /// **掃き出しが回収し切れなかった回は、自分の一時ディレクトリを残す**（#1952）。
    ///
    /// 上の [`reap_one`] 側と同じ欠陥が [`SweptTempDir::drop`] にもあった——`TempDir` を素の
    /// フィールドで持っていた頃は、`drop` が終わった直後にそれが落ちて同じ場所を
    /// `remove_dir_all` するので、**残す選択肢が無かった**。目印が消えると
    /// [`reap_orphans`] は `$R` を名指しできず、ロックが解けても二度と拾えない。
    ///
    /// 苦情は返り値では受け取れない（`Drop` なので [`FAILURE_MARKER`] の `eprintln!` になる）。
    /// 代わりに**実体で測る**——ディレクトリが残っていること、そしてその名前が
    /// [`reap_orphans`] の拾える形（[`orphan_pid`]）であること。PID の生死だけは次の実行に
    /// なるまで変わらないので、そこは [`the_reaper_takes_back_what_a_run_that_died_left_behind`]
    /// が持つ。
    ///
    /// 回収し切れた回に撤去されることは
    /// [`the_sweep_takes_back_what_the_code_under_test_recycled`] が見ている（#1708 に戻らない）。
    ///
    /// **`Drop` が [`FAILURE_MARKER`] を 1 行出すのは、この試験では正しい振る舞いである。**
    #[test]
    fn a_sweep_that_cannot_finish_keeps_its_temp_dir() {
        use std::os::windows::fs::OpenOptionsExt;

        let _com = ComScope::new();

        let swept = temp_dir();
        let root = swept.path().to_path_buf();
        let file = root.join("swept_keep_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        // `$R` の後始末はこのガードが持つ。`locked` を先に手放してから落ちるように、
        // 宣言はここ（＝`locked` より前）に置く。
        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");

        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&trash[0])
            .expect("`$R` を削除共有なしで開ける");

        // ロックを握ったまま落とす。宣言順に任せると `locked` が先に外れて掃き出しが成功する。
        drop(swept);

        assert_eq!(
            in_bin(&trash[0]),
            Some(true),
            "前提: ロックしている `$R` はまだごみ箱に在る"
        );
        assert!(
            root.exists(),
            "回収し切れていないのに一時ディレクトリを撤去した（次の実行が拾えなくなる）: {}",
            root.display()
        );
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .expect("一時ディレクトリ名を読める");
        assert_eq!(
            orphan_pid(name),
            Some(std::process::id()),
            "残したディレクトリが [`reap_orphans`] の拾える形になっていない: {name}"
        );

        drop(locked);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// **見送りを数えるのは、前後が揃わないまま試行を使い切った回だけ**（#2443）。
    ///
    /// [`a_sweep_that_cannot_see_every_item_keeps_its_temp_dir`] はこの計数で「見送って撤去した
    /// 回」と「揃ったのに撤去した退行」を見分ける。揃った回まで数えると本物の退行がやり直しに
    /// 吸い込まれて別の文言で落ち、数え損ねると flaky が戻るだけで誰も気付かない——どちらも
    /// 実ごみ箱では確定的に作れないので、判定をここで縛る。
    ///
    /// 計数はスレッドローカルで、単体のこのスレッドでは他の掃き出しが走らないので増分は決定的。
    #[test]
    fn settling_counts_only_the_attempts_that_ran_out() {
        type Pairs = Option<HashSet<Vec<u16>>>;
        let set = |names: &[&str]| -> Pairs {
            Some(names.iter().map(|n| n.encode_utf16().collect()).collect())
        };
        // 渡した組を順に返し、呼ばれた回数を数える。
        let run = |script: Vec<(Pairs, Pairs)>| {
            let mut script = script.into_iter();
            let mut calls = 0;
            let before = UNSETTLED_SWEEPS.with(std::cell::Cell::get);
            let got = settle(|| -> Result<_, ()> {
                calls += 1;
                Ok(script.next().expect("想定より多く測った"))
            })
            .expect("measure は失敗しない");
            let counted = UNSETTLED_SWEEPS.with(std::cell::Cell::get) - before;
            (got, calls, counted)
        };

        assert_eq!(
            run(vec![(set(&["$IA"]), set(&["$IA"]))]),
            (Settlement::Settled(1), 1, 0),
            "1 回目で揃った回"
        );
        assert_eq!(
            run(vec![
                (set(&["$IA"]), set(&["$IA", "$IB"])),
                (set(&["$IA", "$IB"]), set(&["$IA", "$IB"])),
            ]),
            (Settlement::Settled(2), 2, 0),
            "測り直して揃った回は数えない"
        );
        // 件数が同じでも中身が入れ替わっていれば揃っていない（長さで比べる変異で落ちる）。
        let swapped: Vec<(Pairs, Pairs)> = (0..STABLE_COUNT_ATTEMPTS)
            .map(|_| (set(&["$IA"]), set(&["$IB"])))
            .collect();
        assert_eq!(
            run(swapped),
            (Settlement::Moved, STABLE_COUNT_ATTEMPTS, 1),
            "使い切った回だけを 1 回数える"
        );
        assert_eq!(
            run(vec![(None, set(&["$IA"]))]),
            (Settlement::Uncounted, 1, 0),
            "数えられなかった回は打ち切り、見送りとは数えない"
        );

        // `measure` の失敗はそのまま返し、数えない。
        let before = UNSETTLED_SWEEPS.with(std::cell::Cell::get);
        assert_eq!(
            settle(|| Err::<(Pairs, Pairs), _>("列挙失敗")),
            Err("列挙失敗")
        );
        assert_eq!(UNSETTLED_SWEEPS.with(std::cell::Cell::get), before);
    }

    /// **列挙から隠れた項目が在る回は、目印の一時ディレクトリを残す**（#1953）。
    ///
    /// `$I` を他プロセスに開かれた項目は、シェルの列挙から**項目ごと消える**。掃き出しから
    /// 見ると当たり 0 件で、「掃くものが無かった」と区別が付かない——そのまま撤去すると
    /// [`reap_orphans`] が `$R` を名指しする材料が消え、ロックが解けても二度と拾えない。
    ///
    /// 隠すのは**自分が送った項目の `$I`** である。`$R` の後始末は [`Recycled`] が持つ
    /// （握っているパスを直接消すので列挙を通らない＝ロックの影響を受けない）。
    ///
    /// 後半でロックを解いて [`reap_one`] を呼び、**解放後の実行で回収されること**まで見る。
    /// ここを省くと「常に目印を残す」実装——つまり `%TEMP%` に残骸が単調に増える #1708 への
    /// 逆戻り——が素通りする。
    ///
    /// **`Drop` が [`FAILURE_MARKER`] を 1 行出すのは、この試験では正しい振る舞いである。**
    ///
    /// # 突き合わせを見送った回はやり直す（#2443）
    ///
    /// [`ENUM_GATE`] が止めるのは他の掃き出しだけで、**ごみ箱を動かす側は止まらない**
    /// （あちらの doc「止めるのは掃き出しだけで、ごみ箱は止めない」）。前後の数えが
    /// [`STABLE_COUNT_ATTEMPTS`] 回とも揃わないと、掃き出しは設計どおり突き合わせを見送って
    /// 撤去する——フル `--lib` で 1 回だけ落ちたのはこの形である。それはこの試験が守る退行
    /// （**揃ったのに**撤去する）とは別物なので、[`UNSETTLED_SWEEPS`] で見分けて、見送った回
    /// だけを、初回を含めて `UNSETTLED_ATTEMPTS` 回まで試す。**見分けずにやり直すと本物の退行まで
    /// 吸い込む**ので、揃ったのに撤去した回は 1 回目で落とす。
    #[test]
    fn a_sweep_that_cannot_see_every_item_keeps_its_temp_dir() {
        use std::os::windows::fs::OpenOptionsExt;

        /// 試行回数の上限（初回を含む）。1 回の見送りは 3 連続の不一致で、フル `--lib` でも
        /// 1 実行に数回しか起きないので、5 回続くならごみ箱が動き続けている環境である。
        const UNSETTLED_ATTEMPTS: usize = 5;

        // `$I` を掴んでいる間は**並行して落ちた掃き出しも一様に目印を残す**ので、他の
        // 掃き出しを止めてから隠す（[`ENUM_GATE`]）。
        let _hidden = EnumGateExclusive::acquire();
        let _com = ComScope::new();

        let mut attempt = 0;
        // 束縛は逆順に落ちるので、`_guard` は `locked` より前に置く（ループ内の宣言順と同じ理由）。
        let (_guard, locked, root, trash, meta) = loop {
            attempt += 1;
            let swept = temp_dir();
            let root = swept.path().to_path_buf();
            let file = root.join("enum_blind_probe.txt");
            std::fs::write(&file, b"x").expect("write");

            // `$R` の後始末はこのガードが持つ。`locked` を先に手放してから落ちるように、
            // 宣言はここ（＝`locked` より前）に置く。
            let (guard, result) =
                Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
            result.expect("ごみ箱へ送れる");
            let trash = guard.trash_paths();
            assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");
            let meta =
                recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");

            let locked = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&meta)
                .expect("`$I` を削除共有なしで開ける");

            // 前提: この状態でシェルの列挙は項目を返さない。ここが崩れると（＝列挙に出るように
            // なると）この試験は別のものを測っていることになる。
            let volume = volume_root(&root).expect("一時ディレクトリのボリューム");
            let hidden =
                shell_action::items_deleted_under(&root, volume).expect("ごみ箱を列挙できる");
            assert!(
                hidden.paths.is_empty(),
                "前提: `$I` を掴んでいる間はシェルの列挙に出ない: {:?}",
                hidden.paths
            );

            // ロックを握ったまま落とす。宣言順に任せると `locked` が先に外れて掃き出しが成功する。
            let unsettled_before = UNSETTLED_SWEEPS.with(std::cell::Cell::get);
            drop(swept);
            let unsettled = UNSETTLED_SWEEPS.with(std::cell::Cell::get) > unsettled_before;

            if root.exists() || !unsettled {
                break (guard, locked, root, trash, meta);
            }
            // 見送って撤去した回。`$R`/`$I` は `guard` が掴みを解いてから消す。
            assert!(
                attempt < UNSETTLED_ATTEMPTS,
                "{UNSETTLED_ATTEMPTS} 回続けて前後の数えが揃わなかった（ごみ箱が動き続けている）"
            );
            drop(locked);
            drop(guard);
        };

        assert!(
            root.exists(),
            "覗けなかった項目が在るのに一時ディレクトリを撤去した（次の実行が拾えなくなる）: {}",
            root.display()
        );
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .expect("一時ディレクトリ名を読める");
        assert_eq!(
            orphan_pid(name),
            Some(std::process::id()),
            "残したディレクトリが [`reap_orphans`] の拾える形になっていない: {name}"
        );

        // 解放したら、次の実行に当たる [`reap_one`] が回収し切る。
        drop(locked);
        assert_eq!(
            reap_one(&root),
            None,
            "ロックが解けたのに回収できていない: {}",
            root.display()
        );
        assert!(
            !root.exists(),
            "回収し切ったのに一時ディレクトリが残っている: {}",
            root.display()
        );
        assert_eq!(in_bin(&trash[0]), Some(false), "ごみ箱の `$R` が残っている");
        assert_eq!(in_bin(&meta), Some(false), "ごみ箱の `$I` が残っている");
    }

    /// 対の判定は**綴りをそのまま**見る（#1953 / #1563）。
    ///
    /// 数えたいのは「シェルの列挙に出る項目」＝ `$I` と `$R` が揃ったものだけである。実機の
    /// ごみ箱には `$R` を伴わない `$I` が数百個残っている（開発機の実測で 506 対 3）ので、
    /// 対で絞らないと**平常時から数百件ずれる**。
    ///
    /// 未対サロゲートの拡張子（#1563）は `String` を経由すると `U+FFFD` へ潰れ、**別々の項目が
    /// 同じ名前に見える**。ここは生の UTF-16 のまま突き合わせる。
    #[test]
    fn only_a_metadata_file_that_has_its_data_file_counts_as_a_pair() {
        /// `$I…` / `$R…` を組み立てる。`ext` は生の UTF-16（未対サロゲートを含みうる）。
        fn name(marker: char, stem: &str, ext: &[u16]) -> Vec<u16> {
            let mut wide: Vec<u16> = format!("${marker}{stem}").encode_utf16().collect();
            wide.extend_from_slice(ext);
            wide
        }
        let txt: Vec<u16> = ".txt".encode_utf16().collect();
        // 未対サロゲートを 1 つだけ含む拡張子。`String` へ畳むとこの 2 つは同じ綴りになる。
        let lead_a = vec![u16::from(b'.'), 0xD800];
        let lead_b = vec![u16::from(b'.'), 0xD801];

        let names = vec![
            name('I', "AAAAAA", &txt), // 対が揃っている
            name('R', "AAAAAA", &txt),
            name('I', "BBBBBB", &txt),    // `$R` が無い（列挙に出ない残骸）
            name('R', "CCCCCC", &txt),    // `$I` が無い（列挙に出ない）
            name('I', "DDDDDD", &lead_a), // 対が揃っている（未対サロゲート）
            name('R', "DDDDDD", &lead_a),
            name('I', "EEEEEE", &lead_a), // 対の拡張子が**別の**未対サロゲート＝対ではない
            name('R', "EEEEEE", &lead_b),
            name('I', "FFFFFF", &txt), // 目印の大文字小文字が食い違っても対
            name('r', "FFFFFF", &txt),
            "desktop.ini".encode_utf16().collect(),
        ];

        assert_eq!(
            paired_metadata(&names),
            HashSet::from([
                name('I', "AAAAAA", &txt),
                name('I', "DDDDDD", &lead_a),
                name('I', "FFFFFF", &txt),
            ]),
            "対の判定が綴りをそのまま見ていない（数がずれると掃き出しの突き合わせが壊れる）"
        );
    }

    /// **素で数える相手が、シェルが実際に項目を置く場所と一致すること**（#1953）。
    ///
    /// 突き合わせは `<ボリューム>\$Recycle.Bin\<SID>` を素の `read_dir` で数える。SID や
    /// ボリュームを取り違えても**在りもしないディレクトリを数えるだけ**なので、対が 0 件に
    /// なって差が出ず、掃き出しは黙って従来どおり（＝#1953 が直っていない状態）へ戻る。
    /// 赤くできるのはここだけである。
    #[test]
    fn the_bin_we_count_by_hand_is_where_the_shell_puts_the_item() {
        use std::os::windows::ffi::OsStrExt;

        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("bin_dir_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");

        let volume = volume_root(dir.path()).expect("一時ディレクトリのボリューム");
        let bin = user_recycle_bin(volume).expect("このユーザーの SID を引ける");

        // 綴りの大文字小文字はシェルとこちらで揃う保証が無いので、同一性で見る（#958）。
        let parent = trash[0].parent().expect("`$R` の親");
        assert!(
            crate::infrastructure::path_identity::same_path(parent, &bin),
            "素で数える相手がシェルの置き場所と違う: 数える {} / 置かれた {}",
            bin.display(),
            parent.display()
        );

        // その相手を素で数えると、いま送った項目の `$I` が対として見える。
        let meta = recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");
        let meta_name: Vec<u16> = meta
            .file_name()
            .expect("`$I` の名前")
            .encode_wide()
            .collect();
        assert!(
            paired_metadata_names(&bin)
                .expect("ごみ箱を素で数えられる")
                .contains(&meta_name),
            "送った項目の `$I` が対として数えられていない: {}",
            meta.display()
        );
    }

    /// **`$R` が消えたら、読み直す相手は対の `$I` へ移る**（PR#1950 のレビュー指摘）。
    ///
    /// 回収完了の判定が `$R` だけを見ていると、`$I` が残った回に掃き出しが成功を名乗り、
    /// [`reap_one`] が目印のディレクトリを消す——ごみ箱には「開いても戻せない項目」が残り、
    /// 目印が無いので次の実行のどの段からも拾えない。
    ///
    /// # ここで端から端まで測らないのは、経路が違うからである（#1969 で訂正）
    ///
    /// かつてここには「その状態を作れない」と書いてあったが、**誤りだった**。否定していた
    /// 2 通りは:
    ///
    /// - `$I` を開いて削除を止めると、**シェルの列挙が項目ごと見失う**——`FILE_SHARE_READ` を
    ///   許しても [`shell_action::items_deleted_under`] の `paths` は空になる（読み取り共有
    ///   だけでは足りない）。`$R` すら選ばれないので、この分岐へ入らない。
    /// - `$I` に削除拒否の ACE を置いても消せる。親（`$Recycle.Bin\<SID>`）の
    ///   `FILE_DELETE_CHILD` が効くためで、そちらを触るのは**利用者のごみ箱の ACL を変える**
    ///   ことになる。
    ///
    /// 1 つ目は**列挙経路（[`sweep_bin_complaint`]）の話でしかない**。[`Recycled`] は `$R` の
    /// パスを直に握るので列挙を通らず、`$I` を掴んだまま落とせば `$R` は消えて `$I` の削除
    /// だけが共有違反で失敗する。実測（開発機・非昇格）: `$R` は `Some(false)`・戻り値は
    /// `$I`・その `$I` は `Some(true)`、ロックを解けば消える。**孤立 `$I` は確定的に作れる。**
    ///
    /// その端から端までは [`a_metadata_that_could_not_be_removed_is_retried_by_the_next_run`]
    /// が持つ。こちらは [`purge_recycled`] の契約——「`$R` が確かに消えたら `$I` を返す」——を
    /// 直に固定する 1 段で、上位（[`sweep_bin_complaint`] / [`Recycled::drop`]）はこの戻り値を
    /// そのまま [`in_bin`] で読み直す。
    ///
    /// なお実測 1 つ目——`$I` が読めない項目が `items_deleted_under` から丸ごと消えること——は
    /// それ自体が別の穴で、#1953 が受け持った。掃き出しはシェルに聞くだけでなく
    /// `$Recycle.Bin\<SID>` を素で数えて突き合わせる（[`sweep_bin_complaint`] の doc）。
    ///
    /// [`a_metadata_that_could_not_be_removed_is_retried_by_the_next_run`]: a_metadata_that_could_not_be_removed_is_retried_by_the_next_run
    #[test]
    fn once_the_data_file_is_gone_the_readback_moves_to_the_metadata() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("meta_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");
        let meta = recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");
        assert_eq!(in_bin(&meta), Some(true), "前提: 対の `$I` がごみ箱に在る");

        let check = purge_recycled(&trash[0]);

        assert_eq!(
            check, meta,
            "`$R` が消えたのに読み直す相手が `$I` へ移っていない（`$I` の残存を拾えない）"
        );
        assert_eq!(in_bin(&trash[0]), Some(false), "`$R` が消えていない");
        assert_eq!(in_bin(&meta), Some(false), "`$I` が消えていない");
    }

    /// テストが**自分で復元した**項目でも、対の `$I` を残さない（#1964）。
    ///
    /// 復元は `$R` しか消さないので——Explorer の「元に戻す」でも同じ——対の `$I` がごみ箱に
    /// 残る（実 `undelete` での実測は手動実行の
    /// [`the_undelete_verb_leaves_the_pair_metadata_behind`]）。以前のガードは
    /// [`in_bin`] が `!= Some(false)` のものだけに絞っていたので、その項目は回収対象から
    /// 丸ごと外れていた。**絞りを戻すとこのテストが赤くなる。**
    ///
    /// # 復元済みの状態は `rename` で作る（#2683）
    ///
    /// 実 `undelete` はシェルの進捗窓を出し、抑止する手段が無い（[`shell_action::items_deleted_under`]
    /// の doc）。ガードが見るのは「`$R` が無く `$I` が在る」という**終状態だけ**なので、`$R` を
    /// 元のパスへ `std::fs::rename` して同じ状態を作る。
    ///
    /// # 他のどの段でも代わりに測れない
    ///
    /// 孤立 `$I` は**シェルの列挙に出ない**（列挙は `$I` と `$R` が対で揃って初めて項目に
    /// する）。だから [`sweep_bin_complaint`] は見られず、`SHQueryRecycleBin` の件数にも
    /// 入らないので容量上限の自動削除も「ごみ箱を空にする」も効かない。**`$R` パスを握って
    /// いるガードだけが対を求められる**——ここが唯一の測定点である。
    ///
    /// # 前提を先に固定する
    ///
    /// `drop` の前に「`$R` が消えて `$I` が残っている」ことを assert する。回収を止めても前提は
    /// 通り、最後の 1 行だけが赤くなる。
    #[test]
    fn the_guard_removes_the_metadata_of_an_item_the_test_restored() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("restore_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");
        let meta = recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");

        // 復元の終状態だけを作る（`$R` を元のパスへ戻し、`$I` は触らない）。
        std::fs::rename(&trash[0], &file).expect("`$R` を元のパスへ戻せる");
        assert!(file.exists(), "前提: 実体が元の場所へ戻っている");
        assert_eq!(in_bin(&trash[0]), Some(false), "前提: `$R` が消えている");
        assert_eq!(in_bin(&meta), Some(true), "前提: 対の `$I` は残っている");

        drop(guard);

        assert_eq!(
            in_bin(&meta),
            Some(false),
            "復元済み項目の対の `$I` がごみ箱に残った（列挙に出ないので誰も拾えない）: {}",
            meta.display()
        );
    }

    /// **実 `undelete` は `$R` だけを消し、対の `$I` を残す**——上のテストが `rename` で作る
    /// 終状態が Windows の挙動そのものであること（#1964 の前提。#2683 で手動実行へ移した）。
    ///
    /// **そこが変われば守るべきものも変わる**（前提が崩れたまま緑になる形にしない）。手動実行
    /// （`#[ignore]`）なのは、verb の実行がシェルの進捗窓を出し、抑止する手段が無いため
    /// （[`shell_action::items_deleted_under`] の doc）。`undelete` の呼び出し方を変えたら手で回す:
    ///
    /// ```text
    /// cargo test --lib -- --ignored the_undelete_verb_leaves_the_pair_metadata_behind
    /// ```
    #[test]
    #[ignore = "シェルの進捗窓（OperationStatusWindow）が出るため手動実行（#2683）"]
    fn the_undelete_verb_leaves_the_pair_metadata_behind() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("undelete_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");
        let meta = recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");

        // 本番の入口へ `$R` パスを渡して復元する。
        let (outcome, restored) = shell_action::restore_items(&trash[0..1], None);
        restored.expect("復元できる");
        assert!(outcome.restored_any, "前提: 戻ったと申告している");
        assert!(file.exists(), "前提: 実体が元の場所へ戻っている");
        assert_eq!(
            in_bin(&trash[0]),
            Some(false),
            "前提: 復元で `$R` が消えている"
        );
        assert_eq!(in_bin(&meta), Some(true), "前提: 対の `$I` は残っている");

        drop(guard);

        assert_eq!(
            in_bin(&meta),
            Some(false),
            "復元済み項目の対の `$I` がごみ箱に残った（列挙に出ないので誰も拾えない）: {}",
            meta.display()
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

    /// **消せなかった `$I` を、次の実行が拾い直す**（#1969）。端から端まで測る 1 本。
    ///
    /// # 失敗はここでしか注入できない
    ///
    /// `$I` を削除共有なしで掴むと、シェルの列挙は項目ごと見失う——だから
    /// [`sweep_bin_complaint`] 経由では [`purge_recycled`] へ届かない（`$R` すら選ばれない）。
    /// **[`Recycled`] は `$R` のパスを直に握るので列挙を通らない**ので、この経路だけが
    /// 「`$R` は消えたが `$I` は消せなかった」を確定的に作れる。
    /// [`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`] の doc が「作れない」と
    /// 書いていたのは、列挙経路しか数えていなかったためである。
    ///
    /// # 3 つを続けて見る
    ///
    /// 1. **書き留めたか**——落とすと孤立 `$I` はどの段からも拾えない（#1964 の実測）
    /// 2. **掴んだままなら記録を残すか**——消せていないのに落とすと次の実行が拾えなくなる
    ///    （[`reap_one`] の「回収し切れなかった回はディレクトリを残す」と同じ賭け）
    /// 3. **解けたら消し切って、書き留め先ごと片付くか**——残ると `%TEMP%` に残骸が居座る
    ///
    /// 1 だけだと「書くが消さない」実装が緑で通り、3 だけだと「消せていないのに記録を捨てる」
    /// 実装が通る。
    ///
    /// **`Drop` が [`FAILURE_MARKER`] を出すのは、この試験では正しい振る舞いである。**
    #[test]
    fn a_metadata_that_could_not_be_removed_is_retried_by_the_next_run() {
        use std::os::windows::fs::OpenOptionsExt;

        // **[`note_lock`] が先**（あちらの doc「[`ENUM_GATE`] より先に取ること」）。逆にすると
        // 「[`note_lock`] を握ってから掃き出しで [`ENUM_GATE`] を待つ」テストと順序が逆転して
        // 両方止まる。
        let _lock = note_lock();
        // `$I` を掴んでいる間は並行して落ちた掃き出しも一様に目印を残す（[`ENUM_GATE`]）。
        let _hidden = EnumGateExclusive::acquire();
        let _com = ComScope::new();

        let dir = temp_dir();
        let file = dir.path().join("orphan_note_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");
        let meta = recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");
        assert_eq!(in_bin(&meta), Some(true), "前提: 対の `$I` がごみ箱に在る");

        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&meta)
            .expect("`$I` を削除共有なしで開ける");

        drop(guard);

        // 前提: 注入が効いている（`$R` は消え、`$I` だけが孤立して残る）。ここが崩れたら
        // この試験は別のものを測っている。
        assert_eq!(in_bin(&trash[0]), Some(false), "前提: `$R` は消えている");
        assert_eq!(
            in_bin(&meta),
            Some(true),
            "前提: 掴んでいる `$I` は消せていない"
        );

        let notes = orphan_note_dir().expect("書き留め先を作れる").to_path_buf();
        assert!(
            noted_paths(&notes).contains(&meta),
            "孤立した `$I` を書き留めていない（次の実行が名指しできない）: {}",
            meta.display()
        );

        // 掴んだままの回。**消せていないのに記録を落としてはならない。**
        assert!(
            retry_noted_metadata(&notes).is_some(),
            "消せていないのに再試行が成功を名乗っている"
        );
        assert!(
            noted_paths(&notes).contains(&meta),
            "再試行に失敗したのに記録を落とした（次の実行が拾えなくなる）"
        );

        drop(locked);

        // 解けた回＝次の実行に当たる。[`reap_orphans`] はこの形の目印を拾って
        // [`reap_one`] を呼ぶので、そこと同じ入口で測る。
        assert_eq!(
            reap_one(&notes),
            None,
            "ロックが解けたのに回収できていない: {}",
            notes.display()
        );
        assert_eq!(
            in_bin(&meta),
            Some(false),
            "書き留めた `$I` がごみ箱に残っている: {}",
            meta.display()
        );
        assert!(
            !notes.exists(),
            "回収し切ったのに書き留め先が %TEMP% に残っている: {}",
            notes.display()
        );
    }

    /// 書き留めの形が違えば**触らない**（#1969）。
    ///
    /// 記録は前回の実行が書いたものだが、置き場は `%TEMP%` のただのファイルである。書いた側を
    /// 信じる形にすると、壊れた記録がそのまま [`remove_entry`] の入力になる——相手は利用者の
    /// 実ごみ箱なので、`$Recycle.Bin` を騙る形（#1922 の安全弁が挙げた 3 要求）を並べて、
    /// **どれも消されないこと**を見る。
    ///
    /// 当てにいく先が無い記録は**落とす**。残しても次の実行がやることは同じ苦情を出すことだけ
    /// で、書き留め先が `%TEMP%` から永久に消えなくなる（[`retry_noted_metadata`] の doc）。
    /// 人へ知らせる役は苦情の 1 行が持つので、**苦情が出ること**も併せて見る。
    #[test]
    fn a_noted_path_that_is_not_a_recycle_bin_metadata_is_never_removed() {
        let _lock = note_lock();

        let dir = marked_temp_dir();
        // ごみ箱の外のただのファイル。
        let outsider = dir.path().join("user_file.txt");
        // 名前だけを合わせた偽装（`$Recycle.Bin` がボリュームのルート直下ではない）。
        let fake_bin = dir.path().join("$Recycle.Bin").join("S-1-5-21-1");
        std::fs::create_dir_all(&fake_bin).expect("create_dir_all");
        let disguised = fake_bin.join("$Iabcdef.txt");
        // 形は合っているが `$I` ではない（`$R` を書き留めても消さない）。
        let data = fake_bin.join("$Rabcdef.txt");
        for path in [&outsider, &disguised, &data] {
            std::fs::write(path, b"x").expect("write");
        }
        let records: Vec<Noted> = [&outsider, &disguised, &data]
            .into_iter()
            .map(|path| Noted {
                path: path.clone(),
                created: noted_identity(path).expect("作った直後なので作成時刻は引ける"),
            })
            .collect();
        assert_eq!(write_notes(dir.path(), &records), None, "書き留めを置ける");

        let complaint = retry_noted_metadata(dir.path());

        // **消していないことを先に見る。** 苦情の有無より重い——安全弁を素通しにした変異は
        // どちらの assert でも落ちるが、先に苦情を見ると「消した」ほうが後ろに埋もれ、
        // 失敗の文言が実害を名指ししなくなる（実測）。
        for path in [&outsider, &disguised, &data] {
            assert!(
                path.exists(),
                "ごみ箱の `$I` でないものを消した: {}",
                path.display()
            );
        }
        assert!(
            complaint.is_some(),
            "形の違う書き留めを黙って通している（人が辿る手掛かりが消える）"
        );
        assert_eq!(
            noted(dir.path()),
            Vec::new(),
            "二度と当てない記録を残した（書き留め先が %TEMP% から永久に消えなくなる）"
        );
    }

    /// 書き留めた**当時と別物**になっている `$I` には触らない（#1969）。
    ///
    /// # なぜ形だけでは足りないのか
    ///
    /// 記録は次の実行まで（＝何日でも）残る。その間に孤立 `$I` が別経路で消え、**同じ綴りの
    /// `$I` が利用者の削除で作り直される**と、形だけを見る再試行は利用者の `$I` を消す
    /// ——孤立した利用者の `$R` はシェルにも `SHQueryRecycleBin` にも出ないので、「元に戻す」も
    /// 「ごみ箱を空にする」も効かない（#1964 の実測）。`$R`/`$I` の名前は 6 文字 + 拡張子
    /// しかないので、名前が空けば綴りは取り得る。
    ///
    /// **本物のごみ箱の項目で測る。** 形の検査（[`metadata_is_purgeable`]）を通り切った先に
    /// 同一性の段が在ることを見たいので、`$Recycle.Bin` を騙る形では手前で弾かれてしまう。
    /// 同一性だけを食い違わせるため、作成時刻をずらして書き留める。
    #[test]
    fn a_noted_metadata_that_is_no_longer_the_same_file_is_never_removed() {
        let _lock = note_lock();
        let _com = ComScope::new();

        let dir = temp_dir();
        let file = dir.path().join("stale_note_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash = guard.trash_paths();
        assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない");
        let meta = recycled_metadata_path(&trash[0]).expect("捕捉した `$R` は消してよい形のはず");
        let created = noted_identity(&meta).expect("送った直後なので作成時刻は引ける");

        // 形は本物・同一性だけが食い違う記録。**利用者の削除が同じ綴りを取った回**の姿である。
        let sink = marked_temp_dir();
        let stale = Noted {
            path: meta.clone(),
            created: created + 1,
        };
        assert_eq!(
            write_notes(sink.path(), std::slice::from_ref(&stale)),
            None,
            "書き留めを置ける"
        );
        assert!(
            metadata_is_purgeable(&meta),
            "前提: 形の検査は通る（同一性の段まで届く）"
        );

        let complaint = retry_noted_metadata(sink.path());

        assert_eq!(
            in_bin(&meta),
            Some(true),
            "書き留めた当時と別物になっている `$I` を消した（利用者の項目を消しうる）: {}",
            meta.display()
        );
        assert!(complaint.is_some(), "別物を黙って通している");
        assert_eq!(noted(sink.path()), Vec::new(), "二度と当てない記録を残した");
    }

    /// 2 件目の書き留めが 1 件目を潰さない（#1969）。
    ///
    /// 書き足す側は**読んで書き戻さない**（[`note_orphan_metadata`] の doc）。読んで足して
    /// 書き戻す形にすると「読めなければ空」を一度でも通った回に**それまでの記録が全部消える**
    /// ——相手はどの列挙にも出ない `$I` なので、消えた記録は二度と拾えない。追記に倒したこと
    /// 自体を固定する（`truncate` へ戻す変異はここで落ちる）。
    ///
    /// 同じパスが 2 度書き留められた回は**先に書かれたほうが当人**である
    /// （[`dedup_notes`]）。後勝ちにすると、書き留めた当時の同一性が上書きされて
    /// [`retry_noted_metadata`] の 2 段目が必ず `stale` へ落ちる。
    #[test]
    fn a_second_note_does_not_clobber_the_first() {
        let _lock = note_lock();

        let dir = marked_temp_dir();
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");
        let first = Noted {
            path: bin.join("$IFIRST0.txt"),
            created: 11,
        };
        let second = Noted {
            path: bin.join("$ISECOND.txt"),
            created: 22,
        };

        assert_eq!(append_note(dir.path(), &first), None, "1 件目を書ける");
        assert_eq!(append_note(dir.path(), &second), None, "2 件目を書ける");

        assert_eq!(
            noted(dir.path()),
            vec![first.clone(), second.clone()],
            "2 件目が 1 件目を潰した（読んで書き戻す形に戻っている）"
        );

        // 同じパスの 2 度目。**残すのは先に書かれたほう**（書き留めた当時の同一性）。
        let again = Noted {
            path: first.path.clone(),
            created: 99,
        };
        assert_eq!(append_note(dir.path(), &again), None, "重複を書ける");
        assert_eq!(
            dedup_notes(noted(dir.path())),
            vec![first, second],
            "重複を畳めていない（後勝ちだと同一性が上書きされ、必ず別物と判定される）"
        );
    }

    /// 置き換えに失敗した回、**旧い記録がそのまま残る**（PR#1979 のレビュー指摘）。
    ///
    /// 宛先へ [`std::fs::write`] を直に当てる形だと truncate が先に走るので、書き込みが
    /// 失敗した時点で「まだ消せていない `$I`」が落ちる——その相手はどの列挙にも出ないため
    /// **二度と拾えない**。落ちる窓は現実に踏まれる（回収は kill された回も相手にする）。
    ///
    /// # 失敗の注入
    ///
    /// プロセスを途中で殺すことはできないが、**下書きの書き込みだけを失敗させる**ことは
    /// できる——[`ORPHAN_NOTE_STAGE`] の名前でディレクトリを作っておけば
    /// [`std::fs::write`] は必ず落ちる。宛先へ直に書く実装なら、この時点で旧記録が
    /// 消えている。
    #[test]
    fn a_replacement_that_fails_leaves_the_previous_notes_intact() {
        let _lock = note_lock();

        let dir = marked_temp_dir();
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");
        let old = Noted {
            path: bin.join("$IOLD000.txt"),
            created: 7,
        };
        assert_eq!(
            write_notes(dir.path(), std::slice::from_ref(&old)),
            None,
            "旧い記録を置ける"
        );

        // 下書きの置き場をディレクトリで塞ぐ。以後 `write_notes` は必ず失敗する。
        std::fs::create_dir(dir.path().join(ORPHAN_NOTE_STAGE)).expect("create_dir");
        let new = Noted {
            path: bin.join("$INEW000.txt"),
            created: 8,
        };

        let complaint = write_notes(dir.path(), std::slice::from_ref(&new));

        assert!(complaint.is_some(), "書けなかったのに成功を名乗っている");
        assert_eq!(
            noted(dir.path()),
            vec![old],
            "置き換えに失敗した回に旧い記録を失った（消せていない `$I` を二度と拾えなくなる）"
        );
    }

    /// 書き留めは**綴りをそのまま**往復する（#1969 / #1563 / #1785）。
    ///
    /// `$I` 名が元の名前から引き継ぐのは拡張子だけなので、未対サロゲートがここへ入る。
    /// テキストとして書く実装だと `U+FFFD` へ潰れ、読み戻した先は**別のファイル**を指す
    /// ——そのまま [`remove_entry`] の入力になる経路なので、綴りが変わってはならない。
    ///
    /// 書き切れなかった末尾（最後の NUL が無い）は捨てることも見る。落とさないと、途中で
    /// 落ちた回の記録が**元のパスの前半**を指す項目になる。
    #[test]
    fn a_lone_surrogate_extension_survives_the_note_file() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");
        let mut wide: Vec<u16> = "$IABCDEF.".encode_utf16().collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let surrogate = Noted {
            path: bin.join(std::ffi::OsString::from_wide(&wide)),
            created: 1_700_000_000_123_456_789,
        };
        let plain = Noted {
            path: bin.join("$IZZZZZZ.txt"),
            created: 42,
        };

        let bytes = encode_notes(std::slice::from_ref(&surrogate));
        let both = encode_notes(&[surrogate.clone(), plain.clone()]);
        assert_eq!(
            decode_notes(&both),
            vec![surrogate.clone(), plain],
            "往復で綴りか同一性が変わっている（`String` へ畳んだ実装）"
        );
        let got: Vec<u16> = decode_notes(&both)[0]
            .path
            .file_name()
            .expect("file_name")
            .encode_wide()
            .collect();
        assert!(
            got.contains(&0xD83D),
            "未対サロゲートが落ちている: {got:04X?}"
        );

        // 最後の NUL（2 バイト）を欠いた記録＝書き切れなかった回。
        assert_eq!(
            decode_notes(&both[..both.len() - 2]),
            vec![surrogate],
            "終端の無い断片を項目にしている（元のパスの前半を指す）"
        );
        // 同一性の欄まで届かなかった回。**パスだけの記録を作らない**（2 段目が意味を失う）。
        assert_eq!(
            decode_notes(&bytes[..bytes.len() - 2]),
            Vec::new(),
            "同一性を欠いた記録を項目にしている"
        );
    }
}
