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
//! - **`reqwest::Client` / `reqwest::ClientBuilder` に別名を付けない。** 文字列走査は型名の
//!   綴りしか見ないので、`use reqwest::Client as HttpClient;` を足せば `HttpClient::new()` が
//!   走査をすり抜ける。別名を作る宣言のほうを禁じて、綴りを 1 つに保つ。
//!
//! # 何を対象にしないか
//!
//! - **`S3Client::new(` のような別の型。** `Client` の直前が識別子の一部なら別物として通す。
//! - **型として名前を書くこと。** `http: reqwest::Client` のようなフィールドや戻り値の型は
//!   構築しないので通す。禁じるのは**構築**と**別名付け**だけ。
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

/// 別名を付けられると綴りで追えなくなる型。
const ALIASABLE: &[&str] = &["Client", "ClientBuilder"];

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `at` から `ident` がちょうど 1 つの識別子（またはパス）として始まっているか。
fn ident_starts_at(s: &str, at: usize, ident: &str) -> bool {
    s[at..].starts_with(ident)
        && s[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident_char(c))
        && s[at + ident.len()..]
            .chars()
            .next()
            .is_none_or(|c| !is_ident_char(c))
}

/// `s[open]` の `{` に対応する `}` の位置。
fn matching_brace(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `use` 項目のうち **`reqwest::` にぶら下がる枝**だけの範囲を返す。
///
/// `at` は `reqwest` の開始位置。直後が `{` なら対応する `}` の内側、そうでなければ
/// 同じ深さの `,` か枝の終わりまで。`use {crate::foo::Client as D, reqwest::Method};`
/// のような別 root 混在を、パス関係を見ずに巻き込まないためにこれが要る。
fn reqwest_branch(item: &str, at: usize) -> Option<(usize, usize)> {
    let mut p = at + "reqwest".len();
    if !item[p..].starts_with("::") {
        return None;
    }
    p += 2;
    p += item[p..].len() - item[p..].trim_start().len();
    if item[p..].starts_with('{') {
        return matching_brace(item, p).map(|close| (p + 1, close));
    }
    let mut depth = 0usize;
    for (i, c) in item[p..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return Some((p, p + i)),
            '}' => depth -= 1,
            ',' if depth == 0 => return Some((p, p + i)),
            _ => {}
        }
    }
    Some((p, item.len()))
}

/// `reqwest::Client` / `reqwest::ClientBuilder` に別名を与える宣言の位置。
///
/// `use` 項目は `;` までを 1 単位として見るので、`use reqwest::{\n Client as C,\n …\n};` の
/// ように複数行へ折れていても拾える。型別名は `= reqwest::Client;` の形（直後が `::` なら
/// 構築なので [`client_constructions`] の担当）で見る。
fn reqwest_type_aliases(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();

    // `use …;` の中で、reqwest にぶら下がる枝の `Client as` / `ClientBuilder as`
    let mut from = 0usize;
    while let Some(hit) = masked[from..].find("use") {
        let at = from + hit;
        from = at + 3;
        if !ident_starts_at(masked, at, "use") {
            continue;
        }
        let end = masked[at..]
            .find(';')
            .map(|i| at + i)
            .unwrap_or(masked.len());
        let item = &masked[at..end];

        let mut scan = 0usize;
        while let Some(hit) = item[scan..].find("reqwest") {
            let root = scan + hit;
            scan = root + "reqwest".len();
            if !ident_starts_at(item, root, "reqwest") {
                continue;
            }
            let Some((start, stop)) = reqwest_branch(item, root) else {
                continue;
            };
            let branch = &item[start..stop];
            for name in ALIASABLE {
                for i in 0..branch.len() {
                    if ident_starts_at(branch, i, name)
                        && branch[i + name.len()..].trim_start().starts_with("as ")
                    {
                        out.push(at + start + i);
                    }
                }
            }
        }
    }

    // `type X = reqwest::Client;`（構築ではなく型そのものへの別名）
    for name in ALIASABLE {
        let path = format!("reqwest::{name}");
        for i in 0..masked.len() {
            if ident_starts_at(masked, i, &path)
                && masked[..i].trim_end().ends_with('=')
                && !masked[i + path.len()..].starts_with("::")
            {
                out.push(i);
            }
        }
    }

    out.sort_unstable();
    out.dedup();
    out
}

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
        let masked = lex(&src).masked;
        let built = client_constructions(&masked);
        if relative == OWNER {
            owner_seen = !built.is_empty();
            continue;
        }
        for at in built {
            violations.push(format!("{}:{} — 直接構築", relative, line_of(&src, at)));
        }
        for at in reqwest_type_aliases(&masked) {
            violations.push(format!("{}:{} — 別名付け", relative, line_of(&src, at)));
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
        "`reqwest::Client` を共通入口の外で組み立て / 別名付けしている\
         （ring provider の登録と接続の再試行が抜ける）。\
         `infrastructure::http_client::builder()` を通すこと:\n  {}",
        violations.join("\n  ")
    );
}

/// 別名走査の固定テスト。**挙げる形と通す形を両方**押さえる。
#[test]
fn the_scan_rejects_aliases_of_the_reqwest_constructor_types() {
    for bad in [
        "use reqwest::Client as HttpClient;",
        "use reqwest::ClientBuilder as B;",
        "use reqwest::{Client as HttpClient, Method};",
        "use reqwest::{\n    Client as HttpClient,\n    Method,\n};",
        "type HttpClient = reqwest::Client;",
        "type B = reqwest::ClientBuilder;",
        // 別 root と混ざっていても、reqwest の枝の別名は挙げる
        "use {crate::foo::Bar, reqwest::Client as HttpClient};",
        // 入れ子の枝の中でも挙げる
        "use reqwest::{header::HeaderMap, Client as HttpClient};",
    ] {
        assert!(
            !reqwest_type_aliases(&lex(bad).masked).is_empty(),
            "挙げるべき別名を見逃した: {bad}"
        );
    }

    for good in [
        // 別名を作らない import
        "use reqwest::{Method, RequestBuilder, StatusCode};",
        "use reqwest::Method as M;",
        // 型として名前を書くだけ（構築しない）
        "pub struct S3Client {\n    http: reqwest::Client,\n}",
        "fn b() -> reqwest::ClientBuilder { http_client::builder() }",
        // 構築は client_constructions の担当。別名走査では挙げない。
        "let c = reqwest::Client::new();",
        // 別のクレート・別の型の別名
        "use crate::infrastructure::webdav_filesystem::client::WebDavClient as Dav;",
        // 同じ use 項目に別 root が混ざっていても、reqwest の枝に無い `as` は通す
        "use {crate::foo::Client as DomainClient, reqwest::Method};",
        "use {reqwest::Method, crate::foo::ClientBuilder as DomainBuilder};",
        // reqwest の枝は入れ子でも、別名を付けていなければ通す
        "use reqwest::{header::HeaderMap, Client, Method};",
        // 名前に reqwest を含むだけの別モジュール
        "use crate::reqwest_helpers::Client as C;",
    ] {
        assert!(
            reqwest_type_aliases(&lex(good).masked).is_empty(),
            "通すべき形を別名として挙げた: {good}"
        );
    }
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
