//! ポップアップのモーダルループを跨いで `WindowState` の排他参照を持たないことを、書き方の側で
//! 縛る（#1725）。
//!
//! ポップアップ（`MenuBuilder::show_popup`）は**閉じるまで戻らない**モーダルループで、自前
//! ポップアップ（#853）の `pump` も標準の `TrackPopupMenu` も、自分が消費しないメッセージを
//! `DispatchMessageW` する。つまりメニュー表示中に通常の `AppMessage` が main の `wnd_proc` へ
//! 再入し、`GWLP_USERDATA` から**別の `&mut WindowState`** が作られる。呼び出し元が `&mut` を
//! 握ったままだと排他参照が重なる（Rust 上は未定義動作）。
//!
//! #1714(PR#1724) のレビュー P2 で 1 か所だけ直したが、**関数の中を直しても呼び出し元が握って
//! いれば閉じない**——借用は呼び出しの連鎖ぜんぶに跨がる。そこでここでは 2 つを縛る:
//!
//! 1. `.show_popup(` を書いてよいのは [`POPUP_OWNER`] だけ（`popup_host` が唯一の合流点）。
//! 2. **ポップアップを開く関数から呼び出しを遡った推移閉包**に、`WindowState` を参照で受け取る
//!    関数が 1 つも無いこと。1 段だけ見る検査では、今回の事故そのもの（`show_encoding_menu` は
//!    `&mut` を取らないが `open_menu` が握っている）を素通しする。
//!
//! 走査そのものは [`common::fn_scan`] にある。同じ形の検査が
//! `tests/self_send_reentrancy_test.rs`（自窓への同期 `SendMessageW`, #1896）にもあり、複製すると
//! 片方だけ直したときにもう片方が黙って緩む。
//!
//! # 閉包の終端と、そこに開いていた穴
//!
//! 遡りは `*mut WindowState` を受け取る関数で止める。`wnd_proc` の分配関数（`input::handle` /
//! `app_messages::handle`）がそれで、**借用はアームごとに作られてアームの中で閉じる**——ここは
//! 引数に借用を持たないので、上へ遡る意味が無い。
//!
//! ただしそれは「アームごとに作っている」ことが前提で、**`match msg` の手前で 1 つ作ってから
//! 分配していると、ポップアップを開くアームでも借用が生きたまま**になる（PR#1732 のレビュー
//! P2。`input::handle` が実際にその形で、引数から `state` を外しただけでは閉じていなかった）。
//! 遡りを止める以上、この形はここで直接見るしかない
//! （`the_message_dispatchers_borrow_per_arm`）。
//!
//! 同種の「書き方の側で縛る」検査として `tests/dialog_tabstop_test.rs`（#1682 / #1681 / #1697）が
//! ある。場所を名指ししないので、次に足すメニューにもそのまま効く。
//!
//! # カーソルの規約も同じ合流点の性質（#1741）
//!
//! `show_popup` が唯一の入口である（上の 1.）ことを足場に、**開く直前にカーソルを矢印へ戻して
//! いる**ことも縛る（`the_popup_funnel_resets_the_cursor`）。これが無いとメニューは開く直前の
//! 形を引き継ぎ、右ボタンドラッグのドロップメニューは OLE の「移動」カーソルのまま、列境界で
//! 開いた列ヘッダーメニューは列幅変更カーソルのままになる。**ポップアップのクラスカーソルでは
//! 代われない**——実測（#1741）では、捕捉がポップアップにある間は `WM_SETCURSOR` が来ないので
//! `DefWindowProc` がクラスカーソルを引く機会が無い。

use std::collections::BTreeSet;

mod common;

use common::fn_scan::{all_functions, caller_closure, code_part, production_part, sources};

/// `MenuBuilder::show_popup` を呼んでよい唯一の場所（合流点の実装そのもの）。
const POPUP_OWNER: &str = "windows/window_state/popup_host.rs";

/// ポップアップを開く合流点の呼び出し。ここを含む関数が推移閉包の起点になる。
const POPUP_ENTRIES: [&str; 2] = ["popup_host::open(", "popup_host::with_state("];

/// 自前ポップアップと標準 `TrackPopupMenu` の両方が通る唯一の入口（#1741 のカーソル規約の置き場）。
const POPUP_FUNNEL: &str = "components/menu_builder.rs";

/// 開く直前にカーソルを矢印へ戻す関数（#1741）。
const CURSOR_RESET: &str = "reset_cursor_to_arrow(";

/// 合流点を素通りして直に開けるようになると、この検査の残り半分（借用の推移閉包）が
/// 起点を見失う。`show_popup` の可視性は `pub(crate)` なので、型では止められない。
#[test]
fn only_the_popup_host_opens_menus() {
    let mut offenders = Vec::new();

    for (name, text) in sources() {
        if name == POPUP_OWNER {
            continue;
        }
        for (i, line) in production_part(&text).into_iter().enumerate() {
            if code_part(line).contains(".show_popup(") {
                offenders.push(format!("{name}:{}: {}", i + 1, line.trim()));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "`show_popup` を直に呼んでいる。ポップアップは `popup_host::open` / \
         `popup_host::with_state` を通すこと（モーダルループ中は `WindowState` の排他参照を \
         1 つも生かしておけない, #1725）:\n{}",
        offenders.join("\n")
    );
}

/// 合流点がメニューを出す前にカーソルを矢印へ戻していること（#1741）。
///
/// `only_the_popup_host_opens_menus` が「`show_popup` 以外からは開けない」を保証するので、
/// **ここ 1 か所を見れば全部のメニューに効く**。順序も見る——`TrackPopupMenu` / `popup_menu::track`
/// はどちらも閉じるまで戻らないので、後ろに置いたリセットはメニューが閉じてから走る。
#[test]
fn the_popup_funnel_resets_the_cursor() {
    let funcs = all_functions();
    let funnel = funcs
        .iter()
        .find(|f| f.name == "show_popup" && f.file == POPUP_FUNNEL)
        .expect("`show_popup` が見つからない。走査が壊れている");

    let reset = funnel.body.find(CURSOR_RESET).unwrap_or_else(|| {
        panic!(
            "`show_popup` が `{CURSOR_RESET}` を呼んでいない。メニューは開く直前のカーソル形を \
             引き継ぐので、右ドラッグのドロップメニューが「移動」カーソルのまま出る（#1741）"
        )
    });
    let opens = ["popup_menu::track(", "TrackPopupMenu("]
        .iter()
        .filter_map(|p| funnel.body.find(p))
        .min()
        .expect("`show_popup` がメニューを出していない。走査が壊れている");
    assert!(
        reset < opens,
        "カーソルのリセットがメニューを出した後に置かれている。どちらのループも閉じるまで \
         戻らないので、表示中ずっと前の形が残る（#1741）"
    );

    // リセット自体が中身を失っていないこと（`SetCursor` を消せば呼び出しだけ残る）。
    let helper = funcs
        .iter()
        .find(|f| f.name == "reset_cursor_to_arrow" && f.file == POPUP_FUNNEL)
        .expect("`reset_cursor_to_arrow` が見つからない");
    for needle in ["SetCursor(", "IDC_ARROW"] {
        assert!(
            helper.body.contains(needle),
            "`reset_cursor_to_arrow` が `{needle}` を使っていない（#1741）"
        );
    }
}

/// `wnd_proc` の分配関数が、借用を**アームごとに**作っていること（PR#1732 レビュー P2）。
///
/// `nothing_holds_window_state_across_a_popup` は `*mut WindowState` を受け取る関数で遡りを
/// 止める——「引数に借用が無い＝アームの中で作って閉じる」という前提に立っているため。その
/// 前提が崩れるのが**`match msg` の手前で 1 つ作ってから分配する形**で、そうなっているとどの
/// アームでも借用が生きたままになり、ポップアップを開くアームで排他参照が重なる。引数から
/// `state` を外しても閉じないので、実際に `input::handle` がこの形で残っていた。
#[test]
fn the_message_dispatchers_borrow_per_arm() {
    let offenders: Vec<String> = all_functions()
        .into_iter()
        .filter(|f| f.signature.contains("*mut WindowState"))
        .filter_map(|f| {
            // `match msg` を持つものだけが分配関数。持たないもの（`handle_wm_destroy` など）は
            // 関数まるごとが 1 つの処理なので、先頭で借りてよい。
            let at = f.body.find("match msg")?;
            f.body[..at]
                .contains("&mut *")
                .then(|| format!("{}: {}", f.file, f.signature.trim()))
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "`wnd_proc` の分配関数が `match msg` の手前で `WindowState` を借りている。ポップアップを \
         開くアームでも借用が生きたままになり、再入した `wnd_proc` が同じポインタから作る \
         `&mut WindowState` と重なる（#1725）。`&mut *state_ptr` は使うアームの中でだけ作ること:\n{}",
        offenders.join("\n")
    );
}

/// ポップアップを開く経路の関数が `WindowState` を借用で受け取っていないこと。
///
/// **1 段では足りない**——#1725 の本体は「メニューを組む関数は `&mut` を取らないのに、その
/// 呼び出し元が握ったままだった」形だった。呼び出しを遡って閉包を作り、そのどれもが借用を
/// 引数に持たないことを確かめる。
#[test]
fn nothing_holds_window_state_across_a_popup() {
    let funcs = all_functions();

    // 起点: 合流点を呼んでいる関数（合流点の実装そのものは除く）。
    let seeds: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| f.file != POPUP_OWNER && POPUP_ENTRIES.iter().any(|e| f.body.contains(e)))
        .map(|(i, _)| i)
        .collect();
    assert!(
        seeds.len() >= 8,
        "ポップアップを開く関数が {} 件しか見つからない。走査が壊れている",
        seeds.len()
    );

    let offenders: Vec<String> = caller_closure(&funcs, seeds)
        .iter()
        .map(|&i| &funcs[i])
        .filter(|f| f.borrows_state())
        .map(|f| format!("{}: {}", f.file, f.signature.trim()))
        .collect();

    assert!(
        offenders.is_empty(),
        "ポップアップを開く経路の関数が `WindowState` を借用で受け取っている。モーダルループの \
         最中に `wnd_proc` が同じ `WindowState` を借り直すため、排他参照が重なる（#1725）。\
         `HWND` を受け取り、`popup_host::with_state` で「開く前 / メニュー中 / 閉じた後」へ \
         割ること:\n{}",
        offenders.join("\n")
    );
}
