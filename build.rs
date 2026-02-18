fn main() {
    // Windows向けリソースコンパイル
    #[cfg(windows)]
    {
        // マニフェストをリソースとして埋め込む
        let mut res = winres::WindowsResource::new();
        res.set_manifest_file("nextfiler.exe.manifest");
        res.compile().expect("Failed to compile Windows resources");

        // SVGリソースをコンパイル
        let _ = embed_resource::compile("resources.rc", [""]);
    }
}
