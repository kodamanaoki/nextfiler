//! Alias expansion of location input (#1461).
//!
//! Pure rules that convert the following 3 forms typed into the address bar / the go-to dialog into
//! an "expanded location string".
//!
//! - `/name[\rest]` — the `alias` of a bookmark, or failing that a built-in folder name (such as
//!   `/downloads`)
//! - `/$volume-label[\rest]` — the root of the drive whose volume label matches
//! - `~[\rest]` — the home folder
//!
//! This holds only the string rules. The registered list, the known folders and the volume
//! enumeration are received through [`AliasSources`] (enumeration involves I/O, so it is not
//! implemented in domain/application, and the caller plugs it in). The expansion result is
//! interpreted again as ordinary location input.

use crate::domain::config::RegisteredFolder;
use crate::domain::error::AppError;
use crate::domain::virtual_path::{VirtualPath, encode_segment, url_scheme};

/// A built-in folder. It can be looked up by name, like `/home` `/desktop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinFolder {
    Home,
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
}

impl BuiltinFolder {
    pub const ALL: [BuiltinFolder; 7] = [
        BuiltinFolder::Home,
        BuiltinFolder::Desktop,
        BuiltinFolder::Documents,
        BuiltinFolder::Downloads,
        BuiltinFolder::Music,
        BuiltinFolder::Pictures,
        BuiltinFolder::Videos,
    ];

    /// The spelling used when looked up with `/name` (lowercase. Matching ignores case).
    pub fn name(self) -> &'static str {
        match self {
            BuiltinFolder::Home => "home",
            BuiltinFolder::Desktop => "desktop",
            BuiltinFolder::Documents => "documents",
            BuiltinFolder::Downloads => "downloads",
            BuiltinFolder::Music => "music",
            BuiltinFolder::Pictures => "pictures",
            BuiltinFolder::Videos => "videos",
        }
    }
}

/// One enumerated volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// The root (in the `"E:\\"` form).
    pub root: String,
    pub label: String,
}

/// The supplier of the external information needed for expansion.
pub trait AliasSources {
    /// Bookmarks (those that have an `alias`). The order is the priority as it is.
    fn registered(&self) -> Vec<RegisteredFolder>;
    /// The real path of a built-in folder. `None` if it cannot be resolved.
    fn builtin(&self, folder: BuiltinFolder) -> Option<String>;
    /// The list of volumes. Called only for input that starts with `/$` (enumeration involves I/O,
    /// so other input does not cause a wait for a drive to respond).
    fn volumes(&self) -> Vec<Volume>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum AliasOutcome {
    /// Not an alias. The caller falls back to the conventional interpretation (a root-relative
    /// path, etc.).
    NotAlias,
    /// The expanded location string.
    Expanded(String),
}

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// When the input is in a form that [`expand`] treats as an "alias candidate", returns that name
/// (including `~`).
///
/// Used by the destination dialog (#2706) to tell whether an input that became `NotAlias` was in
/// the alias form (= whether there was merely no matching registration or built-in name). `expand`
/// also goes through this decision. `/$` (an empty label) is `Some("$")` as a form, but `expand`
/// makes it `NotAlias`.
///
/// - `~` alone, or starting with `~\` / `~/` → `Some("~")` (`~user` is `None`)
/// - exactly one `/` at the start and the second character is not a separator → the name up to the
///   first separator
/// - `/` alone, `//srv/share`, `/\x`, anything else → `None`
pub fn alias_form_name(input: &str) -> Option<&str> {
    if let Some(rest) = input.strip_prefix('~') {
        return (rest.is_empty() || rest.starts_with(is_sep)).then_some("~");
    }
    let body = input.strip_prefix('/')?;
    if body.is_empty() || body.starts_with(is_sep) {
        return None;
    }
    Some(match body.find(is_sep) {
        Some(pos) => &body[..pos],
        None => body,
    })
}

/// Expands the input as an alias.
///
/// `input` assumes that the caller has already trimmed the surrounding whitespace, and it is not
/// tidied here (how whitespace is handled has a different contract at each entry point. #1894).
///
/// - Only `~` alone, or starting with `~\` / `~/`, points to home. Other
///   `~`-prefixed input such as `~user` is an ordinary name, so `NotAlias`.
/// - Only when there is exactly one `/` at the start and the second character is not a separator is
///   it a candidate. `//srv/share` (UNC-like), `/` alone and `/\x` are not regarded as aliases.
/// - `volumes()` is not called for anything other than `/$label`.
/// - For name resolution, user-defined ones (the first in registration order) take priority over
///   built-in names. If neither has it, `NotAlias` (the possibility that it was a root-relative
///   path is not ruled out).
pub fn expand(input: &str, sources: &impl AliasSources) -> Result<AliasOutcome, AppError> {
    // The decision of the form is held only by `alias_form_name` (so it does not drift from the
    // destination dialog's "no match" decision).
    let Some(name) = alias_form_name(input) else {
        return Ok(AliasOutcome::NotAlias);
    };
    // `~`: only when immediately followed by the end or a separator (`/~` is on the side of
    // `/name`).
    if let Some(rest) = input.strip_prefix('~') {
        let Some(base) = sources.builtin(BuiltinFolder::Home) else {
            return Ok(AliasOutcome::NotAlias);
        };
        return join_rest(&base, rest, "~").map(AliasOutcome::Expanded);
    }
    // `/` + what follows the name is the rest (including the leading separator).
    let rest = &input[1 + name.len()..];

    if let Some(label) = name.strip_prefix('$') {
        if label.is_empty() {
            return Ok(AliasOutcome::NotAlias);
        }
        let wanted = label.to_lowercase();
        let hits: Vec<Volume> = sources
            .volumes()
            .into_iter()
            .filter(|v| v.label.to_lowercase() == wanted)
            .collect();
        return match hits.as_slice() {
            [] => Err(AppError::VolumeLabelNotFound(label.to_string())),
            [one] => join_rest(&one.root, rest, name).map(AliasOutcome::Expanded),
            _ => Err(AppError::VolumeLabelAmbiguous {
                label: label.to_string(),
                roots: hits.into_iter().map(|v| v.root).collect(),
            }),
        };
    }

    let wanted = name.to_lowercase();
    let user = sources.registered().into_iter().find(|f| {
        f.alias
            .as_deref()
            .is_some_and(|a| a.to_lowercase() == wanted)
    });
    let base = match user {
        Some(f) => Some(f.path),
        None => BuiltinFolder::ALL
            .into_iter()
            .find(|b| b.name() == wanted)
            .and_then(|b| sources.builtin(b)),
    };
    match base {
        Some(base) => join_rest(&base, rest, name).map(AliasOutcome::Expanded),
        None => Ok(AliasOutcome::NotAlias),
    }
}

/// Appends the rest to the base location. `rest` may have a leading separator.
///
/// If the rest is empty (`/proj` `/proj\` `/proj/`), the base is returned as it is. How to append
/// differs by the kind of base: local is joined plainly with a `\` separator, and a URL-type FS
/// whose children can be pointed to by name encodes the segment and joins with `/` (because the
/// parsing side percent-decodes. #1377). Otherwise (URL-type cloud is ID-based and cannot make a
/// child from a name, and shell and archive have separate rules), the joined result would be
/// something else, so it is rejected with `alias_name`.
fn join_rest(base: &str, rest: &str, alias_name: &str) -> Result<String, AppError> {
    let rest = rest.trim_start_matches(is_sep);
    if rest.is_empty() {
        return Ok(base.to_string());
    }
    let location = VirtualPath::from_string(base);
    let url_joinable = match &location {
        VirtualPath::Sftp { .. }
        | VirtualPath::Ftp { .. }
        | VirtualPath::WebDav { .. }
        | VirtualPath::S3 { .. }
        // WPD (#1401) can also append a path within the device to the URL.
        | VirtualPath::Wpd { .. } => true,
        // Seafile only **inside** a library. The segment directly under the server root (the
        // library list) is not a library name but a repo_id (#2537), and appending a name would
        // query `Documents` as an ID and fail. The same dividing line as `parent_location` of
        // completion.
        VirtualPath::Seafile { path, .. } => !path.trim_matches('/').is_empty(),
        // MEGA has node handles (not display names, #2536) as segments **at every level**.
        // Appending a name would make the segment a non-handle, so appending an alias is always
        // rejected.
        VirtualPath::Mega { .. } => false,
        _ => false,
    };
    match location {
        // A pseudo root such as `home://` and a shell parsing name are also returned as `Physical`,
        // but appending a name with `\` would make something else like `home:\sub`. Only a plain
        // local path or UNC can be appended to.
        VirtualPath::Physical(_)
            if url_scheme(base).is_none() && !VirtualPath::is_shell_parsing_name(base) =>
        {
            // Drop the trailing separator before adding, so that even the drive root `E:\` becomes
            // `E:\sub`.
            let head = base.trim_end_matches(is_sep);
            Ok(format!("{head}\\{}", rest.replace('/', "\\")))
        }
        _ if url_joinable => {
            let head = base.trim_end_matches('/');
            let tail = rest
                .split(is_sep)
                .filter(|s| !s.is_empty())
                .map(encode_segment)
                .collect::<Vec<_>>()
                .join("/");
            Ok(format!("{head}/{tail}"))
        }
        _ => Err(AppError::AliasSubpathUnsupported(alias_name.to_string())),
    }
}

/// Whether it is a spelling usable as an alias name.
///
/// It must be non-empty, at most 64 characters, contain no whitespace, control characters, `\` `/`
/// `:`, and not start with `$` or `~`. Separators and `:` collide with the input side's splitting
/// and drive notation, and starting with `$` `~` collides with the notation of volume labels and
/// home. Whitespace cannot be in a name because the entry point trims the ends. Japanese and the
/// like are allowed.
pub fn is_valid_alias(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 64
        && !s.starts_with(['$', '~'])
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '/' | ':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        registered: Vec<RegisteredFolder>,
        home: Option<String>,
        downloads: Option<String>,
        desktop: Option<String>,
        volumes: Vec<Volume>,
    }

    impl Default for Fake {
        fn default() -> Self {
            Self {
                registered: vec![],
                home: Some("C:\\Users\\u".into()),
                downloads: Some("C:\\Users\\u\\Downloads".into()),
                desktop: Some("C:\\Users\\u\\Desktop".into()),
                volumes: vec![],
            }
        }
    }

    impl AliasSources for Fake {
        fn registered(&self) -> Vec<RegisteredFolder> {
            self.registered.clone()
        }
        fn builtin(&self, folder: BuiltinFolder) -> Option<String> {
            match folder {
                BuiltinFolder::Home => self.home.clone(),
                BuiltinFolder::Downloads => self.downloads.clone(),
                BuiltinFolder::Desktop => self.desktop.clone(),
                _ => None,
            }
        }
        fn volumes(&self) -> Vec<Volume> {
            self.volumes.clone()
        }
    }

    /// A supplier that fails when `volumes()` is called.
    struct NoVolumes(Fake);

    impl AliasSources for NoVolumes {
        fn registered(&self) -> Vec<RegisteredFolder> {
            self.0.registered()
        }
        fn builtin(&self, folder: BuiltinFolder) -> Option<String> {
            self.0.builtin(folder)
        }
        fn volumes(&self) -> Vec<Volume> {
            panic!("volumes() is not called for input that does not start with /$");
        }
    }

    fn reg(path: &str, alias: &str) -> RegisteredFolder {
        let mut f = RegisteredFolder::new(path.to_string());
        f.alias = Some(alias.to_string());
        f
    }

    fn vol(root: &str, label: &str) -> Volume {
        Volume {
            root: root.into(),
            label: label.into(),
        }
    }

    fn ex(s: &impl AliasSources, input: &str) -> AliasOutcome {
        expand(input, s).expect("the expansion succeeds")
    }

    fn expanded(s: &str) -> AliasOutcome {
        AliasOutcome::Expanded(s.to_string())
    }

    fn proj() -> Fake {
        Fake {
            registered: vec![reg("C:\\p", "proj")],
            ..Fake::default()
        }
    }

    #[test]
    fn registered_alias_expands_with_rest() {
        let s = proj();
        assert_eq!(ex(&s, "/proj"), expanded("C:\\p"));
        assert_eq!(ex(&s, "/PROJ\\a/b"), expanded("C:\\p\\a\\b"));
        assert_eq!(ex(&s, "/proj/"), expanded("C:\\p"));
        assert_eq!(ex(&s, "/proj\\"), expanded("C:\\p"));
    }

    #[test]
    fn non_alias_inputs_fall_through() {
        let s = proj();
        for input in ["/nope", "//srv/share", "/\\x", "/", "proj", "", "\\proj"] {
            assert_eq!(ex(&s, input), AliasOutcome::NotAlias, "{input:?}");
        }
    }

    #[test]
    fn tilde_expands_to_home() {
        let s = Fake::default();
        assert_eq!(ex(&s, "~"), expanded("C:\\Users\\u"));
        assert_eq!(ex(&s, "~\\a"), expanded("C:\\Users\\u\\a"));
        assert_eq!(ex(&s, "~/a"), expanded("C:\\Users\\u\\a"));
        assert_eq!(ex(&s, "~user"), AliasOutcome::NotAlias);
    }

    #[test]
    fn tilde_without_home_is_not_alias() {
        let s = Fake {
            home: None,
            ..Fake::default()
        };
        assert_eq!(ex(&s, "~"), AliasOutcome::NotAlias);
    }

    #[test]
    fn user_alias_overrides_builtin() {
        let s = Fake {
            registered: vec![reg("D:\\dl", "downloads")],
            ..Fake::default()
        };
        assert_eq!(ex(&s, "/Downloads"), expanded("D:\\dl"));
        assert_eq!(ex(&s, "/Desktop"), expanded("C:\\Users\\u\\Desktop"));
    }

    #[test]
    fn builtin_without_path_is_not_alias() {
        // Fake does not return Music.
        assert_eq!(ex(&Fake::default(), "/music"), AliasOutcome::NotAlias);
    }

    #[test]
    fn first_duplicate_alias_wins() {
        let s = Fake {
            registered: vec![reg("C:\\first", "x"), reg("C:\\second", "X")],
            ..Fake::default()
        };
        assert_eq!(ex(&s, "/x"), expanded("C:\\first"));
    }

    #[test]
    fn volume_label_resolves_case_insensitively() {
        let s = Fake {
            volumes: vec![vol("C:\\", "OS"), vol("E:\\", "USB")],
            ..Fake::default()
        };
        assert_eq!(ex(&s, "/$usb"), expanded("E:\\"));
        assert_eq!(ex(&s, "/$USB\\x"), expanded("E:\\x"));
        assert_eq!(ex(&s, "/$"), AliasOutcome::NotAlias);
    }

    #[test]
    fn volume_label_not_found_and_ambiguous() {
        let none = Fake::default();
        assert!(matches!(
            expand("/$usb", &none),
            Err(AppError::VolumeLabelNotFound(l)) if l == "usb"
        ));
        let two = Fake {
            volumes: vec![vol("E:\\", "USB"), vol("F:\\", "usb")],
            ..Fake::default()
        };
        match expand("/$USB", &two) {
            Err(AppError::VolumeLabelAmbiguous { label, roots }) => {
                assert_eq!(label, "USB");
                assert_eq!(roots, vec!["E:\\".to_string(), "F:\\".to_string()]);
            }
            other => panic!("expected an ambiguity error: {other:?}"),
        }
    }

    #[test]
    fn volumes_are_not_enumerated_unless_dollar() {
        let s = NoVolumes(proj());
        for input in ["/proj", "~", "/nope", "/proj\\a", "/", "plain"] {
            expand(input, &s).expect("succeeds without touching volumes()");
        }
    }

    #[test]
    fn sftp_rest_is_encoded_and_slash_joined() {
        let s = Fake {
            registered: vec![reg("sftp://u@h:22/home/u", "s")],
            ..Fake::default()
        };
        assert_eq!(ex(&s, "/s\\a b"), expanded("sftp://u@h:22/home/u/a%20b"));
        assert_eq!(ex(&s, "/s"), expanded("sftp://u@h:22/home/u"));
    }

    /// Seafile can append a name when inside a library, but directly under the server root (the
    /// library list) the segment is a repo_id, so it does not append (PR#2705 review P2).
    #[test]
    fn seafile_joins_only_inside_a_library() {
        let s = Fake {
            registered: vec![
                reg("seafile://u@host/", "root"),
                reg("seafile://u@host/repo1", "lib"),
            ],
            ..Fake::default()
        };
        assert!(matches!(
            expand("/root\\Documents", &s),
            Err(AppError::AliasSubpathUnsupported(_))
        ));
        assert_eq!(ex(&s, "/root"), expanded("seafile://u@host/"));
        assert_eq!(
            ex(&s, "/lib\\a b"),
            expanded("seafile://u@host/repo1/a%20b")
        );
    }

    /// MEGA has node handles as segments at every level (#2536). An alias that appends a name is
    /// always rejected.
    #[test]
    fn mega_never_joins_a_name() {
        let s = Fake {
            registered: vec![
                reg("mega://alice@example.com/", "root"),
                reg("mega://alice@example.com/AbCd1234", "dir"),
            ],
            ..Fake::default()
        };
        for alias in ["/root\\Documents", "/dir\\a b"] {
            assert!(
                matches!(expand(alias, &s), Err(AppError::AliasSubpathUnsupported(_))),
                "{alias}"
            );
        }
        assert_eq!(ex(&s, "/root"), expanded("mega://alice@example.com/"));
        assert_eq!(
            ex(&s, "/dir"),
            expanded("mega://alice@example.com/AbCd1234")
        );
    }

    /// A bookmark of a WPD device can append a path within the device (#1401).
    #[test]
    fn wpd_joins_device_paths() {
        let s = Fake {
            registered: vec![reg("wpd://Pixel%208/", "phone")],
            ..Fake::default()
        };
        assert_eq!(
            ex(&s, "/phone\\DCIM\\a b"),
            expanded("wpd://Pixel%208/DCIM/a%20b")
        );
    }

    #[test]
    fn pseudo_root_and_shell_names_reject_rest() {
        for base in ["home://", "shell:Downloads"] {
            let mut folder = RegisteredFolder::new(base.into());
            folder.alias = Some("p".into());
            let src = Fake {
                registered: vec![folder],
                ..Fake::default()
            };
            assert_eq!(
                expand("/p", &src).unwrap(),
                AliasOutcome::Expanded(base.into())
            );
            assert!(
                matches!(
                    expand("/p\\x", &src),
                    Err(AppError::AliasSubpathUnsupported(_))
                ),
                "{base}"
            );
        }
    }

    #[test]
    fn id_based_cloud_rejects_rest_only() {
        let s = Fake {
            registered: vec![reg("gdrive://root:Google%20Drive", "gd")],
            ..Fake::default()
        };
        assert_eq!(ex(&s, "/gd"), expanded("gdrive://root:Google%20Drive"));
        assert!(matches!(
            expand("/gd\\x", &s),
            Err(AppError::AliasSubpathUnsupported(n)) if n == "gd"
        ));
    }

    #[test]
    fn is_valid_alias_table() {
        let long = "a".repeat(65);
        let ok64 = "a".repeat(64);
        for (s, expect) in [
            ("proj", true),
            ("仕事", true),
            (ok64.as_str(), true),
            ("", false),
            ("a b", false),
            ("a\\b", false),
            ("a/b", false),
            ("a:b", false),
            ("$x", false),
            ("~x", false),
            ("a\tb", false),
            (long.as_str(), false),
        ] {
            assert_eq!(is_valid_alias(s), expect, "{s:?}");
        }
    }

    #[test]
    fn alias_form_name_matches_the_forms_expand_considers() {
        let cases: [(&str, Option<&str>); 14] = [
            ("~", Some("~")),
            ("~\\a", Some("~")),
            ("~/a", Some("~")),
            ("~user", None),
            ("/proj", Some("proj")),
            ("/proj\\sub", Some("proj")),
            ("/proj/sub", Some("proj")),
            ("/$usb", Some("$usb")),
            ("/", None),
            ("//srv/share", None),
            ("/\\x", None),
            ("C:\\x", None),
            ("proj", None),
            ("\\proj", None),
        ];
        for (input, want) in cases {
            assert_eq!(alias_form_name(input), want, "input: {input}");
        }
    }

    #[test]
    fn not_alias_with_alias_form_means_unmatched() {
        let f = Fake::default();
        assert_eq!(expand("/nosuch", &f).unwrap(), AliasOutcome::NotAlias);
        assert_eq!(alias_form_name("/nosuch"), Some("nosuch"));
        assert_eq!(expand("//srv/share", &f).unwrap(), AliasOutcome::NotAlias);
        assert_eq!(alias_form_name("//srv/share"), None);
    }
}
