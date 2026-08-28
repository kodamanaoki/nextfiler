//! `WindowState` を借用したまま自窓へ同期メッセージを送って `wnd_proc` へ再入しないことを、
//! 書き方の側で縛る（#1896）。
//!
//! メインウィンドウの `wnd_proc` は `GWLP_USERDATA` から `&mut WindowState` を作る。したがって
//! **借用を持っている側が自窓へ `SendMessageW` を送ると、送信中は同じオブジェクトへの排他参照が
//! 2 本生きる**（Rust 上は未定義動作）。同期送信なので、`PostMessageW` のように「呼び出し元の
//! 借用が閉じてから届く」ことも無い。
//!
//! #1725（`tests/popup_state_borrow_test.rs`）が塞いだのは同じ族の別種——ポップアップの
//! モーダルループが `DispatchMessageW` で再入させる形だった。こちらは**ポップアップを介さず
//! こちらから明示的に送る**ぶん経路が短く、見つけにくい。実際 #1896 の時点で 4 か所あり、
//! うち 1 つは「`view_mode.rs` のパターンに合わせる」とコメントに書かれた**写し**だった。
//!
//! # 何を禁じるか
//!
//! [`REENTRANT_MESSAGES`] の同期送信。この 2 つを扱うのは `main_window.rs` の最終 `match` と
//! `main_window/layout.rs` の 1 腕だけで、**どちらの腕も `&mut *state_ptr` を作る**。送る代わりに
//! 受け側の本体（`CommandHandler::handle` / `LayoutController::apply_size`）を直に呼べば、
//! 呼び出し元が既に持っている `&mut` を渡すだけで済み、実行順も変わらない（どちらの腕も
//! `DefWindowProc` へ落ちない）。`input.rs` の `WM_APPCOMMAND` 腕は元からこの形だった。
//!
//! # 1 段だけ見ても足りない
//!
//! 送信そのものはヘルパーに畳まれていることがあり、そのヘルパーは `HWND` しか受け取らない。
//! 借用を持っているのは**その呼び出し元**なので、#1725 と同じく**呼び出しを遡った推移閉包**を
//! 見る。実際 `popup_host::forward_as_command`（#1725 の合流点）と、子ウィンドウが親へ
//! `WM_COMMAND` を回す `toolbar::perform` / `drive_bar::notify_parent` がこの形をしている。
//! どれも借用の外から呼ばれているので通るが、それは**閉包を見て初めて言えること**で、
//! 「ファイルを名指しして除外する」形では確かめられない。
//!
//! 走査は [`common::fn_scan`] を `tests/popup_state_borrow_test.rs` と共有する。

use std::collections::BTreeSet;

mod common;

use common::fn_scan::{Func, all_functions, caller_closure};

/// 受け側の腕が `&mut WindowState` を作るメッセージ。
const REENTRANT_MESSAGES: [&str; 2] = ["WM_COMMAND", "WM_SIZE"];

/// `SendMessageW(` の呼び出しの引数リストを、対応する `)` まで（改行を跨いで）取り出す。
///
/// 引数の中の括弧（`Some(WPARAM(0))` 等）を数えるので、`SendMessageW(hwnd, WM_SIZE, …)` の
/// 第 2 引数だけを見たいときに次の呼び出しまで飲み込まない。
fn send_message_args(text: &str) -> Vec<String> {
    const NEEDLE: &str = "SendMessageW(";
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find(NEEDLE) {
        let open = at + found + NEEDLE.len();
        let mut i = text[..open].chars().count();
        let mut depth = 1usize;
        let mut args = String::new();
        while i < chars.len() {
            match chars[i] {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            args.push(chars[i]);
            i += 1;
        }
        out.push(args);
        at = open;
    }
    out
}

/// この関数の本体が再入メッセージを同期送信しているなら、そのメッセージ名。
fn sends_reentrant_message(f: &Func) -> Option<&'static str> {
    send_message_args(&f.body).into_iter().find_map(|args| {
        REENTRANT_MESSAGES
            .iter()
            .find(|m| args.contains(*m))
            .copied()
    })
}

/// 走査器が**完全修飾パスの呼び出し**を解決できること。
///
/// #1896 の変異検証で見つかった取りこぼしの固定。`dispatch` から
/// `crate::presentation::windows::window_state::popup_host::forward_as_command(…)` を呼ぶ形へ
/// 変異させても、走査器が `::` に続く識別子を丸ごと読み飛ばしていたため閉包が伸びず、
/// **下の検査が緑のままだった**。ここが緩むと `nothing_holds_window_state_across_a_self_send` も
/// `tests/popup_state_borrow_test.rs` の推移閉包も、赤くならない形で効かなくなる。
#[test]
fn the_scanner_resolves_fully_qualified_calls() {
    let f = Func {
        file: "dummy.rs".to_string(),
        impl_ty: None,
        name: "caller".to_string(),
        signature: " fn caller(window: HWND) {".to_string(),
        body: "\
crate::presentation::windows::window_state::popup_host::forward_as_command(window, id);
Self::apply_size(state, window, w, h);
LayoutController::relayout(state, window);
bare_helper(window);
"
        .to_string(),
    };
    let calls = f.calls();
    let has = |q: Option<&str>, n: &str| calls.iter().any(|(cq, cn)| cq.as_deref() == q && cn == n);

    assert!(
        has(Some("popup_host"), "forward_as_command"),
        "完全修飾パスの呼び出しを拾えていない。修飾子は最後の 1 段（`popup_host`）で解決する: \
         {calls:?}"
    );
    assert!(has(Some("Self"), "apply_size"), "`Self::` を拾えていない");
    assert!(
        has(Some("LayoutController"), "relayout"),
        "`Type::` を拾えていない"
    );
    assert!(has(None, "bare_helper"), "修飾無しの呼び出しを拾えていない");
    assert!(
        !has(None, "forward_as_command"),
        "修飾付きの呼び出しを修飾無しとしても数えている。同名の自由関数へ誤って当たる"
    );
}

/// 再入メッセージを同期送信する経路の関数が、`WindowState` を借用で受け取っていないこと。
///
/// 場所を名指ししないので、次に「レイアウトを引き直したい」「コマンドへ合流させたい」と
/// 思った人が同じ形を書き写した時にも効く——#1896 の 4 か所はそうやって増えた。
#[test]
fn nothing_holds_window_state_across_a_self_send() {
    let funcs = all_functions();

    let seeds: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| sends_reentrant_message(f).is_some())
        .map(|(i, _)| i)
        .collect();
    assert!(
        seeds.len() >= 5,
        "再入メッセージを送る関数が {} 件しか見つからない。走査が壊れている",
        seeds.len()
    );

    let offenders: Vec<String> = caller_closure(&funcs, seeds)
        .iter()
        .map(|&i| &funcs[i])
        .filter(|f| f.borrows_state())
        .map(|f| {
            let via = sends_reentrant_message(f)
                .map(|m| format!("（{m} を直接送っている）"))
                .unwrap_or_else(|| "（送る関数を呼んでいる）".to_string());
            format!("{}: {}{via}", f.file, f.signature.trim())
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "`WindowState` を借用したまま自窓へ `WM_COMMAND` / `WM_SIZE` を同期送信する経路がある。\
         受け側の腕は `GWLP_USERDATA` から `&mut WindowState` を作るので、送信中は排他参照が \
         2 本生きる（#1896）。呼び出し元は既に借用を持っているのだから、受け側の本体 \
         （`CommandHandler::handle` / `LayoutController::apply_size` / `LayoutController::relayout`）\
         を直に呼ぶこと:\n{}",
        offenders.join("\n")
    );
}
