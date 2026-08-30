//! モーダルダイアログのループを跨いで `WindowState` の排他参照を持たないことを、書き方の側で
//! 縛る（#1940）。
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
//! # 起点の作り方（3 通り要る）
//!
//! 1. `run_modal_loop(` を直に呼ぶ関数——各ダイアログの `show`。
//! 2. **モーダルループを持つ型の名前**が出てくる関数（[`modal_types`]）。`let d = T::new(w);
//!    d.show(…)` の `.show(` はレシーバーの型が追えず、名前で解決すると `toast.show(` まで
//!    当たってしまう。型名なら誤爆しない。#1940 の起票時に grep では挙がったのに走査が
//!    拾わなかった `file_ops_properties.rs` の 2 か所がこれ。
//! 3. `dispatch_commands!` の腕（[`common::fn_scan`] が疑似関数として合成する）。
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
//! # ここが見ていないもの（#1942 へ）
//!
//! - **`DialogService` 越しの経路**（`state.services.dialog_service.show_xxx(…)`）。トレイト
//!   オブジェクトのメソッド呼び出しなので、この走査器は実装（`dialogs/service.rs` の
//!   `FileOperationDialog` など）まで辿れない。**戻り値が実行中の操作の続きを駆動する**もの
//!   （削除確認・上書き確認・一括リネーム・圧縮/展開/分割・重複確認）が集まっており、投函
//!   方式への書き換えは制御フローの作り直しになるため #1940 では扱わない。**この検査を
//!   通すために `DialogService` へ迂回すると黙って抜けられる**点に注意。
//! - `MessageBoxW` と `IFileDialog::Show`。OS の中で同じようにメッセージを配送するが、確認
//!   ダイアログはほぼ全経路にあるので数が桁違いになる。この検査は自前のモーダルループ
//!   （`run_modal_loop`）だけを対象にする。

use std::collections::BTreeSet;

mod common;

use common::fn_scan::{Func, all_functions, state_borrowers_reaching};

/// モーダルループを回す呼び出し。
const MODAL_ENTRY: &str = "run_modal_loop(";

/// `run_modal_loop` の実装そのものを載せている型。
///
/// 同じ型に `show_error_message` / `show_login_confirm`（どちらも `MessageBoxW`）などモーダル
/// ループを回さない補助も載っているので、**型名を起点にする輪からは外す**。外さないと
/// `DialogHelper::show_error_message` を呼ぶだけの関数が全部起点になる。
const MODAL_LOOP_OWNER: &str = "DialogHelper";

/// 起点の下限。走査が壊れて 0 件になっても「違反なし」で緑になるので、実数
/// （2026-08 時点で 40 件超）より下に置いて死亡を検出する。
const MIN_MODAL_ENTRIES: usize = 30;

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
/// 起点にすると**エラーを出すだけの関数が全部起点**になる。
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
    // `DialogHelper::show_error_message` だけを呼ぶ関数は起点でない（モーダルループを回さない）。
    let message_box_only = find("ensure_smb_connected", "keyboard/navigation.rs");
    assert!(
        !opens_modal_dialog(message_box_only, &types),
        "`MessageBoxW` の補助を呼ぶだけの関数を起点にしている。閉包が無関係に広がる"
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

    let seeds: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| opens_modal_dialog(f, &types))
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
