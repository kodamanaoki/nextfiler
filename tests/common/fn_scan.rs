//! `src/presentation` の関数を拾い、呼び出しを遡って閉包を作る走査器。
//!
//! # なぜ共有するか
//!
//! 「`WindowState` の排他参照を握ったまま `wnd_proc` へ再入しない」を書き方の側で縛る検査が
//! 2 本ある。どちらも**同じ形の走査**を要る——1 段だけ見る検査では、借用を持たない中間関数
//! （メニューを組む関数・`WM_COMMAND` を親へ回すヘルパー）がそのまま素通りするため。
//!
//! - [`tests/popup_state_borrow_test.rs`] — ポップアップのモーダルループ（#1725）
//! - [`tests/self_send_reentrancy_test.rs`] — 自窓への同期 `SendMessageW`（#1896）
//!
//! 複製すると片方だけ直したときにもう片方が黙って緩む（`tests/common/mod.rs` の冒頭と同じ
//! 理由）。走査器そのものの固定は `tests/self_send_reentrancy_test.rs` の
//! `the_scanner_resolves_fully_qualified_calls` にある——ここが取りこぼすと、どちらの検査も
//! 「赤くならない」形で緩む。
//!
//! [`tests/popup_state_borrow_test.rs`]: ../popup_state_borrow_test.rs
//! [`tests/self_send_reentrancy_test.rs`]: ../self_send_reentrancy_test.rs

// テストバイナリごとに別々にコンパイルされるので、使わない側では `dead_code` になる。
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// 検査対象。ウィンドウとその周辺はすべてこの下にある。
pub const SCAN_DIR: &str = "src/presentation";

/// 借用を跨がせない対象。`*mut WindowState`（生ポインタ）は借用ではないので含めない。
pub const BORROWED_STATE: [&str; 2] = ["&mut WindowState", "&WindowState"];

fn scan_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SCAN_DIR)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("検査対象のディレクトリを読めない") {
        let path = entry.expect("ディレクトリ項目を読めない").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `SCAN_DIR` 配下の `.rs` を `(相対パス, 中身)` で返す。区切りは `/`。
pub fn sources() -> Vec<(String, String)> {
    let dir = scan_dir();
    let mut files = Vec::new();
    collect_rs_files(&dir, &mut files);
    assert!(
        files.len() > 100,
        "ソースが {} 件しか見つからない。検査対象のパスがずれている",
        files.len()
    );
    files
        .into_iter()
        .map(|p| {
            let name = p
                .strip_prefix(&dir)
                .expect("対象ディレクトリ配下でない")
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&p).expect("ソースを読めない");
            (name, text)
        })
        .collect()
}

/// テストモジュールを落とした製品コード部分。テストは足場として `WindowState` を組み立てるので、
/// 借用の規約はそこには効かない。
pub fn production_part(text: &str) -> Vec<&str> {
    let all: Vec<&str> = text.lines().collect();
    let is_test_mod = |line: &str| {
        let t = line.trim_start();
        t.starts_with("mod ") || t.starts_with("pub mod ")
    };
    let cut = all
        .windows(2)
        .position(|w| w[0].trim_start().starts_with("#[cfg(test)]") && is_test_mod(w[1]));
    match cut {
        Some(i) => all[..i].to_vec(),
        None => all,
    }
}

/// 行からコメントを落とす。文書としての言及は禁じない。
pub fn code_part(line: &str) -> &str {
    match line.find("//") {
        Some(i) => &line[..i],
        None => line,
    }
}

/// 走査で見つけた関数 1 つ。
pub struct Func {
    /// `SCAN_DIR` からの相対パス（区切りは `/`）。
    pub file: String,
    /// 直近の `impl` の型名（自由関数なら `None`）。呼び出しの `Type::name(` を解決するのに使う。
    pub impl_ty: Option<String>,
    pub name: String,
    /// `fn` から本体の `{` までを 1 行に畳んだもの。
    pub signature: String,
    /// 本体（コメントを落とした行の連結）。クロージャの中身もここに入る。
    pub body: String,
}

impl Func {
    /// この関数が呼んでいそうな名前。`Type::name(` / `module::name(` / `name(` を拾い、
    /// 修飾子は解決のためにそのまま残す。
    ///
    /// **`crate::…::module::name(` のような完全修飾パスも拾う**。修飾子として使うのは最後の
    /// 1 段だけで、手前の段は読み飛ばす。ここを「`::` に続く識別子は無視する」で済ませていると、
    /// 完全修飾で書いた呼び出しだけが閉包から抜け落ちる（#1896 の変異検証で発覚。
    /// `crate::presentation::windows::window_state::popup_host::forward_as_command(…)` が
    /// 素通りしていた）。
    pub fn calls(&self) -> Vec<(Option<String>, String)> {
        let bytes: Vec<char> = self.body.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if !is_ident_start(bytes[i]) {
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && is_ident_char(bytes[i]) {
                i += 1;
            }
            let ident: String = bytes[start..i].iter().collect();
            if i + 1 < bytes.len() && bytes[i] == ':' && bytes[i + 1] == ':' {
                // `ident::next(` の形。修飾子付きの呼び出しとして拾い直す。
                let mut j = i + 2;
                let s2 = j;
                while j < bytes.len() && is_ident_char(bytes[j]) {
                    j += 1;
                }
                if j > s2 && bytes.get(j) == Some(&'(') {
                    let callee: String = bytes[s2..j].iter().collect();
                    out.push((Some(ident), callee));
                }
                continue;
            }
            // 修飾無しの呼び出し。直前が `::` のものは上の枝で修飾子付きとして拾い済み。
            let qualified = start >= 2 && bytes[start - 1] == ':' && bytes[start - 2] == ':';
            if !qualified && bytes.get(i) == Some(&'(') {
                out.push((None, ident));
            }
        }
        out
    }

    /// 借用で `WindowState` を受け取っているか。
    pub fn borrows_state(&self) -> bool {
        BORROWED_STATE.iter().any(|s| self.signature.contains(s))
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// 関数宣言の行なら、インデント幅と関数名を返す。
///
/// `fn` の手前に置けるのは可視性・`unsafe` などの修飾だけ。`impl FnOnce(...)` のような型注記は
/// 小文字の `fn ` を含まないので誤検出しない。
fn parse_fn_decl(line: &str) -> Option<(usize, String)> {
    let code = code_part(line);
    let indent = code.len() - code.trim_start().len();
    let t = code.trim_start();
    let at = t.find("fn ")?;
    let prefix = &t[..at];
    let allowed = prefix.split_whitespace().all(|w| {
        matches!(
            w,
            "pub" | "unsafe" | "async" | "const" | "extern" | "default" | "\"system\"" | "\"C\""
        ) || w.starts_with("pub(")
    });
    if !allowed {
        return None;
    }
    let rest = &t[at + 3..];
    let end = rest.find(|c: char| !is_ident_char(c)).unwrap_or(rest.len());
    let name = rest[..end].to_string();
    if name.is_empty() {
        return None;
    }
    Some((indent, name))
}

/// `impl` の行なら、対象の型名を返す（`impl<T> Trait for Type` は `Type`）。
fn parse_impl_ty(line: &str) -> Option<String> {
    let t = code_part(line).trim_start();
    let rest = t.strip_prefix("impl")?;
    if !rest.starts_with([' ', '<']) {
        return None;
    }
    let head = rest.split('{').next()?.trim();
    let target = match head.rsplit_once(" for ") {
        Some((_, ty)) => ty,
        None => head,
    };
    let target = target.trim().trim_start_matches('<');
    let name: String = target
        .chars()
        .skip_while(|c| !is_ident_start(*c))
        .take_while(|c| is_ident_char(*c))
        .collect();
    (!name.is_empty()).then_some(name)
}

/// 1 ファイルから関数を拾う。本体の終端は**同じインデントの `}`**（rustfmt 済みの前提）。
fn functions_in(file: &str, lines: &[&str]) -> Vec<Func> {
    let mut out = Vec::new();
    let mut impl_ty: Option<String> = None;
    let mut i = 0;
    while i < lines.len() {
        if let Some(ty) = parse_impl_ty(lines[i]) {
            impl_ty = Some(ty);
        }
        let Some((indent, name)) = parse_fn_decl(lines[i]) else {
            i += 1;
            continue;
        };
        // シグネチャは本体の `{` までを畳む。
        let mut signature = String::new();
        let mut j = i;
        loop {
            let code = code_part(lines[j]).trim();
            signature.push(' ');
            signature.push_str(code);
            if code.ends_with('{') {
                break;
            }
            if code.ends_with(';') || j + 1 >= lines.len() {
                // 本体を持たない宣言（trait のシグネチャ等）。
                break;
            }
            j += 1;
        }
        // 本体は同じインデントの `}` まで。
        let closing = " ".repeat(indent) + "}";
        let mut body = String::new();
        let mut k = j + 1;
        while k < lines.len() && lines[k].trim_end() != closing {
            body.push_str(code_part(lines[k]));
            body.push('\n');
            k += 1;
        }
        out.push(Func {
            file: file.to_string(),
            impl_ty: impl_ty.clone(),
            name,
            signature,
            body,
        });
        i = j + 1;
    }
    out
}

/// 呼び出し `(qualifier, name)` が関数 `f` を指しうるか。
///
/// 修飾子は `Self` / 型名 / モジュール名の 3 通り。型名は `impl` の対象、モジュール名は
/// ファイル名（`popup_host::open` → `popup_host.rs`）で照合する。修飾無しは同一ファイル。
///
/// モジュール名は**同名のファイルが複数あれば全部に当たる**（`drive_bar/event_handler.rs` と
/// `home_view/event_handler.rs`）。閉包が実際より広くなる方向の誤差で、検査としては安全側
/// ——広く取ったぶん余分に「借用を持たないこと」を求めるだけで、取りこぼしにはならない。
pub fn call_matches(caller: &Func, qualifier: Option<&str>, name: &str, f: &Func) -> bool {
    if f.name != name {
        return false;
    }
    match qualifier {
        None => f.file == caller.file,
        Some("Self") => f.file == caller.file,
        Some(q) if q.starts_with(|c: char| c.is_ascii_uppercase()) => {
            f.impl_ty.as_deref() == Some(q)
        }
        Some(q) => {
            let stem = f
                .file
                .rsplit('/')
                .next()
                .and_then(|n| n.strip_suffix(".rs"))
                .unwrap_or_default();
            let parent = f.file.rsplit('/').nth(1).unwrap_or_default();
            stem == q || (stem == "mod" && parent == q)
        }
    }
}

/// `SCAN_DIR` 配下の製品コードの関数すべて。
pub fn all_functions() -> Vec<Func> {
    sources()
        .iter()
        .flat_map(|(name, text)| functions_in(name, &production_part(text)))
        .collect()
}

/// `seeds` を起点に**呼び出しを遡った推移閉包**を作る。
///
/// `*mut WindowState` を受け取る関数（`wnd_proc` の分配関数）で止める——そこは引数に借用を
/// 持たず、借用はアームごとに作られてアームの中で閉じるため、上へ遡る意味が無い。その前提が
/// 崩れる形（`match msg` の手前で 1 つ作る）は
/// `tests/popup_state_borrow_test.rs` が直接見張っている。
pub fn caller_closure(funcs: &[Func], seeds: BTreeSet<usize>) -> BTreeSet<usize> {
    let mut set = seeds;
    loop {
        let mut added = false;
        for (i, caller) in funcs.iter().enumerate() {
            if set.contains(&i) || caller.signature.contains("*mut WindowState") {
                continue;
            }
            let calls = caller.calls();
            let hits = calls.iter().any(|(q, n)| {
                set.iter()
                    .any(|&j| call_matches(caller, q.as_deref(), n, &funcs[j]))
            });
            if hits {
                set.insert(i);
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    set
}
