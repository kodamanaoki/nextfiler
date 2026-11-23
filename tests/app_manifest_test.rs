//! The executable declares its requested execution level as `asInvoker` (#3240).
//!
//! Without a `trustInfo` element an exe does not state whether it wants elevation. For an x64
//! image neither installer detection nor UAC file/registry virtualization applies, so the app
//! behaves the same either way — **nothing here can be seen by running it**. The declaration
//! states the intent and satisfies the usual binary-analysis rule, so the manifest embedded in
//! the built exe (`build.rs` embeds `nextfiler.exe.manifest` as `RT_MANIFEST` #1) is read back
//! here.

use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;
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

/// The namespace of the root `assembly` element.
const ASM_V1: &str = "urn:schemas-microsoft-com:asm.v1";
/// The namespaces in which the loader reads `trustInfo`.
const TRUST_INFO_NAMESPACES: [&str; 2] = [
    "urn:schemas-microsoft-com:asm.v3",
    "urn:schemas-microsoft-com:asm.v2",
];

/// One `requestedExecutionLevel` element, with every name resolved to its XML namespace.
#[derive(Debug)]
struct ExecutionLevel {
    namespace: String,
    /// (namespace, local name) of each ancestor, root first.
    ancestors: Vec<(String, String)>,
    level: Option<String>,
    ui_access: Option<String>,
}

/// Every element whose local name is `requestedExecutionLevel`, in any namespace and at any
/// depth, so a misplaced or re-namespaced copy is reported rather than skipped.
fn execution_levels(manifest: &str) -> Vec<ExecutionLevel> {
    let mut reader = NsReader::from_str(manifest);
    let mut stack: Vec<(String, String)> = Vec::new();
    let mut found = Vec::new();
    loop {
        let (resolved, event) = reader
            .read_resolved_event()
            .unwrap_or_else(|e| panic!("the manifest is not well-formed XML: {e}"));
        let namespace = match resolved {
            ResolveResult::Bound(namespace) => namespace.into_inner().to_owned(),
            _ => String::new(),
        };
        match event {
            Event::Start(ref element) | Event::Empty(ref element) => {
                let name = element.local_name().into_inner().to_owned();
                if name == "requestedExecutionLevel" {
                    let attribute = |key: &str| {
                        element
                            .try_get_attribute(key)
                            .unwrap_or_else(|e| panic!("bad attribute in {name}: {e}"))
                            .map(|a| a.value.into_owned())
                    };
                    found.push(ExecutionLevel {
                        namespace: namespace.clone(),
                        ancestors: stack.clone(),
                        level: attribute("level"),
                        ui_access: attribute("uiAccess"),
                    });
                }
                if matches!(event, Event::Start(_)) {
                    stack.push((namespace, name));
                }
            }
            Event::End(_) => {
                stack.pop();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    found
}

fn manifest_text(exe: &Path) -> String {
    let bytes = embedded_manifest(exe)
        .unwrap_or_else(|| panic!("{} has no RT_MANIFEST resource #1", exe.display()));
    String::from_utf8(bytes).expect("the embedded manifest is not UTF-8")
}

/// Names are compared after namespace resolution: an element that only looks right as text —
/// `requestedExecutionLevel` with an `xmlns` of its own, or outside `requestedPrivileges` — is
/// not a declaration to the loader, and fails here.
#[test]
fn app_exe_requests_as_invoker() {
    let exe = Path::new(env!("CARGO_BIN_EXE_nextfiler"));
    let levels = execution_levels(&manifest_text(exe));
    assert_eq!(
        levels.len(),
        1,
        "the manifest embedded in {} must carry exactly one requestedExecutionLevel \
         (found {levels:#?}); see trustInfo in nextfiler.exe.manifest",
        exe.display()
    );
    let declared = &levels[0];
    let namespace = declared.namespace.as_str();
    assert!(
        TRUST_INFO_NAMESPACES.contains(&namespace),
        "requestedExecutionLevel is in namespace {namespace:?}, not asm.v3/asm.v2, so the \
         loader ignores it: {declared:#?}"
    );
    // Each ancestor may be in asm.v3 or asm.v2 on its own: Microsoft's own example puts
    // trustInfo/security in asm.v2 and requestedPrivileges/requestedExecutionLevel in asm.v3.
    let names: Vec<&str> = declared
        .ancestors
        .iter()
        .map(|(_, name)| name.as_str())
        .collect();
    assert_eq!(
        names,
        ["assembly", "trustInfo", "security", "requestedPrivileges"],
        "requestedExecutionLevel must sit in assembly/trustInfo/security/requestedPrivileges: \
         {declared:#?}"
    );
    assert_eq!(
        declared.ancestors[0].0, ASM_V1,
        "the root assembly is not in asm.v1: {declared:#?}"
    );
    for (ancestor_namespace, name) in &declared.ancestors[1..] {
        assert!(
            TRUST_INFO_NAMESPACES.contains(&ancestor_namespace.as_str()),
            "{name} is in namespace {ancestor_namespace:?}, not asm.v3/asm.v2, so the loader \
             ignores the declaration: {declared:#?}"
        );
    }
    assert_eq!(
        declared.level.as_deref(),
        Some("asInvoker"),
        "{declared:#?}"
    );
    assert_eq!(
        declared.ui_access.as_deref(),
        Some("false"),
        "{declared:#?}"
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
