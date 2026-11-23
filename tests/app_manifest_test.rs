//! The executable declares its requested execution level as `asInvoker` (#3240).
//!
//! Without a `trustInfo` element an exe does not state whether it wants elevation. For an x64
//! image neither installer detection nor UAC file/registry virtualization applies, so the app
//! behaves the same either way — **nothing here can be seen by running it**. The declaration
//! states the intent and satisfies the usual binary-analysis rule, so the manifest embedded in
//! the built exe (`build.rs` embeds `nextfiler.exe.manifest` as `RT_MANIFEST` #1) is read back
//! here.

use std::path::Path;
use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::System::LibraryLoader::{
    FindResourceW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW,
    LoadResource, LockResource, SizeofResource,
};
use windows::Win32::UI::WindowsAndMessaging::RT_MANIFEST;
use windows::core::{HSTRING, PCWSTR};

/// `CREATEPROCESS_MANIFEST_RESOURCE_ID`: the manifest the loader uses for an exe.
const CREATEPROCESS_MANIFEST_RESOURCE_ID: usize = 1;

/// The bytes of the `RT_MANIFEST` resource #1 of `exe`, `None` when it has none.
fn embedded_manifest(exe: &Path) -> Option<Vec<u8>> {
    // SAFETY: the module is mapped as a data file (no code runs) and is freed before returning;
    // the resource bytes are copied out while it is still mapped.
    unsafe {
        let module = LoadLibraryExW(
            &HSTRING::from(exe),
            None,
            LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        )
        .unwrap_or_else(|e| panic!("cannot map {}: {e}", exe.display()));
        let resource = FindResourceW(
            Some(module),
            PCWSTR(CREATEPROCESS_MANIFEST_RESOURCE_ID as *const u16),
            RT_MANIFEST,
        );
        let bytes = if resource.is_invalid() {
            None
        } else {
            let size = SizeofResource(Some(module), resource) as usize;
            let data = LoadResource(Some(module), resource)
                .unwrap_or_else(|e| panic!("cannot load the manifest resource: {e}"));
            let pointer = LockResource(data) as *const u8;
            assert!(!pointer.is_null(), "LockResource returned null");
            Some(std::slice::from_raw_parts(pointer, size).to_vec())
        };
        let _ = FreeLibrary(module);
        bytes
    }
}

/// `text` with every `<!-- ... -->` comment removed, so prose in comments is not read as markup.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let end = rest[start..]
            .find("-->")
            .unwrap_or_else(|| panic!("unterminated comment in the manifest"));
        rest = &rest[start + end + 3..];
    }
    out.push_str(rest);
    out
}

/// The value of attribute `name` in the start tag `tag` (`<name ... />`).
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let (found, _) = tag.match_indices(&needle).find(|(at, _)| {
        tag[..*at]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
    })?;
    let start = found + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

fn manifest_text(exe: &Path) -> String {
    let bytes = embedded_manifest(exe)
        .unwrap_or_else(|| panic!("{} has no RT_MANIFEST resource #1", exe.display()));
    String::from_utf8(bytes).expect("the embedded manifest is not UTF-8")
}

#[test]
fn app_exe_requests_as_invoker() {
    let exe = Path::new(env!("CARGO_BIN_EXE_nextfiler"));
    let manifest = without_comments(&manifest_text(exe));

    let levels: Vec<&str> = manifest
        .match_indices("<requestedExecutionLevel")
        .map(|(start, _)| {
            let end = manifest[start..]
                .find('>')
                .expect("unterminated requestedExecutionLevel tag")
                + start;
            &manifest[start..=end]
        })
        .collect();
    assert_eq!(
        levels.len(),
        1,
        "the manifest embedded in {} must carry exactly one requestedExecutionLevel \
         (found {levels:?}); see trustInfo in nextfiler.exe.manifest",
        exe.display()
    );
    let tag = levels[0];
    assert_eq!(attribute(tag, "level"), Some("asInvoker"), "{tag}");
    assert_eq!(attribute(tag, "uiAccess"), Some("false"), "{tag}");

    // The loader reads it only inside trustInfo/security/requestedPrivileges: each opening tag
    // must come before the next one and each closing tag after it, in that nesting order.
    let at = |needle: &str| {
        manifest
            .find(needle)
            .unwrap_or_else(|| panic!("no `{needle}` in the manifest:\n{manifest}"))
    };
    let order = [
        ("<trustInfo", at("<trustInfo")),
        ("<security", at("<security")),
        ("<requestedPrivileges", at("<requestedPrivileges")),
        ("<requestedExecutionLevel", at("<requestedExecutionLevel")),
        ("</requestedPrivileges>", at("</requestedPrivileges>")),
        ("</security>", at("</security>")),
        ("</trustInfo>", at("</trustInfo>")),
    ];
    for pair in order.windows(2) {
        assert!(
            pair[0].1 < pair[1].1,
            "`{}` must come before `{}`: requestedExecutionLevel must sit in \
             trustInfo/security/requestedPrivileges",
            pair[0].0,
            pair[1].0
        );
    }
    let trust = &manifest[order[0].1..order[6].1];
    assert!(
        trust.contains("urn:schemas-microsoft-com:asm.v3")
            || trust.contains("urn:schemas-microsoft-com:asm.v2"),
        "trustInfo is not in the asm.v2/asm.v3 namespace, so the loader ignores it: {trust}"
    );
}

/// The resource read above is the source manifest itself, not one the linker generated or a
/// stale copy: if it were not, the test above would be measuring something else.
#[test]
fn the_embedded_manifest_is_the_source_file() {
    let exe = Path::new(env!("CARGO_BIN_EXE_nextfiler"));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("nextfiler.exe.manifest");
    let expected = std::fs::read_to_string(&source)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", source.display()));
    assert_eq!(
        manifest_text(exe).trim_end_matches('\0').trim(),
        expected.trim(),
        "the manifest embedded in {} differs from {}",
        exe.display(),
        source.display()
    );
}
