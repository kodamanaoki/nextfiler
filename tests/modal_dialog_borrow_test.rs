//! モーダルを跨いで `WindowState` の排他参照を持たないことを、書き方の側で縛る
//! （#1940・#1942・#1957）。
//!
//! `DialogHelper::run_modal_loop` はポップアップと同じく、自分が消費しないメッセージを
//! `DispatchMessageW` する。つまりダイアログ表示中に通常の `AppMessage` が main の `wnd_proc`
//! へ再入し、`GWLP_USERDATA` から**別の `&mut WindowState`** が作られる。`dispatch_commands!` も
//! 各コントローラーも `&mut WindowState` を受け取るので、その中で直接ダイアログを開くと排他
//! 参照が重なる（Rust 上は未定義動作）。
//!
//! #1725（`tests/popup_state_borrow_test.rs`）が塞いだのは同じ族の別種で、縛っていたのは
//! `MenuBuilder::show_popup` だけ。`run_modal_loop` は対象外のまま残っていた。
//!
//! # 1 段だけ見ても足りない
//!
//! ループを回すのは各ダイアログの `show`（`src/presentation/dialogs/`）で、そこは `HWND` しか
//! 受け取らない。借用を持っているのは**その呼び出し元**なので、#1725 / #1896 と同じく
//! **呼び出しを遡った推移閉包**を見る。走査と判定は [`common::fn_scan`] を 3 本で共有する。
//!
//! # 起点の作り方（4 通り要る）
//!
//! 1. `run_modal_loop(` を直に呼ぶ関数——各ダイアログの `show`。
//! 2. **モーダルループを持つ型の名前**が出てくる関数（[`modal_types`]）。`let d = T::new(w);
//!    d.show(…)` の `.show(` はレシーバーの型が追えず、名前で解決すると `toast.show(` まで
//!    当たってしまう。型名なら誤爆しない。#1940 の起票時に grep では挙がったのに走査が
//!    拾わなかった `file_ops_properties.rs` の 2 か所がこれ。
//! 3. `dispatch_commands!` の腕（[`common::fn_scan`] が疑似関数として合成する）。
//! 4. **`DialogService` のメソッド名**（[`service_modal_methods`]）。`state.services.
//!    dialog_service.show_xxx(…)` はトレイトオブジェクト越しなので実装まで辿れない。実装の側
//!    （`dialogs/service.rs`）から「モーダルループへ届くメソッド」を機械的に導き、その名前で
//!    呼び出し側を起点にする。`show_create_dir_dialog` のような固有名なので、2 と違って名前
//!    解決でも誤爆しない（#1942）。
//!
//! # 直し方
//!
//! `AppMessage` を投函してコマンドの処理をそこで終わらせ、受信側は `&mut WindowState` を引数に
//! **取らず**、`hwnd` と生ポインタから借用を 3 区間へ割る（`popup_host` と同じ形）:
//!
//! 1. **開く前**——必要な値を**値で**取り出す（借用はここで閉じる）。
//! 2. **モーダル中**——借用ゼロ。再入した `AppMessage` は普通に処理されてよい。
//! 3. **閉じた後**——`GWLP_USERDATA` から**取り直して**続きをやる。
//!
//! `&mut WindowState` を引数に取った時点で**呼び出し元が握ったまま**になるので閉じない
//! （`src/presentation/windows/window_state/popup_host.rs` のモジュールコメント）。
//!
//! # 戻り値が操作の続きを駆動するもの（#1942）
//!
//! `DialogService` 越しに開いていた側は、#1940 の「開いて閉じたら続き」とは形が違った——削除
//! 確認の `bool` がそのまま可否になり、一括リネームの outcome がリネームの内容になる。投函へ
//! 倒すと呼び出し元は「答えを待つ」形をやめる必要があるので、**門番と承認の判断を投函の前へ
//! 残し、ダイアログとその後始末だけを配送先へ移す**形にしてある。判断まで配送先へ動かすと、
//! 「何を確かめてから開いたのか」が経路ごとに散る（`confirm_duplicate` の
//! [`DuplicateApproval`] がその形の例で、承認を出す場所は 1 つのまま、モーダルを回す枝だけを
//! 投函へ回している）。
//!
//! [`DuplicateApproval`]: ../src/presentation/windows/window_state/file_operation_controller/operations.rs
//!
//! # OS のモーダルも同じ族（#1957）
//!
//! `MessageBoxW` と `IFileDialog::Show` は自前のループを回さないが、**OS の中で投函済みの
//! `AppMessage` を同じスレッドの `wnd_proc` へ配送する**ので、借用の重なり方は
//! `run_modal_loop` と変わらない。#1940 / #1942 で対象外にしていたのは危険が無いからでは
//! なく、確認ダイアログがほぼ全経路にあって数が桁違いだったからで、この 3 本目で起点へ
//! 入れた（[`OS_MODAL_ENTRIES`]）。
//!
//! 直し方は 2 通りに分かれる:
//!
//! - **通知**（戻り値を使わない）——`AppMessage::NotifyUser` を投函する
//!   （`ErrorPresenter::post_notify` / `post_message`）。呼び出し元は答えを待たなくてよいので
//!   制御フローは変わらず、代わりに通知が 1 メッセージ遅れて出る。
//! - **確認**（`bool` などが続きを駆動する）——上の「戻り値が操作の続きを駆動するもの」と
//!   同じ形。門番と承認の判断は投函の前に残す。

use std::collections::BTreeSet;

mod common;

use common::fn_scan::{Func, all_functions, caller_closure, state_borrowers_reaching};

/// モーダルループを回す呼び出し。
const MODAL_ENTRY: &str = "run_modal_loop(";

/// OS 側でメッセージを配送するモーダル（#1957）。
///
/// `MessageBoxW` は名前で拾えばよい。`IFileDialog::Show` は `.Show(` だけだと他の
/// `show` と紛れるので、**同じ本体にインターフェース名が出ていること**を併せて見る
/// （`IFileOpenDialog` / `IFileSaveDialog` / `IFileDialog` のどれかを必ず束縛してから
/// `Show` を呼ぶ形なので、これで漏れない）。
const OS_MODAL_ENTRIES: [&str; 1] = ["MessageBoxW("];

/// `IFileDialog::Show` の目印。`.Show(` と型名の**両方**が要る。
const FILE_DIALOG_SHOW: &str = ".Show(";
const FILE_DIALOG_TYPES: [&str; 3] = ["IFileOpenDialog", "IFileSaveDialog", "IFileDialog"];

/// `run_modal_loop` の実装そのものを載せている型。
///
/// 同じ型に `show_error_message` / `show_login_confirm`（どちらも `MessageBoxW`）などモーダル
/// ループを回さない補助も載っているので、**型名を起点にする輪からは外す**。外さないと
/// `DialogHelper::show_error_message` を呼ぶだけの関数が全部起点になる。
const MODAL_LOOP_OWNER: &str = "DialogHelper";

/// 起点の下限。走査が壊れて 0 件になっても「違反なし」で緑になるので、実数
/// （OS のモーダルを入れた #1957 以降は 110 件超）より下に置いて死亡を検出する。
const MIN_MODAL_ENTRIES: usize = 60;

/// `DialogService` の実装。ここからモーダルへ届くメソッド名を機械的に導く（#1942）。
const SERVICE_IMPL_FILE: &str = "dialogs/service.rs";
const SERVICE_IMPL_TY: &str = "WindowsDialogService";

/// `DialogService` の実装メソッドの下限。走査がこの `impl` を見失うと**サービス越しの経路が
/// まるごと**起点から消えるので、0 件でも緑にならないよう置く（2026-08 時点で 18 件）。
const MIN_SERVICE_METHODS: usize = 12;

/// モーダルループを持つ型の名前（`SettingsDialog` / `PropertyDialog` …）。
fn modal_types(funcs: &[Func]) -> BTreeSet<String> {
    funcs
        .iter()
        .filter(|f| f.ui_body().contains(MODAL_ENTRY))
        .filter_map(|f| f.impl_ty.clone())
        .filter(|t| t != MODAL_LOOP_OWNER)
        .collect()
}

/// この関数がモーダルダイアログを開いているか（＝推移閉包の起点か）。
fn opens_modal_dialog(f: &Func, types: &BTreeSet<String>) -> bool {
    let body = f.ui_body();
    body.contains(MODAL_ENTRY) || types.iter().any(|t| body.contains(&format!("{t}::")))
}

/// この関数が OS のモーダル（`MessageBoxW` / `IFileDialog::Show`）を開いているか（#1957）。
fn opens_os_modal(f: &Func) -> bool {
    let body = f.ui_body();
    OS_MODAL_ENTRIES.iter().any(|e| body.contains(e))
        || (body.contains(FILE_DIALOG_SHOW) && FILE_DIALOG_TYPES.iter().any(|t| body.contains(t)))
}

/// この関数が**自分の本体で**モーダルを開いているか。サービス越しの経路を導く元にする。
fn opens_modal_directly(f: &Func, types: &BTreeSet<String>) -> bool {
    opens_modal_dialog(f, types) || opens_os_modal(f)
}

/// `DialogService` のうち、実装がモーダルループへ届くメソッドの名前。
///
/// # なぜ名前で拾うのか
///
/// 呼び出し側は `state.services.dialog_service.show_xxx(…)`——**トレイトオブジェクトのメソッド
/// 呼び出し**なので、[`common::fn_scan`] の解決（同一ファイル / 型名 / モジュール名）はどれも
/// 当たらず、実装（`dialogs/service.rs` の `WindowsDialogService`）まで辿れない。そこで、
/// **実装の側から名前を機械的に導いて**呼び出し側を起点にする。
///
/// `.show(` を名前で解決すると `toast.show(` まで当たって全経路が偽陽性になるが、ここで拾う
/// のは `show_create_dir_dialog` のような固有名なので誤爆しない。
///
/// # 1 段では足りない
///
/// `show_rename_dialog` の実装は `self.show_input_dialog(…)` へ委譲するだけで、モーダルループを
/// 持つ型の名前がどこにも出てこない。1 段の判定で済ませると**この 1 つだけが起点から漏れ**、
/// `handle_rename_path` が検査を素通りする。不動点まで回すこと（[`the_scanner_follows_service_delegation`]）。
///
/// 委譲を自前で辿らず [`common::fn_scan::caller_closure`] へ通すのは、**サービス内の委譲だけ
/// では足りない**ため（#1957）。`show_error_message` の実装は `DialogHelper::show_error_message`
/// を呼ぶだけで、`MessageBoxW` も他のサービスメソッドも本体に出てこない——自前の 1 段
/// 不動点では拾えず、`ErrorPresenter::notify` 経由の経路がまるごと起点から抜けていた。
///
/// [`the_scanner_follows_service_delegation`]: the_scanner_follows_service_delegation
fn service_modal_methods(funcs: &[Func], types: &BTreeSet<String>) -> BTreeSet<String> {
    let impls = funcs
        .iter()
        .filter(|f| f.file == SERVICE_IMPL_FILE && f.impl_ty.as_deref() == Some(SERVICE_IMPL_TY));
    assert!(
        impls.clone().count() >= MIN_SERVICE_METHODS,
        "`{SERVICE_IMPL_TY}` のメソッドが {} 件しか見つからない。走査が壊れている",
        impls.clone().count()
    );
    let direct: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| opens_modal_directly(f, types))
        .map(|(i, _)| i)
        .collect();
    caller_closure(funcs, direct)
        .into_iter()
        .map(|i| &funcs[i])
        .filter(|f| f.file == SERVICE_IMPL_FILE && f.impl_ty.as_deref() == Some(SERVICE_IMPL_TY))
        .map(|f| f.name.clone())
        .collect()
}

/// この関数が `DialogService` 越しにモーダルダイアログを開いているか。
fn opens_modal_via_service(f: &Func, methods: &BTreeSet<String>) -> bool {
    let body = f.ui_body();
    methods.iter().any(|m| body.contains(&format!(".{m}(")))
}

/// この関数が（直接またはサービス越しに）モーダルダイアログを開いているか＝推移閉包の起点か。
fn opens_modal(f: &Func, types: &BTreeSet<String>, methods: &BTreeSet<String>) -> bool {
    opens_modal_directly(f, types) || opens_modal_via_service(f, methods)
}

/// 走査器が `dispatch_commands!` の腕を見ていること。
///
/// このマクロはコマンド id ごとの本体を `pub fn handle(window, state: &mut WindowState, …)` の
/// `match` の腕へ展開する。`fn` がテキストに現れないので、素朴な走査では**丸ごと見えない**
/// ——#1940 の起票時に grep では挙がった `command_handler/view.rs` の 3 か所（設定 /
/// ショートカット一覧 / バージョン情報）がそれで、ここが緩むと**コマンドハンドラー全体**が
/// この検査からも `tests/popup_state_borrow_test.rs` / `tests/self_send_reentrancy_test.rs`
/// からも抜け落ちる。
#[test]
fn the_scanner_sees_dispatch_command_arms() {
    let funcs = all_functions();
    let arms: Vec<&Func> = funcs
        .iter()
        .filter(|f| f.name == "handle" && f.file.starts_with("command_handler/"))
        .collect();

    assert!(
        arms.len() >= 5,
        "`dispatch_commands!` の腕が {} 件しか見つからない。マクロの合成が壊れている",
        arms.len()
    );
    assert!(
        arms.iter().all(|f| f.borrows_state()),
        "合成した疑似関数が `&mut WindowState` を持っていない。展開後のシグネチャと食い違う"
    );
    // 中身が本当に入っていること（空の本体でも上の 2 つは通る）。
    let view = arms
        .iter()
        .find(|f| f.file == "command_handler/view.rs")
        .expect("`view.rs` の `dispatch_commands!` が見つからない");
    assert!(
        view.body.contains("IDM_VIEW_REFRESH"),
        "腕の中身が拾えていない。マクロブロックの終端判定が壊れている"
    );
}

/// 走査器が**空白を含む可視性**の関数を見ていること（#1957）。
///
/// `pub(in crate::presentation::windows::window_state) fn` は修飾に空白が入るので、素朴に
/// 語で切ると宣言と認められず**その関数が丸ごと消える**。消えると呼び出しの連鎖がそこで
/// 切れ、上流も下流もこの検査から抜ける——`submit_transfer_with_policy` は転送の合流点
/// （#1916）で、`confirm_transfer`（`MessageBoxW`）を呼びながら `&mut WindowState` を
/// 受け取っているのに、#1957 で気づくまで 3 本の検査すべてが素通りしていた。
#[test]
fn the_scanner_sees_restricted_visibility_fns() {
    let funcs = all_functions();
    let found = funcs.iter().find(|f| {
        f.name == "submit_transfer_with_policy"
            && f.file == "windows/window_state/file_operation_controller/operations.rs"
    });
    let found = found.expect(
        "`submit_transfer_with_policy` が見つからない。\
         `pub(in …)` の畳み込み（`fn_scan::fold_visibility_paren`）が壊れている",
    );
    assert!(
        found.borrows_state(),
        "シグネチャを取り違えている。`&mut WindowState` を受け取る関数として見えていない: {}",
        found.signature.trim()
    );
    assert!(
        !found.body.is_empty(),
        "本体が空。宣言は拾えても中身が取れていない"
    );
}

/// 型名を起点にする輪が効いていること（レシーバー経由で開くダイアログ）。
///
/// `let d = PropertyDialog::new(w); d.show(…)` の `.show(` はレシーバーの型が追えない。名前で
/// 解決すると `toast.show(` まで当たって全経路が偽陽性になるので、**型名の出現**で拾っている。
/// この輪には**現時点で違反が 1 件も無い**——つまり
/// [`nothing_holds_window_state_across_a_modal_dialog`] は輪を外しても緑のままで、緩んだことに
/// 気づけない（#1929「走査器の穴は少なく拾う側へ倒れる」）。だから拾えていること自体をここで
/// 直接見る。
///
/// 同時に、外している側も見る。`run_modal_loop` を載せている `DialogHelper` は
/// `show_error_message` / `show_login_confirm`（どちらも `MessageBoxW`）も持つので、型名で
/// 起点にすると**`DialogHelper` の名前が出るだけの関数が全部起点**になる。#1957 で
/// `MessageBoxW` 自体は起点へ入ったが、それは[本体に書いてある関数]
/// (`opens_os_modal`)だけを拾う輪で、型名の輪とは別——ここを緩めると、モーダルを開かない
/// 補助（`create_font` など）を呼ぶだけの関数まで起点になる。
#[test]
fn the_scanner_seeds_receiver_style_dialogs() {
    let funcs = all_functions();
    let types = modal_types(&funcs);

    for expected in ["PropertyDialog", "TimestampDialog", "SettingsDialog"] {
        assert!(
            types.contains(expected),
            "`{expected}` がモーダルループを持つ型として拾えていない: {types:?}"
        );
    }
    assert!(
        !types.contains(MODAL_LOOP_OWNER),
        "`{MODAL_LOOP_OWNER}` を型名の輪へ入れている。`MessageBoxW` の補助まで起点になる"
    );

    let find = |name: &str, file: &str| {
        funcs
            .iter()
            .find(|f| f.name == name && f.file == file)
            .unwrap_or_else(|| panic!("`{name}`（{file}）が見つからない。走査が壊れている"))
    };
    // 型名を書くだけで `.show(` はレシーバー経由——ここが拾えなければ輪は死んでいる。
    let receiver_style = find(
        "open_attribute_change",
        "windows/window_state/file_ops_properties.rs",
    );
    assert!(
        !receiver_style.ui_body().contains(MODAL_ENTRY),
        "`open_attribute_change` が `run_modal_loop` を直に呼んでいる。この検査の前提が崩れた"
    );
    assert!(
        opens_modal_dialog(receiver_style, &types),
        "レシーバー経由で開くダイアログを起点にできていない"
    );
    // `DialogHelper::show_error_message` を**呼ぶだけ**の関数は、型名の輪では起点にしない
    // （`MessageBoxW` を本体に書いていないため。呼び出しの側は `calls()` が `DialogHelper` の
    // 修飾子で解決するので、閉包にはちゃんと入る）。
    let message_box_only = find("ensure_smb_connected", "keyboard/navigation.rs");
    assert!(
        !opens_modal_dialog(message_box_only, &types),
        "`MessageBoxW` の補助を呼ぶだけの関数を型名の輪で起点にしている。閉包が無関係に広がる"
    );
    assert!(
        !opens_os_modal(message_box_only),
        "`MessageBoxW` を本体に書いていない関数を OS モーダルの輪で起点にしている"
    );
}

/// OS 側でメッセージを配送するモーダルが起点に入っていること（#1957）。
///
/// `MessageBoxW` と `IFileDialog::Show` は #1940 / #1942 では対象外だった。ここが死ぬと
/// [`nothing_holds_window_state_across_a_modal_dialog`] は**緑のまま**、確認ダイアログ・
/// エラー通知・フォルダー選択の経路がまるごと検査から抜ける（#1929「走査器の穴は少なく
/// 拾う側へ倒れる」）。だから拾えていること自体を直接見る。
#[test]
fn the_scanner_seeds_os_modals() {
    let funcs = all_functions();
    let find = |name: &str, file: &str| {
        funcs
            .iter()
            .find(|f| f.name == name && f.file == file)
            .unwrap_or_else(|| panic!("`{name}`（{file}）が見つからない。走査が壊れている"))
    };

    // 生の `MessageBoxW`。
    for (name, file) in [
        ("show_error_message", "dialogs/dialog_helper.rs"),
        ("show_login_confirm", "dialogs/dialog_helper.rs"),
        ("confirm_yes_no", "dialogs/dialog_helper.rs"),
        ("confirm_sweep", "windows/window_state/tag_controller.rs"),
    ] {
        assert!(
            opens_os_modal(find(name, file)),
            "`{name}`（{file}）が `MessageBoxW` の起点になっていない"
        );
    }

    // `IFileDialog::Show`。`.Show(` だけでは他の `show` と紛れるので型名と併せて見ている
    // ——その「型名も要る」側が効いていることまで固定する。
    let picker = find("browse_for_folder", "dialogs/dialog_helper.rs");
    assert!(
        opens_os_modal(picker),
        "`IFileOpenDialog::Show` の起点になっていない"
    );
    let show_only = Func {
        file: "dummy.rs".to_string(),
        impl_ty: None,
        name: "toast_like".to_string(),
        signature: " fn toast_like() {".to_string(),
        body: "self.dialog.Show(None);\n".to_string(),
    };
    assert!(
        !opens_os_modal(&show_only),
        "型名の無い `.Show(` を起点にしている。`toast.show(` の類まで当たる"
    );
}

/// `DialogService` 越しの経路が起点になっていること（#1942）。
///
/// 呼び出し側はトレイトオブジェクトのメソッド呼び出しで、走査器は実装まで辿れない。ここが
/// 死ぬと [`nothing_holds_window_state_across_a_modal_dialog`] は**緑のまま**、削除確認・
/// 一括リネーム・圧縮 / 展開 / 分割・重複確認の経路がまるごと検査から抜ける（#1929「走査器の
/// 穴は少なく拾う側へ倒れる」）。だから拾えていること自体を直接見る。
///
/// 併せて、外している側も見る。`create_progress_dialog` は modeless（`run_modal_loop` を
/// 持たず `MessageBoxW` も出さない）ので、**起点にしてはいけない**——入れると進捗を出す
/// だけの関数が全部起点になる。`show_error_message` / `show_confirm_dialog` は #1957 で
/// 起点へ**入った**（`MessageBoxW` も OS の中で `AppMessage` を配送する）。
#[test]
fn the_scanner_seeds_dialog_service_calls() {
    let funcs = all_functions();
    let types = modal_types(&funcs);
    let methods = service_modal_methods(&funcs, &types);

    for expected in [
        "show_input_dialog",
        "show_create_dir_dialog",
        "show_delete_confirm_dialog",
        "show_batch_rename_dialog",
        "show_compress_dialog",
        "show_extract_dialog",
        "show_split_dialog",
        "show_duplicate_dialog",
        "show_overwrite_confirm_dialog",
        "show_archive_password_dialog",
        // `MessageBoxW` の 2 本（#1957）。`show_error_message` は実装が
        // `DialogHelper::show_error_message` へ委ねるだけで、本体に `MessageBoxW` も他の
        // サービスメソッドも出てこない——**サービス内の委譲だけを辿る作りでは拾えない**。
        "show_error_message",
        "show_confirm_dialog",
    ] {
        assert!(
            methods.contains(expected),
            "`{expected}` がモーダルへ届くサービスメソッドとして拾えていない: {methods:?}"
        );
    }
    // modeless（`run_modal_loop` を持たず `MessageBoxW` も出さない進捗ダイアログ）。ここが
    // 起点に入ると、進捗を出すだけの関数が全部起点になる。
    assert!(
        !methods.contains("create_progress_dialog"),
        "`create_progress_dialog` を起点にしている。モーダルを回さないものまで数えている: \
         {methods:?}"
    );

    // 実物の呼び出し側が起点になること。`.show_delete_confirm_dialog(` はレシーバーが
    // `Arc<dyn DialogService>` なので、名前で拾えなければここは偽になる。
    let opener = funcs
        .iter()
        .find(|f| {
            f.name == "open_delete_confirm"
                && f.file == "windows/window_state/file_operation_controller/operations.rs"
        })
        .expect("`open_delete_confirm` が見つからない。走査が壊れている");
    assert!(
        !opener.ui_body().contains(MODAL_ENTRY),
        "`open_delete_confirm` が `run_modal_loop` を直に呼んでいる。この検査の前提が崩れた"
    );
    assert!(
        opens_modal(opener, &types, &methods),
        "`DialogService` 越しに開く関数を起点にできていない"
    );
}

/// サービス内の委譲を最後まで辿っていること（#1942）。
///
/// `show_rename_dialog` の実装は `self.show_input_dialog(…)` を呼ぶだけで、モーダルループを持つ
/// 型の名前がどこにも出てこない。1 段の判定で止めると**この 1 つだけ**が起点から漏れ、
/// `handle_rename_path`（改名ダイアログを開く経路）が黙って素通りする。1 か所の漏れなので
/// [`the_scanner_seeds_dialog_service_calls`] の名前一覧を見るだけでは気づけない——不動点まで
/// 回していることをここで直接固定する。
#[test]
fn the_scanner_follows_service_delegation() {
    let funcs = all_functions();
    let types = modal_types(&funcs);
    let methods = service_modal_methods(&funcs, &types);

    let delegating = funcs
        .iter()
        .find(|f| f.name == "show_rename_dialog" && f.file == SERVICE_IMPL_FILE)
        .expect("`show_rename_dialog` の実装が見つからない。走査が壊れている");
    assert!(
        !opens_modal_dialog(delegating, &types),
        "`show_rename_dialog` の本体からモーダルループを持つ型が見えている。\
         この検査の前提（委譲だけ）が崩れた"
    );
    assert!(
        methods.contains("show_rename_dialog"),
        "委譲を辿れていない。`show_input_dialog` へ委ねるだけのメソッドが起点から漏れる"
    );
}

/// 走査器が**別スレッドで走る部分**を閉包から外していること。
///
/// `command_handler/auth_orchestrator.rs` の `run_login` は `AuthWaitDialog`（モーダルループ）を
/// `std::thread::spawn` の中で開き、自分は直後に戻る。`GetMessageW` は**呼んだスレッドのキュー**
/// を回すので main の `wnd_proc` は再入せず、呼び出し元の借用も生きていない。ここを切らないと
/// `&mut WindowState` を持つ呼び出し元（`handle_gd_login` など）まで遡って**偽陽性**になる。
///
/// spawn の**後ろ**に書いた呼び出しは切ってはいけない（そこは UI スレッドの続き）。
#[test]
fn the_scanner_stops_at_thread_boundaries() {
    let f = Func {
        file: "dummy.rs".to_string(),
        impl_ty: None,
        name: "caller".to_string(),
        signature: " fn caller(window: HWND) {".to_string(),
        body: "\
std::thread::spawn(move || {
    AuthWaitDialog::show(window, font, service, |_| in_thread(\")(\"));
});
after_spawn(window);
"
        .to_string(),
    };
    let calls = f.calls();
    let has = |n: &str| calls.iter().any(|(_, cn)| cn == n);

    assert!(
        !has("in_thread"),
        "spawn の中の呼び出しを閉包へ入れている。別スレッドは main の `wnd_proc` を再入しない: \
         {calls:?}"
    );
    assert!(
        has("after_spawn"),
        "spawn の後ろの呼び出しまで落としている。括弧の対応が取れていない: {calls:?}"
    );
    assert!(
        !f.ui_body().contains("AuthWaitDialog"),
        "`ui_body` が spawn の中を落としていない。型名を起点にする側で偽陽性になる"
    );

    // 実物でも効いていること。名指しの除外ではなく構造で切れている、の固定。
    let funcs = all_functions();
    let run_login = funcs
        .iter()
        .find(|f| f.name == "run_login" && f.file == "command_handler/auth_orchestrator.rs")
        .expect("`run_login` が見つからない。走査が壊れている");
    assert!(
        !opens_modal_dialog(run_login, &modal_types(&funcs)),
        "`run_login` が起点になっている。spawn の中のモーダルを数えている"
    );
}

/// モーダルダイアログを開く経路の関数が `WindowState` を借用で受け取っていないこと。
///
/// 場所を名指ししないので、次にダイアログを足した人が同じ形を書いた時にも効く。
#[test]
fn nothing_holds_window_state_across_a_modal_dialog() {
    let funcs = all_functions();
    let types = modal_types(&funcs);

    let methods = service_modal_methods(&funcs, &types);

    let seeds: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| opens_modal(f, &types, &methods))
        .map(|(i, _)| i)
        .collect();

    let offenders: Vec<String> = state_borrowers_reaching(
        &funcs,
        seeds,
        MIN_MODAL_ENTRIES,
        "モーダルダイアログを開く関数",
    )
    .into_iter()
    .map(|i| format!("{}: {}", funcs[i].file, funcs[i].signature.trim()))
    .collect();

    assert!(
        offenders.is_empty(),
        "モーダルダイアログを開く経路の関数が `WindowState` を借用で受け取っている。\
         `run_modal_loop` は自分が消費しないメッセージを配送するので、表示中に再入した \
         `wnd_proc` が `GWLP_USERDATA` から作る `&mut WindowState` と排他参照が重なる（#1940）。\
         `AppMessage` を投函し、受信側は `&mut WindowState` を取らずに借用を \
         「開く前 / モーダル中 / 閉じた後」へ割ること:\n{}",
        offenders.join("\n")
    );
}
