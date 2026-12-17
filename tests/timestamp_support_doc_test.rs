//! Binds the declarations of `timestamp_change_support()` to the lists in the documents that
//! copy them in prose (#1862).
//!
//! This list **was left behind twice in a row**. #1828 raised SFTP / FTP to `ModifiedOnly` and
//! #1847 raised Box to `ModifiedOnly`, yet the scattered copies were left stale both times, and
//! `docs/user/configuration.md` in particular kept saying "Box, SFTP and FTP do not support
//! changing timestamps", **the opposite of the implementation**. It is the kind of error in which
//! a user reads "the timestamps will be lost" and takes a workaround, so rather than just
//! fixing the wording it is pinned by machine.
//!
//! # What is matched against what
//!
//! - **The measured side** is the `timestamp_change_support` of `impl WritableFileSystem /
//!   CloudProvider / ConnectionProvider` itself. With no override it is **the default of that
//!   trait**, and that default is also read from the same AST (it is not hard-coded as `None`;
//!   PR#1866 review P2).
//! - **The document side** is only 2 places:
//!   - the table of §4.3 of `docs/dev/specs/ui/dialogs/properties.md` (the single list for
//!     developers)
//!   - "locations that support / do not support changing timestamps (…)" of
//!     `docs/user/configuration.md` (the user-facing one needs file system names, so it cannot be
//!     reduced to a link)
//!
//! Other sections and other documents only link to §4.3. **Not increasing the copies is itself
//! part of the fix**, and this test checks that those 2 do not drift from the declarations.
//!
//! # Why real instances are not built
//!
//! The declaration is an instance method, not a compile-time constant, but building the file
//! systems to get the values needs mockito for S3 and a tokio runtime for SFTP, and **it cannot
//! catch "a new file system was added"** — the list of types to construct would be hand-written,
//! and that is exactly what gets left behind. If the `impl`s are walked with `syn`, both the
//! enumeration and the values are obtained by the same route. A `//` comment is not a token, so
//! there is no worry of picking up the name of another variant written in a body (#1763 uses `syn`
//! for the same reason).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use syn::visit::Visit;

const SRC_DIR: &str = "src";
const DEV_DOC: &str = "docs/dev/specs/ui/dialogs/properties.md";
const USER_DOC: &str = "docs/user/configuration.md";

/// The traits that can hold a declaration. The file system itself (`WritableFileSystem`) and the 2
/// kinds of provider that the common layers pass through to.
const TRAITS: [&str; 3] = ["WritableFileSystem", "CloudProvider", "ConnectionProvider"];

/// The hook name of the declaration.
const HOOK: &str = "timestamp_change_support";

/// The heading that has the table of §4.3.
const DEV_DOC_HEADING: &str = "### 4.3 FileSystem support (capability query)";

/// The 2 user-facing enumerations. From right after `(` up to `)` is read as a sequence of names.
const USER_DOC_ANCHORS: [(&str, bool); 2] = [
    ("locations that support changing timestamps (", true),
    ("locations that do not support changing timestamps (", false),
];

/// File system name that appears in the documents → the type that holds its declaration.
///
/// One type is called by several names (`FTP` / `FTPS`, the developer-facing `Local` and the
/// user-facing `this PC`, `S3` and `Amazon S3`). OneDrive and SharePoint are both decided by the
/// declaration of `GraphFileSystem` — the Graph twins have no hook on the provider side.
const NAMES: [(&str, &str); 18] = [
    ("Local", "LocalFileSystem"),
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
    ("inside a ZIP archive", "ArchiveFileSystem"),
];

/// The common layers that do not declare for themselves and pass through to a provider. They do
/// not appear in the documents' lists (to a user it is "SFTP", not "ConnectionFileSystem").
const DELEGATING: [&str; 2] = ["ConnectionFileSystem", "RestCloudFileSystem"];

/// Test doubles. They are not real file systems, so they do not appear in the documents' lists.
///
/// **They are made to be written here rather than silently discarded** so that
/// [`every_declaring_impl_is_accounted_for`] fails when a new file system is added. For a double,
/// adding one line is enough; for a real file system, updating the document and the table is
/// forced.
const TEST_DOUBLES: [&str; 17] = [
    "ActualDestFs",
    "BusyDeviceFs",
    "CloudLike",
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

/// The variants of `TimestampSupport`.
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
// 1. The developer-facing table (§4.3) matches the declarations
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
                "{name} ({ty}) … is in the table, but the declaration of that type is not found in `{SRC_DIR}`"
            ));
            continue;
        };
        if actual != declared {
            mismatches.push(format!(
                "{name} ({ty}) … the table says `{}`, the implementation says `{}`",
                declared.spelling(),
                actual.spelling()
            ));
        }
    }

    // The table lists **all** the file systems. A forgotten one falls to the side where it "reads
    // as unsupported".
    let covered: BTreeSet<&str> = table.keys().map(|n| type_for_name(n)).collect();
    let all: BTreeSet<&str> = measured.keys().copied().collect();
    for missing in all.difference(&covered) {
        mismatches.push(format!(
            "{missing} … has a declaration but no row in the §4.3 table"
        ));
    }

    assert!(
        mismatches.is_empty(),
        "The §4.3 table of {DEV_DOC} has drifted from the declarations of `{HOOK}()` (#1862).\n\
         This table is the single list on the document side, so when a declaration changes, fix it here too.\n{}",
        mismatches.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 2. The user-facing enumerations match the declarations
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
                problems.push(format!(
                    "{name} ({ty}) … no declaration found in `{SRC_DIR}`"
                ));
                continue;
            };
            let actually_supported = *actual != Support::None;
            if actually_supported != supported {
                problems.push(format!(
                    "{name} ({ty}) … the document lists it on the \"{}\" side, but the declaration is `{}`",
                    if supported {
                        "supported"
                    } else {
                        "not supported"
                    },
                    actual.spelling()
                ));
            }
        }
    }

    assert!(
        problems.is_empty(),
        "\"Locations that support / do not support changing timestamps\" in {USER_DOC} has drifted from the declarations of `{HOOK}()` \
         (#1862).\n\
         **The direction of the error is bad** — writing a supported location as \"not supported\" makes the user \
         read that the timestamps will be lost and take a workaround.\n{}",
        problems.join("\n")
    );
}

/// The 2 user-facing enumerations together list every file system, without omission, exactly once.
///
/// If only one is fixed and a stale name remains in the other, the same name appears on both
/// sides. The value check (the test above) does not detect that — because one of the two is
/// correct.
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
        "{USER_DOC} lists the same name twice (it remains on both the supported and the not-supported side): {names:?}"
    );

    // Coverage is looked at by type. OneDrive and SharePoint are decided by the same
    // `GraphFileSystem` declaration, so the number of names and the number of types do not match.
    let covered: BTreeSet<&str> = names.iter().map(|n| type_for_name(n)).collect();
    let all: BTreeSet<&str> = measured.keys().copied().collect();
    assert_eq!(
        covered, all,
        "the 2 enumerations in {USER_DOC} do not cover all the file systems (#1862)"
    );
}

// ---------------------------------------------------------------------------
// 3. Every implementation found is classified
// ---------------------------------------------------------------------------

#[test]
fn every_declaring_impl_is_accounted_for() {
    let found = scan_sources().declarations;
    assert!(
        !found.is_empty(),
        "not a single `impl` was found. The starting point of the scan or the trait names ({TRAITS:?}) have drifted from the implementation"
    );

    let discovered: BTreeSet<&str> = found.keys().map(|s| s.as_str()).collect();
    let mut classified: BTreeSet<&str> = NAMES.iter().map(|(_, ty)| *ty).collect();
    classified.extend(DELEGATING);
    classified.extend(TEST_DOUBLES);

    let unknown: Vec<&&str> = discovered.difference(&classified).collect();
    assert!(
        unknown.is_empty(),
        "There are unclassified implementations of `{HOOK}()` (#1862): {unknown:?}\n\
         For a real file system, add it to `NAMES` and also add rows to the §4.3 table of {DEV_DOC} and to the \
         enumerations of {USER_DOC}. For a test double, add it to `TEST_DOUBLES`."
    );

    let stale: Vec<&&str> = classified.difference(&discovered).collect();
    assert!(
        stale.is_empty(),
        "The classification table still has types that no longer exist (#1862): {stale:?}\n\
         Drop them from `NAMES` / `DELEGATING` / `TEST_DOUBLES`."
    );

    // The pass-through side really does pass through. If it starts declaring a value, the
    // correspondence between file system names and declarations stops being per provider
    // (`ConnectionFileSystem` would override SFTP and FTP together).
    for ty in DELEGATING {
        assert_eq!(
            found.get(ty),
            Some(&Declaration::Delegates),
            "{ty} should pass through to the provider but declares for itself (the convention of #1828)"
        );
    }
}

// ---------------------------------------------------------------------------
// 4. The parser does not drop variations in how things are written
// ---------------------------------------------------------------------------

/// Measures the ways of writing an `impl` header and the 3 shapes of a declaration body (literal
/// / pass-through / no override) directly with samples (the same intent as PR#1767 review P2 of
/// #1763).
///
/// Even if the real tree has no such shape now, it is pinned here so that the next one added is
/// not dropped.
#[test]
fn the_parser_handles_every_shape() {
    const SAMPLE: &str = r#"
        pub trait WritableFileSystem: Send + Sync {
            fn timestamp_change_support(&self) -> TimestampSupport {
                TimestampSupport::None
            }
        }

        // A target trait with no default is not put in the defaults table.
        pub trait ConnectionProvider: Send + Sync {
            fn timestamp_change_support(&self) -> TimestampSupport;
        }

        // The default of a non-target trait is not picked up.
        pub trait GraphProvider: Send + Sync {
            fn timestamp_change_support(&self) -> TimestampSupport {
                TimestampSupport::All
            }
        }

        impl WritableFileSystem for Literal {
            fn timestamp_change_support(&self) -> TimestampSupport {
                // Writing TimestampSupport::All in a comment in the body is not a token.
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

        // A non-target trait.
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
        "must pick up all 4 header shapes (one line, path-qualified, generic, multi-line) and all 3 shapes of a declaration body"
    );
    assert_eq!(
        found.defaults,
        vec![("WritableFileSystem", Support::None)],
        "must pick up only the defaults of the target traits, with the value the body writes \
         (required methods are not listed; non-target traits are not looked at)"
    );
}

/// When one type has several implementations of the target traits (the file system itself left
/// at the default while the provider holds the value), **the one that states a value is taken**.
/// It must not depend on the order.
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

/// The default takes **the value that the trait actually writes, rather than being hard-coded as
/// `None`** (review P2).
///
/// If hard-coded, on the day the trait's default changes to `ModifiedOnly` or the like, a file
/// system without an override keeps being measured as `None`, and all the tests pass with the
/// document stale.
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

/// **A mismatch is not folded silently.** The type name is a bare identifier with the generic
/// arguments dropped, so types of the same name in different modules gather under the same key. If
/// one were discarded first-come-first-served, the value this test sees would be decided by the
/// scan order of files — a test meant not to create "silently passes" would be dropping silently.
#[test]
#[should_panic(expected = "says different things in 2 places")]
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
// The measured side (the AST of `src/`)
// ---------------------------------------------------------------------------

/// What one `impl` says about `timestamp_change_support`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Declaration {
    /// Returns a variant directly.
    Declared(Support),
    /// It has the hook, but the value comes from another type (a provider).
    Delegates,
    /// No override. The value is decided by **the default of that trait** (it holds no value, only
    /// the trait name).
    ///
    /// **The default is not hard-coded as `None`** (PR#1866 review P2). If hard-coded, when the
    /// trait's default changes to `ModifiedOnly` or the like in the future, a file system without
    /// an override keeps being measured as `None`, and all the tests pass with the document stale —
    /// the very hole this test means to plug stays open. The default is also read from the same
    /// AST.
    Inherited(&'static str),
}

impl Declaration {
    /// Applies the defaults table to get the effective value. A pass-through (`Delegates`) holds
    /// no value, so `None`.
    fn resolve(self, defaults: &BTreeMap<&'static str, Support>) -> Option<Support> {
        match self {
            Self::Declared(s) => Some(s),
            Self::Inherited(tr) => Some(
                *defaults
                    .get(tr)
                    .unwrap_or_else(|| panic!("the default of trait `{tr}` could not be read")),
            ),
            Self::Delegates => None,
        }
    }
}

/// The effective value per file system, excluding test doubles and pass-through layers.
fn production_declarations() -> BTreeMap<&'static str, Support> {
    let scan = scan_sources();
    let mut out = BTreeMap::new();
    for (_, ty) in NAMES {
        if out.contains_key(ty) {
            continue;
        }
        let declaration = *scan.declarations.get(ty).unwrap_or_else(|| {
            panic!(
                "the `impl` of {ty} was not found in `{SRC_DIR}`; the type may have been renamed"
            )
        });
        let support = declaration.resolve(&scan.defaults).unwrap_or_else(|| {
            panic!(
                "{ty} is a file system listed in the documents, yet it defers its value to another type. \
                 Point the mapping target of `NAMES` to the type that holds the declaration"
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
                "`NAMES` has no type for \"{name}\", which appears in the documents (#1862). \
                 If a name was changed, fix `NAMES` too"
            )
        })
}

/// The measured values obtained by sweeping `src/` just once.
struct Scan {
    /// Type name → declaration.
    declarations: BTreeMap<String, Declaration>,
    /// Trait name → the default value of that trait.
    defaults: BTreeMap<&'static str, Support>,
}

/// Collects the `impl`s of the target traits and the traits' own defaults.
///
/// When one type has several implementations of the target traits (such as both the file system
/// itself and the provider), **the one that states a value is taken**.
///
/// **A mismatch is not folded silently.** The type name is a bare identifier with the generic
/// arguments dropped, so types of the same name in different modules gather under the same key. If
/// one were discarded first-come-first-served, the value this test sees would be decided by the
/// scan order of files — a test meant not to create "silently passes" would be dropping silently.
fn scan_sources() -> Scan {
    let mut entries = Vec::new();
    let mut defaults: BTreeMap<&'static str, (Support, PathBuf)> = BTreeMap::new();
    for file in rust_sources(&repo_root().join(SRC_DIR)) {
        let text = fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", file.display()));
        let parsed = parse_file(&text, &file);
        for (ty, declaration) in parsed.impls {
            entries.push((ty, declaration, file.clone()));
        }
        for (tr, support) in parsed.defaults {
            if let Some((previous, previous_file)) = defaults.get(tr) {
                panic!(
                    "the default of trait `{tr}` is in 2 places: {} has `{previous:?}`, {} has `{support:?}`",
                    previous_file.display(),
                    file.display()
                );
            }
            defaults.insert(tr, (support, file.clone()));
        }
    }

    // All 3 have a default. If a default disappears (= becomes a required method), `Inherited`
    // cannot occur, but that cannot be told apart from merely failing to read it, so it fails
    // here.
    let missing: Vec<&str> = TRAITS
        .iter()
        .copied()
        .filter(|t| !defaults.contains_key(t))
        .collect();
    assert!(
        missing.is_empty(),
        "the trait default `{HOOK}` cannot be read: {missing:?}. \
         If it changed to a required method, revisit the handling of `Declaration::Inherited` too"
    );

    let defaults: BTreeMap<&'static str, Support> =
        defaults.into_iter().map(|(t, (s, _))| (t, s)).collect();
    Scan {
        declarations: merge_declarations(entries, &defaults),
        defaults,
    }
}

/// Folds the declarations of each type into one.
fn merge_declarations(
    entries: Vec<(String, Declaration, PathBuf)>,
    defaults: &BTreeMap<&'static str, Support>,
) -> BTreeMap<String, Declaration> {
    /// Whether it says anything for itself (`Inherited` is "saying nothing").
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
            // The side that is "saying nothing" does not overwrite a record that holds a value.
            (true, false) => {}
            (false, true) => {
                out.insert(ty, (declaration, file));
            }
            // Of the same rank. Compare by **the value resolved all the way down to the
            // default** — even if the trait names an `Inherited` holds differ, they say the same
            // thing if the defaults are the same.
            _ if previous.resolve(defaults) == declaration.resolve(defaults) => {}
            _ => panic!(
                "the `{HOOK}` of {ty} says different things in 2 places: \
                 {} has `{previous:?}`, {} has `{declaration:?}`. \
                 If they are different types of the same name, this test cannot decide which one to look at",
                previous_file.display(),
                file.display()
            ),
        }
    }
    out.into_iter().map(|(ty, (d, _))| (ty, d)).collect()
}

/// The scan result of one file.
#[derive(Debug, Default, PartialEq, Eq)]
struct FileScan {
    /// The `impl`s of the target traits. Several implementations of the same type are returned
    /// lined up as they are, and folding them is the job of [`merge_declarations`] (to gather the
    /// detection of mismatches in that one place).
    impls: Vec<(String, Declaration)>,
    /// The default values that the target traits themselves hold.
    defaults: Vec<(&'static str, Support)>,
}

/// **A syntax error is not skipped silently.** If a file that cannot be read were skipped, the
/// file system in it would vanish from the check and it would stay green.
fn parse_file(text: &str, file: &Path) -> FileScan {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("cannot parse {} as Rust: {e}", file.display()));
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
    /// Takes exactly one returned variant from the body of `fn timestamp_change_support`.
    ///
    /// A branching declaration (2 or more variants) cannot be copied into one line of the
    /// document, so it **fails instead of guessing**.
    fn support_in(&self, block: &syn::Block, ty: &str) -> Option<Support> {
        let mut variants = VariantVisitor { found: Vec::new() };
        variants.visit_block(block);
        match variants.found.as_slice() {
            [] => None,
            [one] => Some(*one),
            many => panic!(
                "{}: the `{HOOK}` of {ty} returns {} variants ({many:?}). \
                 A branching declaration cannot be copied into one line of the document, so it fails instead of guessing",
                self.file.display(),
                many.len()
            ),
        }
    }
}

impl<'ast> Visit<'ast> for ImplVisitor {
    /// The trait's own default (the body of `fn timestamp_change_support(&self) -> … { … }`).
    fn visit_item_trait(&mut self, node: &'ast syn::ItemTrait) {
        syn::visit::visit_item_trait(self, node);

        let Some(name) = TRAITS.iter().copied().find(|t| node.ident == t) else {
            return;
        };
        let default = node.items.iter().find_map(|item| match item {
            syn::TraitItem::Fn(f) if f.sig.ident == HOOK => f.default.as_ref(),
            _ => None,
        });
        // If it has no default (a required method), it is not recorded. `scan_sources` checks
        // whether all 3 are present.
        if let Some(block) = default
            && let Some(support) = self.support_in(block, name)
        {
            self.found.defaults.push((name, support));
        }
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        // It also follows an `impl` inside a nested `mod` / function, so the default traversal is
        // run first.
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
            // No override. The value is decided by that trait's default, so remember which trait
            // it is.
            None => Declaration::Inherited(trait_name),
            Some(f) => match self.support_in(&f.block, &ty) {
                None => Declaration::Delegates,
                Some(one) => Declaration::Declared(one),
            },
        };
        self.found.impls.push((ty, declaration));
    }
}

/// Collects the `TimestampSupport::<variant>` that appear in a body.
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

/// The name of the implemented type. Generic arguments are dropped, leaving only the last
/// identifier.
fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_else(|| "<type>".into()),
        _ => "<type>".into(),
    }
}

fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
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
// The document side
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// Reduces the table of §4.3 to "file system name → declaration". A row that lines up several
/// file systems in one row (a row of unsupported ones) is split per name.
fn parse_dev_doc_table() -> BTreeMap<String, Support> {
    let text = read_repo_file(DEV_DOC);
    let mut lines = text.lines();
    let found = lines.any(|l| l.trim() == DEV_DOC_HEADING);
    assert!(
        found,
        "{DEV_DOC} has no heading \"{DEV_DOC_HEADING}\". If the table was moved, fix this test's constant too"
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
        assert_eq!(
            cells.len(),
            3,
            "{DEV_DOC}: a row with an unexpected number of columns: {line}"
        );
        if cells[0] == "File system" || cells[0].starts_with("---") {
            continue;
        }
        rows += 1;

        let support = parse_backticked_support(&cells[1], line);
        for name in cells[0].split(" / ") {
            let previous = out.insert(name.trim().to_string(), support);
            assert!(
                previous.is_none(),
                "{DEV_DOC}: \"{name}\" appears twice in the table"
            );
        }
    }

    assert!(
        rows >= 2,
        "{DEV_DOC}: only {rows} rows of the §4.3 table could be read. There is no table right after the heading"
    );
    out
}

/// Splits one row of a Markdown table into cells.
///
/// **`\|` is not a delimiter.** Code in a cell (`` `PUT /files\|folders/{id}` ``) contains a `|`
/// in this form, so a naive `split('|')` shifts the columns — in fact this was found when this
/// parsing failed right after the Box row was added.
fn split_table_row(line: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut escaped = false;
    for c in line.trim().trim_matches('|').chars() {
        if escaped {
            cells.last_mut().expect("there is always one").push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '|' {
            cells.push(String::new());
        } else {
            cells.last_mut().expect("there is always one").push(c);
        }
    }
    cells.iter().map(|c| c.trim().to_string()).collect()
}

/// From a spelling like `` `ModifiedOnly` (modified time only) ``, takes the contents of the first
/// backticks.
fn parse_backticked_support(cell: &str, line: &str) -> Support {
    let mut parts = cell.split('`');
    let _before = parts.next();
    let token = parts
        .next()
        .unwrap_or_else(|| panic!("{DEV_DOC}: declaration not in backticks in row: {line}"));
    Support::parse(token).unwrap_or_else(|| {
        panic!("{DEV_DOC}: `{token}` is not a variant of `TimestampSupport`: {line}")
    })
}

/// Takes the sequence `<anchor>name, name, … and name)`. The anchor must appear only once.
///
/// A line break can fall in the middle because of wrapping, so it reads up to the `)` and then
/// turns line breaks into spaces. The delimiter is `,`, and the `and ` at the head of each element
/// is stripped.
fn parse_parenthesized_names(text: &str, anchor: &str) -> Vec<String> {
    let occurrences = text.matches(anchor).count();
    assert_eq!(
        occurrences, 1,
        "{USER_DOC}: \"{anchor}\" appears {occurrences} times (it must be exactly once). \
         If it was reworded, fix `USER_DOC_ANCHORS` of this test too"
    );

    let start = text.find(anchor).expect("just counted above") + anchor.len();
    let rest = &text[start..];
    let end = rest
        .find(')')
        .unwrap_or_else(|| panic!("{USER_DOC}: \"{anchor}\" has no closing parenthesis"));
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
