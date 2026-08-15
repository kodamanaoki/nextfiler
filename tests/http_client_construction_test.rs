//! `reqwest::Client` を `http_client` 以外で組み立てさせない（#1692）。
//!
//! # なぜ機械で押さえるか
//!
//! [`nextfiler::infrastructure::http_client`] は元々「rustls の ring provider を登録してから
//! 生成する」ためだけの入口だった。#1692 でここに**接続段階の再試行方針**が乗ったので、
//! 入口を通らずに `reqwest::Client::builder()` を直に呼ぶと、provider の登録と再試行の
//! **両方が黙って抜ける**。
//!
//! 抜けたときに出るのは「20〜30 回に 1 回どれかの HTTP テストが赤くなる」という顔で、
//! しかも落ちるテストは毎回変わる。#1692 の調査では原因の特定だけで全件実行 70 回超と
//! 400,000 接続のストレスが要った。**1 行足しただけで同じ確率が戻る**ので、書き方のほうを縛る。
//!
//! # 縛りの形
//!
//! - `Client::new(` / `Client::builder(` を [`http_client`] の外で書かない。
//!   共通設定を載せた [`nextfiler::infrastructure::http_client`] の `builder()` / `new_client()`
//!   を通す。個別の timeout やリダイレクト方針は返ってきた builder へ足せる。
//!
//! # 何を対象にしないか
//!
//! - **`S3Client::new(` のような別の型。** `Client` の直前が識別子の一部なら別物として通す。
//! - **コメントと文字列リテラル。** `lex` が潰すので、説明文に書いた例は違反にならない。

mod common;
use common::{lex, line_of, rel, rust_files};

/// 走査の唯一の例外。ここだけが `reqwest::Client` を組み立ててよい。
const OWNER: &str = "src/infrastructure/http_client.rs";

/// `Client` を作る呼び出しの形。`reqwest::` が前置されていてもいなくても拾う。
///
/// `Client::builder()` だけ塞いでも `ClientBuilder::new()` が同じ物を返すので、
/// **同じ結果になる綴りを全部並べる**。`Default` 実装も `new()` へ委譲している。
const NEEDLES: &[&str] = &[
    "Client::new(",
    "Client::builder(",
    "Client::default(",
    "ClientBuilder::new(",
    "ClientBuilder::default(",
];

/// `masked` から違反位置を列挙する。`Client` の直前が識別子の一部なら別の型とみなす。
fn client_constructions(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for needle in NEEDLES {
        let mut from = 0usize;
        while let Some(hit) = masked[from..].find(needle) {
            let at = from + hit;
            let preceded_by_ident = masked[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            if !preceded_by_ident {
                out.push(at);
            }
            from = at + needle.len();
        }
    }
    out.sort_unstable();
    out
}

#[test]
fn reqwest_clients_are_built_only_through_http_client() {
    let mut violations = Vec::new();
    let mut owner_seen = false;
    for path in rust_files() {
        let relative = rel(&path);
        let src = std::fs::read_to_string(&path).expect("Rust ソースを読めない");
        let hits = client_constructions(&lex(&src).masked);
        if relative == OWNER {
            owner_seen = !hits.is_empty();
            continue;
        }
        for at in hits {
            violations.push(format!("{}:{}", relative, line_of(&src, at)));
        }
    }
    // 例外に挙げた側が実際に組み立てていること。移動や改名でここが空になると、走査は
    // 「違反ゼロ」を出したまま何も守らなくなる。
    assert!(
        owner_seen,
        "{OWNER} が `reqwest::Client` を組み立てていない。走査の前提が壊れている"
    );
    assert!(
        violations.is_empty(),
        "`reqwest::Client` を直に組み立てている（ring provider の登録と接続の再試行が抜ける）。\
         `infrastructure::http_client::builder()` を通すこと:\n  {}",
        violations.join("\n  ")
    );
}

/// 走査そのものの固定テスト。**挙げる形と通す形を両方**押さえる——挙げる側だけだと、
/// 判定を「常に空」にしても緑になる。
#[test]
fn the_scan_distinguishes_client_construction_from_look_alikes() {
    for bad in [
        "let c = reqwest::Client::new();",
        "let c = reqwest::Client::builder().build();",
        "use reqwest::Client;\nlet c = Client::builder().build();",
        // `Client::builder()` と同じ物を返す綴り
        "let c = reqwest::ClientBuilder::new().build();",
        "let c = reqwest::ClientBuilder::default().build();",
        "let c = reqwest::Client::default();",
    ] {
        assert!(
            !client_constructions(&lex(bad).masked).is_empty(),
            "挙げるべき形を見逃した: {bad}"
        );
    }

    for good in [
        // 入口を通る形
        "let c = http_client::new_client();",
        "let c = http_client::builder().build();",
        // 別の型。`Client` の直前が識別子の一部。
        "let c = S3Client::new(endpoint, credentials);",
        "let c = WebDavClient::builder();",
        "let c = GraphClientBuilder::new();",
        // 説明としてコメントに書いた例（`lex` が潰す）
        "// reqwest::Client::new() を直に呼ばないこと",
        "let msg = \"reqwest::Client::builder()\";",
    ] {
        assert!(
            client_constructions(&lex(good).masked).is_empty(),
            "通すべき形を違反として挙げた: {good}"
        );
    }
}
