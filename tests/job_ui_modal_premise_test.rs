//! ジョブ由来モーダルを開く型の集合を固定する（#1475）。
//!
//! # 何を守るか
//!
//! `Win32JobUiDelegate`（`src/presentation/windows/job_ui_delegate.rs`）は**ワーカースレッドで
//! モーダルループを回す**意図的な例外（#1958）で、その module doc は安全である根拠を列挙して
//! いる。そのうちの 1 点「ジョブ由来のモーダルが 2 枚同時に出ることは無い」は、この型の門
//! （`modal_gate`）が `JobUiDelegate` の 2 メソッドを直列にすることで成り立つ。門が全経路を
//! 覆うのは、`JobContext::ui` を叩く型がどれも `Arc<dyn JobUiDelegate>` 越しに同じ
//! 1 インスタンスへ届くからで、doc はその型を名指しで 6 つ挙げている。ここではその集合を
//! 固定し、7 つ目が生えたら doc の一覧を揃えさせる。
//!
//! # 経緯（#1475 より前の前提）
//!
//! 起票時点の根拠は別だった——**当時の 4 型（`CopyJob` / `MoveJob` / `ExtractJob` /
//! `SyncApplyJob`）がどれも `lane()` を実装しない＝既定の
//! `JobLane::Exclusive`（当時は単一ワーカーの直列実行）である**こと。この検査はまずその前提を
//! 固定する形で入り（`documented_ctx_ui_users_do_not_implement_lane`）、Exclusive レーンが
//! キーの交わらないジョブを並走させるようになった時点で、排他の根拠が門へ移ったので
//! その 1 本を退役させた。**`lane()` の有無はもう安全性と無関係**で、縛り続けると
//! 「なぜこの 4 型だけレーンを変えてはいけないのか」という嘘の規則が残る。
//! 門そのものの振る舞いは `job_ui_delegate.rs` の
//! `a_second_job_modal_waits_for_the_first_to_close` が関門つきモックで固定している。
//!
//! # 縛りの形
//!
//! `src/` の製品コードを `syn` で辿り、`JobContext` 型の引数 `ctx` に対する `ctx.ui` の参照を
//! 拾って、それを囲む `impl` の Self 型を集める。
//!
//! 1. 集合が [`DOCUMENTED_USERS`] と**一致する**（増えても減っても赤）
//! 2. 拾えた件数の下限（陽性対照, #1411）——全ファイルが「対象外」に倒れても
//!    `assert!(offenders.is_empty())` は緑になるので、件数そのものも固定する
//!
//! # 走査器が見なければならないもの
//!
//! **inherent impl。** `SyncApplyJob` の `ctx.ui` は `impl FileJob for SyncApplyJob` の**外**の
//! `impl SyncApplyJob`（inherent）にある。`impl FileJob` のブロックだけを見る走査器は 4 件の
//! うちこれだけ取り逃がす（#1940 の「検査で縛った範囲は走査器が見えている範囲でしかない」と
//! 同じ形）。[`the_scanner_sees_inherent_impls`] がこの取りこぼしを固定する。
//!
//! `mod tests` は落として製品側だけを数える（#1980）。`syn` を使うのは
//! `tests/unsafe_send_sync_test.rs`（#2044）と同じ理由——`grep` は doc コメントの中の
//! `ctx.ui` まで数え、囲っている `impl` を知る術も無い。

mod common;
use common::{rel, rust_files};

use std::collections::BTreeSet;
use std::fs;
use syn::visit::Visit;

/// `JobContext::ui` を叩くと文書化されているジョブ型。`Win32JobUiDelegate` の module doc と
/// `docs/dev/architecture/job_queue_visibility.md`（前提 3）が同じ 6 つを挙げている
/// （5 つ目の `CreateLinksJob` は #1342。宛先の同名衝突をコピーと同じ `ConflictResolver` で捌く。
/// 6 つ目の `DiffFetchJob` は #1382。差分ツールへ渡す取得で暗号化書庫の鍵を尋ねる）。
const DOCUMENTED_USERS: [&str; 6] = [
    "CopyJob",
    "MoveJob",
    "ExtractJob",
    "SyncApplyJob",
    "CreateLinksJob",
    "DiffFetchJob",
];

/// ジョブのトレイト。陽性対照で「文書化された全型の impl が見えている」ことを数えるのに使う。
const JOB_TRAIT: &str = "FileJob";

/// 製品コードにある `ctx.ui` の参照の**件数**（陽性対照, #1411）。型の集合とは別に固定する。
///
/// 1 型 1 件ではない——`CopyJob` / `MoveJob` は `ConflictResolver`（上書き確認）と
/// `JobArchivePassword`（書庫から外へ運ぶときの鍵の調達先、#2187）の 2 件ずつ持ち、
/// `CopyJob` はさらにコピー後の検証（#1387）で出所の書庫を読み直すための `JobArchivePassword`
/// をもう 1 件持つ（計 3 件）。`ExtractJob` / `SyncApplyJob` / `CreateLinksJob` / `DiffFetchJob`
/// は 1 件ずつ。
const KNOWN_USE_COUNT: usize = 9;

/// `ctx.ui` の参照 1 件。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct UiUse {
    file: String,
    line: usize,
    /// 囲んでいる `impl` の Self 型。`impl` の外（自由関数）なら `<free fn 名前>`。
    owner: String,
    /// 囲んでいる `impl` が inherent impl か（trait impl でない）。
    inherent: bool,
}

/// `impl FileJob for <型>` 1 件。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct JobImpl {
    file: String,
    ty: String,
}

#[derive(Default)]
struct Scan {
    ui_uses: Vec<UiUse>,
    job_impls: Vec<JobImpl>,
}

/// 囲んでいる `impl` の情報。関数の入れ子（クロージャ・内部関数）を越えても変わらない。
#[derive(Clone)]
struct ImplFrame {
    self_ty: String,
    trait_name: Option<String>,
}

struct Visitor<'a> {
    file: &'a str,
    out: Scan,
    impls: Vec<ImplFrame>,
    /// いま辿っている関数のうち、`JobContext` 型で受けている引数名。関数の入れ子で積む。
    ctx_params: Vec<BTreeSet<String>>,
    /// 自由関数の名前（`impl` の外で `ctx.ui` に当たったときの所有者表示用）。
    free_fns: Vec<String>,
}

fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg")
            && a.meta
                .require_list()
                .is_ok_and(|l| l.tokens.to_string() == "test")
    })
}

/// 型が `JobContext`（参照・ライフタイム・ジェネリクス付きを含む）か。
fn is_job_context(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Reference(r) => is_job_context(&r.elem),
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "JobContext"),
        _ => false,
    }
}

/// 関数シグネチャから `JobContext` 型の引数名を集める。
fn job_context_params(sig: &syn::Signature) -> BTreeSet<String> {
    sig.inputs
        .iter()
        .filter_map(|arg| match arg {
            syn::FnArg::Typed(pat) if is_job_context(&pat.ty) => match &*pat.pat {
                syn::Pat::Ident(id) => Some(id.ident.to_string()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_else(|| "<型>".into()),
        _ => "<型>".into(),
    }
}

impl<'ast> Visit<'ast> for Visitor<'_> {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        // 製品側だけを数える（#1980）。
        if is_cfg_test(&node.attrs) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        let trait_name = node
            .trait_
            .as_ref()
            .and_then(|(path, _)| path.segments.last().map(|s| s.ident.to_string()));
        let self_ty = type_name(&node.self_ty);
        if trait_name.as_deref() == Some(JOB_TRAIT) {
            self.out.job_impls.push(JobImpl {
                file: self.file.to_string(),
                ty: self_ty.clone(),
            });
        }
        self.impls.push(ImplFrame {
            self_ty,
            trait_name,
        });
        syn::visit::visit_item_impl(self, node);
        self.impls.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.ctx_params.push(job_context_params(&node.sig));
        syn::visit::visit_impl_item_fn(self, node);
        self.ctx_params.pop();
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        self.ctx_params.push(job_context_params(&node.sig));
        self.free_fns.push(node.sig.ident.to_string());
        syn::visit::visit_item_fn(self, node);
        self.free_fns.pop();
        self.ctx_params.pop();
    }

    fn visit_expr_field(&mut self, node: &'ast syn::ExprField) {
        syn::visit::visit_expr_field(self, node);

        let syn::Member::Named(member) = &node.member else {
            return;
        };
        if member != "ui" {
            return;
        }
        let syn::Expr::Path(base) = &*node.base else {
            return;
        };
        let Some(base_ident) = base.path.get_ident().map(|i| i.to_string()) else {
            return;
        };
        // 一番内側の関数のシグネチャから見える `JobContext` 引数だけを数える。クロージャは
        // 関数の中にあるので、囲む関数の引数がそのまま見える。
        let in_scope = self
            .ctx_params
            .iter()
            .rev()
            .any(|params| params.contains(&base_ident));
        if !in_scope {
            return;
        }
        let (owner, inherent) = match self.impls.last() {
            Some(frame) => (frame.self_ty.clone(), frame.trait_name.is_none()),
            None => (
                format!(
                    "<free fn {}>",
                    self.free_fns.last().cloned().unwrap_or_default()
                ),
                false,
            ),
        };
        self.out.ui_uses.push(UiUse {
            file: self.file.to_string(),
            line: member.span().start().line,
            owner,
            inherent,
        });
    }
}

fn scan_source(file: &str, src: &str) -> Scan {
    let ast =
        syn::parse_file(src).unwrap_or_else(|e| panic!("{file} を Rust として解析できない: {e}"));
    let mut visitor = Visitor {
        file,
        out: Scan::default(),
        impls: Vec::new(),
        ctx_params: Vec::new(),
        free_fns: Vec::new(),
    };
    visitor.visit_file(&ast);
    visitor.out
}

fn scan_repo() -> Scan {
    let mut out = Scan::default();
    let mut scanned = 0usize;
    for path in rust_files() {
        let r = rel(&path);
        if !r.starts_with("src/") {
            continue;
        }
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        // `JobContext` を綴らないファイルに `ctx.ui` も `impl FileJob` も無い（必要条件）。
        if !src.contains("JobContext") && !src.contains(JOB_TRAIT) {
            continue;
        }
        scanned += 1;
        let part = scan_source(&r, &src);
        out.ui_uses.extend(part.ui_uses);
        out.job_impls.extend(part.job_impls);
    }
    assert!(
        scanned >= 2,
        "走査対象が {scanned} ファイルしかない。`jobs.rs` と `job_manager.rs` だけでも 2 つある"
    );
    out.ui_uses.sort();
    out.job_impls.sort();
    out
}

#[test]
fn ctx_ui_users_are_exactly_the_documented_ones() {
    let scan = scan_repo();
    let found: BTreeSet<String> = scan.ui_uses.iter().map(|u| u.owner.clone()).collect();
    let documented: BTreeSet<String> = DOCUMENTED_USERS.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        found,
        documented,
        "`JobContext::ui` を叩く型の集合が `Win32JobUiDelegate` の module doc と食い違う。\n\
         実測:\n{}\n\
         増やしたなら doc（job_ui_delegate.rs / job_queue_visibility.md）とこの一覧を揃える。",
        scan.ui_uses
            .iter()
            .map(|u| format!(
                "  {}:{} {}{}",
                u.file,
                u.line,
                u.owner,
                if u.inherent {
                    "（inherent impl）"
                } else {
                    ""
                }
            ))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// 陽性対照。走査が空振りしていれば上の 2 本は「対象外」で緑になりうる。
#[test]
fn the_scan_finds_the_known_uses() {
    let scan = scan_repo();
    assert_eq!(
        scan.ui_uses.len(),
        KNOWN_USE_COUNT,
        "`ctx.ui` の参照は {KNOWN_USE_COUNT} 件のはず: {:?}",
        scan.ui_uses
    );
    // 参照は `jobs.rs` と、ジョブを別ファイルに切り出した `diff_fetch.rs`（#1382）にだけある。
    // それ以外の場所で拾えたなら、走査器がジョブ以外を見ている。
    assert!(
        scan.ui_uses.iter().all(|u| matches!(
            u.file.as_str(),
            "src/application/job_manager/jobs.rs" | "src/application/job_manager/diff_fetch.rs"
        )),
        "参照は `jobs.rs` と `diff_fetch.rs` にだけあるはず: {:?}",
        scan.ui_uses
    );
    assert_eq!(
        scan.ui_uses
            .iter()
            .filter(|u| u.file == "src/application/job_manager/diff_fetch.rs")
            .count(),
        1,
        "`DiffFetchJob` の参照（鍵の調達先）は 1 件のはず: {:?}",
        scan.ui_uses
    );
    // `SyncApplyJob` の参照は inherent impl にある。ここが trait impl 扱いで拾われている
    // なら走査器が別の場所を見ている。
    let sync = scan
        .ui_uses
        .iter()
        .find(|u| u.owner == "SyncApplyJob")
        .expect("SyncApplyJob の参照");
    assert!(
        sync.inherent,
        "SyncApplyJob の `ctx.ui` は inherent impl の中にある"
    );
    // 文書化された全型の `impl FileJob` が見えていることも固定する（集合の一致は `ctx.ui` の側だけで
    // 決まるので、impl の走査が空振りしても気付けない）。
    for ty in DOCUMENTED_USERS {
        assert!(
            scan.job_impls.iter().any(|i| i.ty == ty),
            "`impl {JOB_TRAIT} for {ty}` が見つからない: {:?}",
            scan.job_impls
        );
    }
}

/// 走査器の固定: inherent impl・trait impl・自由関数・クロージャ越し・`mod tests` の落とし・
/// `JobContext` 以外の `.ui`。
#[test]
fn the_scanner_sees_inherent_impls() {
    let src = r#"
        struct A; struct B; struct C;
        impl FileJob for A {
            fn execute(&self, ctx: &JobContext) -> R { helper(ctx.ui) }
            fn lane(&self) -> JobLane { JobLane::Concurrent }
        }
        impl B {
            fn inner(&self, ctx: &JobContext<'_>) { let f = || use_it(ctx.ui); f() }
        }
        impl FileJob for B {
            fn execute(&self, ctx: &JobContext) -> R { self.inner(ctx) }
        }
        impl FileJob for C {
            // `state` は JobContext ではないので数えない。
            fn execute(&self, ctx: &JobContext, state: &State) -> R { state.ui.beep() }
        }
        fn free(ctx: &JobContext) { touch(ctx.ui) }
        #[cfg(test)]
        mod tests {
            impl FileJob for Hidden { fn execute(&self, ctx: &JobContext) -> R { ctx.ui } }
        }
    "#;
    let scan = scan_source("fixture.rs", src);
    let owners: Vec<(String, bool)> = scan
        .ui_uses
        .iter()
        .map(|u| (u.owner.clone(), u.inherent))
        .collect();
    assert_eq!(
        owners,
        vec![
            ("A".to_string(), false),
            ("B".to_string(), true),
            ("<free fn free>".to_string(), false),
        ]
    );
    let impls: Vec<String> = scan.job_impls.iter().map(|i| i.ty.clone()).collect();
    assert_eq!(
        impls,
        vec!["A".to_string(), "B".to_string(), "C".to_string()]
    );
}
