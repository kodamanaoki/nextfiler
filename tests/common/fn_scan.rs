//! `src/presentation` の関数を拾い、呼び出しを遡って閉包を作る走査器。
//!
//! # なぜ共有するか
//!
//! 「`WindowState` の排他参照を握ったまま `wnd_proc` へ再入しない」を書き方の側で縛る検査が
//! 3 本ある。どれも**同じ形の走査**を要る——1 段だけ見る検査では、借用を持たない中間関数
//! （メニューを組む関数・`WM_COMMAND` を親へ回すヘルパー・ダイアログの `show`）がそのまま
//! 素通りするため。
//!
//! - [`tests/popup_state_borrow_test.rs`] — ポップアップのモーダルループ（#1725）
//! - [`tests/self_send_reentrancy_test.rs`] — 自窓への同期 `SendMessageW`（#1896）
//! - [`tests/modal_dialog_borrow_test.rs`] — モーダルダイアログのループ（#1940）
//!
//! 複製すると片方だけ直したときにもう片方が黙って緩む（`tests/common/mod.rs` の冒頭と同じ
//! 理由）。**違うのは起点の作り方だけ**なので、そこから先は [`state_borrowers_reaching`] に
//! 集めてある。
//!
//! # 走査器そのものの固定
//!
//! ここが取りこぼすと、どの検査も「赤くならない」形で緩む（#1929）。変異で試した結果を
//! 各検査に置いてある:
//!
//! - 完全修飾パスの解決 — `self_send_reentrancy_test::the_scanner_resolves_fully_qualified_calls`
//! - `dispatch_commands!` の腕 — `modal_dialog_borrow_test::the_scanner_sees_dispatch_command_arms`
//! - スレッド境界 — `modal_dialog_borrow_test::the_scanner_stops_at_thread_boundaries`
//! - 空白を含む可視性 — `modal_dialog_borrow_test::the_scanner_sees_restricted_visibility_fns`
//!
//! [`tests/popup_state_borrow_test.rs`]: ../popup_state_borrow_test.rs
//! [`tests/self_send_reentrancy_test.rs`]: ../self_send_reentrancy_test.rs
//! [`tests/modal_dialog_borrow_test.rs`]: ../modal_dialog_borrow_test.rs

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
        let body = without_spawned_threads(&self.body);
        let bytes: Vec<char> = body.chars().collect();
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

    /// **UI スレッドで走る部分だけ**の本体（`thread::spawn(…)` の実引数を落とす）。
    ///
    /// 再入の検査（`WindowState` の借用を跨がせない）は「main の `wnd_proc` へ戻ってくるか」を
    /// 見るものなので、起点を探すときも [`calls`](Self::calls) と同じ切り方をする。生の
    /// [`body`](Self::body) を見ると、`command_handler/auth_orchestrator.rs` の `run_login` が
    /// spawn の中で開く `AuthWaitDialog` を「この関数がモーダルを開く」と数えてしまい、そこから
    /// 呼び出し元（`&mut WindowState` を持つ）まで遡って偽陽性になる。
    pub fn ui_body(&self) -> String {
        without_spawned_threads(&self.body)
    }

    /// 借用で `WindowState` を受け取っているか。
    pub fn borrows_state(&self) -> bool {
        BORROWED_STATE.iter().any(|s| self.signature.contains(s))
    }
}

/// スレッド境界の目印。`std::thread::spawn` の実引数（＝クロージャ本体）は**別スレッド**で走る。
const THREAD_SPAWN: &str = "thread::spawn(";

/// `thread::spawn(…)` の実引数を落とす。
///
/// [`Func::body`] はクロージャの中身も畳んで持つので、素朴に呼び出しを拾うと**別スレッドで
/// 走るコード**まで呼び出し元の続きとして数えてしまう。再入の検査（`WindowState` の借用を
/// 跨がせない）は「main の `wnd_proc` へ戻ってくるか」を見るものなので、そこは切る必要がある
/// ——`GetMessageW` は**呼んだスレッドのキュー**を回すし、`WindowState` は `Send` でないので
/// 借用がスレッドを越えることもない。実例は `command_handler/auth_orchestrator.rs` の
/// `run_login`：`AuthWaitDialog::show`（モーダルループ）を spawn の中で呼び、`run_login` 自身は
/// 直後に戻る。ここを切らないと `&mut WindowState` を持つ呼び出し元まで遡って**偽陽性**になる。
///
/// 括弧の対応が取れないとき（文字列リテラル中の括弧など）は**何も落とさない**——閉包が実際より
/// 広くなる方向の誤差で、検査としては安全側（#1929 の「走査器の穴は少なく拾う側へ倒れる」）。
fn without_spawned_threads(body: &str) -> String {
    let chars: Vec<char> = body.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let rest: String = chars[i..].iter().take(THREAD_SPAWN.len()).collect();
        if rest != THREAD_SPAWN {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // `spawn(` までは残し、対応する `)` までを落とす。
        out.push_str(THREAD_SPAWN);
        let mut j = i + THREAD_SPAWN.len();
        let mut depth = 1usize;
        let mut in_str = false;
        while j < chars.len() {
            match chars[j] {
                '\\' if in_str => j += 1,
                '"' => in_str = !in_str,
                '(' if !in_str => depth += 1,
                ')' if !in_str => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        if depth != 0 {
            // 対応が取れない。落とさずそのまま読み進める（安全側）。
            i += THREAD_SPAWN.len();
            continue;
        }
        i = j;
    }
    out
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// 可視性の括弧（`pub(crate)` / `pub(in a::b)`）を `pub` 1 語へ畳む。
///
/// `pub(in crate::presentation::windows::window_state)` は**空白を含む**ので、素朴に
/// `split_whitespace` すると `crate::…)` が知らない語として残り、
/// [`parse_fn_decl`] がその行を関数宣言と認めない——**その関数が丸ごと走査から消える**。
/// #1957 で `submit_transfer_with_policy`（転送の合流点 #1916）を含む 8 件が見えておらず、
/// 借用の検査 3 本すべてがそこを素通りしていた（#1929「走査器の穴は少なく拾う側へ倒れる」）。
fn fold_visibility_paren(prefix: &str) -> String {
    let Some(open) = prefix.find("pub(") else {
        return prefix.to_string();
    };
    let rest = &prefix[open + 3..];
    let mut depth = 0usize;
    for (i, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return format!("{}pub {}", &prefix[..open], &rest[i + 1..]);
                }
            }
            _ => {}
        }
    }
    prefix.to_string()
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
    let prefix = fold_visibility_paren(&t[..at]);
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

/// `dispatch_commands!` が生成する関数の名前（`src/presentation/command_handler.rs` の
/// `macro_rules!` を参照）。
const DISPATCH_MACRO: &str = "dispatch_commands!";

/// `dispatch_commands! { … }` を 1 つの関数として拾う。
///
/// このマクロはコマンド id ごとの本体を**`pub fn handle(window, state: &mut WindowState, …)` の
/// `match` の腕**へ展開する。つまり腕の中は `&mut WindowState` を握った文脈なのだが、`fn` が
/// テキストに現れないので、素朴な走査では**丸ごと見えない**——`command_handler/view.rs` の
/// 「設定 / ショートカット一覧 / バージョン情報」を開く 3 か所がそれで、#1940 の起票時に
/// grep では挙がったのに検査が拾わなかった。
///
/// 展開後と同じシグネチャを持つ疑似関数を 1 つ作り、マクロの中身をまとめて本体にする。腕ごとに
/// 分けないのは、腕の境界が分かっても借用の話は変わらないため（どの腕も同じ `&mut` の中）。
fn dispatch_macro_fn(file: &str, lines: &[&str], at: usize) -> Option<(Func, usize)> {
    // 次に来る `Handler(window, state, id_val);` から型名を取る（doc コメントを挟みうる）。
    let handler = lines[at + 1..]
        .iter()
        .take(8)
        .find_map(|l| {
            let t = code_part(l).trim();
            let name = t.split('(').next()?.trim();
            (t.ends_with(");") && !name.is_empty() && name.chars().all(is_ident_char))
                .then(|| name.to_string())
        })
        .filter(|n| n.starts_with(|c: char| c.is_ascii_uppercase()))?;

    let mut body = String::new();
    let mut end = lines.len();
    for (k, line) in lines.iter().enumerate().skip(at + 1) {
        if line.trim_end() == "}" {
            end = k;
            break;
        }
        body.push_str(code_part(line));
        body.push('\n');
    }
    let func = Func {
        file: file.to_string(),
        impl_ty: Some(handler),
        name: "handle".to_string(),
        // 展開後のシグネチャ。`borrows_state()` はここを見る。
        signature:
            " pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {"
                .to_string(),
        body,
    };
    Some((func, end))
}

/// 1 ファイルから関数を拾う。本体の終端は**同じインデントの `}`**（rustfmt 済みの前提）。
fn functions_in(file: &str, lines: &[&str]) -> Vec<Func> {
    let mut out = Vec::new();
    let mut impl_ty: Option<String> = None;
    let mut i = 0;
    while i < lines.len() {
        if code_part(lines[i]).trim_start().starts_with(DISPATCH_MACRO)
            && let Some((func, end)) = dispatch_macro_fn(file, lines, i)
        {
            out.push(func);
            i = end + 1;
            continue;
        }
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

/// 「再入する処理へ届く経路が `WindowState` を借用で受け取っていないこと」を見る 3 本の検査で
/// 共通の判定（起点の健全性 → 推移閉包 → 借用を持つ関数の抽出）。
///
/// 起点の作り方だけが検査ごとに違う（ポップアップ = 合流点の呼び出し・自窓への同期送信 =
/// `SendMessageW` の引数・モーダルダイアログ = `run_modal_loop` の呼び出し）。そこから先を
/// 各テストへ書き写すと、片方だけ直したときにもう片方が黙って緩む。
///
/// `min_seeds` は**走査が壊れたら赤くする**ための下限。起点が 0 件でも「違反なし」で緑になる
/// ので、これが無いと検査そのものの死亡に気づけない。
pub fn state_borrowers_reaching(
    funcs: &[Func],
    seeds: BTreeSet<usize>,
    min_seeds: usize,
    what: &str,
) -> Vec<usize> {
    assert!(
        seeds.len() >= min_seeds,
        "{what}の起点が {} 件しか見つからない（下限 {min_seeds}）。走査が壊れている",
        seeds.len()
    );
    caller_closure(funcs, seeds)
        .into_iter()
        .filter(|&i| funcs[i].borrows_state())
        .collect()
}
