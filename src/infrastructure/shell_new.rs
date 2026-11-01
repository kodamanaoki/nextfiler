//! Enumeration of the shell's "New" templates (`ShellNew`) and file creation from them (#884).
//!
//! Explorer's "New" submenu builds its templates from values registered in the registry at
//! `HKCR\<extension>\ShellNew` (and `HKCR\<extension>\<ProgID>\ShellNew`). There are four kinds
//! of values, and this module handles the three whose real entity can be created on the spot:
//!
//! | Value name | Meaning |
//! | --- | --- |
//! | `NullFile` | Creates a 0-byte file |
//! | `FileName` | Copies a template file (`.docx` / `.xlsx`, etc.) |
//! | `Data` | Writes out the `REG_BINARY` bytes as they are (`.zip`, etc.) |
//! | `Command` | **Out of scope.** A method that launches an application to create it (`.contact`, etc.) |
//! | `Handler` | **Out of scope.** A method that has a COM handler create it (`.lnk` / `.library-ms`) |
//!
//! `Command` / `Handler` delegate the creation itself to the outside, and neither the name nor the
//! path of the created item can be decided here. **Do not pick up a `NullFile` that sits alongside
//! them and create an empty file** — an empty `.lnk` is just a broken shortcut (`.library-ms` is
//! explicitly forbidden by `Config\NoEmptyFile`).
//!
//! Enumeration involves scanning all keys directly under `HKCR`, so [`templates`] runs it only
//! once in the process and caches it (running it on every right-click would put hundreds of
//! `RegOpenKeyEx` calls on the UI thread). An application newly installed during the session is
//! not reflected in the list, but Explorer itself has a similar cache, so there is no practical
//! difference.

use crate::domain::error::AppError;
use crate::infrastructure::registry::{RegKey, enum_subkeys};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;
use windows::core::PCWSTR;

use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};

/// The list of registered templates (ascending by display name). The first call scans the
/// registry, and later calls return the cache.
pub fn templates() -> &'static [ShellNewTemplate] {
    static CACHE: OnceLock<Vec<ShellNewTemplate>> = OnceLock::new();
    CACHE.get_or_init(enumerate_templates)
}

/// Creates `dest` from a template.
///
/// **For all three kinds, the destination is claimed exclusively with `create_new` before the
/// contents are written.** An existing file is not overwritten (the convention is that the caller
/// decides the name by a unique name and a preview before handing it over, and this is the last
/// line of defense). If `FileName` were "check with `exists`, then `std::fs::copy`", a same-named
/// file that another process created between the check and the copy would be overwritten, and it
/// would be recorded in the history as our own created item (the next Undo would send that file to
/// the Recycle Bin; PR#2694 review P2).
///
/// **If writing the contents fails, the claimed destination is removed before the failure is
/// returned.** If an empty or partly written file were left by running out of space or an SMB
/// write error, the caller knows only the failure, so it would not be recorded in the history and
/// would remain with no way to undo it (the same P2). Only the file we created with `create_new`
/// is removed, so someone else's file is never removed.
///
/// **If it could not be removed, that fact is attached to the failure and returned**
/// ([`TemplateCreateError::left_behind`]). A half-made file can remain, for example when an SMB
/// disconnect fails both the write and the cleanup, or when space runs out in a place where only
/// deletion is denied. The caller records it in the history as a created item — if it did not,
/// the change would leak out of the history, and when every case failed in this form the next Undo
/// would undo another, earlier operation (the re-raising of PR#2694 review P2).
pub fn create_from_template(
    template: &ShellNewTemplate,
    dest: &Path,
) -> Result<(), TemplateCreateError> {
    match &template.content {
        ShellNewContent::NullFile => create_and_fill(dest, |_| Ok(())),
        ShellNewContent::Data(bytes) => {
            use std::io::Write;
            create_and_fill(dest, |f| f.write_all(bytes))
        }
        ShellNewContent::FileName(src) => {
            // Open it before creating the destination so that a denial of reading the template is
            // not mistaken for a denial of writing (if it cannot be opened, nothing is created).
            let mut input = std::fs::File::open(src).map_err(|e| TemplateCreateError {
                error: AppError::Io(e),
                left_behind: false,
            })?;
            create_and_fill(dest, |f| std::io::copy(&mut input, f).map(|_| ()))
        }
    }
}

/// A failure of [`create_from_template`].
#[derive(Debug)]
pub struct TemplateCreateError {
    pub error: AppError,
    /// Whether a half-made destination was left because it could not be removed. If true, the
    /// destination may exist (one we created with `create_new`), so the caller records it in the
    /// history as a created item.
    pub left_behind: bool,
}

impl From<TemplateCreateError> for AppError {
    fn from(e: TemplateCreateError) -> Self {
        e.error
    }
}

/// Creates `dest` exclusively and writes the contents with `fill`. If `fill` fails, the created
/// file is removed and that failure is returned (the doc of [`create_from_template`]).
fn create_and_fill(
    dest: &Path,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), TemplateCreateError> {
    create_and_fill_with(dest, fill, |p| std::fs::remove_file(p))
}

/// The body of [`create_and_fill`] with its cleanup (`remove`) replaceable. A cleanup failure is
/// hard to produce in a test, so this is made the seam.
fn create_and_fill_with(
    dest: &Path,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
    remove: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), TemplateCreateError> {
    // This is a direct write, so it cannot be elevated. Only the access denial of the call that
    // creates the destination is mapped to a dedicated wording (#2343).
    let mut file = std::fs::File::create_new(dest).map_err(|e| TemplateCreateError {
        error: crate::infrastructure::local_filesystem::write_denied::admin_required_or(
            AppError::Io(e),
            dest,
        ),
        left_behind: false,
    })?;
    if let Err(e) = fill(&mut file) {
        drop(file);
        let left_behind = match remove(dest) {
            Ok(()) => false,
            Err(remove_err) => {
                log::warn!(
                    "Could not remove the created item whose template write failed: {} ({remove_err})",
                    dest.display()
                );
                true
            }
        };
        return Err(TemplateCreateError {
            error: AppError::Io(e),
            left_behind,
        });
    }
    Ok(())
}

// ============================================================
// Registry scan
// ============================================================

/// Scans the extension keys directly under `HKCR` and gathers the templates.
fn enumerate_templates() -> Vec<ShellNewTemplate> {
    let mut out: Vec<ShellNewTemplate> = Vec::new();
    for ext in enum_subkeys(HKEY_CLASSES_ROOT, "") {
        // Only extension keys are targets (`.txt`). ProgID keys (`txtfile`) and CLSIDs are out of
        // scope.
        if !ext.starts_with('.') || ext.len() < 2 {
            continue;
        }
        let Some(found) = find_shell_new_content(&ext) else {
            continue;
        };
        out.push(ShellNewTemplate {
            display_name: display_name_for(&ext, &found),
            item_name: item_name_for(&found),
            extension: ext,
            content: found.content,
        });
    }
    // The same extension never appears twice (key names are unique). Sorting by display name keeps
    // the menu stable.
    out.sort_by(|a, b| {
        a.display_name
            .cmp(&b.display_name)
            .then_with(|| a.extension.cmp(&b.extension))
    });
    out
}

/// Looks for the contents of `ShellNew` under an extension key.
///
/// It looks not only directly under (`.txt\ShellNew`) but also at **a position with a ProgID in
/// between** (`.docx\Word.Document.12\ShellNew`). The Office family registers only there, so
/// looking only directly under would leave the main templates out.
fn find_shell_new_content(ext: &str) -> Option<FoundShellNew> {
    let direct = format!("{ext}\\ShellNew");
    if let Some(content) = read_shell_new_values(&direct) {
        return Some(FoundShellNew {
            content,
            key: direct,
            owner_progid: None,
        });
    }
    enum_subkeys(HKEY_CLASSES_ROOT, ext)
        .into_iter()
        .find_map(|sub| {
            let key = format!("{ext}\\{sub}\\ShellNew");
            read_shell_new_values(&key).map(|content| FoundShellNew {
                content,
                key,
                owner_progid: Some(sub),
            })
        })
}

/// Where the found `ShellNew` is and its contents. Returned together because resolving the display
/// name needs to know "which key it was".
struct FoundShellNew {
    content: ShellNewContent,
    /// The path of the adopted `ShellNew` key (where `MenuText` / `ItemName` are read from).
    key: String,
    /// The ProgID, when it was found at a position with a ProgID in between (the
    /// `CompressedFolder` of `.zip\CompressedFolder\ShellNew`). **It is not necessarily the
    /// default ProgID of the extension** — the default for `.zip` is sometimes taken over by a
    /// third-party application, and showing that one's type name would disagree with the source
    /// of the template.
    owner_progid: Option<String>,
}

/// Reads the values of a `ShellNew` key and decides the contents.
///
/// `Command` / `Handler` delegate the creation to an application / a COM handler, so **that whole
/// ShellNew is out of scope** (it is not adopted even if other values sit alongside). On a real
/// machine `.lnk` / `.library-ms` list both `Handler` and `NullFile`, and picking up the latter
/// would produce a broken empty file.
fn read_shell_new_values(subkey: &str) -> Option<ShellNewContent> {
    let key = RegKey::open(HKEY_CLASSES_ROOT, subkey)?;
    if key.value_exists("Command") || key.value_exists("Handler") {
        return None;
    }
    // The priority is "a template with a real entity > embedded bytes > an empty file". Multiple
    // registrations are rare, but the one with more information is adopted.
    if let Some(raw) = key.read_string("FileName")
        && let Some(path) = resolve_template_path(&raw)
    {
        return Some(ShellNewContent::FileName(path));
    }
    if let Some(bytes) = key.read_binary("Data") {
        return Some(ShellNewContent::Data(bytes));
    }
    if key.value_exists("NullFile") {
        return Some(ShellNewContent::NullFile);
    }
    None
}

/// Looks up the type name shown in the menu. It follows the candidates in the same order as
/// Explorer, and if none can be found, falls to a generic name built from the extension ("TXT
/// File").
///
/// 1. `ShellNew\MenuText` — the very wording Explorer shows in the menu
/// 2. The type name of **the ProgID that registered the template** (`.zip\CompressedFolder` →
///    "Compressed (zipped) Folder")
/// 3. The type name of the default ProgID of the extension — used when a direct registration
///    (`.ext\ShellNew`) has no 2
///
/// For either ProgID the type name is looked up in the order `FriendlyTypeName` → the default
/// value of the key. The former is an **indirect reference** of the form `@shell32.dll,-30318`, so
/// it is resolved to the real string by [`resolve_indirect_string`] (if it cannot be resolved it
/// is sent on to the next candidate; an indirect reference is never shown on screen as it is).
///
/// `ShellNew\ItemName` is **not looked at here**. That is the default name of the created item
/// ([`item_name_for`]), and for `.zip` it holds a wording not meant for menus,
/// `新しい圧縮された (ZIP) フォルダー`.
fn display_name_for(ext: &str, found: &FoundShellNew) -> String {
    if let Some(name) = RegKey::open(HKEY_CLASSES_ROOT, &found.key)
        .and_then(|k| k.read_string("MenuText"))
        .and_then(|s| resolve_indirect_string(&s))
    {
        return name;
    }
    let default_progid = RegKey::open(HKEY_CLASSES_ROOT, ext).and_then(|k| k.read_string(""));
    let candidates = [found.owner_progid.as_deref(), default_progid.as_deref()];
    for progid in candidates.into_iter().flatten() {
        if let Some(name) = progid_type_name(progid) {
            return name;
        }
    }
    crate::fl!(
        "shellnew-generic-type",
        ext = ext.trim_start_matches('.').to_uppercase()
    )
}

/// The type name of a ProgID (`FriendlyTypeName` → the default value of the key).
fn progid_type_name(progid: &str) -> Option<String> {
    let key = RegKey::open(HKEY_CLASSES_ROOT, progid)?;
    key.read_string("FriendlyTypeName")
        .and_then(|s| resolve_indirect_string(&s))
        .or_else(|| {
            key.read_string("")
                .and_then(|s| resolve_indirect_string(&s))
        })
}

/// Looks up the default name of the created item (`ShellNew\ItemName`). It may be registered
/// with the extension included, so the trailing extension is dropped to align it to the "base
/// name" (the caller re-attaches the extension).
fn item_name_for(found: &FoundShellNew) -> Option<String> {
    let ext = found.key.split('\\').next().unwrap_or_default();
    let raw = RegKey::open(HKEY_CLASSES_ROOT, &found.key)?.read_string("ItemName")?;
    let stem = strip_trailing_extension(&resolve_indirect_string(&raw)?, ext);
    (!stem.is_empty()).then_some(stem)
}

/// If the end of `name` is `ext`, drops it (ignoring case). If nothing is dropped, the input is
/// returned as it is.
fn strip_trailing_extension(name: &str, ext: &str) -> String {
    // Make sure the cut position is a character boundary (a non-ASCII extension with a mismatched
    // byte count would panic).
    match name.len().checked_sub(ext.len()) {
        Some(cut)
            if !ext.is_empty()
                && name.is_char_boundary(cut)
                && name[cut..].eq_ignore_ascii_case(ext) =>
        {
            name[..cut].trim_end().to_string()
        }
        _ => name.to_string(),
    }
}

/// Resolves an indirect reference of the form `@<dll>,-<id>` to the real string. A value that does
/// not start with `@` is returned as it is. If it cannot be resolved (no such resource, the DLL
/// cannot be read), `None` — it is better for the caller to send it on to the next candidate than
/// to show the indirect reference on screen as it is.
fn resolve_indirect_string(raw: &str) -> Option<String> {
    use windows::Win32::UI::Shell::SHLoadIndirectString;

    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if !raw.starts_with('@') {
        return Some(raw.to_string());
    }
    let src: Vec<u16> = raw.encode_utf16().chain(std::iter::once(0)).collect();
    // A shell resource string is short enough to fit one menu line. Capping the length merely
    // truncates it and does no harm.
    let mut buf = [0u16; 512];
    unsafe {
        SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut buf, None).ok()?;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Resolves the value of `FileName` to the real path of the template file.
///
/// The value is usually registered as "a file name only" (`winword.doc`), and the real entity is
/// under `%SystemRoot%\ShellNew`. It may also be registered as an absolute path or with
/// environment variables, so it is expanded before judging. A template that does not exist is
/// discarded at enumeration time (better than showing it in the menu and failing at creation).
fn resolve_template_path(raw: &str) -> Option<PathBuf> {
    let expanded = expand_env(raw);
    let candidate = PathBuf::from(&expanded);
    if candidate.is_absolute() {
        return candidate.is_file().then_some(candidate);
    }
    let system_root = std::env::var_os("SystemRoot")?;
    let under_shell_new = PathBuf::from(system_root).join("ShellNew").join(&expanded);
    under_shell_new.is_file().then_some(under_shell_new)
}

/// Expands `%VAR%`. An undefined variable is left as `%VAR%` (the same rule as
/// `ExpandEnvironmentStringsW`).
pub(crate) fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('%') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        // If there is no matching `%`, the rest passes through (so a string like `50%` is not
        // broken).
        let Some(close) = after.find('%') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = &after[..close];
        match std::env::var(name) {
            Ok(v) if !name.is_empty() => out.push_str(&v),
            _ => {
                out.push('%');
                out.push_str(name);
                out.push('%');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failure to read the template (`FileName`) is not a write access denial, so it must not be
    /// mapped to `WriteAccessDenied` and must be returned as a raw `Io` (#2343).
    #[test]
    fn unreadable_file_name_template_is_not_write_access_denied() {
        let dir = tempfile::tempdir().unwrap();
        let template = ShellNewTemplate {
            display_name: "t".into(),
            item_name: None,
            extension: ".t".into(),
            content: ShellNewContent::FileName(dir.path().to_path_buf()),
        };
        let dest = dir.path().join("new.t");
        let err = create_from_template(&template, &dest).expect_err(
            "unreadable template (File::open on a directory fails with access denied 5)",
        );
        assert!(
            matches!(&err.error, AppError::Io(e) if e.raw_os_error() == Some(5)),
            "{err:?}"
        );
        assert!(!dest.exists());
    }

    /// The enumeration of the real registry satisfies the invariants. The count and the presence of
    /// a specific extension depend on the environment (installed applications), so they are not
    /// asserted.
    #[test]
    fn enumerated_templates_are_well_formed() {
        for t in templates() {
            assert!(
                t.extension.starts_with('.') && t.extension.len() >= 2,
                "only extension keys are picked up: {:?}",
                t.extension
            );
            assert!(
                !t.display_name.is_empty(),
                "type name is empty: {:?}",
                t.extension
            );
            if let ShellNewContent::FileName(p) = &t.content {
                assert!(
                    p.is_absolute(),
                    "the template is a resolved absolute path: {}",
                    p.display()
                );
            }
        }
    }

    /// The `Handler` / `Command` kinds that delegate creation to the outside must not be in the
    /// enumeration.
    ///
    /// `.lnk` and `.library-ms` are the standard Windows `Handler` kind and **also list**
    /// `NullFile`. Picking up by the mere presence of a value would line up in the menu a template
    /// that creates "an empty, broken shortcut" (a real pitfall confirmed in the registry of a
    /// real machine).
    #[test]
    fn handler_backed_extensions_are_excluded() {
        for ext in [".lnk", ".library-ms", ".contact"] {
            assert!(
                !templates().iter().any(|t| t.extension == ext),
                "{ext} is a Handler / Command kind, so it is not listed"
            );
        }
    }

    /// Even if `ItemName` includes the extension, it is aligned to the base name (so it does not
    /// double up on re-attaching).
    #[test]
    fn strip_trailing_extension_trims_only_matching_suffix() {
        let cases = [
            ("新しいフォルダー.zip", ".zip", "新しいフォルダー"),
            ("新しいフォルダー.ZIP", ".zip", "新しいフォルダー"),
            ("新しいフォルダー", ".zip", "新しいフォルダー"),
            ("archive.tar.gz", ".gz", "archive.tar"),
            // Nothing is dropped if the extension is empty.
            ("名前", "", "名前"),
            // It does not break even when the end is multibyte and the cut position is not a
            // character boundary.
            ("あ", ".z", "あ"),
        ];
        for (name, ext, expected) in cases {
            assert_eq!(
                strip_trailing_extension(name, ext),
                expected,
                "{name} / {ext}"
            );
        }
    }

    /// The cache returns the same real entity (no scan on every right-click).
    #[test]
    fn templates_are_cached() {
        assert!(std::ptr::eq(templates(), templates()));
    }

    /// A string that contains no `%VAR%` is returned as it is, and one that does is expanded.
    #[test]
    fn expand_env_expands_only_when_needed() {
        assert_eq!(expand_env("winword.doc"), "winword.doc");
        let expanded = expand_env("%SystemRoot%\\ShellNew");
        assert!(
            !expanded.contains('%'),
            "environment variable was not expanded: {expanded}"
        );
    }

    /// A template that does not exist is discarded (so it is not shown in the menu and then made to
    /// fail at creation).
    #[test]
    fn resolve_template_path_rejects_missing_file() {
        assert_eq!(resolve_template_path("no-such-template-file.xyz"), None);
        assert_eq!(
            resolve_template_path("C:\\no-such-dir\\no-such-template.xyz"),
            None
        );
    }

    /// An existing absolute path is adopted as it is.
    #[test]
    fn resolve_template_path_accepts_existing_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("template.txt");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(
            resolve_template_path(&file.to_string_lossy()),
            Some(file.clone())
        );
    }

    /// Each of the three kinds of contents creates the intended file.
    #[test]
    fn create_from_template_writes_expected_content() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"template body").unwrap();

        let cases: Vec<(ShellNewContent, &str, &[u8])> = vec![
            (ShellNewContent::NullFile, "null.txt", b""),
            (ShellNewContent::Data(vec![1, 2, 3]), "data.bin", &[1, 2, 3]),
            (
                ShellNewContent::FileName(src.clone()),
                "copied.txt",
                b"template body",
            ),
        ];
        for (content, name, expected) in cases {
            let t = ShellNewTemplate {
                extension: ".txt".to_string(),
                item_name: None,
                display_name: "T".to_string(),
                content,
            };
            let dest = dir.path().join(name);
            create_from_template(&t, &dest).unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), expected, "{name}");
        }
    }

    /// An existing file is not overwritten (resolving a unique name is the caller's responsibility,
    /// and this is the last line of defense).
    #[test]
    fn create_from_template_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"new").unwrap();
        let dest = dir.path().join("existing.txt");
        std::fs::write(&dest, b"old").unwrap();

        for content in [
            ShellNewContent::NullFile,
            ShellNewContent::Data(vec![9]),
            ShellNewContent::FileName(src.clone()),
        ] {
            let t = ShellNewTemplate {
                extension: ".txt".to_string(),
                item_name: None,
                display_name: "T".to_string(),
                content,
            };
            assert!(create_from_template(&t, &dest).is_err());
            assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        }
    }

    /// If writing the contents fails, the half-made destination is removed and the failure is
    /// returned (PR#2694 review P2). If it were left, the caller would know only the failure, and
    /// an empty / partly written file that is not in the history would remain with no way to undo
    /// it.
    #[test]
    fn create_and_fill_removes_the_file_when_writing_fails() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("partial.bin");
        let result = create_and_fill(&dest, |f| {
            f.write_all(b"half")?;
            Err(std::io::Error::other("disk full"))
        });
        let err = result.expect_err("should return the write failure");
        assert!(
            !err.left_behind,
            "it was removed, so nothing is left behind"
        );
        assert!(!dest.exists(), "a half-written file must not remain");
    }

    /// If even the cleanup deletion fails, the fact that the half-made file was left is attached
    /// to the failure (the caller records it in the history; the re-raising of PR#2694 review P2).
    #[test]
    fn create_and_fill_reports_a_file_it_could_not_remove() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("stuck.bin");
        let err = create_and_fill_with(
            &dest,
            |f| {
                f.write_all(b"half")?;
                Err(std::io::Error::other("disk full"))
            },
            |_| Err(std::io::Error::other("delete denied")),
        )
        .expect_err("should return the write failure");
        assert!(
            err.left_behind,
            "should report that it could not be removed"
        );
        assert!(
            dest.exists(),
            "it really remains (that is why it must be recorded in the history)"
        );
    }

    /// If the destination already exists, it fails without calling `fill` and does not remove the
    /// existing one (what we did not create is not cleaned up).
    #[test]
    fn create_and_fill_leaves_an_existing_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("taken.bin");
        std::fs::write(&dest, b"theirs").unwrap();
        let mut called = false;
        let result = create_and_fill(&dest, |_| {
            called = true;
            Err(std::io::Error::other("unreachable"))
        });
        assert!(result.is_err());
        assert!(!called, "if it exists, the contents are not written");
        assert_eq!(std::fs::read(&dest).unwrap(), b"theirs");
    }

    /// If the `FileName` template cannot be read, it fails without creating the destination (no
    /// empty file is left).
    #[test]
    fn unreadable_file_name_template_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let t = ShellNewTemplate {
            extension: ".txt".to_string(),
            item_name: None,
            display_name: "T".to_string(),
            content: ShellNewContent::FileName(dir.path().join("missing.txt")),
        };
        let dest = dir.path().join("out.txt");
        assert!(create_from_template(&t, &dest).is_err());
        assert!(!dest.exists());
    }
}
