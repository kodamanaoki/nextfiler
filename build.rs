/// The imports of `nextfiler.exe` loaded on first call instead of at startup (#3216, see `main`).
#[cfg(windows)]
const DELAY_LOADED_DLLS: &[&str] = &[
    "advapi32.dll",
    "cfgmgr32.dll",
    "crypt32.dll",
    "dwmapi.dll",
    "mpr.dll",
    "msimg32.dll",
    "oleacc.dll",
    "powrprof.dll",
    "propsys.dll",
    "rpcrt4.dll",
    "rstrtmgr.dll",
    "secur32.dll",
    "uiautomationcore.dll",
    "uxtheme.dll",
    "wintrust.dll",
];

fn main() {
    // Compile resources for Windows
    #[cfg(windows)]
    {
        // Embed the manifest as a resource
        let mut res = winres::WindowsResource::new();
        res.set_manifest_file("nextfiler.exe.manifest");
        res.compile().expect("Failed to compile Windows resources");

        // Compile the SVG resources and put them in **all artifacts** (#1771). What `compile()`
        // emits is only `cargo:rustc-link-arg-bins`, so the SVGs do not get into the binary of
        // the `--lib` unit tests (the `-tests` of `compile_for_tests` also takes effect only on
        // the side of the integration tests in `tests/`). Without them,
        // `ImageLoader::load_svg_as_hicon` always fails, and the tests of the code that bakes the
        // icons turn into a contentless green of "all match at -1".
        let _ = embed_resource::compile_for_everything("resources.rc", [""]);

        // Keep DLLs planted next to the exe out of the process (#3216). A portable exe is often
        // run from Downloads, and the loader searches the exe's folder first for every DLL that
        // is not a KnownDLL — unless told otherwise.
        //
        // Only `nextfiler` gets these arguments (#3358). The other bins (`gen_app_icon`,
        // `gen_third_party_licenses`) are build-time tools that are not shipped, and an entry
        // they happen not to import would make the linker warn (LNK4199) on every build.
        //
        // 0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32 for the exe's own static imports. It does not
        // reach the dependencies of those imports: a System32 DLL built without the flag
        // resolves its own imports, the delay loads its DllMain triggers and the export
        // forwarders it points at with the default search, exe folder first — measured: with
        // the flag alone, ncrypt / DPAPI / CRYPTBASE / SSPICLI / UMPDC / NTASN1 were still taken
        // from the exe's folder before `main`.
        println!("cargo:rustc-link-arg-bin=nextfiler=/DEPENDENTLOADFLAG:0x800");
        // So every static import whose dependency tree leaves the KnownDLLs is delay-loaded: the
        // first call loads it after `main` has run `SetDefaultDllDirectories`, and then the whole
        // tree resolves from System32. `advapi32` is a KnownDLL, but `SystemFunction036`
        // (`getrandom` 0.2) is forwarded to CRYPTBASE, which the forwarder would load from the
        // exe's folder. The list is pinned both ways by `tests/dll_search_order_test.rs`: a new
        // static import fails the test until it is added here or shown to be safe, and an entry
        // the exe no longer imports (`bcrypt.dll` after `ring` left, #3358) fails it until it is
        // removed.
        //
        // Accepted cost: a missing DLL or function is no longer refused by the loader at startup
        // but raises a structured exception (0xC06D007E / 0xC06D007F) at the first call, which
        // the panic hook does not see. Every DLL here ships in System32 on every supported
        // Windows.
        for dll in DELAY_LOADED_DLLS {
            println!("cargo:rustc-link-arg-bin=nextfiler=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bin=nextfiler=delayimp.lib");
    }
}
