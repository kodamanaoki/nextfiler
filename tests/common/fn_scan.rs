//! A scanner that collects the functions of `src/presentation` and traces calls backward to build
//! a closure.
//!
//! # Why it is shared
//!
//! Three checks constrain, on the writing side, "do not re-enter `wnd_proc` while holding an
//! exclusive reference to `WindowState`". All of them need **the same kind of scan** — a check
//! that looks only one level deep lets an intermediate function that holds no borrow (a function
//! that builds a menu, a helper that forwards `WM_COMMAND` to the parent, a dialog's `show`) pass
//! straight through.
//!
//! - [`tests/popup_state_borrow_test.rs`] — the modal loop of a pop-up (#1725)
//! - [`tests/self_send_reentrancy_test.rs`] — a synchronous `SendMessageW` to the window itself
//!   (#1896)
//! - [`tests/modal_dialog_borrow_test.rs`] — the loop of a modal dialog (#1940)
//!
//! If it were duplicated, fixing only one copy would silently loosen the other (the same reason as
//! the head of `tests/common/mod.rs`). **Only the way the seeds are built differs**, so everything
//! after that is gathered in [`state_borrowers_reaching`].
//!
//! # Pinning the scanner itself
//!
//! If it misses something, every check loosens in a way that does "not turn red" (#1929). The
//! results of trying mutations are placed in each check:
//!
//! - resolution of fully qualified paths —
//!   `self_send_reentrancy_test::the_scanner_resolves_fully_qualified_calls`
//! - the arms of `dispatch_commands!` —
//!   `modal_dialog_borrow_test::the_scanner_sees_dispatch_command_arms`
//! - thread boundaries — `modal_dialog_borrow_test::the_scanner_stops_at_thread_boundaries`
//! - visibility that contains whitespace —
//!   `modal_dialog_borrow_test::the_scanner_sees_restricted_visibility_fns`
//!
//! [`tests/popup_state_borrow_test.rs`]: ../popup_state_borrow_test.rs
//! [`tests/self_send_reentrancy_test.rs`]: ../self_send_reentrancy_test.rs
//! [`tests/modal_dialog_borrow_test.rs`]: ../modal_dialog_borrow_test.rs

// Each test binary is compiled separately, so the side that does not use them gets `dead_code`.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The check target. The windows and everything around them are under this.
pub const SCAN_DIR: &str = "src/presentation";

/// What must not be carried across a borrow. `*mut WindowState` (a raw pointer) is not a borrow,
/// so it is not included.
pub const BORROWED_STATE: [&str; 2] = ["&mut WindowState", "&WindowState"];

fn scan_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SCAN_DIR)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("cannot read the directory to check") {
        let path = entry.expect("cannot read the directory entry").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Returns the `.rs` files under `SCAN_DIR` as `(relative path, contents)`. The separator is `/`.
pub fn sources() -> Vec<(String, String)> {
    let dir = scan_dir();
    let mut files = Vec::new();
    collect_rs_files(&dir, &mut files);
    assert!(
        files.len() > 100,
        "only {} sources were found. The path of the check target is off",
        files.len()
    );
    files
        .into_iter()
        .map(|p| {
            let name = p
                .strip_prefix(&dir)
                .expect("not under the target directory")
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&p).expect("cannot read the source");
            (name, text)
        })
        .collect()
}

/// The production-code part with the test modules cut off. Tests build a `WindowState` as a
/// scaffold, so the borrow convention does not apply there.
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

/// Drops the comment from a line. Mentions in documentation are not forbidden.
pub fn code_part(line: &str) -> &str {
    match line.find("//") {
        Some(i) => &line[..i],
        None => line,
    }
}

/// One function found by the scan.
pub struct Func {
    /// The path relative to `SCAN_DIR` (the separator is `/`).
    pub file: String,
    /// The type name of the nearest `impl` (`None` for a free function). Used to resolve the call
    /// `Type::name(`.
    pub impl_ty: Option<String>,
    pub name: String,
    /// What lies from `fn` to the `{` of the body, folded into one line.
    pub signature: String,
    /// The body (the lines with comments dropped, concatenated). The contents of closures go in
    /// here too.
    pub body: String,
}

impl Func {
    /// The names this function seems to call. Picks up `Type::name(` / `module::name(` /
    /// `name(`, and leaves the qualifier as is for resolution.
    ///
    /// **It also picks up fully qualified paths such as `crate::…::module::name(`**. Only the last
    /// level is used as the qualifier; the earlier levels are skipped. If this were handled by
    /// "ignore an identifier that follows `::`", only the calls written fully qualified would drop
    /// out of the closure (found by the mutation check of #1896;
    /// `crate::presentation::windows::window_state::popup_host::forward_as_command(…)` passed
    /// straight through).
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
                // The form `ident::next(`. Pick it up again as a call with a qualifier.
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
            // A call without a qualifier. One preceded by `::` was already picked up as qualified
            // in the branch above.
            let qualified = start >= 2 && bytes[start - 1] == ':' && bytes[start - 2] == ':';
            if !qualified && bytes.get(i) == Some(&'(') {
                out.push((None, ident));
            }
        }
        out
    }

    /// The body of **only the part that runs on the UI thread** (drops the actual argument of
    /// `thread::spawn(…)`).
    ///
    /// The re-entrancy checks (do not carry a `WindowState` borrow across) look at "does it come
    /// back to the main `wnd_proc`", so the seeds are searched with the same cut as
    /// [`calls`](Self::calls). Looking at the raw [`body`](Self::body) would count the
    /// `AuthWaitDialog` that `run_login` in `command_handler/auth_orchestrator.rs` opens inside a
    /// spawn as "this function opens a modal", and trace back from there to the callers (which
    /// hold `&mut WindowState`), producing a false positive.
    pub fn ui_body(&self) -> String {
        without_spawned_threads(&self.body)
    }

    /// Whether it receives `WindowState` by borrow.
    pub fn borrows_state(&self) -> bool {
        BORROWED_STATE.iter().any(|s| self.signature.contains(s))
    }
}

/// The mark of a thread boundary. The actual argument of `std::thread::spawn` (= the closure
/// body) runs on a **different thread**.
const THREAD_SPAWN: &str = "thread::spawn(";

/// Drops the actual argument of `thread::spawn(…)`.
///
/// [`Func::body`] folds in the contents of closures too, so picking up calls naively would count
/// even the **code that runs on a different thread** as a continuation of the caller. The
/// re-entrancy checks (do not carry a `WindowState` borrow across) look at "does it come back to
/// the main `wnd_proc`", so this has to be cut — `GetMessageW` pumps **the queue of the thread
/// that called it**, and `WindowState` is not `Send`, so a borrow never crosses a thread either.
/// A real example is `run_login` in `command_handler/auth_orchestrator.rs`: it calls
/// `AuthWaitDialog::show` (a modal loop) inside a spawn, and `run_login` itself returns right
/// after. Without this cut, the trace goes back to the callers that hold `&mut WindowState`,
/// producing a **false positive**.
///
/// When the brackets do not pair up (e.g. a bracket inside a string literal), **nothing is
/// dropped** — the error goes in the direction of making the closure wider than it really is,
/// which is the safe side for a check (#1929: "a hole in the scanner falls to the side of
/// catching less").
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
        // Keep up to `spawn(` and drop up to the matching `)`.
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
            // They do not pair up. Keep reading without dropping anything (the safe side).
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

/// Folds the visibility parentheses (`pub(crate)` / `pub(in a::b)`) into the single word `pub`.
///
/// `pub(in crate::presentation::windows::window_state)` **contains whitespace**, so a naive
/// `split_whitespace` leaves `crate::…)` behind as an unknown word, and [`parse_fn_decl`] does not
/// accept that line as a function declaration — **the function vanishes from the scan
/// altogether**. In #1957, 8 functions including `submit_transfer_with_policy` (the transfer
/// merge point, #1916) were not seen, and all 3 borrow checks passed straight through there
/// (#1929: "a hole in the scanner falls to the side of catching less").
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

/// If the line is a function declaration, returns the indentation width and the function name.
///
/// Only modifiers such as visibility and `unsafe` may precede `fn`. A type annotation such as
/// `impl FnOnce(...)` does not contain a lower-case `fn `, so it is not detected by mistake.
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

/// If the line is an `impl`, returns the target type name (`Type` for `impl<T> Trait for Type`).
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

/// The name of the macro that generates the function (see the `macro_rules!` in
/// `src/presentation/command_handler.rs`).
const DISPATCH_MACRO: &str = "dispatch_commands!";

/// Picks up `dispatch_commands! { … }` as one function.
///
/// This macro expands the body for each command id into **an arm of the `match` in
/// `pub fn handle(window, state: &mut WindowState, …)`**. So the inside of an arm is a context
/// that holds `&mut WindowState`, but `fn` does not appear in the text, so a naive scan **cannot
/// see it at all** — the 3 places in `command_handler/view.rs` that open "Settings / Shortcut
/// List / About" are that case; they turned up by grep when #1940 was filed, but the check did
/// not pick them up.
///
/// It builds one pseudo function with the same signature as after the expansion, and makes the
/// whole contents of the macro its body. It is not split per arm because knowing the arm
/// boundaries does not change the borrow story (every arm is inside the same `&mut`).
fn dispatch_macro_fn(file: &str, lines: &[&str], at: usize) -> Option<(Func, usize)> {
    // Take the type name from the `Handler(window, state, id_val);` that comes next (a doc
    // comment may sit in between).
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
        // The signature after the expansion. `borrows_state()` looks at this.
        signature:
            " pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {"
                .to_string(),
        body,
    };
    Some((func, end))
}

/// Picks up functions from one file. The end of a body is **a `}` at the same indentation**
/// (assuming rustfmt has been applied).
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
        // The signature is folded up to the `{` of the body.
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
                // A declaration without a body (a trait signature, etc.).
                break;
            }
            j += 1;
        }
        // The body runs to the `}` at the same indentation.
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

/// Whether the call `(qualifier, name)` can refer to the function `f`.
///
/// The qualifier is one of 3 kinds: `Self` / a type name / a module name. A type name is checked
/// against the target of the `impl`, a module name against the file name (`popup_host::open` →
/// `popup_host.rs`). Without a qualifier, the same file.
///
/// A module name **matches every file of that name if there are several**
/// (`drive_bar/event_handler.rs` and `home_view/event_handler.rs`). The error goes in the direction
/// of making the closure wider than it really is, which is the safe side for a check — the wider
/// net only demands "holds no borrow" of a few extra functions, and never misses anything.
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

/// All the functions of the production code under `SCAN_DIR`.
pub fn all_functions() -> Vec<Func> {
    sources()
        .iter()
        .flat_map(|(name, text)| functions_in(name, &production_part(text)))
        .collect()
}

/// Builds the **transitive closure of tracing calls backward** from `seeds`.
///
/// It stops at a function that receives `*mut WindowState` (the dispatch function of `wnd_proc`)
/// — that one holds no borrow in its arguments, and a borrow is made per arm and closes inside the
/// arm, so there is no point tracing further up. The form that breaks that premise (making one
/// before the `match msg`) is watched directly by `tests/popup_state_borrow_test.rs`.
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

/// The judgment shared by the 3 checks that verify "the route that reaches a re-entering process
/// does not receive `WindowState` by borrow" (soundness of the seeds → transitive closure →
/// extraction of the functions that hold a borrow).
///
/// Only the way the seeds are built differs per check (pop-up = a call of the merge point;
/// synchronous send to the window itself = the arguments of `SendMessageW`; modal dialog = a call
/// of `run_modal_loop`). Copying what comes after into each test would let fixing only one copy
/// silently loosen the other.
///
/// `min_seeds` is a lower bound so that **the check turns red when the scan breaks**. With 0 seeds
/// it would still be green with "no violation", so without this the death of the check itself
/// would go unnoticed.
pub fn state_borrowers_reaching(
    funcs: &[Func],
    seeds: BTreeSet<usize>,
    min_seeds: usize,
    what: &str,
) -> Vec<usize> {
    assert!(
        seeds.len() >= min_seeds,
        "only {} seeds of {what} were found (minimum {min_seeds}). The scan is broken",
        seeds.len()
    );
    caller_closure(funcs, seeds)
        .into_iter()
        .filter(|&i| funcs[i].borrows_state())
        .collect()
}
