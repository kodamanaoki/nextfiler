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
use std::fs;
use std::path::{Path, PathBuf};

/// 検査対象。ポップアップも `wnd_proc` の分配もすべてこの下にある。
const SCAN_DIR: &str = "src/presentation";

/// `MenuBuilder::show_popup` を呼んでよい唯一の場所（合流点の実装そのもの）。
const POPUP_OWNER: &str = "windows/window_state/popup_host.rs";

/// ポップアップを開く合流点の呼び出し。ここを含む関数が推移閉包の起点になる。
const POPUP_ENTRIES: [&str; 2] = ["popup_host::open(", "popup_host::with_state("];

/// 自前ポップアップと標準 `TrackPopupMenu` の両方が通る唯一の入口（#1741 のカーソル規約の置き場）。
const POPUP_FUNNEL: &str = "components/menu_builder.rs";

/// 開く直前にカーソルを矢印へ戻す関数（#1741）。
const CURSOR_RESET: &str = "reset_cursor_to_arrow(";

/// 借用を跨がせない対象。`*mut WindowState`（生ポインタ）は借用ではないので含めない。
const BORROWED_STATE: [&str; 2] = ["&mut WindowState", "&WindowState"];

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

fn sources() -> Vec<(String, String)> {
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
fn production_part(text: &str) -> Vec<&str> {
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
fn code_part(line: &str) -> &str {
    match line.find("//") {
        Some(i) => &line[..i],
        None => line,
    }
}

/// 走査で見つけた関数 1 つ。
struct Func {
    /// `SCAN_DIR` からの相対パス（区切りは `/`）。
    file: String,
    /// 直近の `impl` の型名（自由関数なら `None`）。呼び出しの `Type::name(` を解決するのに使う。
    impl_ty: Option<String>,
    name: String,
    /// `fn` から本体の `{` までを 1 行に畳んだもの。
    signature: String,
    /// 本体（コメントを落とした行の連結）。
    body: String,
}

impl Func {
    /// この関数が呼んでいそうな名前。`Type::name(` / `module::name(` / `name(` を拾い、
    /// 修飾子は解決のためにそのまま残す。
    fn calls(&self) -> Vec<(Option<String>, String)> {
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
            // 直前が `::` なら修飾子側なので、識別子としては次を待つ。
            if start >= 2 && bytes[start - 1] == ':' && bytes[start - 2] == ':' {
                continue;
            }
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
            if bytes.get(i) == Some(&'(') {
                out.push((None, ident));
            }
        }
        out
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
fn call_matches(caller: &Func, qualifier: Option<&str>, name: &str, f: &Func) -> bool {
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

fn all_functions() -> Vec<Func> {
    sources()
        .iter()
        .flat_map(|(name, text)| functions_in(name, &production_part(text)))
        .collect()
}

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
    let mut opener: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| f.file != POPUP_OWNER && POPUP_ENTRIES.iter().any(|e| f.body.contains(e)))
        .map(|(i, _)| i)
        .collect();
    assert!(
        opener.len() >= 8,
        "ポップアップを開く関数が {} 件しか見つからない。走査が壊れている",
        opener.len()
    );

    // 呼び出しを遡って閉じる。`*mut WindowState` を受け取る関数（`wnd_proc` の分配）は
    // 借用を引数に持たないので、そこで止める。
    loop {
        let mut added = false;
        for (i, caller) in funcs.iter().enumerate() {
            if opener.contains(&i) || caller.signature.contains("*mut WindowState") {
                continue;
            }
            let calls = caller.calls();
            let hits = calls.iter().any(|(q, n)| {
                opener
                    .iter()
                    .any(|&j| call_matches(caller, q.as_deref(), n, &funcs[j]))
            });
            if hits {
                opener.insert(i);
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    let offenders: Vec<String> = opener
        .iter()
        .map(|&i| &funcs[i])
        .filter(|f| BORROWED_STATE.iter().any(|s| f.signature.contains(s)))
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
