//! 非同期の結果を待つ締切を、テストごとに秒で書かせない（#1689）。
//!
//! # なぜ機械で押さえるか
//!
//! ワーカースレッドの結果を待つ `recv_timeout(Duration::from_secs(5))` は、書いた本人の意図は
//! 「壊れていたら永久に待たない」だけなのに、**実際には「5 秒以内に届くこと」という遅延の
//! 検査**になっている。20 コア機の実測で、完了通知が届くまでの時間は無負荷なら最大 92ms、
//! CPU を飽和させると 2.3s まで伸び、さらに負荷を上げると 5 秒を超えて**実際にテストが落ちた**。
//!
//! 落ちる顔ぶれは実行ごとに変わり、単独実行では必ず緑になるので、この形の赤は原因の切り分けに
//! 一番手間が掛かる。1 か所直しても**次に同じ書き方をした 1 行から同じ確率で戻る**ので、
//! 書き方のほうを縛る。
//!
//! # 縛りの形
//!
//! - **`recv_timeout` に `Duration::from_secs(<リテラル>)` を渡さない。** 秒単位で待つのは
//!   「結果が届くのを待つ」用途しかなく、その上限は
//!   [`nextfiler::tests::wait::ASYNC_RESULT_TIMEOUT`] に集約してある。
//! - **`Instant::now() + Duration::from_secs(<リテラル>)` で締切を作らない。** 手書きの
//!   ポーリングループも同じ上限を使い、締切は経過時間で測る（加算はオーバーフローで panic
//!   しうる。#1155）。[`nextfiler::tests::wait::until`] がその形。
//!
//! # 何を対象にしないか
//!
//! - **`from_millis` の待ち。** 「来ないこと」を見る負の確認（`recv_timeout(200ms)` で
//!   `Err(Timeout)` を期待する）は、**待ち時間そのものが検査の中身**なので延ばしてはいけない。
//! - **変数で渡す締切**（`recv_timeout(Duration::from_secs(secs))` / `recv_timeout(remaining)`）。
//!   呼び出し側が「何秒で諦めるか」を検査対象にしている（#1516 の junction cycle 検出など）か、
//!   実行時に決まる残り時間。どちらもリテラルの直書きとは意図が違う。
//! - **`wait_until_armed(Duration::from_secs(10))`。** 監視が**立ち上がらないこと**を言う否定側
//!   （`assert!(!watcher.wait_until_armed(…))`）があり、そこは短い上限が検査の中身。

mod common;
use common::{lex, line_of, rel, rust_files};

/// `haystack` の `from` 以降で、`open` の対応が閉じる位置（`)` の index）を返す。
fn matching_paren(haystack: &str, open: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut depth = 0usize;
    for (i, b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// 空白をすべて落とした形。`Duration :: from_secs ( 5 )` のような書き方でも同じ形になる。
fn squeeze(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 引数が `Duration::from_secs(<数値リテラル>)` か（`std::time::` 付きも見る）。
fn is_literal_secs(arg: &str) -> bool {
    let arg = squeeze(arg);
    let arg = arg.strip_prefix("std::time::").unwrap_or(&arg);
    let Some(inner) = arg
        .strip_prefix("Duration::from_secs(")
        .and_then(|s| s.strip_suffix(')'))
    else {
        return false;
    };
    !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit() || c == '_')
}

/// `masked` から `recv_timeout(…)` の引数を列挙する（`(位置, 引数)`）。
fn recv_timeout_args(masked: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(hit) = masked[from..].find("recv_timeout(") {
        let open = from + hit + "recv_timeout".len();
        if let Some(close) = matching_paren(masked, open) {
            out.push((open, masked[open + 1..close].to_string()));
            from = close;
        } else {
            from = open + 1;
        }
    }
    out
}

/// 秒単位のリテラル締切を `recv_timeout` へ直に渡していないこと。
#[test]
fn recv_timeout_does_not_take_a_literal_second_budget() {
    let mut violations = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path).expect("Rust ソースを読めない");
        let lexed = lex(&src);
        for (at, arg) in recv_timeout_args(&lexed.masked) {
            if is_literal_secs(&arg) {
                violations.push(format!(
                    "{}:{} — recv_timeout({})",
                    rel(&path),
                    line_of(&src, at),
                    squeeze(&arg)
                ));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "結果の到着を待つ締切を秒で直書きしている（負荷で落ちる）。\
         `nextfiler::tests::wait::ASYNC_RESULT_TIMEOUT` を使うこと:\n  {}",
        violations.join("\n  ")
    );
}

/// 手書きのポーリングループが `Instant::now() + <秒リテラル>` で締切を作っていないこと。
#[test]
fn hand_rolled_deadlines_do_not_add_a_literal_second_budget() {
    let mut violations = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path).expect("Rust ソースを読めない");
        let lexed = lex(&src);
        let squeezed = squeeze(&lexed.masked);
        // 空白を落とした形で探し、見つかったら元ソース側の行を出すために元の並びも当たる。
        if !squeezed.contains("Instant::now()+Duration::from_secs(")
            && !squeezed.contains("Instant::now()+std::time::Duration::from_secs(")
        {
            continue;
        }
        let mut from = 0usize;
        while let Some(hit) = lexed.masked[from..].find("Instant::now()") {
            let at = from + hit;
            // `masked` はコメント・リテラルを空白へ潰した結果なので実質 ASCII だが、切り出しは
            // 文字境界まで戻してから行う（境界を割ると panic する）。
            let mut end = (at + 80).min(lexed.masked.len());
            while !lexed.masked.is_char_boundary(end) {
                end -= 1;
            }
            let tail = squeeze(&lexed.masked[at..end]);
            let tail = tail.strip_prefix("Instant::now()+").unwrap_or("");
            let tail = tail.strip_prefix("std::time::").unwrap_or(tail);
            if let Some(rest) = tail.strip_prefix("Duration::from_secs(")
                && rest
                    .split(')')
                    .next()
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            {
                violations.push(format!("{}:{}", rel(&path), line_of(&src, at)));
            }
            from = at + "Instant::now()".len();
        }
    }
    assert!(
        violations.is_empty(),
        "締切を `Instant::now() + <秒>` で作っている。`nextfiler::tests::wait::until` を使うこと\
         （上限は共通、締切は経過時間で測る）:\n  {}",
        violations.join("\n  ")
    );
}

/// 走査そのものの固定テスト。**通す形と落とす形を両方**押さえる——落とす側だけだと、
/// 判定を「常に false」にしても緑になる。
#[test]
fn the_scan_distinguishes_literal_budgets_from_the_allowed_forms() {
    let bad = "rx.recv_timeout(Duration::from_secs(5)).unwrap();";
    assert!(
        recv_timeout_args(&lex(bad).masked)
            .iter()
            .any(|(_, arg)| is_literal_secs(arg))
    );

    for good in [
        // 共通の上限
        "rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT).unwrap();",
        // 負の確認（来ないことを見る）
        "rx.recv_timeout(Duration::from_millis(200)).unwrap_err();",
        // 呼び出し側が秒数を決める
        "rx.recv_timeout(std::time::Duration::from_secs(secs)).unwrap();",
        // 実行時に決まる残り時間
        "rx.recv_timeout(remaining).ok();",
    ] {
        assert!(
            !recv_timeout_args(&lex(good).masked)
                .iter()
                .any(|(_, arg)| is_literal_secs(arg)),
            "通すべき形を違反として挙げた: {good}"
        );
    }

    // コメントの中の例は潰されている（`lex` の役目）。
    let commented = "// rx.recv_timeout(Duration::from_secs(5));";
    assert!(recv_timeout_args(&lex(commented).masked).is_empty());
}
