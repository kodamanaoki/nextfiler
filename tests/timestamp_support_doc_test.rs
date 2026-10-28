//! `timestamp_change_support()` の宣言と、それを文章で写した文書の一覧が一致することを
//! 縛る（#1862）。
//!
//! この一覧は **2 回続けて取り残された**。#1828 が SFTP / FTP を `ModifiedOnly` へ、#1847 が
//! Box を `ModifiedOnly` へ上げたのに、散在していた写しはどちらも古いままで、
//! `docs/user/configuration.md` に至っては「Box・SFTP・FTP は日時の変更に対応していない」と
//! **実装と逆のこと**を書き続けていた。利用者が「日時が失われる」と読んで回避策を取る向きの
//! 誤りなので、綴りを直すだけでなく機械で押さえる。
//!
//! # 何と何を突き合わせるか
//!
//! - **実測側**は `impl WritableFileSystem / CloudProvider / ConnectionProvider` の
//!   `timestamp_change_support` そのもの。override が無ければ**そのトレイトの既定**で、
//!   その既定も同じ AST から読む（`None` と決め打ちにしない。PR#1866 レビュー P2）。
//! - **文書側**は 2 つだけ:
//!   - `docs/dev/specs/ui/dialogs/properties.md` の §4.3 の表（開発者向けの唯一の一覧）
//!   - `docs/user/configuration.md` の「日時の変更に対応している / していない場所（…）」
//!     （利用者向けは FS 名が要るので、リンクへ寄せられない）
//!
//! ほかの節・ほかの文書は §4.3 へリンクするだけにしてある。**写しを増やさないこと自体が
//! 直しの一部**で、このテストはその 2 つが宣言からずれないことを見る。
//!
//! # なぜ実インスタンスを作らないか
//!
//! 宣言はコンパイル時定数ではなくインスタンスメソッドだが、値を得るために FS を組み立てると
//! S3 は mockito、SFTP は tokio ランタイムが要る一方で、**「新しい FS が足された」を捕まえ
//! られない**——構築する型の一覧が手書きになり、それこそが取り残される。`syn` で `impl` を
//! 辿れば列挙も値も同じ経路で得られる。`//` コメントはトークンではないので、本文に書かれた
//! 別バリアントの名前を拾う心配も無い（#1763 が同じ理由で `syn` を使っている）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use syn::visit::Visit;

const SRC_DIR: &str = "src";
const DEV_DOC: &str = "docs/dev/specs/ui/dialogs/properties.md";
const USER_DOC: &str = "docs/user/configuration.md";

/// 宣言を持ちうるトレイト。FS 本体（`WritableFileSystem`）と、共通層が素通しする先の
/// provider 2 種。
const TRAITS: [&str; 3] = ["WritableFileSystem", "CloudProvider", "ConnectionProvider"];

/// 宣言のフック名。
const HOOK: &str = "timestamp_change_support";

/// §4.3 の表がある見出し。
const DEV_DOC_HEADING: &str = "### 4.3 FileSystem 側の対応（能力照会）";

/// 利用者向けの 2 つの列挙。`(` の直後から `)` までを名前の並びとして読む。
const USER_DOC_ANCHORS: [(&str, bool); 2] = [
    ("locations that support changing timestamps (", true),
    ("locations that do not support changing timestamps (", false),
];

/// 文書に出る FS 名 → その宣言を持つ型。
///
/// 1 つの型が複数の名前で呼ばれる（`FTP` / `FTPS`、開発者向けの `ローカル` と
/// 利用者向けの `this PC`、`S3` と `Amazon S3`）。OneDrive と SharePoint は
/// どちらも `GraphFileSystem` の宣言で決まる——Graph 双子は provider 側にフックを持たない。
const NAMES: [(&str, &str); 19] = [
    ("ローカル", "LocalFileSystem"),
    ("this PC", "LocalFileSystem"),
    ("Google Drive", "GoogleDriveProvider"),
    ("Box", "BoxProvider"),
    ("pCloud", "PCloudProvider"),
    ("SFTP", "SftpProvider"),
    ("FTP", "FtpProvider"),
    ("FTPS", "FtpProvider"),
    ("OneDrive", "GraphFileSystem"),
    ("SharePoint", "GraphFileSystem"),
    ("Dropbox", "DropboxProvider"),
    ("WebDAV", "WebDavFileSystem"),
    ("S3", "S3FileSystem"),
    ("Amazon S3", "S3FileSystem"),
    ("Seafile", "SeafileFileSystem"),
    ("MEGA", "MegaFileSystem"),
    ("WPD", "WpdProvider"),
    ("ZIP 書庫の中", "ArchiveFileSystem"),
    ("inside a ZIP archive", "ArchiveFileSystem"),
];

/// 自分では宣言せず provider へ素通しする共通層。文書の一覧には出ない（利用者から見て
/// 「SFTP」であって「ConnectionFileSystem」ではない）。
const DELEGATING: [&str; 2] = ["ConnectionFileSystem", "RestCloudFileSystem"];

/// テスト用の作り物。実在の FS ではないので文書の一覧には出ない。
///
/// **黙って捨てずここへ書かせる**のは、新しい FS が足されたときに
/// [`every_declaring_impl_is_accounted_for`] を落とすため。作り物なら 1 行足せば済み、
/// 実 FS なら文書と表の更新を迫られる。
const TEST_DOUBLES: [&str; 16] = [
    "ActualDestFs",
    "BusyDeviceFs",
    "FaultyLocalFs",
    "GdMockFs",
    "HandleMockFs",
    "KeyStub",
    "LateFinalizingFs",
    "MockConnectionProvider",
    "MockFileSystem",
    "NoNativeFs",
    "OdMockFs",
    "PartialFailureFs",
    "RecordingAclFs",
    "ReproducingFs",
    "ServerCopyFs",
    "SpMockFs",
];

/// `TimestampSupport` のバリアント。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Support {
    None,
    ModifiedOnly,
    All,
}

impl Support {
    fn parse(ident: &str) -> Option<Self> {
        match ident {
            "None" => Some(Self::None),
            "ModifiedOnly" => Some(Self::ModifiedOnly),
            "All" => Some(Self::All),
            _ => None,
        }
    }

    fn spelling(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::ModifiedOnly => "ModifiedOnly",
            Self::All => "All",
        }
    }
}

// ---------------------------------------------------------------------------
// 1. 開発者向けの表（§4.3）が宣言と一致する
// ---------------------------------------------------------------------------

#[test]
fn the_dev_doc_table_matches_the_declarations() {
    let measured = production_declarations();
    let table = parse_dev_doc_table();

    let mut mismatches = Vec::new();
    for (name, declared) in &table {
        let ty = type_for_name(name);
        let Some(actual) = measured.get(ty) else {
            mismatches.push(format!(
                "{name}（{ty}）… 表に載っているが、その型の宣言が `{SRC_DIR}` に見つからない"
            ));
            continue;
        };
        if actual != declared {
            mismatches.push(format!(
                "{name}（{ty}）… 表は `{}`、実装は `{}`",
                declared.spelling(),
                actual.spelling()
            ));
        }
    }

    // 表が **全部** の FS を載せていること。載せ忘れは「非対応だと読める」側へ倒れる。
    let covered: BTreeSet<&str> = table.keys().map(|n| type_for_name(n)).collect();
    let all: BTreeSet<&str> = measured.keys().copied().collect();
    for missing in all.difference(&covered) {
        mismatches.push(format!("{missing} … 宣言はあるのに §4.3 の表に行が無い"));
    }

    assert!(
        mismatches.is_empty(),
        "{DEV_DOC} の §4.3 の表が `{HOOK}()` の宣言とずれている（#1862）。\n\
         この表が文書側の唯一の一覧なので、宣言を変えたらここも直すこと。\n{}",
        mismatches.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 2. 利用者向けの列挙が宣言と一致する
// ---------------------------------------------------------------------------

#[test]
fn the_user_doc_lists_match_the_declarations() {
    let measured = production_declarations();
    let text = read_repo_file(USER_DOC);

    let mut problems = Vec::new();
    for (anchor, supported) in USER_DOC_ANCHORS {
        for name in parse_parenthesized_names(&text, anchor) {
            let ty = type_for_name(&name);
            let Some(actual) = measured.get(ty) else {
                problems.push(format!("{name}（{ty}）… 宣言が `{SRC_DIR}` に見つからない"));
                continue;
            };
            let actually_supported = *actual != Support::None;
            if actually_supported != supported {
                problems.push(format!(
                    "{name}（{ty}）… 文書は「{}」側に載せているが、宣言は `{}`",
                    if supported {
                        "対応している"
                    } else {
                        "対応していない"
                    },
                    actual.spelling()
                ));
            }
        }
    }

    assert!(
        problems.is_empty(),
        "{USER_DOC} の「日時の変更に対応している / していない場所」が `{HOOK}()` の宣言と\
         ずれている（#1862）。\n\
         **誤りの向きが悪い**——対応している場所を「対応していない」と書くと、利用者は日時が\
         失われると読んで回避策を取る。\n{}",
        problems.join("\n")
    );
}

/// 利用者向けの 2 つの列挙が、合わせて全 FS を漏れなく 1 度ずつ挙げていること。
///
/// 片方だけ直して片方に古い名前が残ると、同じ名前が両側に出る。値の一致（上のテスト）は
/// それを検出しない——どちらか一方は正しいため。
#[test]
fn the_user_doc_lists_cover_every_filesystem_exactly_once() {
    let measured = production_declarations();
    let text = read_repo_file(USER_DOC);

    let mut names: Vec<String> = Vec::new();
    for (anchor, _) in USER_DOC_ANCHORS {
        names.extend(parse_parenthesized_names(&text, anchor));
    }

    let unique_names: BTreeSet<&String> = names.iter().collect();
    assert_eq!(
        names.len(),
        unique_names.len(),
        "{USER_DOC} が同じ名前を 2 度挙げている（対応する側と対応しない側の両方に残っている）: {names:?}"
    );

    // 型で覆いを見る。OneDrive と SharePoint は同じ `GraphFileSystem` の宣言で決まるので、
    // 名前の数と型の数は一致しない。
    let covered: BTreeSet<&str> = names.iter().map(|n| type_for_name(n)).collect();
    let all: BTreeSet<&str> = measured.keys().copied().collect();
    assert_eq!(
        covered, all,
        "{USER_DOC} の 2 つの列挙が全 FS を覆っていない（#1862）"
    );
}

// ---------------------------------------------------------------------------
// 3. 見つけた実装がすべて分類されている
// ---------------------------------------------------------------------------

#[test]
fn every_declaring_impl_is_accounted_for() {
    let found = scan_sources().declarations;
    assert!(
        !found.is_empty(),
        "`impl` が 1 つも見つからない。走査の起点かトレイト名（{TRAITS:?}）が実装とずれている"
    );

    let discovered: BTreeSet<&str> = found.keys().map(|s| s.as_str()).collect();
    let mut classified: BTreeSet<&str> = NAMES.iter().map(|(_, ty)| *ty).collect();
    classified.extend(DELEGATING);
    classified.extend(TEST_DOUBLES);

    let unknown: Vec<&&str> = discovered.difference(&classified).collect();
    assert!(
        unknown.is_empty(),
        "分類されていない `{HOOK}()` の実装がある（#1862）: {unknown:?}\n\
         実在の FS なら `NAMES` へ足し、{DEV_DOC} の §4.3 の表と {USER_DOC} の列挙にも\
         行を足すこと。テスト用の作り物なら `TEST_DOUBLES` へ足す。"
    );

    let stale: Vec<&&str> = classified.difference(&discovered).collect();
    assert!(
        stale.is_empty(),
        "分類表に、もう存在しない型が残っている（#1862）: {stale:?}\n\
         `NAMES` / `DELEGATING` / `TEST_DOUBLES` から落とすこと。"
    );

    // 素通し側が本当に素通しであること。ここが値を宣言し始めたら、FS 名と宣言の対応が
    // provider 単位でなくなる（`ConnectionFileSystem` が SFTP と FTP をまとめて上書きする）。
    for ty in DELEGATING {
        assert_eq!(
            found.get(ty),
            Some(&Declaration::Delegates),
            "{ty} は provider へ素通しするはずが、自分で宣言している（#1828 の規約）"
        );
    }
}

// ---------------------------------------------------------------------------
// 4. 解析器が書き方の揺れを落とさない
// ---------------------------------------------------------------------------

/// `impl` ヘッダーの書き方と、宣言本体の 3 形（リテラル / 素通し / override 無し）を
/// 見本で直に測る（#1763 の PR#1767 レビュー P2 と同じ趣旨）。
///
/// 実ツリーに今その形が無くても、次に足された 1 件を落とさないためにここで固定する。
#[test]
fn the_parser_handles_every_shape() {
    const SAMPLE: &str = r#"
        pub trait WritableFileSystem: Send + Sync {
            fn timestamp_change_support(&self) -> TimestampSupport {
                TimestampSupport::None
            }
        }

        // 既定を持たない対象トレイトは既定表に載らない。
        pub trait ConnectionProvider: Send + Sync {
            fn timestamp_change_support(&self) -> TimestampSupport;
        }

        // 対象外のトレイトの既定は拾わない。
        pub trait GraphProvider: Send + Sync {
            fn timestamp_change_support(&self) -> TimestampSupport {
                TimestampSupport::All
            }
        }

        impl WritableFileSystem for Literal {
            fn timestamp_change_support(&self) -> TimestampSupport {
                // 本文のコメントに TimestampSupport::All と書いてもトークンではない。
                TimestampSupport::ModifiedOnly
            }
        }

        impl crate::domain::file_system::WritableFileSystem for Qualified {
            fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
                crate::domain::file_system::TimestampSupport::All
            }
        }

        impl<P: CloudProvider> WritableFileSystem for Wrapper<P> {
            fn timestamp_change_support(&self) -> TimestampSupport {
                self.provider.timestamp_change_support()
            }
        }

        impl<P>
            ConnectionProvider for Broken<P>
        where
            P: Send + Sync,
        {
            fn name_equivalence(&self) -> NameEquivalence { NameEquivalence::Exact }
        }

        // 対象外のトレイト。
        impl GraphProvider for Unrelated {
            fn timestamp_change_support(&self) -> TimestampSupport { TimestampSupport::All }
        }
    "#;

    let found = parse_file(SAMPLE, Path::new("<sample>"));

    assert_eq!(
        found.impls,
        vec![
            (
                "Literal".to_string(),
                Declaration::Declared(Support::ModifiedOnly)
            ),
            ("Qualified".to_string(), Declaration::Declared(Support::All)),
            ("Wrapper".to_string(), Declaration::Delegates),
            (
                "Broken".to_string(),
                Declaration::Inherited("ConnectionProvider")
            ),
        ],
        "1 行・パス修飾・ジェネリック・複数行ヘッダーの 4 形と、宣言本体の 3 形すべてを拾うこと"
    );
    assert_eq!(
        found.defaults,
        vec![("WritableFileSystem", Support::None)],
        "対象トレイトの既定だけを、本体が書いている値のまま拾うこと\
         （必須メソッドは載せない・対象外のトレイトは見ない）"
    );
}

/// 同じ型に対象トレイトの実装が複数あるとき（FS 本体は既定のまま、provider が値を持つ形）は
/// **値を言っているほうを採る**。順序に依らないこと。
#[test]
fn a_declaration_wins_over_an_inherited_default() {
    let defaults = BTreeMap::from([("WritableFileSystem", Support::None)]);
    let inherited = (
        "X".to_string(),
        Declaration::Inherited("WritableFileSystem"),
        PathBuf::from("a.rs"),
    );
    let declared = (
        "X".to_string(),
        Declaration::Declared(Support::All),
        PathBuf::from("b.rs"),
    );
    let expected = BTreeMap::from([("X".to_string(), Declaration::Declared(Support::All))]);

    assert_eq!(
        merge_declarations(vec![inherited.clone(), declared.clone()], &defaults),
        expected
    );
    assert_eq!(
        merge_declarations(vec![declared, inherited], &defaults),
        expected
    );
}

/// 既定は **`None` と決め打ちにせず、そのトレイトが実際に書いている値**を採る（レビュー P2）。
///
/// 決め打ちだと、トレイトの既定が `ModifiedOnly` などへ変わった日に、override を持たない FS が
/// `None` と測られ続け、文書が古いまま全テストが通る。
#[test]
fn an_inherited_declaration_takes_the_traits_default() {
    let defaults = BTreeMap::from([
        ("CloudProvider", Support::ModifiedOnly),
        ("WritableFileSystem", Support::None),
    ]);
    assert_eq!(
        Declaration::Inherited("CloudProvider").resolve(&defaults),
        Some(Support::ModifiedOnly)
    );
    assert_eq!(
        Declaration::Inherited("WritableFileSystem").resolve(&defaults),
        Some(Support::None)
    );
}

/// **食い違いは黙って畳まない。** 型名はジェネリック引数を落とした裸の識別子なので、別々の
/// モジュールに同じ名前の型があれば同じ鍵に集まる。片方を先勝ちで捨てると、このテストが
/// 見ている値がファイルの走査順で決まってしまう——「黙って通る」を作らないためのテストで
/// 黙って落とすことになる。
#[test]
#[should_panic(expected = "2 か所で別々のことを言っている")]
fn two_types_with_the_same_name_are_not_folded_silently() {
    merge_declarations(
        vec![
            (
                "X".to_string(),
                Declaration::Declared(Support::All),
                PathBuf::from("a.rs"),
            ),
            (
                "X".to_string(),
                Declaration::Declared(Support::None),
                PathBuf::from("b.rs"),
            ),
        ],
        &BTreeMap::new(),
    );
}

// ---------------------------------------------------------------------------
// 実測側（`src/` の AST）
// ---------------------------------------------------------------------------

/// 1 つの `impl` が `timestamp_change_support` について言っていること。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Declaration {
    /// バリアントを直に返す。
    Declared(Support),
    /// フックは持つが、値は別の型（provider）から来る。
    Delegates,
    /// override 無し。値は**そのトレイトの既定**で決まる（値は持たず、トレイト名だけ持つ）。
    ///
    /// **既定を `None` と決め打ちにしない**（PR#1866 レビュー P2）。決め打ちだと、
    /// トレイトの既定が将来 `ModifiedOnly` などへ変わったときに、override を持たない FS が
    /// `None` と測られ続け、文書が古いまま全テストが通る——このテストが塞ぐつもりの穴が
    /// そのまま開く。既定も同じ AST から読む。
    Inherited(&'static str),
}

impl Declaration {
    /// 既定表を当てて実効値にする。素通し（`Delegates`）は値を持たないので `None`。
    fn resolve(self, defaults: &BTreeMap<&'static str, Support>) -> Option<Support> {
        match self {
            Self::Declared(s) => Some(s),
            Self::Inherited(tr) => Some(
                *defaults
                    .get(tr)
                    .unwrap_or_else(|| panic!("トレイト `{tr}` の既定が読めていない")),
            ),
            Self::Delegates => None,
        }
    }
}

/// 作り物と素通し層を除いた、FS ごとの実効値。
fn production_declarations() -> BTreeMap<&'static str, Support> {
    let scan = scan_sources();
    let mut out = BTreeMap::new();
    for (_, ty) in NAMES {
        if out.contains_key(ty) {
            continue;
        }
        let declaration = *scan.declarations.get(ty).unwrap_or_else(|| {
            panic!("{ty} の `impl` が `{SRC_DIR}` に見つからない。型名が変わった可能性がある")
        });
        let support = declaration.resolve(&scan.defaults).unwrap_or_else(|| {
            panic!(
                "{ty} は文書の一覧に載る FS なのに、値を別の型へ委ねている。\
                 `NAMES` の写し先を宣言を持つ型へ直すこと"
            )
        });
        out.insert(ty, support);
    }
    out
}

fn type_for_name(name: &str) -> &'static str {
    NAMES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, ty)| *ty)
        .unwrap_or_else(|| {
            panic!(
                "文書に載っている「{name}」に対応する型が `NAMES` に無い（#1862）。\
                 名前を変えたなら `NAMES` も直すこと"
            )
        })
}

/// `src/` を 1 回だけ舐めて得た実測値。
struct Scan {
    /// 型名 → 宣言。
    declarations: BTreeMap<String, Declaration>,
    /// トレイト名 → そのトレイトの既定値。
    defaults: BTreeMap<&'static str, Support>,
}

/// 対象トレイトの `impl` と、トレイト自身の既定を集める。
///
/// 同じ型に対象トレイトの実装が複数あるとき（FS 本体と provider の両方など）は
/// **値を言っているほうを採る**。
///
/// **食い違いは黙って畳まない。** 型名はジェネリック引数を落とした裸の識別子なので、別々の
/// モジュールに同じ名前の型があれば同じ鍵に集まる。片方を先勝ちで捨てると、このテストが
/// 見ている値がファイルの走査順で決まってしまう——「黙って通る」を作らないためのテストで
/// 黙って落とすことになる。
fn scan_sources() -> Scan {
    let mut entries = Vec::new();
    let mut defaults: BTreeMap<&'static str, (Support, PathBuf)> = BTreeMap::new();
    for file in rust_sources(&repo_root().join(SRC_DIR)) {
        let text = fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", file.display()));
        let parsed = parse_file(&text, &file);
        for (ty, declaration) in parsed.impls {
            entries.push((ty, declaration, file.clone()));
        }
        for (tr, support) in parsed.defaults {
            if let Some((previous, previous_file)) = defaults.get(tr) {
                panic!(
                    "トレイト `{tr}` の既定が 2 か所にある: {} は `{previous:?}`、{} は `{support:?}`",
                    previous_file.display(),
                    file.display()
                );
            }
            defaults.insert(tr, (support, file.clone()));
        }
    }

    // 3 つとも既定を持つこと。既定が消える（＝必須メソッドになる）と `Inherited` は
    // 起きえないが、読めなかっただけの場合と区別が付かないのでここで落とす。
    let missing: Vec<&str> = TRAITS
        .iter()
        .copied()
        .filter(|t| !defaults.contains_key(t))
        .collect();
    assert!(
        missing.is_empty(),
        "トレイトの既定 `{HOOK}` が読めない: {missing:?}。\
         必須メソッドへ変わったのなら、`Declaration::Inherited` の扱いも見直すこと"
    );

    let defaults: BTreeMap<&'static str, Support> =
        defaults.into_iter().map(|(t, (s, _))| (t, s)).collect();
    Scan {
        declarations: merge_declarations(entries, &defaults),
        defaults,
    }
}

/// 型ごとの宣言を 1 つへ畳む。
fn merge_declarations(
    entries: Vec<(String, Declaration, PathBuf)>,
    defaults: &BTreeMap<&'static str, Support>,
) -> BTreeMap<String, Declaration> {
    /// 自分で何か言っているか（`Inherited` は「言っていない」）。
    fn is_explicit(d: &Declaration) -> bool {
        !matches!(d, Declaration::Inherited(_))
    }

    let mut out: BTreeMap<String, (Declaration, PathBuf)> = BTreeMap::new();
    for (ty, declaration, file) in entries {
        let Some((previous, previous_file)) = out.get(&ty) else {
            out.insert(ty, (declaration, file));
            continue;
        };
        match (is_explicit(previous), is_explicit(&declaration)) {
            // 「言っていない」側は、値を持つ記録を上書きしない。
            (true, false) => {}
            (false, true) => {
                out.insert(ty, (declaration, file));
            }
            // 同じ格どうし。**既定まで解いた値**で突き合わせる——`Inherited` は持っている
            // トレイト名が違っても、既定が同じなら同じことを言っている。
            _ if previous.resolve(defaults) == declaration.resolve(defaults) => {}
            _ => panic!(
                "{ty} の `{HOOK}` が 2 か所で別々のことを言っている: \
                 {} は `{previous:?}`、{} は `{declaration:?}`。\
                 同名の別の型なら、どちらを見るのかこのテストからは決められない",
                previous_file.display(),
                file.display()
            ),
        }
    }
    out.into_iter().map(|(ty, (d, _))| (ty, d)).collect()
}

/// 1 ファイル分の走査結果。
#[derive(Debug, Default, PartialEq, Eq)]
struct FileScan {
    /// 対象トレイトの `impl`。同じ型の複数の実装をそのまま並べて返し、畳むのは
    /// [`merge_declarations`] の仕事にする（食い違いの検出をそこ 1 か所へ集めるため）。
    impls: Vec<(String, Declaration)>,
    /// 対象トレイト自身が持つ既定値。
    defaults: Vec<(&'static str, Support)>,
}

/// **構文エラーは黙って飛ばさない。** 読めないファイルを skip すると、そこに入った FS が
/// 検査対象から消えたまま緑になる。
fn parse_file(text: &str, file: &Path) -> FileScan {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} を Rust として解析できない: {e}", file.display()));
    let mut visitor = ImplVisitor {
        found: FileScan::default(),
        file: file.to_path_buf(),
    };
    visitor.visit_file(&ast);
    visitor.found
}

struct ImplVisitor {
    found: FileScan,
    file: PathBuf,
}

impl ImplVisitor {
    /// `fn timestamp_change_support` の本体から、返しているバリアントを 1 つだけ採る。
    ///
    /// 分岐する宣言（バリアントが 2 つ以上）は文書の 1 行へ写せないので、**推測せず落とす**。
    fn support_in(&self, block: &syn::Block, ty: &str) -> Option<Support> {
        let mut variants = VariantVisitor { found: Vec::new() };
        variants.visit_block(block);
        match variants.found.as_slice() {
            [] => None,
            [one] => Some(*one),
            many => panic!(
                "{}: {ty} の `{HOOK}` が {} 個のバリアントを返している（{many:?}）。\
                 分岐する宣言は文書の 1 行へ写せないので、推測せず落とす",
                self.file.display(),
                many.len()
            ),
        }
    }
}

impl<'ast> Visit<'ast> for ImplVisitor {
    /// トレイト自身の既定（`fn timestamp_change_support(&self) -> … { … }` の本体）。
    fn visit_item_trait(&mut self, node: &'ast syn::ItemTrait) {
        syn::visit::visit_item_trait(self, node);

        let Some(name) = TRAITS.iter().copied().find(|t| node.ident == t) else {
            return;
        };
        let default = node.items.iter().find_map(|item| match item {
            syn::TraitItem::Fn(f) if f.sig.ident == HOOK => f.default.as_ref(),
            _ => None,
        });
        // 既定を持たない（必須メソッド）なら記録しない。`scan_sources` が 3 つ揃うかを見る。
        if let Some(block) = default
            && let Some(support) = self.support_in(block, name)
        {
            self.found.defaults.push((name, support));
        }
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        // ネストした `mod` / 関数内の `impl` も辿るので、先に既定の巡回を回す。
        syn::visit::visit_item_impl(self, node);

        let (Some((path, _)), None) = (&node.trait_, &node.modifiers.polarity) else {
            return;
        };
        let Some(trait_name) = path
            .segments
            .last()
            .and_then(|seg| TRAITS.iter().copied().find(|t| seg.ident == t))
        else {
            return;
        };

        let hook = node.items.iter().find_map(|item| match item {
            syn::ImplItem::Fn(f) if f.sig.ident == HOOK => Some(f),
            _ => None,
        });
        let ty = type_name(&node.self_ty);
        let declaration = match hook {
            // override 無し。値はそのトレイトの既定で決まるので、どのトレイトかを覚えておく。
            None => Declaration::Inherited(trait_name),
            Some(f) => match self.support_in(&f.block, &ty) {
                None => Declaration::Delegates,
                Some(one) => Declaration::Declared(one),
            },
        };
        self.found.impls.push((ty, declaration));
    }
}

/// 本体に現れる `TimestampSupport::<バリアント>` を集める。
struct VariantVisitor {
    found: Vec<Support>,
}

impl<'ast> Visit<'ast> for VariantVisitor {
    fn visit_path(&mut self, node: &'ast syn::Path) {
        syn::visit::visit_path(self, node);

        let mut segments = node.segments.iter().rev();
        let Some(last) = segments.next() else {
            return;
        };
        if !segments
            .next()
            .is_some_and(|s| s.ident == "TimestampSupport")
        {
            return;
        }
        if let Some(support) = Support::parse(&last.ident.to_string()) {
            self.found.push(support);
        }
    }
}

/// 実装対象の型名。ジェネリック引数は落として末尾の識別子だけにする。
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

fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} を読めない: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリ項目").path();
        if path.is_dir() {
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// 文書側
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()))
}

/// §4.3 の表を「FS 名 → 宣言」へ落とす。1 行が複数の FS を並べる行（非対応の行）は
/// 名前ごとに分ける。
fn parse_dev_doc_table() -> BTreeMap<String, Support> {
    let text = read_repo_file(DEV_DOC);
    let mut lines = text.lines();
    let found = lines.any(|l| l.trim() == DEV_DOC_HEADING);
    assert!(
        found,
        "{DEV_DOC} に見出し「{DEV_DOC_HEADING}」が無い。表を移したならこのテストの定数も直すこと"
    );

    let mut out = BTreeMap::new();
    let mut rows = 0;
    let mut in_table = false;
    for line in lines {
        let line = line.trim();
        if line.starts_with('|') {
            in_table = true;
        } else if in_table {
            break;
        } else {
            continue;
        }

        let cells = split_table_row(line);
        assert_eq!(cells.len(), 3, "{DEV_DOC}: 想定と違う列数の行: {line}");
        if cells[0] == "ファイルシステム" || cells[0].starts_with("---") {
            continue;
        }
        rows += 1;

        let support = parse_backticked_support(&cells[1], line);
        for name in cells[0].split(" / ") {
            let previous = out.insert(name.trim().to_string(), support);
            assert!(
                previous.is_none(),
                "{DEV_DOC}: 「{name}」が表に 2 度出ている"
            );
        }
    }

    assert!(
        rows >= 2,
        "{DEV_DOC}: §4.3 の表が {rows} 行しか読めていない。見出しの直後に表が無い"
    );
    out
}

/// Markdown の表の 1 行をセルへ割る。
///
/// **`\|` は区切りではない。** セル内のコード（`` `PUT /files\|folders/{id}` ``）が
/// この形で `|` を含むため、素朴に `split('|')` すると列がずれる——実際、Box の行を足した
/// 直後にこの解析が落ちて分かった。
fn split_table_row(line: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut escaped = false;
    for c in line.trim().trim_matches('|').chars() {
        if escaped {
            cells.last_mut().expect("常に 1 つはある").push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '|' {
            cells.push(String::new());
        } else {
            cells.last_mut().expect("常に 1 つはある").push(c);
        }
    }
    cells.iter().map(|c| c.trim().to_string()).collect()
}

/// `` `ModifiedOnly`（更新日時のみ） `` のような綴りから、最初のバッククォートの中身を採る。
fn parse_backticked_support(cell: &str, line: &str) -> Support {
    let mut parts = cell.split('`');
    let _before = parts.next();
    let token = parts
        .next()
        .unwrap_or_else(|| panic!("{DEV_DOC}: 宣言がバッククォートで括られていない行: {line}"));
    Support::parse(token).unwrap_or_else(|| {
        panic!("{DEV_DOC}: `{token}` は `TimestampSupport` のバリアントではない: {line}")
    })
}

/// `<アンカー>名前, 名前, … and 名前)` の並びを採る。アンカーは 1 度しか現れてはならない。
///
/// 折り返しで途中に改行が入るので、`)` までを読んでから改行を空白に直す。区切りは `,` で、
/// 各要素の先頭の `and ` は剥がす。
fn parse_parenthesized_names(text: &str, anchor: &str) -> Vec<String> {
    let occurrences = text.matches(anchor).count();
    assert_eq!(
        occurrences, 1,
        "{USER_DOC}: 「{anchor}」が {occurrences} 回現れる（1 回であること）。\
         言い換えたならこのテストの `USER_DOC_ANCHORS` も直すこと"
    );

    let start = text.find(anchor).expect("直前に数えている") + anchor.len();
    let rest = &text[start..];
    let end = rest
        .find(')')
        .unwrap_or_else(|| panic!("{USER_DOC}: 「{anchor}」に閉じ括弧が無い"));
    rest[..end]
        .replace(['\r', '\n'], " ")
        .split(',')
        .map(|s| {
            let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
            s.strip_prefix("and ").unwrap_or(&s).trim().to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}
