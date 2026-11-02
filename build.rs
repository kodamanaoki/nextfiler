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
    }
}
