//! `reqwest::Client` を名前で書いて `http_client` 以外で組み立てさせない（#1692）。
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
//! 綴りを 1 つずつ禁じにいくと際限が無い（`Client::builder()` を塞げば `ClientBuilder::new()`、
//! それも塞げば `<reqwest::Client as Default>::default()`、`::reqwest::Client` の別名……と
//! いくらでも書き換えられる）。**「対象型が現れてよい文脈」のほうを決める**。
//!
//! - **`reqwest::Client` / `reqwest::ClientBuilder` は、型として書くときだけ許す。**
//!   直後に `::` か `as` が続く形はすべて挙げる。`::new()` も `::default()` も
//!   `<… as Default>::default()` も、この 1 つの形に収まる。共通設定を載せた
//!   [`nextfiler::infrastructure::http_client`] の `builder()` / `new_client()` を通すこと
//!   （個別の timeout やリダイレクト方針は返ってきた builder へ足せる）。
//!
//! - **`reqwest::Client` / `reqwest::ClientBuilder` を名前で import しない。** 文字列走査は
//!   型名の綴りしか見ないので、別名を挟まれると追えなくなる。しかも別名は**二段階で作れる**
//!   （`use reqwest::Client;` + `type HttpClient = Client;`、`use reqwest as http;` +
//!   `use http::Client as HttpClient;`）ので、`as` の付いた宣言だけ禁じても閉じない。
//!   **名前で持ち込むこと自体**を禁じれば、別名の材料がそもそも手に入らない。型として
//!   書きたいときは `reqwest::Client` と完全修飾すればよい（現に全箇所そうしている）。
//! - **crate 自体に別名を付けない。** `use reqwest as X;` / `use reqwest::{self as X};` /
//!   `extern crate reqwest as X;`。いずれも上の二段階の 1 段目になる。`extern crate` は
//!   2024 edition で書く理由が無いので形ごと禁じる（`use` だけ見ていると丸ごと迂回される）。
//! - **型別名の RHS は「`reqwest::Client` で終わるパス」で見る。** 前置は `::` / `self::` /
//!   再エクスポート経由と際限が無いので、1 つずつ潰さず末尾 2 セグメントで押さえる。
//! - **対象型だと名乗った束縛・関数・クロージャは、入口を通ったものを返す。** 初期化子や
//!   本体に対象型の綴りが 1 つも無い形（`let c: reqwest::Client = Default::default();`、
//!   `fn make() -> reqwest::Client { Default::default() }`）は、生成側の綴りを数えても
//!   捕まらない。**受け取る側が名乗っている**ことを手掛かりに、中身のほうを許可制にする。
//!   関数・クロージャの判定は本体全体ではなく**実際に返される式**（`return X;` の X と
//!   末尾式）で行う。本体のどこかに `.clone()` があれば通す、では `config.clone()` を
//!   1 行挟むだけで抜けられる。
//!
//! # 何を対象にしないか
//!
//! - **`S3Client::new(` のような別の型。** `Client` の直前が識別子の一部なら別物として通す。
//!   他クレートの `Client` への別名（`use crate::foo::Client as DomainClient;`）も、走査が
//!   reqwest の枝に錨を打っているので通る。
//! - **完全修飾で型を書くこと。** `http: reqwest::Client` のようなフィールドや戻り値の型は
//!   構築せず、別名の材料にもならないので通す。
//! - **構築そのものの追跡。** 別名を追って `HttpClient::new()` を挙げる、という解決は採らない
//!   （文字列走査では import グラフを追えず、正しくやるなら構文解析が要る）。材料の持ち込みを
//!   1 段目で塞げば、その綴りがそもそも存在しえないので契約としては同値になる。
//! - **コメントと文字列リテラル。** `lex` が潰すので、説明文に書いた例は違反にならない。
//!
//! # この走査が保証しないこと
//!
//! **「共通入口の外で `reqwest::Client` が生成されない」ことは保証できない。** 保証するのは
//! 「**対象型を名前で書いた**構築・別名付け・型注釈つき束縛が入口を通ること」までである。
//! 文字列走査に映らない生成経路が残る。
//!
//! - **型推論。** `fn make<T: Default>() -> T { T::default() }` を `make::<reqwest::Client>()`
//!   や戻り値位置の推論で呼ぶと、生成側に対象型の綴りが出ない。型注釈を書いた形
//!   （`let c: reqwest::Client = make();`）だけは初期化子を許可制にして拾っている。
//! - **マクロが生成するコード。** 展開後のトークンは走査に映らない。
//! - **トレイト経由の間接生成。** `Box<dyn Fn() -> reqwest::Client>` を配って呼ぶ形など。
//! - **返る式が `if` / `match` のブロックである本体。** 各腕までは追えないので、追えないものは
//!   違反として挙げる（緑のまま見逃すより赤くする）。入口経由なら `return` で書けば通る。
//!
//! ここまで塞ぐには型情報を持つ lint（`dylint` 等）が要る。現状は「うっかり書く形」を全部
//! 塞ぐことを目的にしていて、意図的な迂回を止める仕組みではない。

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

/// `type` 項目の RHS（`=` から `;` まで）。`=` は総称引数の中のもの（`<T = u8>`、
/// `<Item = u8>`）と `->` を避けて、外側の 1 つ目だけを取る。
fn type_alias_rhs(item: &str) -> Option<&str> {
    let mut angle = 0usize;
    let bytes: Vec<char> = item.chars().collect();
    let mut byte_at = 0usize;
    for (idx, c) in bytes.iter().enumerate() {
        match c {
            '<' => angle += 1,
            '>' => {
                // `->` の `>` は総称の閉じではない
                if idx == 0 || bytes[idx - 1] != '-' {
                    angle = angle.saturating_sub(1);
                }
            }
            '=' if angle == 0 => {
                let prev = if idx == 0 { ' ' } else { bytes[idx - 1] };
                let next = *bytes.get(idx + 1).unwrap_or(&' ');
                if !matches!(prev, '!' | '<' | '>' | '=') && !matches!(next, '=' | '>') {
                    return Some(&item[byte_at + c.len_utf8()..]);
                }
            }
            _ => {}
        }
        byte_at += c.len_utf8();
    }
    None
}

/// RHS が**まるごと**対象型かどうか。括弧と空白を剥がし、**末尾 2 セグメント**で見る。
///
/// 前置は 1 つずつ潰さない（`::reqwest::Client`、`self::reqwest::Client`、再エクスポート
/// 経由の `crate::x::reqwest::Client` と、書き方はいくらでも増やせる）。「`reqwest::Client`
/// で終わるパス」という形で一度に押さえる。
///
/// `Option<reqwest::Client>` のように包まれた形は対象にしない。別名越しに `X::new()` で
/// 構築できず、完全修飾の型記述を許す方針とも整合する。
fn rhs_is_constructor_type(rhs: &str) -> bool {
    let mut s: String = rhs.chars().filter(|c| !c.is_whitespace()).collect();
    while s.starts_with('(') && s.ends_with(')') {
        s = s[1..s.len() - 1].to_string();
    }
    ALIASABLE.iter().any(|name| {
        let path = format!("reqwest::{name}");
        s == path || s.ends_with(&format!("::{path}"))
    })
}

/// 対象型を**構築や資格化に使っている**位置。
///
/// 型として名前を書くだけ（`client: reqwest::Client,`）は通し、直後に `::` か `as` が続く
/// 形だけを挙げる。これで綴りを 1 つずつ足さずに済む——`reqwest::Client::new()`,
/// `reqwest::Client::default()`, `<reqwest::Client as Default>::default()` は、どれも
/// 「`reqwest::Client` の直後に `::` か `as`」という 1 つの形に収まる。
fn qualified_constructor_paths(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for name in ALIASABLE {
        let path = format!("reqwest::{name}");
        let mut from = 0usize;
        while let Some(hit) = masked[from..].find(&path) {
            let at = from + hit;
            from = at + path.len();
            if !ident_starts_at(masked, at, &path) {
                continue;
            }
            let tail = masked[at + path.len()..].trim_start();
            if tail.starts_with("::") || tail.starts_with("as ") || tail.starts_with("as\n") {
                out.push(at);
            }
        }
    }
    out.sort_unstable();
    out
}

/// 対象型で型注釈した束縛のうち、**共通入口を経由していない**ものの位置。
///
/// `let client: reqwest::Client = Default::default();` は、対象型の直後が `=` なので
/// [`qualified_constructor_paths`] を通り、初期化子側には対象型の綴りが 1 つも無い。
/// ここでも綴りを数えると `<_ as Default>::default()`、generic factory……と際限が無いので、
/// **初期化子の側を許可制**にする——対象型だと名乗った束縛は `http_client::` を通ること。
fn annotated_bindings_bypassing_the_entry(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for name in ALIASABLE {
        let path = format!("reqwest::{name}");
        let mut from = 0usize;
        while let Some(hit) = masked[from..].find(&path) {
            let at = from + hit;
            from = at + path.len();
            if !ident_starts_at(masked, at, &path) {
                continue;
            }
            let tail = masked[at + path.len()..].trim_start();
            let Some(init) = tail.strip_prefix('=') else {
                continue;
            };
            // `==` は型注釈ではない
            if init.starts_with('=') {
                continue;
            }
            let init = &init[..init.find(';').unwrap_or(init.len())];
            if !init.contains("http_client::") {
                out.push(at);
            }
        }
    }
    out.sort_unstable();
    out
}

/// 本体から「返される式」の候補を取り出す。`return X;` の X と、末尾式。
///
/// `;` は入れ子の外側だけを数える（`{}` / `()` / `[]` の中の `;` は本体の区切りではない）。
fn returned_expressions(body: &str) -> Vec<&str> {
    let mut out = Vec::new();

    // `return X;`
    let mut from = 0usize;
    while let Some(hit) = body[from..].find("return") {
        let at = from + hit;
        from = at + "return".len();
        if !ident_starts_at(body, at, "return") {
            continue;
        }
        let rest = &body[at + "return".len()..];
        let end = rest.find(';').unwrap_or(rest.len());
        out.push(rest[..end].trim());
    }

    // 末尾式（外側の最後の文の区切りより後ろ）。
    // 区切りは `;` だけでなく**深さ 0 で閉じた `}`** も含める——`if x { … }` を文として
    // 書いた後ろに末尾式が続く形は、`;` が入れ子の中にしか無い。
    let mut depth = 0usize;
    let mut boundary = None;
    for (i, c) in body.char_indices() {
        match c {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && c == '}' {
                    boundary = Some(i);
                }
            }
            ';' if depth == 0 => boundary = Some(i),
            _ => {}
        }
    }
    let tail = match boundary {
        Some(i) => body[i + 1..].trim(),
        None => body.trim(),
    };
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// 返される式が共通入口を通っているか（既にあるクライアントの clone も可）。
///
/// **ブロック式（`if` / `match` / `{ … }`）は一律で偽**にする。中に `{` があるものを
/// `contains("http_client::")` で許すと、
/// `if x { http_client::new_client() } else { Default::default() }` のように**片方の腕だけ
/// 入口を通る形**が通ってしまう。各腕を追わない方針なら、追えない形は許可式として扱わない。
fn expression_uses_the_entry(expr: &str) -> bool {
    let e = expr.trim();
    if e.contains('{') {
        return false;
    }
    e.contains("http_client::") || e.ends_with(".clone()")
}

/// 対象型を戻り値型に書いた関数・クロージャのうち、本体が**共通入口を経由していない**位置。
///
/// `fn make() -> reqwest::Client { Default::default() }` は、対象型の直後が `{` なので
/// [`qualified_constructor_paths`] を通り、本体に対象型の綴りが無いので
/// [`annotated_bindings_bypassing_the_entry`] にも掛からない。束縛と同じ考えで、
/// **本体の側を許可制**にする。`|| -> reqwest::Client { … }` も `->` の形が同じなので入る。
///
/// 判定は本体全体ではなく**実際に返される式**に結び付ける。本体のどこかに `.clone()` が
/// あれば通す、では `let _copy = config.clone(); Default::default()` が抜ける（設定値を
/// clone しているだけで、返しているのは新しい Client）。返る式は `return X;` の X と末尾式
/// で取り、そのすべてが `http_client::` を通っているか既存の clone であることを要求する。
///
/// 末尾式が `if` / `match` のようなブロックだと、この走査では中の各腕を追えない。**追えない
/// ものは挙げる**（緑のまま見逃すより、赤くして人に見てもらうほうを選ぶ）。
fn return_types_bypassing_the_entry(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for name in ALIASABLE {
        let path = format!("reqwest::{name}");
        let mut from = 0usize;
        while let Some(hit) = masked[from..].find(&path) {
            let at = from + hit;
            from = at + path.len();
            if !ident_starts_at(masked, at, &path) {
                continue;
            }
            // 戻り値位置だけを見る（`Box<reqwest::Client>` の中などは対象外）。
            if !masked[..at].trim_end().ends_with("->") {
                continue;
            }
            let rest = &masked[at + path.len()..];
            let Some(brace) = rest.find('{') else {
                continue;
            };
            // `;` が先に来るならシグネチャだけで本体が無い。
            if rest.find(';').is_some_and(|semi| semi < brace) {
                continue;
            }
            let open = at + path.len() + brace;
            let Some(close) = matching_brace(masked, open) else {
                continue;
            };
            let body = &masked[open + 1..close];
            let returned = returned_expressions(body);
            if returned.is_empty() || !returned.iter().all(|e| expression_uses_the_entry(e)) {
                out.push(at);
            }
        }
    }
    out.sort_unstable();
    out
}

/// `extern crate reqwest …;` の位置。`as` を付ければ crate 自体の別名になり、`use` だけを
/// 見ている走査を丸ごと迂回できる。2024 edition で書く理由が無いので、形ごと禁じる。
fn extern_crate_reqwest(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(hit) = masked[from..].find("extern") {
        let at = from + hit;
        from = at + "extern".len();
        if !ident_starts_at(masked, at, "extern") {
            continue;
        }
        let rest = masked[at + "extern".len()..].trim_start();
        let Some(rest) = rest.strip_prefix("crate") else {
            continue;
        };
        if rest.trim_start().starts_with("reqwest") {
            out.push(at);
        }
    }
    out
}

/// `type X = reqwest::Client;` の形の別名の位置（`type` の位置で返す）。
fn constructor_type_aliases(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(hit) = masked[from..].find("type") {
        let at = from + hit;
        from = at + "type".len();
        if !ident_starts_at(masked, at, "type") {
            continue;
        }
        let end = masked[at..]
            .find(';')
            .map(|i| at + i)
            .unwrap_or(masked.len());
        if let Some(rhs) = type_alias_rhs(&masked[at..end])
            && rhs_is_constructor_type(rhs)
        {
            out.push(at);
        }
    }
    out
}

/// 構築の材料を名前で持ち込む宣言の位置。
///
/// 拾うのは 3 つ。いずれも **reqwest に錨を打つ**ので、他クレートの `Client` は巻き込まない。
///
/// 1. reqwest の枝の中の `Client` / `ClientBuilder`（`as` の有無を問わない）
/// 2. `use reqwest as X;` / `use reqwest::{self as X};`（crate 自体への別名）
/// 3. `type X = reqwest::Client;`（直後が `::` なら構築なので [`client_constructions`] の担当）
///
/// `use` 項目は `;` までを 1 単位として見るので、複数行へ折れた brace list も拾える。
fn reqwest_constructor_imports(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();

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
            // `use reqwest as http;` — crate 自体への別名
            if item[root + "reqwest".len()..]
                .trim_start()
                .starts_with("as ")
            {
                out.push(at + root);
                continue;
            }
            let Some((start, stop)) = reqwest_branch(item, root) else {
                continue;
            };
            let branch = &item[start..stop];
            // `use reqwest::{self as http};` も crate 自体への別名
            for name in ALIASABLE.iter().chain(std::iter::once(&"self")) {
                for i in 0..branch.len() {
                    if !ident_starts_at(branch, i, name) {
                        continue;
                    }
                    // `self` は別名を付けたときだけ材料になる（`use reqwest::{self, Method}` は
                    // reqwest という綴りを増やさない）。型のほうは import した時点で材料。
                    if *name == "self" && !branch[i + name.len()..].trim_start().starts_with("as ")
                    {
                        continue;
                    }
                    out.push(at + start + i);
                }
            }
        }
    }

    // `type X = reqwest::Client;`（構築ではなく型そのものへの別名）
    out.extend(constructor_type_aliases(masked));
    out.extend(extern_crate_reqwest(masked));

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

/// 対象型を**名前で書いた**構築・別名付け・型注釈つき束縛が、共通入口を通ること。
///
/// 名前に現れない生成（型推論・マクロ・トレイト経由）までは保証しない。モジュール
/// ドキュメントの「この走査が保証しないこと」を参照。
#[test]
fn named_reqwest_client_construction_goes_through_http_client() {
    let mut violations = Vec::new();
    let mut owner_seen = false;
    for path in rust_files() {
        let relative = rel(&path);
        let src = std::fs::read_to_string(&path).expect("Rust ソースを読めない");
        let masked = lex(&src).masked;
        let mut built = client_constructions(&masked);
        built.extend(qualified_constructor_paths(&masked));
        built.extend(annotated_bindings_bypassing_the_entry(&masked));
        built.extend(return_types_bypassing_the_entry(&masked));
        built.sort_unstable();
        built.dedup();
        if relative == OWNER {
            owner_seen = !built.is_empty();
            continue;
        }
        for at in built {
            violations.push(format!("{}:{} — 直接構築", relative, line_of(&src, at)));
        }
        for at in reqwest_constructor_imports(&masked) {
            violations.push(format!(
                "{}:{} — 名前で import",
                relative,
                line_of(&src, at)
            ));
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
        "`reqwest::Client` を名前で書いて共通入口の外で組み立てるか、その材料を持ち込んでいる\
         （ring provider の登録と接続の再試行が抜ける）。\
         `infrastructure::http_client::builder()` を通すこと。型として書きたいだけなら\
         `reqwest::Client` と完全修飾すること（走査が保証する範囲はモジュールドキュメント\
         「この走査が保証しないこと」を参照）:\n  {}",
        violations.join("\n  ")
    );
}

/// import 走査の固定テスト。**挙げる形と通す形を両方**押さえる。
#[test]
fn the_scan_rejects_named_imports_of_the_reqwest_constructor_types() {
    for bad in [
        // 別名あり
        "use reqwest::Client as HttpClient;",
        "use reqwest::ClientBuilder as B;",
        "use reqwest::{Client as HttpClient, Method};",
        "use reqwest::{\n    Client as HttpClient,\n    Method,\n};",
        // 別名なしでも「材料を名前で持ち込む」ので挙げる。これを通すと
        // `type HttpClient = Client;` の 2 段階で迂回できてしまう。
        "use reqwest::Client;",
        "use reqwest::{Client, Method};",
        "use reqwest::ClientBuilder;",
        "use reqwest::blocking::Client;",
        // crate 自体への別名。`use http::Client as HttpClient;` の 1 段目になる。
        "use reqwest as http;",
        "use reqwest::{self as http};",
        "extern crate reqwest as http;",
        "extern crate reqwest;",
        // 型別名。`=` の直後だけを見ると、絶対パスや括弧で表記を変えるだけで抜けられる。
        "type HttpClient = reqwest::Client;",
        "type B = reqwest::ClientBuilder;",
        "type HttpClient = ::reqwest::Client;",
        "type HttpClient = (reqwest::Client);",
        "type B = ((::reqwest::ClientBuilder));",
        "type HttpClient =\n    reqwest::Client;",
        "pub type HttpClient = ::reqwest::Client;",
        // `use reqwest::{self, Method};` が作る binding 経由。前置は 1 つずつ潰さず、
        // 「`reqwest::Client` で終わるパス」で押さえる。
        "type HttpClient = self::reqwest::Client;",
        "type HttpClient = crate::re::reqwest::ClientBuilder;",
        // 別 root と混ざっていても、reqwest の枝なら挙げる
        "use {crate::foo::Bar, reqwest::Client as HttpClient};",
        // 入れ子の枝の中でも挙げる
        "use reqwest::{header::HeaderMap, Client as HttpClient};",
    ] {
        assert!(
            !reqwest_constructor_imports(&lex(bad).masked).is_empty(),
            "挙げるべき import を見逃した: {bad}"
        );
    }

    for good in [
        // 構築の材料にならない import
        "use reqwest::{Method, RequestBuilder, StatusCode};",
        "use reqwest::Method as M;",
        "use reqwest::{self, Method};",
        "use reqwest::header::HeaderMap;",
        // 型として完全修飾で書くだけ（構築しない）
        "pub struct S3Client {\n    http: reqwest::Client,\n}",
        "fn b() -> reqwest::ClientBuilder { http_client::builder() }",
        // 構築は client_constructions の担当。import 走査では挙げない。
        "let c = reqwest::Client::new();",
        // 別のクレート・別の型
        "use crate::infrastructure::webdav_filesystem::client::WebDavClient as Dav;",
        "use {crate::foo::Client as DomainClient, reqwest::Method};",
        "use {reqwest::Method, crate::foo::ClientBuilder as DomainBuilder};",
        "type Dav = crate::infrastructure::webdav_filesystem::client::WebDavClient;",
        // 包まれた形は別名越しに構築できない（`MaybeClient::new()` は Client を作らない）
        "type MaybeClient = Option<reqwest::Client>;",
        "type Pair = (reqwest::Client, reqwest::Method);",
        "type R = std::result::Result<reqwest::Response, AppError>;",
        // 総称の既定値や `->` があっても RHS の切り出しを誤らない
        "type Boxed<T = u8> = Box<dyn Iterator<Item = T>>;",
        "type F = fn(u8) -> reqwest::Method;",
        // 名前に reqwest を含むだけの別モジュール
        "use crate::reqwest_helpers::Client as C;",
    ] {
        assert!(
            reqwest_constructor_imports(&lex(good).masked).is_empty(),
            "通すべき形を違反として挙げた: {good}"
        );
    }
}

/// レビューで挙がった**二段階の迂回**を、走査のどこかが必ず捕まえること（#1692 / PR#1702）。
///
/// 1 段目（材料の持ち込み）で落とすのが要点。構築の綴りだけを見ていると
/// `HttpClient::new()` は `Client` の直前が識別子なので通ってしまう。
#[test]
fn the_scan_closes_two_step_aliases() {
    for bypass in [
        "use reqwest::Client;\ntype HttpClient = Client;\nlet c = HttpClient::new();",
        "use reqwest as http;\nuse http::Client as HttpClient;\nlet c = HttpClient::new();",
        // import を経ずに、型別名だけで材料を作る形
        "type HttpClient = ::reqwest::Client;\nlet c = HttpClient::new();",
        "type HttpClient = (reqwest::Client);\nlet c = HttpClient::new();",
        // `use reqwest::{self, Method};` が作る binding を経由する形
        "use reqwest::{self, Method};\ntype HttpClient = self::reqwest::Client;\nlet c = HttpClient::new();",
        // `use` を通らない crate 別名
        "extern crate reqwest as http;\nuse http::Client as HttpClient;\nlet c = HttpClient::new();",
    ] {
        let masked = lex(bypass).masked;
        assert!(
            !reqwest_constructor_imports(&masked).is_empty(),
            "二段階の 1 段目を見逃した: {bypass}"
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
        // 資格化パス。綴りを足すのではなく「直後が `::` か `as`」で拾う。
        "let c = <reqwest::Client as Default>::default();",
        "let c = <reqwest::ClientBuilder as Default>::default().build();",
        // 型注釈だけを頼りに、初期化子に対象型の綴りを 1 つも出さない形。
        "let client: reqwest::Client = Default::default();",
        "let b: reqwest::ClientBuilder = Default::default();",
        "let client: reqwest::Client = make();",
        "static C: reqwest::Client = Default::default();",
        // 戻り値型で名乗り、本体には対象型の綴りを出さない形。
        "fn make() -> reqwest::Client { Default::default() }",
        "fn make() -> reqwest::ClientBuilder { Default::default() }",
        "let f = || -> reqwest::Client { Default::default() };",
        // 本体のどこかに `.clone()` / `http_client::` があるだけでは通さない。
        // 返しているのは新しい Client で、clone しているのは設定値。
        "fn make(config: &Config) -> reqwest::Client {\n    let _copy = config.clone();\n    Default::default()\n}",
        "fn make() -> reqwest::Client {\n    let _warm = http_client::new_client();\n    Default::default()\n}",
        // `return` で返す側も見る
        "fn make() -> reqwest::Client {\n    if x {\n        return Default::default();\n    }\n    http_client::new_client()\n}",
        // 末尾が `if` / `match` のブロック式。片方の腕だけ入口を通る形を通さない。
        "fn make(u: bool) -> reqwest::Client {\n    if u {\n        http_client::new_client()\n    } else {\n        Default::default()\n    }\n}",
        "fn make(u: bool) -> reqwest::Client {\n    return if u {\n        http_client::new_client()\n    } else {\n        Default::default()\n    };\n}",
        "fn make(u: u8) -> reqwest::Client {\n    match u {\n        0 => http_client::new_client(),\n        _ => Default::default(),\n    }\n}",
    ] {
        let masked = lex(bad).masked;
        let mut hits = client_constructions(&masked);
        hits.extend(qualified_constructor_paths(&masked));
        hits.extend(annotated_bindings_bypassing_the_entry(&masked));
        hits.extend(return_types_bypassing_the_entry(&masked));
        assert!(!hits.is_empty(), "挙げるべき形を見逃した: {bad}");
    }

    for good in [
        // 型として名前を書くだけ。既存コードは全部この形。
        "pub struct S { client: reqwest::Client }",
        "fn f(client: &reqwest::Client) {}",
        // 型注釈・戻り値型があっても、共通入口を通っていれば通す（既存 helper の形）。
        "fn b() -> reqwest::ClientBuilder { http_client::builder() }",
        "fn client() -> reqwest::Client {\n    crate::infrastructure::http_client::new_client()\n}",
        "let c: reqwest::Client = http_client::new_client();",
        "let b: reqwest::ClientBuilder = http_client::builder().timeout(t);",
        // 既にあるクライアントを配り直すだけの本体
        "fn share(&self) -> reqwest::Client { self.http.clone() }",
        // 手前に別の処理があっても、返す式が入口経由なら通す
        "fn client() -> reqwest::Client {\n    let _ = warm_up();\n    http_client::new_client()\n}",
        "fn client() -> reqwest::Client {\n    if x {\n        return http_client::new_client();\n    }\n    self.http.clone()\n}",
        // 本体の無いシグネチャ
        "trait T {\n    fn client(&self) -> reqwest::Client;\n}",
    ] {
        let masked = lex(good).masked;
        let mut hits = qualified_constructor_paths(&masked);
        hits.extend(annotated_bindings_bypassing_the_entry(&masked));
        hits.extend(return_types_bypassing_the_entry(&masked));
        assert!(hits.is_empty(), "通すべき形を挙げた: {good}");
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
