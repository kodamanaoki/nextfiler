fn main() {
    // Windows向けリソースコンパイル
    #[cfg(windows)]
    {
        // マニフェストをリソースとして埋め込む
        let mut res = winres::WindowsResource::new();
        res.set_manifest_file("nextfiler.exe.manifest");
        res.compile().expect("Failed to compile Windows resources");

        // SVG リソースをコンパイルし、**すべての成果物**へ載せる（#1771）。`compile()` が出すのは
        // `cargo:rustc-link-arg-bins` だけで、`--lib` のユニットテストのバイナリには
        // SVG が入らない（`compile_for_tests` の `-tests` も `tests/` の統合テスト側にしか
        // 効かない）。入っていないと `ImageLoader::load_svg_as_hicon` が常に失敗し、
        // アイコンを焼くコードのテストが「全部 -1 で一致」という無内容な緑になる。
        let _ = embed_resource::compile_for_everything("resources.rc", [""]);
    }
}
