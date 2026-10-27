//! C ランタイムが静的リンクされていること（#2824）。
//!
//! `.cargo/config.toml` の `+crt-static` が外れると、リリース exe は `VCRUNTIME140.dll` を
//! import し、Visual C++ 再頒布可能パッケージの無い環境で起動しなくなる。開発機には大抵
//! 入っているので、**手元で動かしても気付けない。**
//!
//! 設定はデバッグビルドにも同じ値で効くので、ここではデバッグ版の exe の import 表を読む。
//! 設定が消えたときのほか、環境変数 `RUSTFLAGS` が設定の rustflags を丸ごと上書きした
//! ときも落ちる。配る exe そのものは `packaging/package_release.ps1` が同じ規則で見る。
//!
//! 見るのはテスト自身の exe だけでは足りない。テスト exe は C をビルドする依存（ring /
//! lzma-sys / zstd-sys / unrar_sys）をリンクしないので、そのどれかが /MD でコンパイルされて
//! CRT が混在しても（リンカーは LNK4098 の警告だけで通す）気付けない。アプリ本体の
//! `nextfiler.exe` も読む。

use std::fs;
use std::path::Path;

fn u16_at(bytes: &[u8], offset: usize) -> usize {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]]) as usize
}

fn u32_at(bytes: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

/// RVA をファイル上の位置へ直す。
fn rva_to_offset(bytes: &[u8], sections: usize, count: usize, rva: usize) -> usize {
    for i in 0..count {
        let header = sections + i * 40;
        let virtual_size = u32_at(bytes, header + 8);
        let virtual_address = u32_at(bytes, header + 12);
        let raw_size = u32_at(bytes, header + 16);
        let raw_pointer = u32_at(bytes, header + 20);
        if rva >= virtual_address && rva < virtual_address + virtual_size.max(raw_size) {
            return rva - virtual_address + raw_pointer;
        }
    }
    panic!("RVA {rva:#x} がどのセクションにも入っていない");
}

fn c_string(bytes: &[u8], offset: usize) -> String {
    let end = bytes[offset..].iter().position(|&b| b == 0).unwrap() + offset;
    String::from_utf8_lossy(&bytes[offset..end]).into_owned()
}

/// PE32+ の import と遅延 import の DLL 名（小文字）。
fn imported_dlls(bytes: &[u8]) -> Vec<String> {
    let pe = u32_at(bytes, 0x3C);
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0", "PE シグネチャが無い");
    let coff = pe + 4;
    let section_count = u16_at(bytes, coff + 2);
    let optional = coff + 20;
    assert_eq!(u16_at(bytes, optional), 0x20B, "PE32+ ではない");
    let sections = optional + u16_at(bytes, coff + 16);
    let data_directory = optional + 112;

    let mut names = Vec::new();
    // (データディレクトリの番号, 記述子の大きさ, 記述子の中の名前 RVA の位置)
    for (index, descriptor_size, name_field) in [(1, 20, 12), (13, 32, 4)] {
        let rva = u32_at(bytes, data_directory + index * 8);
        if rva == 0 {
            continue;
        }
        let mut descriptor = rva_to_offset(bytes, sections, section_count, rva);
        loop {
            let name_rva = u32_at(bytes, descriptor + name_field);
            if name_rva == 0 {
                break;
            }
            let name = c_string(
                bytes,
                rva_to_offset(bytes, sections, section_count, name_rva),
            );
            names.push(name.to_ascii_lowercase());
            descriptor += descriptor_size;
        }
    }
    names
}

/// 動的リンクの CRT が持ち込む DLL か。
fn is_dynamic_crt(dll: &str) -> bool {
    dll.starts_with("vcruntime")
        || dll.starts_with("msvcp")
        || dll.starts_with("ucrtbase")
        || dll.starts_with("api-ms-win-crt-")
}

fn assert_links_the_crt_statically(exe: &Path) {
    let bytes = fs::read(exe).unwrap_or_else(|e| panic!("{} を読めない: {e}", exe.display()));
    let dlls = imported_dlls(&bytes);

    // 読み方が壊れて 0 件になると、下の検査は無内容に通る。
    assert!(
        dlls.iter().any(|d| d == "kernel32.dll"),
        "{} の import 表を読めていない（kernel32.dll が見つからない）: {dlls:?}",
        exe.display()
    );

    let crt: Vec<&String> = dlls.iter().filter(|d| is_dynamic_crt(d)).collect();
    assert!(
        crt.is_empty(),
        "{} は C ランタイムを動的リンクしている: {crt:?}\n\
         .cargo/config.toml の +crt-static が外れたか、環境変数 RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS が\
         それを上書きしたか、C をビルドする依存が /MD でコンパイルされている",
        exe.display()
    );
}

#[test]
fn the_app_links_the_crt_statically() {
    assert_links_the_crt_statically(Path::new(env!("CARGO_BIN_EXE_nextfiler")));
}

#[test]
fn the_test_build_links_the_crt_statically() {
    let exe = std::env::current_exe().expect("テストの exe の場所が分からない");
    assert_links_the_crt_statically(&exe);
}

#[test]
fn dynamic_crt_names_are_recognized() {
    for dll in [
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "msvcp140.dll",
        "ucrtbase.dll",
        "api-ms-win-crt-runtime-l1-1-0.dll",
    ] {
        assert!(is_dynamic_crt(dll), "{dll} を CRT と判定できない");
    }
    for dll in [
        "kernel32.dll",
        "api-ms-win-core-synch-l1-2-0.dll",
        "msvcrt.dll",
    ] {
        assert!(!is_dynamic_crt(dll), "{dll} を CRT と誤判定した");
    }
}
