use super::RECYCLE_BIN_PARSING_NAME;
use super::SearchQuery;
use super::VirtualPath;
use super::normalize_path_buf;
use super::trim_url_body_trailing_slashes;
use std::path::{Path, PathBuf};

trait VirtualPathExt {
    fn expect_parent(&self, msg: &str) -> VirtualPath;
    fn expect_join(&self, child: &str) -> VirtualPath;
}

impl VirtualPathExt for VirtualPath {
    fn expect_parent(&self, msg: &str) -> VirtualPath {
        self.parent()
            .unwrap_or_else(|| panic!("{}: path={:?}", msg, self))
    }

    /// 配下を持つ場所であることを前提に `join` する（#1808 で `Option` になった）。
    /// 共有リンクを渡すと落ちるので、そちらは `join` を直に呼んで `None` を見ること。
    fn expect_join(&self, child: &str) -> VirtualPath {
        self.join(child)
            .unwrap_or_else(|| panic!("配下を持つ場所のはず: path={:?}, child={:?}", self, child))
    }
}

#[test]
fn test_display_path() {
    let physical = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
    assert_eq!(physical.to_canonical_url(), "file:///C:/foo/bar");

    let archive = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("images\\pic.jpg"),
    };
    assert_eq!(
        archive.to_canonical_url(),
        "archive:///C:/data.zip!/images/pic.jpg"
    );

    let archive_root = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    assert_eq!(archive_root.to_canonical_url(), "archive:///C:/data.zip!/");
}

#[test]
fn test_parent() {
    // Physical path parent
    let p1 = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
    let parent1 = p1.parent();
    assert_eq!(
        parent1,
        Some(VirtualPath::Physical(PathBuf::from("C:\\foo")))
    );

    // Archive internal parent
    let a1 = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("folder\\sub"),
    };
    let ap1 = a1.parent();
    assert_eq!(
        ap1,
        Some(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("folder"),
        })
    );

    // Archive internal root parent -> Archive root
    let a2 = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("folder"),
    };
    let ap2 = a2.parent();
    assert_eq!(
        ap2,
        Some(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from(""),
        })
    );

    // Archive root parent -> Physical folder
    let a3 = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    let ap3 = a3.parent();
    assert_eq!(ap3, Some(VirtualPath::Physical(PathBuf::from("C:\\"))));
}

#[test]
fn test_join() {
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo"));
    let child = p.expect_join("bar");
    assert_eq!(child, VirtualPath::Physical(PathBuf::from("C:\\foo\\bar")));

    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("folder"),
    };
    let child_a = a.expect_join("file.txt");
    assert_eq!(
        child_a,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("folder\\file.txt"),
        }
    );
}

#[test]
fn test_file_name_physical() {
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar.txt"));
    assert_eq!(p.file_name(), Some("bar.txt".to_string()));

    let root = VirtualPath::Physical(PathBuf::from("C:\\"));
    // Root usually has no file_name in Rust Path, implementation delegates to file_name()
    assert_eq!(root.file_name(), None);
}

#[test]
fn test_file_name_archive_root() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    // Should return archive file name
    assert_eq!(a.file_name(), Some("data.zip".to_string()));
}

#[test]
fn test_file_name_archive_internal() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("folder\\file.txt"),
    };
    assert_eq!(a.file_name(), Some("file.txt".to_string()));
}

#[test]
fn test_is_in_archive() {
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo"));
    assert!(!p.is_in_archive());

    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    assert!(a.is_in_archive());
}

#[test]
fn test_as_physical_path() {
    let p_buf = PathBuf::from("C:\\foo");
    let p = VirtualPath::Physical(p_buf.clone());
    assert_eq!(p.as_physical_path(), Some(&p_buf));

    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    assert_eq!(a.as_physical_path(), None);
}

#[test]
fn test_to_path_buf_archive() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("inner\\file.txt"),
    };
    let pb = a.to_path_buf();
    let expected = PathBuf::from("C:\\data.zip\\inner\\file.txt");
    assert_eq!(pb, expected);
}

#[test]
fn test_to_string_lossy() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("inner\\file.txt"),
    };
    assert_eq!(
        a.to_string_lossy(),
        "archive:///C:/data.zip!/inner/file.txt"
    );
}

#[test]
fn test_unc_paths() {
    let unc = VirtualPath::Physical(PathBuf::from("\\\\server\\share\\folder\\file.txt"));
    assert_eq!(
        unc.to_canonical_url(),
        "file://server/share/folder/file.txt"
    );
    assert_eq!(
        unc.parent(),
        Some(VirtualPath::Physical(PathBuf::from(
            "\\\\server\\share\\folder"
        )))
    );
    assert_eq!(unc.file_name(), Some("file.txt".to_string()));
}

#[test]
fn test_special_characters() {
    let path_str = "C:\\temp\\!@#$%^&()_+-=[]{};',.~.txt";
    let p = VirtualPath::Physical(PathBuf::from(path_str));
    // canonical URL ではセグメントがパーセントエンコードされるため、正確な
    // エンコード結果ではなく往復で元のパスが復元できることを検証する。
    assert_eq!(VirtualPath::from_string(&p.to_canonical_url()), p);
    assert_eq!(
        p.file_name(),
        Some("!@#$%^&()_+-=[]{};',.~.txt".to_string())
    );
}

#[test]
fn test_very_long_path() {
    let mut long_str = String::from("C:\\");
    for _ in 0..50 {
        long_str.push_str("very_long_directory_name\\");
    }
    long_str.push_str("final_file.txt");
    let p = VirtualPath::Physical(PathBuf::from(&long_str));
    assert_eq!(
        p.to_canonical_url(),
        format!("file:///{}", long_str.replace('\\', "/"))
    );
    assert_eq!(p.file_name(), Some("final_file.txt".to_string()));
}

#[test]
fn test_archive_internal_normalization() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("a\\b\\..\\c"),
    };
    // Normalize 実行
    let normalized = a.normalize();
    assert_eq!(normalized.to_canonical_url(), "archive:///C:/data.zip!/a/c");

    // joinの挙動確認
    let joined = a
        .expect_parent("archive parent")
        .expect_join("d")
        .normalize();

    // internal_path: "a\\b" の親は "a"、それに "d" を結合 -> "a\\d"
    // 実際には PathBuf の parent() は Lexical ではないため "a\\b\\.." の親は "a\\b" になる（注意が必要）
    assert_eq!(
        joined,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("a\\d"),
        }
    );
}

#[test]
fn test_normalization_physical() {
    // ".." や "." を含む物理パスの正規化テスト
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar\\..\\baz"));
    let normalized = p.normalize();
    assert_eq!(normalized.to_canonical_url(), "file:///C:/foo/baz");

    let p2 = VirtualPath::Physical(PathBuf::from("C:\\foo\\.\\bar"));
    let normalized2 = p2.normalize();
    assert_eq!(normalized2.to_canonical_url(), "file:///C:/foo/bar");
}

#[test]
fn test_normalization_archive() {
    // アーカイブ内パスの正規化
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("foo/bar/../baz"),
    };

    // 正規化を実行
    let normalized = a.normalize();

    // Windows環境では \ に統一されることを期待
    let display = normalized.to_canonical_url();
    assert_eq!(display, "archive:///C:/data.zip!/foo/baz");
}

#[test]
fn test_mixed_separators() {
    // セパレータの混在
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo/bar\\baz"));
    let normalized = p.normalize();
    // 正規化によりセパレータが統一されることを期待
    assert_eq!(normalized.to_canonical_url(), "file:///C:/foo/bar/baz");
}

#[test]
fn test_extended_unc_path() {
    // \\?\ プレフィックス
    let path_str = "\\\\?\\C:\\Very\\Long\\Path\\...";
    let p = VirtualPath::Physical(PathBuf::from(path_str));
    // canonical URL からの往復で元の物理パスが復元できること
    assert_eq!(VirtualPath::from_string(&p.to_canonical_url()), p);
}

#[test]
fn test_complex_relative_paths() {
    // 複雑な相対パス解決
    let p = VirtualPath::Physical(PathBuf::from("C:\\a\\b\\..\\..\\c"));
    let normalized = p.normalize();
    assert_eq!(normalized.to_canonical_url(), "file:///C:/c");

    // ルートを超えて遡ろうとするケース (C:\..\a -> C:\a となるべきかはPathBufの仕様依存だが、通常はルートで止まるかそのまま残る)
    // RustのPathBuf::pushで ".." を処理する場合、ルートを超えるとそのまま ".." が残ることがあるが、
    // 今回の normalize_path_buf 実装では pop() を使っているので、ルートで止まる挙動になるはず。
    let p2 = VirtualPath::Physical(PathBuf::from("C:\\..\\a"));
    let normalized2 = p2.normalize();
    // C:\ から pop しても C:\ のまま等の挙動を確認
    // WindowsのPathBufの挙動: PathBuf::from("C:\\").pop() は false (親がない)
    // C:\.. -> C:\ となることを期待
    assert_eq!(normalized2.to_canonical_url(), "file:///C:/a");
}

#[test]
fn test_boundary_conditions() {
    // 空パスの物理パス
    let p_empty = VirtualPath::Physical(PathBuf::from(""));
    let normalized = p_empty.normalize();
    assert_eq!(normalized.to_canonical_url(), "file:///");

    // ドライブレターのみ（`C:` はドライブ相対パスなので `C:\` へ補完される）
    let p_drive = VirtualPath::Physical(PathBuf::from("C:"));
    let normalized_drive = p_drive.normalize();
    assert_eq!(normalized_drive.to_canonical_url(), "file:///C:/");

    // カレントディレクトリのみ
    let p_dot = VirtualPath::Physical(PathBuf::from("."));
    let normalized_dot = p_dot.normalize();
    assert_eq!(normalized_dot.to_canonical_url(), "file:///");
}

// #958: ドライブ相対パス（ルート区切り `\` を欠く `X:` / `X:foo`）を
// ドライブルート基準の絶対パスへ揃える。
/// #1489: サーバーだけの UNC は `\server`（先頭の `\` を 1 つ失った別の場所）へ畳まれない。
#[test]
fn normalize_path_buf_keeps_bare_server_unc() {
    for raw in [r"\\server", r"\\server\", "//server", "//server/"] {
        assert_eq!(
            normalize_path_buf(Path::new(raw)),
            PathBuf::from(r"\\server"),
            "{raw}"
        );
    }
    // 共有以下は従来どおり。
    assert_eq!(
        normalize_path_buf(Path::new(r"\\server\share\a\..\b")),
        PathBuf::from(r"\\server\share\b"),
    );
}

#[test]
fn test_normalize_path_buf_drive_relative() {
    // ドライブレター単独 → ドライブルート
    assert_eq!(normalize_path_buf(Path::new("W:")), PathBuf::from(r"W:\"));
    // 既にルートならそのまま（冪等）
    assert_eq!(normalize_path_buf(Path::new(r"W:\")), PathBuf::from(r"W:\"));
    // ドライブ直下の項目パス（一覧生成で `join` した結果に相当）
    assert_eq!(
        normalize_path_buf(Path::new("W:img_01.txt")),
        PathBuf::from(r"W:\img_01.txt")
    );
    assert_eq!(
        normalize_path_buf(Path::new(r"W:foo\bar")),
        PathBuf::from(r"W:\foo\bar")
    );
    // ドライブ相対の `..` もルート基準で解決する
    assert_eq!(
        normalize_path_buf(Path::new(r"W:..\x")),
        PathBuf::from(r"W:\x")
    );
}

/// #1712: 「同じ場所を指しているか」の判定キーは **`normalize()` を通した `VirtualPath`
/// 同士の `==`**。正規 URL 文字列（`to_canonical_url()`）では判定しない。
///
/// 正規 URL は**両方向に外す**:
///
/// - ドライブ相対（#958）を揃えない。`W:` と `W:\` は `file:///W:` / `file:///W:/` に
///   分かれたままで、揃えるのは [`normalize_path_buf`] の側。
/// - Google Drive / Box は綴りに `file_id:表示名` を含むため、**同じフォルダーでも表示名の
///   解決が違う経路で別文字列**になる（`gdrive://` URL から復元した形は表示名が空）。
///   [`VirtualPath`] の `PartialEq` は file_id チェーンだけを見るのでここを取りこぼさない。
#[test]
fn test_same_location_identity_uses_normalized_eq() {
    // ドライブ相対と絶対は同じ場所を指す。
    let relative = VirtualPath::Physical(PathBuf::from("W:"));
    let absolute = VirtualPath::Physical(PathBuf::from(r"W:\"));
    assert_ne!(
        relative, absolute,
        "正規化前に一致してしまうなら、そもそも正規化を挟む理由が無い"
    );
    assert_ne!(
        relative.to_canonical_url(),
        absolute.to_canonical_url(),
        "正規 URL はドライブ相対を揃えない（同一性キーに使うと同じ場所を別物と見る）"
    );
    assert_eq!(
        relative.normalize(),
        absolute.normalize(),
        "正規化した `VirtualPath` 同士は一致すべき"
    );

    // GD は file_id チェーンが同じなら同じ場所。表示名は綴りに出るので正規 URL は割れる。
    let named = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), "マイドライブ".to_string()),
            ("abc123".to_string(), "Work".to_string()),
        ],
    };
    let unnamed = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), String::new()),
            ("abc123".to_string(), String::new()),
        ],
    };
    assert_ne!(
        named.to_canonical_url(),
        unnamed.to_canonical_url(),
        "正規 URL は表示名込み（同一性キーに使うと経路違いで別物と見る）"
    );
    assert_eq!(
        named.normalize(),
        unnamed.normalize(),
        "file_id チェーンが同じなら同じ場所"
    );
}

// #958: `C://Windows`（ドライブレター + 二重スラッシュ）は疑似ルートではなく物理パス。
// 判定は `normalize_path_buf` と `parent()` で共有しているので、両方で物理パスとして
// 扱われる。単純な `contains("://")` に戻すと `parent()` がセクション見出し扱いで
// `None` を返すようになる。
#[test]
fn test_drive_letter_with_double_slash_is_not_pseudo_root() {
    assert!(super::is_pseudo_root_path(Path::new("onedrive-root://")));
    assert!(!super::is_pseudo_root_path(Path::new("C://Windows")));
    assert_eq!(
        normalize_path_buf(Path::new("C://Windows")).as_os_str(),
        r"C:\Windows"
    );

    let parent = VirtualPath::Physical(PathBuf::from("C://Windows"))
        .parent()
        .expect("`C://Windows` の親が疑似ルート扱いで失われた");
    match parent {
        VirtualPath::Physical(p) => {
            assert_eq!(normalize_path_buf(&p).as_os_str(), r"C:\");
        }
        other => panic!("物理パス以外の親が返った: {:?}", other),
    }
}

/// #1302: 「URL の形か」の唯一の規則。アドレスバー入力の正規化・疑似ルート判定・未対応
/// スキームの切り分けがこの 1 つを共有するので、ここが崩れると 3 者が同時に食い違う。
///
/// 表で持つのは、真の側だけを並べても**偽であるべき入力を巻き込んでいない**ことが言えない
/// ため。ローカルパスの各形（ドライブレター / UNC / 相対 / アーカイブ成分 / シェル名）を
/// 同じ表に入れて、片側だけの緩和・厳格化が必ずどちらかの行を割るようにしてある。
#[test]
fn test_url_scheme_accepts_only_real_schemes() {
    use super::url_scheme;

    // スキームとして受けるもの（`://` を含まないスキーム名を返す）
    for (input, expected) in [
        ("dropbox://home", "dropbox"),
        ("foo://bar", "foo"),
        ("gdrive://root", "gdrive"),
        ("onedrive-root://", "onedrive-root"),
        (
            "sharepoint-site://https://contoso.sharepoint.com",
            "sharepoint-site",
        ),
        ("archive:///C:/work/src.zip!/docs", "archive"),
        ("https://www.dropbox.com/home", "https"),
        ("ms-excel://ofe/open", "ms-excel"),
        ("webdav+1://host", "webdav+1"),
    ] {
        assert_eq!(url_scheme(input), Some(expected), "input={input:?}");
    }

    // スキームではないもの。ドライブレター（1 文字）・UNC・相対・シェル名前空間・
    // ネイティブ表記のアーカイブ内パスは、今までどおり物理パスとして通す。
    for input in [
        r"C:\Users",
        "C://Windows",
        "c://",
        r"\\server\share",
        r"\\server\share://x",
        "//server/share",
        r"C:\work\src.zip\docs",
        "::{645FF040-5081-101B-9F08-00AA002F954E}",
        "shell:Desktop",
        "1drv://x",
        "://x",
        "",
        "dropbox:/home",
    ] {
        assert_eq!(url_scheme(input), None, "input={input:?}");
    }
}

// #958: ドライブ相対の補完が他のパス形を壊さないこと。
#[test]
fn test_normalize_path_buf_preserves_other_forms() {
    // 通常の絶対パス（`.` / `..` の解決は従来どおり）
    assert_eq!(
        normalize_path_buf(Path::new(r"C:\a\b\..\.\c")),
        PathBuf::from(r"C:\a\c")
    );
    // UNC / `\\?\` プレフィックスは補完対象外（判定が `Prefix::Disk` 限定であるため）
    assert_eq!(
        normalize_path_buf(Path::new(r"\\server\share\foo")),
        PathBuf::from(r"\\server\share\foo")
    );
    assert_eq!(
        normalize_path_buf(Path::new(r"\\?\C:\Very\Long")),
        PathBuf::from(r"\\?\C:\Very\Long")
    );
    // verbatim ドライブ単独形。判定を `VerbatimDisk` へ広げると `\\?\C:\` になって
    // verbatim パスの表記が変わる。`PathBuf` の `==` は components 比較で末尾区切りの
    // 差を吸収してしまうので、ここは文字列として比較する。
    assert_eq!(
        normalize_path_buf(Path::new(r"\\?\C:")).as_os_str(),
        r"\\?\C:"
    );
    // ドライブレター + 二重スラッシュは物理パス。疑似ルートの素通しに巻き込まれず、
    // 通常どおり `\` 区切りへ直る（`SHCreateItemFromParsingName` は `/` 混じりを拒否する）。
    // ここも `PathBuf` の `==` では `C://Windows` と `C:\Windows` が等しくなるため
    // 文字列として比較する。
    assert_eq!(
        normalize_path_buf(Path::new("C://Windows")).as_os_str(),
        r"C:\Windows"
    );
    // ルート相対（`\foo`）はドライブを持たない。PathResolver によるドライブ補完に
    // 委ねるため、ここでは絶対パス化しない。
    assert_eq!(
        normalize_path_buf(Path::new(r"\foo\bar")),
        PathBuf::from(r"\foo\bar")
    );
    // 疑似ルートは素通し（components を通すと `://` が `:` に畳まれて壊れる）。
    // `PathBuf` 同士の `==` は components の比較なので `drives://` と `drives:` が
    // 等しくなってしまう。素通しが壊れたことを検出するため文字列として比較する。
    for pseudo in [
        "onedrive-root://",
        "sharepoint-root://",
        "drives://",
        "cloud://",
        "pinned://",
        "wsl://",
        "onedrive-root://a/b",
    ] {
        assert_eq!(normalize_path_buf(Path::new(pseudo)).as_os_str(), pseudo);
    }
}

#[test]
fn test_shell_path_creation_and_display() {
    let shell_path =
        VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
    assert!(shell_path.is_shell());
    assert_eq!(
        shell_path.to_canonical_url(),
        "shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
    );
}

/// ごみ箱判定（#1326）。復元系コマンドの有効条件がこれ 1 つに乗るので、**ごみ箱そのもの**を
/// 指す表記のゆれ（大小文字・末尾の区切り）で落ちないことを固定する。
#[test]
fn is_recycle_bin_covers_the_bin_itself() {
    let bin = VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string());
    assert!(bin.is_recycle_bin());
    // config から読み戻したパスは小文字で来ることがある。
    assert!(
        VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_lowercase()).is_recycle_bin(),
        "GUID の大小文字で判定が変わってはいけない"
    );
    // 末尾の区切りだけの違いも同じ場所。
    assert!(VirtualPath::from_shell(format!(r"{RECYCLE_BIN_PARSING_NAME}\")).is_recycle_bin());
}

/// ごみ箱**以外**は偽。ここが緩いと、通常フォルダーでも復元がパレットに載る（#1326 の症状）。
#[test]
fn is_recycle_bin_rejects_other_locations() {
    // 別のシェル名前空間（PC）。
    assert!(
        !VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string())
            .is_recycle_bin()
    );
    // ローカルの実体パス。`$Recycle.Bin` の実体を開いていてもシェル名前空間ではない
    // （`undelete` verb を持たないので復元はできない）。**ごみ箱の中のフォルダーへ入った
    // ときのカレントがまさにこの形**（下の `descending_into_a_deleted_folder_lands_on_a_physical_path`）。
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21")).is_recycle_bin());
    assert!(
        !VirtualPath::Physical(PathBuf::from(
            r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA"
        ))
        .is_recycle_bin()
    );
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\work")).is_recycle_bin());
}

/// ごみ箱の中のフォルダーへ入った先は [`VirtualPath::Physical`]（#1564 / #1604 の実測）。
///
/// **ここが「配下を含むで見なくてよい」根拠**。ごみ箱を列挙して得る子の解析名は
/// `C:\$Recycle.Bin\{SID}\$R…` という絶対パス（`SIGDN_DESKTOPABSOLUTEPARSING`）なので、
/// 一覧のダブルクリックと同じ導出（`child_for_listing_item`）を通すと `Shell` ではなく
/// `Physical` になる。`::{645FF040-…}\<名前>` という形はここでも作られないし、シェル自身も
/// 解決しない（`shell_filesystem.rs` の `the_shell_does_not_resolve_a_path_below_the_bin`）。
#[test]
fn descending_into_a_deleted_folder_lands_on_a_physical_path() {
    let bin = VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string());
    // 実測した解析名の形（SID と `$R…` 名は環境ごとに変わるが、絶対パスであることが要点）。
    let child = bin.child_for_listing_item(
        r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA",
        "DeletedFolder",
    );
    assert!(
        matches!(child, VirtualPath::Physical(_)),
        "ごみ箱の子は絶対パスなので Physical になる（実際は {child:?}）"
    );
    assert!(
        !child.is_recycle_bin(),
        "降りた先はシェル名前空間ではない＝個別の「元に戻す」を出してはいけない"
    );
    // 導出はこの形のままだが、**この形へは遷移しない**（#1672）。作られたパスを開く側
    // （`Navigator::prepare_set_path`）が下の述語で落とす。
    assert!(child.is_recycle_bin_internal());
}

/// ごみ箱の**内部表現**の真理値表（#1672）。ここが唯一の根拠なので、真になる形と偽になる形を
/// 1 か所に並べて固定する。
#[test]
fn is_recycle_bin_internal_covers_every_shape_that_opening_a_bin_item_produces() {
    // 一覧・ツリーが持つ子のパス（#1564 の実測形。SID と `$R…` 名は環境ごとに変わる）。
    assert!(
        VirtualPath::Physical(PathBuf::from(
            r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA"
        ))
        .is_recycle_bin_internal()
    );
    // 深さは問わない（削除済みフォルダーの中まで降りた形）。
    assert!(
        VirtualPath::Physical(PathBuf::from(
            r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA\sub\deep.txt"
        ))
        .is_recycle_bin_internal()
    );
    // ごみ箱フォルダーそのものと SID 層も内部表現（アドレスバー直打ちで到達しうる）。
    assert!(VirtualPath::Physical(PathBuf::from(r"C:\$Recycle.Bin")).is_recycle_bin_internal());
    assert!(
        VirtualPath::Physical(PathBuf::from(r"D:\$Recycle.Bin\S-1-5-21")).is_recycle_bin_internal(),
        "ボリュームごとに実体があるので C: 限定にしてはいけない"
    );
    // 綴りの大小はボリュームによって割れる（FAT32 は `$RECYCLE.BIN`）。
    assert!(
        VirtualPath::Physical(PathBuf::from(r"E:\$RECYCLE.BIN\S-1-5-21\$RABCDEF"))
            .is_recycle_bin_internal()
    );
    // verbatim（`\\?\C:`）もドライブなので同じ扱い（長いパスの正規化で現れる）。
    assert!(
        VirtualPath::Physical(PathBuf::from(r"\\?\C:\$Recycle.Bin\S-1-5-21\$RABCDEF"))
            .is_recycle_bin_internal()
    );
    // `current.join(name)` が組み立てるシェル配下形（`IDM_FILE_OPEN` / パレット Open）。
    assert!(
        VirtualPath::from_shell(format!(r"{RECYCLE_BIN_PARSING_NAME}\DeletedFolder"))
            .is_recycle_bin_internal()
    );
    assert!(
        VirtualPath::from_shell(format!(
            "{}/DeletedFolder",
            RECYCLE_BIN_PARSING_NAME.to_lowercase()
        ))
        .is_recycle_bin_internal(),
        "GUID の大小文字と区切りの向きで判定が変わってはいけない"
    );

    // ── ここから偽 ──
    // ごみ箱そのものは開ける場所（ここを真にすると、ごみ箱自体が開けなくなる）。
    assert!(
        !VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string()).is_recycle_bin_internal()
    );
    assert!(
        !VirtualPath::from_shell(format!(r"{RECYCLE_BIN_PARSING_NAME}\")).is_recycle_bin_internal(),
        "末尾の区切りだけの違いはルート"
    );
    // 名前が似ているだけの普通のファイル・フォルダー（前方一致で見ると巻き込む）。
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"C:\$Recycle.Bin.bak")).is_recycle_bin_internal()
    );
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\work\report.txt")).is_recycle_bin_internal());
    // **ボリューム直下でない同名フォルダー**（PR#1685 レビュー P2）。`$Recycle.Bin` は一般の
    // ディレクトリ名として作れるので、深さを問わず照合すると利用者のフォルダーが開けなくなる。
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"C:\work\$Recycle.Bin")).is_recycle_bin_internal()
    );
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"C:\work\$Recycle.Bin\notes.txt"))
            .is_recycle_bin_internal()
    );
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"\\server\share\docs\$Recycle.Bin\notes.txt"))
            .is_recycle_bin_internal()
    );
    // **UNC は共有のルート直下でも偽**（PR#1685 再レビュー）。ごみ箱の列挙が返すのは
    // `SIGDN_DESKTOPABSOLUTEPARSING`＝ローカルドライブの絶対パスだけで、この形は出てこない。
    // 一方 `\\server\share\$Recycle.Bin` は利用者が共有のルートに作れる普通のディレクトリ。
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"\\server\share\$Recycle.Bin\notes.txt"))
            .is_recycle_bin_internal()
    );
    assert!(
        !VirtualPath::Physical(PathBuf::from(
            r"\\server\share\$Recycle.Bin\S-1-5-21\$RABCDEF"
        ))
        .is_recycle_bin_internal()
    );
    // ルートを持たないパス（ドライブ相対・相対）は「ボリューム直下」だと言えない。
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:$Recycle.Bin")).is_recycle_bin_internal());
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"$Recycle.Bin\$R1MRPYA")).is_recycle_bin_internal()
    );
    // 別のシェル名前空間。
    assert!(
        !VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string())
            .is_recycle_bin_internal()
    );
}

/// **ごみ箱を基点にした検索そのものは開ける**（#1586 と両立する, #1672）。
///
/// `Search` は基底へ再帰するので、基底がごみ箱ルートなら偽（検索結果の一覧は出る）、
/// 基底が内部表現なら真（その項目を開く操作は止まる）。ここを一律に真へ倒すと、
/// #1586 で通した「ごみ箱を検索して復元する」導線が丸ごと消える。
#[test]
fn is_recycle_bin_internal_passes_a_search_over_the_bin_but_not_its_results() {
    let over_bin = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(
            RECYCLE_BIN_PARSING_NAME.to_string(),
        )),
        query: Box::new(SearchQuery::new("report")),
    };
    assert!(!over_bin.is_recycle_bin_internal(), "検索の一覧は開ける");
    assert!(
        over_bin.is_recycle_bin(),
        "文脈としてはごみ箱のまま（#1586）"
    );

    // 検索結果の項目を開いたとき（`child_for_listing_item` は行のロケーションをそのまま使う）。
    let hit = over_bin.child_for_listing_item(
        r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA",
        "DeletedFolder",
    );
    assert!(hit.is_recycle_bin_internal());

    // 入れ子アーカイブ（`archive://C:\$Recycle.Bin\…\$R….zip` を手打ちする経路）も基底で見る。
    let in_archive = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from(
            r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA.zip",
        ))),
        internal_path: PathBuf::from("inner"),
    };
    assert!(in_archive.is_recycle_bin_internal());
}

/// 「ごみ箱の文脈にいるか」と「解析名がごみ箱そのものか」は別の述語（#1586 / #1604）。
///
/// **比較の中身は同じで、違うのは入力の型と `Search` の扱い。** 検索の基点として引き受けて
/// よいかを文脈の側で判定してはいけない——透過した結果、解析名ではない `search://…` を
/// `SHCreateItemFromParsingName` へ渡すことになる（PR#1603 レビュー P2）。
///
/// 配下の形（`::{645FF040-…}\<名前>`）はどちらも偽。シェルが解決せず、生成もされない
/// （#1604 の実測。以前は文脈の側だけ真にしていたが、その形は存在しなかった）。
#[test]
fn the_context_predicate_differs_from_the_parsing_name_one_only_in_search_transparency() {
    use super::is_recycle_bin_root_parsing_name;

    let root = RECYCLE_BIN_PARSING_NAME;
    assert!(is_recycle_bin_root_parsing_name(root));
    // GUID の大小文字では変わらない（config から小文字で戻る経路がある）。
    assert!(is_recycle_bin_root_parsing_name(&root.to_lowercase()));
    // 末尾の区切りだけの違いはルートとして扱う。
    assert!(is_recycle_bin_root_parsing_name(&format!("{root}\\")));
    // 別のシェル名前空間は偽。
    assert!(!is_recycle_bin_root_parsing_name(
        "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
    ));

    // 配下の形は両方とも偽。
    let below = format!(r"{root}\DeletedFolder");
    assert!(!is_recycle_bin_root_parsing_name(&below));
    assert!(!VirtualPath::from_shell(below).is_recycle_bin());

    // 唯一の違いは `Search`。文脈の側だけが基点まで透過し、生の解析名を見る側は
    // 透過しない——`to_fs_path()` が返すのは解析名ではなく `search://…` の URL。
    let over_bin = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(root.to_string())),
        query: Box::new(SearchQuery::new("report")),
    };
    assert!(over_bin.is_recycle_bin());
    assert!(!is_recycle_bin_root_parsing_name(
        &over_bin.to_fs_path().to_string_lossy()
    ));
}

/// ごみ箱を基点にした検索結果も「ごみ箱の文脈」（#1586）。
///
/// 検索結果のカレントは [`VirtualPath::Search`] で、**項目の実体パスは
/// `C:\$Recycle.Bin\…\$R…` というローカルの物理パス**（`SIGDN_DESKTOPABSOLUTEPARSING`, #1564）。
/// つまり項目側からはごみ箱だと判定できず、基点を透過する以外に判定の手がかりが無い。
#[test]
fn is_recycle_bin_sees_through_a_search_over_the_bin() {
    let query = SearchQuery::new("report");
    let over_bin = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(
            RECYCLE_BIN_PARSING_NAME.to_string(),
        )),
        query: Box::new(query.clone()),
    };
    assert!(
        over_bin.is_recycle_bin(),
        "ごみ箱を基点にした検索結果から復元へ到達できなければならない"
    );

    // 通常フォルダーを基点にした検索結果は偽。ここが緩いと、どこで検索しても
    // 復元がパレットに載る（#1326 が潰した症状の再来）。
    let over_folder = VirtualPath::Search {
        base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\work"))),
        query: Box::new(query.clone()),
    };
    assert!(!over_folder.is_recycle_bin());

    // 別のシェル名前空間（PC）を基点にした検索も偽。
    let over_pc = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string(),
        )),
        query: Box::new(query),
    };
    assert!(!over_pc.is_recycle_bin());
}

/// ごみ箱基点の検索 URL が往復すること（#1586）。往復が壊れると、タブの復元・履歴・
/// 登録フォルダーから戻ったときだけ基点が失われ、復元の導線が静かに消える。
#[test]
fn search_over_the_recycle_bin_round_trips_through_its_url() {
    let original = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(
            RECYCLE_BIN_PARSING_NAME.to_string(),
        )),
        query: Box::new(SearchQuery::new("report")),
    };
    let url = original.to_canonical_url();
    assert_eq!(
        url,
        format!("search://shell://{RECYCLE_BIN_PARSING_NAME}?q=report")
    );
    let restored = VirtualPath::from_string(&url);
    assert_eq!(restored, original);
    assert!(restored.is_recycle_bin());
}

#[test]
fn test_shell_path_parent() {
    let shell_path =
        VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
    assert_eq!(shell_path.parent(), None);
}

#[test]
fn test_shell_path_join() {
    let shell_path = VirtualPath::from_shell("::{20D04FE0}".to_string());
    let joined = shell_path.expect_join("ChildFolder");
    assert_eq!(
        joined,
        VirtualPath::Shell("::{20D04FE0}\\ChildFolder".to_string())
    );
}

#[test]
fn test_shell_path_file_name() {
    let shell_path = VirtualPath::from_shell("::{20D04FE0}\\ChildFolder".to_string());
    assert_eq!(shell_path.file_name(), Some("ChildFolder".to_string()));
}

#[test]
fn test_shell_path_conversion() {
    let shell_path = VirtualPath::from_shell("::{20D04FE0}".to_string());
    assert_eq!(shell_path.as_physical_path(), None);
    assert_eq!(shell_path.to_path_buf(), PathBuf::from("::{20D04FE0}"));
    assert_eq!(shell_path.normalize(), shell_path);
}

#[test]
fn test_from_string() {
    // Physical cases
    assert!(matches!(
        VirtualPath::from_string(""),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("   "),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("file.txt"),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("shellextension"),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("C:\\Windows"),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("/usr/bin"),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("\\\\server\\share"),
        VirtualPath::Physical(_)
    ));

    // Shell cases
    assert!(matches!(
        VirtualPath::from_string("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
        VirtualPath::Shell(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("::{"),
        VirtualPath::Shell(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("shell:AppsFolder"),
        VirtualPath::Shell(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("shell:"),
        VirtualPath::Shell(_)
    ));
}

#[test]
fn test_normalize_reserved_names() {
    // Windows 予約デバイス名がパニックせずに正規化されることを確認
    let reserved = vec!["CON", "PRN", "AUX", "NUL", "COM1", "LPT1"];
    for name in reserved {
        let p = VirtualPath::Physical(PathBuf::from(name));
        let normalized = p.normalize();
        // 予約名はそのまま維持されるべき
        assert_eq!(normalized.to_canonical_url(), format!("file:///{}", name));
    }

    // 親ディレクトリ解決との組み合わせ
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\..\\CON"));
    let normalized = p.normalize();
    assert_eq!(normalized.to_canonical_url(), "file:///C:/CON");
}

#[test]
fn test_sharepoint_path_creation_and_display() {
    // SharePoint URL はエンコード済みで格納・表示される
    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt"
            .to_string(),
    };
    assert!(sp.is_sharepoint());
    assert_eq!(
        sp.to_canonical_url(),
        "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt"
    );

    let sp_root = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents".to_string(),
    };
    assert_eq!(
        sp_root.to_canonical_url(),
        "https://contoso.sharepoint.com/sites/team/Shared%20Documents"
    );
}

#[test]
fn test_address_bar_path_decodes_url() {
    // SharePoint: パーセントエンコードされたセグメントがデコードされる
    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder%23name"
            .to_string(),
    };
    assert_eq!(
        sp.address_bar_path(),
        "https://contoso.sharepoint.com/sites/team/Shared Documents/folder#name"
    );

    // OneDrive: 同様にデコードされる
    let od = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user/Documents/My%20Folder".to_string(),
    };
    assert_eq!(
        od.address_bar_path(),
        "https://contoso-my.sharepoint.com/personal/user/Documents/My Folder"
    );

    // 物理パスはそのまま
    let phys = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
    assert_eq!(phys.address_bar_path(), "C:\\foo\\bar");

    // 末尾 \ は除去される
    let phys_trailing = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar\\"));
    assert_eq!(phys_trailing.address_bar_path(), "C:\\foo\\bar");

    // ドライブルートの末尾 \ は保持される
    let drive_root = VirtualPath::Physical(PathBuf::from("C:\\"));
    assert_eq!(drive_root.address_bar_path(), "C:\\");

    // エンコードなしのURLはそのまま返る（冪等）
    let sp_plain = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/team/Library".to_string(),
    };
    assert_eq!(
        sp_plain.address_bar_path(),
        "https://contoso.sharepoint.com/sites/team/Library"
    );

    // Google Drive: スラッシュ区切り（スペースなし）
    let gd = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), "Google Drive".to_string()),
            ("abc123".to_string(), "My Folder".to_string()),
            ("def456".to_string(), "Sub Folder".to_string()),
        ],
    };
    assert_eq!(gd.address_bar_path(), "Google Drive/My Folder/Sub Folder");

    // Google Drive ルートのみ
    let gd_root = VirtualPath::GoogleDrive {
        segments: vec![("root".to_string(), "Google Drive".to_string())],
    };
    assert_eq!(gd_root.address_bar_path(), "Google Drive");
}

#[test]
fn test_to_input_default_local_is_native_and_roundtrips() {
    // ローカルパスはネイティブ表記（file:// にならない）
    let phys = VirtualPath::Physical(PathBuf::from("C:\\foo\\My Docs"));
    assert_eq!(phys.to_input_default(), "C:\\foo\\My Docs");
    // from_string で Physical に復元できる（round-trip）
    assert_eq!(VirtualPath::from_string(&phys.to_input_default()), phys);

    // UNC パスもネイティブ表記で round-trip する
    let unc = VirtualPath::Physical(PathBuf::from("\\\\server\\share\\folder"));
    assert_eq!(unc.to_input_default(), "\\\\server\\share\\folder");
    assert_eq!(VirtualPath::from_string(&unc.to_input_default()), unc);
}

#[test]
fn test_to_input_default_cloud_keeps_canonical_url() {
    // Google Drive は正規 URL（gdrive://）を保持し round-trip する
    let gd = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), "Google Drive".to_string()),
            ("abc123".to_string(), "My Folder".to_string()),
        ],
    };
    assert_eq!(gd.to_input_default(), gd.to_canonical_url());
    assert!(gd.to_input_default().starts_with("gdrive://"));
    assert_eq!(VirtualPath::from_string(&gd.to_input_default()), gd);

    // アーカイブは archive:// を保持する（address_bar_path だと Physical に誤判定される）
    let archive = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("images\\pic.jpg"),
    };
    assert_eq!(archive.to_input_default(), archive.to_canonical_url());
    assert!(archive.to_input_default().starts_with("archive://"));
    assert_eq!(
        VirtualPath::from_string(&archive.to_input_default()),
        archive
    );
}

#[test]
fn test_from_string_empty_body_scheme_resolves_to_root() {
    // #773: 空ボディのクラウドスキームがそれぞれのルートへ解決されることを固定する。
    // アドレスバー正規化（navigation.rs）が `://` を保護した後、from_string がルートを返す。
    assert_eq!(
        VirtualPath::from_string("box://"),
        VirtualPath::Box {
            segments: vec![("0".to_string(), "Box".to_string())],
        }
    );
    assert_eq!(
        VirtualPath::from_string("gdrive://"),
        VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        }
    );
    assert_eq!(
        VirtualPath::from_string("pcloud://"),
        VirtualPath::PCloud {
            segments: vec![("d0".to_string(), "pCloud".to_string())],
        }
    );
    // ルートは各々の canonical URL と round-trip する。
    let box_root = VirtualPath::Box {
        segments: vec![("0".to_string(), "Box".to_string())],
    };
    assert_eq!(
        VirtualPath::from_string(&box_root.to_input_default()),
        box_root
    );
}

#[test]
fn test_normalize_https_url_for_input() {
    // 未エンコードのスペースをエンコードする
    let result = super::url_normalizer::normalize_https_url_for_input(
        "https://contoso.sharepoint.com/sites/Team/Shared Documents",
    );
    assert_eq!(
        result,
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents"
    );

    // エンコード済みはそのまま（冪等）
    let result2 = super::url_normalizer::normalize_https_url_for_input(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
    );
    assert_eq!(
        result2,
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents"
    );

    // # をパス内のフォルダー名として扱い %23 にエンコード
    let result3 = super::url_normalizer::normalize_https_url_for_input(
        "https://contoso.sharepoint.com/sites/Team/Docs/Q#A",
    );
    assert_eq!(
        result3,
        "https://contoso.sharepoint.com/sites/Team/Docs/Q%23A"
    );

    // クエリ文字列は保持される（OneDrive ポータル URL 用）
    let result4 = super::url_normalizer::normalize_https_url_for_input(
        "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments",
    );
    assert_eq!(
        result4,
        "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments"
    );
}

#[test]
fn test_from_string_decoded_url() {
    // 未エンコード入力 → 内部はエンコード済み形式
    let sp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/Team/Shared Documents/My Folder",
    );
    assert_eq!(
        sp,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Folder"
                .to_string(),
        }
    );

    // # を含む入力 → %23 にエンコード
    let sp2 = VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/Docs/Q#A");
    assert_eq!(
        sp2,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Docs/Q%23A".to_string(),
        }
    );
}

#[test]
fn test_sharepoint_path_parent() {
    // SharePoint URL はエンコード済みで格納されるため、
    // テスト用 URL も正規形（エンコード済み）で構築する。
    let sp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt",
    );
    let parent = sp.parent();
    assert_eq!(
        parent,
        Some(VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder".to_string(),
        })
    );

    let parent_of_parent = parent
        .expect("sp parent should exist")
        .expect_parent("sharepoint grandparent");
    assert_eq!(
        parent_of_parent,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents".to_string(),
        }
    );

    // ライブラリルートには親がない
    let root_parent = parent_of_parent.parent();
    assert_eq!(root_parent, None);
}

#[test]
fn test_sharepoint_path_join() {
    let sp_root = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/test/Library".to_string(),
    };
    let joined = sp_root.expect_join("folder").expect_join("file.txt");
    assert_eq!(
        joined,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Library/folder/file.txt".to_string(),
        }
    );
}

#[test]
fn test_sharepoint_path_file_name() {
    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/test/Library/folder/file.txt".to_string(),
    };
    assert_eq!(sp.file_name(), Some("file.txt".to_string()));

    // エンコード済みで格納された URL から file_name() はデコードして返す
    let sp_root = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents".to_string(),
    };
    assert_eq!(sp_root.file_name(), Some("Shared Documents".to_string()));
}

#[test]
fn test_sharepoint_from_string() {
    // スペースを含む URL を入力しても、格納時はエンコード済み形式になる
    let path_str = "https://contoso.sharepoint.com/sites/test/Shared Documents/folder/child";
    let parsed = VirtualPath::from_string(path_str);
    assert_eq!(
        parsed,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents/folder/child"
                .to_string(),
        }
    );

    let root_str = "https://contoso.sharepoint.com/sites/test/Shared Documents";
    let root_parsed = VirtualPath::from_string(root_str);
    assert_eq!(
        root_parsed,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents".to_string(),
        }
    );

    // sp:// は Physical として扱われる（旧スキームは非サポート）
    assert!(matches!(
        VirtualPath::from_string("sp://contoso.com/sites/test/drive_id/folder"),
        VirtualPath::Physical(_)
    ));
}

#[test]
fn test_parse_sharepoint_https_url() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder1";
    let parsed = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: parsed_url } = parsed else {
        panic!("Should be parsed as SharePoint");
    };
    // SharePoint URL はエンコード済みで格納される（OneDrive と同じ設計）
    assert_eq!(
        parsed_url,
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder1"
    );
}

// ─── OneDrive テスト ───────────────────────────────────────────

#[test]
fn test_is_onedrive_url() {
    // Consumer OneDrive
    assert!(matches!(
        VirtualPath::from_string("https://onedrive.live.com/Documents/folder"),
        VirtualPath::OneDrive { .. }
    ));
    // OneDrive for Business
    assert!(matches!(
        VirtualPath::from_string(
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
        ),
        VirtualPath::OneDrive { .. }
    ));
    // 通常の SharePoint は OneDrive にならない
    assert!(matches!(
        VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/Shared Documents"),
        VirtualPath::SharePoint { .. }
    ));
    // -my.sharepoint.com でも /sites/ があれば SharePoint
    assert!(matches!(
        VirtualPath::from_string("https://contoso-my.sharepoint.com/sites/Team/Docs"),
        VirtualPath::SharePoint { .. }
    ));
    // -my.sharepoint.com のルートURL は OneDrive として扱う
    assert!(matches!(
        VirtualPath::from_string("https://contoso-my.sharepoint.com/"),
        VirtualPath::OneDrive { .. }
    ));
}

#[test]
fn test_onedrive_display_path() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/folder".to_string(),
    };
    assert_eq!(
        od.to_canonical_url(),
        "https://onedrive.live.com/Documents/folder"
    );
}

#[test]
fn test_onedrive_file_name() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/folder/file.txt".to_string(),
    };
    assert_eq!(od.file_name(), Some("file.txt".to_string()));

    let od_root = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    assert_eq!(od_root.file_name(), Some("Documents".to_string()));
}

#[test]
fn test_onedrive_join() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    let joined = od.expect_join("subfolder").expect_join("file.txt");
    assert_eq!(
        joined,
        VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/subfolder/file.txt".to_string(),
        }
    );
}

#[test]
fn test_onedrive_parent_consumer() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/folder/file.txt".to_string(),
    };
    assert_eq!(
        od.parent(),
        Some(VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/folder".to_string(),
        })
    );
    assert_eq!(
        od.expect_parent("onedrive consumer folder")
            .expect_parent("onedrive consumer documents"),
        VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        }
    );
    // `Documents` はルート直下の普通のフォルダーで、親はドライブルート（0 段, #2790）。
    // ドライブルートからは上に行けない。
    let drive_root = od
        .expect_parent("onedrive consumer folder")
        .expect_parent("onedrive consumer documents")
        .expect_parent("onedrive consumer drive root");
    assert_eq!(
        drive_root,
        VirtualPath::OneDrive {
            url: "https://onedrive.live.com".to_string(),
        }
    );
    assert_eq!(drive_root.parent(), None);
}

#[test]
fn test_onedrive_parent_business() {
    let od = VirtualPath::OneDrive {
        url:
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder/file.txt"
                .to_string(),
    };
    assert_eq!(
        od.parent(),
        Some(VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
                .to_string(),
        })
    );
    assert_eq!(
        od.expect_parent("onedrive business folder")
            .expect_parent("onedrive business documents"),
        VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
                .to_string(),
        }
    );
    // Documents がルート → None
    assert_eq!(
        od.expect_parent("onedrive business folder")
            .expect_parent("onedrive business documents")
            .parent(),
        None
    );
}

#[test]
fn test_onedrive_normalize() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/a/../b/./c".to_string(),
    };
    assert_eq!(
        od.normalize(),
        VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/b/c".to_string(),
        }
    );
}

#[test]
fn test_onedrive_is_onedrive() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    assert!(od.is_onedrive());
    assert!(!od.is_sharepoint());
    assert!(!od.is_in_archive());
    assert!(!od.is_shell());
    assert_eq!(od.as_physical_path(), None);
}

#[test]
fn test_onedrive_from_string_precedence() {
    // -my.sharepoint.com/personal/ は SharePoint ではなく OneDrive として分類される
    let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/report.xlsx";
    let parsed = VirtualPath::from_string(url);
    assert!(
        matches!(parsed, VirtualPath::OneDrive { .. }),
        "OneDrive for Business URL should be classified as OneDrive, not SharePoint"
    );
}

// ─── アドレスバー入力フローのテスト（issue #66）────────────────────────

#[test]
fn test_address_bar_consumer_onedrive_url() {
    // ユーザーがアドレスバーに Consumer OneDrive URL を入力した場合
    let url = "https://onedrive.live.com/Documents/MyFolder";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "Consumer OneDrive URL must resolve to VirtualPath::OneDrive, got: {:?}",
        result
    );
    if let VirtualPath::OneDrive { url: stored } = result {
        assert_eq!(stored, url);
    }
}

#[test]
fn test_address_bar_business_onedrive_url() {
    // ユーザーがアドレスバーに OneDrive for Business URL を入力した場合
    let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "OneDrive for Business URL must resolve to VirtualPath::OneDrive, got: {:?}",
        result
    );
}

#[test]
fn test_onedrive_live_browser_url_uses_viewid_as_item_id() {
    // onedrive.live.com のブラウザー URL は viewid (アイテム ID) で items/{id} 形式に変換される
    let url = "https://onedrive.live.com/?id=%2Fpersonal%2F351b05e83ae50a44%2FDocuments%2FTemp&viewid=ac138648%2D6f91%2D469f%2D943e%2D65bdee723b46&view=0";
    let result = VirtualPath::from_string(url);
    assert!(matches!(result, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    assert_eq!(
        url,
        "https://onedrive.live.com/items/ac138648-6f91-469f-943e-65bdee723b46"
    );
}

#[test]
fn test_onedrive_live_browser_url_fallback_to_id_when_no_viewid() {
    // viewid がない場合は id パラメーターからパス構築（フォールバック）
    let url = "https://onedrive.live.com/?id=%2Fpersonal%2F351b05e83ae50a44%2FDocuments%2FTemp";
    let result = VirtualPath::from_string(url);
    assert!(matches!(result, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    assert_eq!(
        url,
        "https://onedrive.live.com/personal/351b05e83ae50a44/Documents/Temp"
    );
}

#[test]
fn test_onedrive_portal_url_with_id_query() {
    // ブラウザーのポータルURL（?id= クエリパラメーター付き）を正規のパスに変換する
    // 例: SharePoint のフォルダーを開いたときのURLを L コマンドで貼り付けた場合
    let url = "https://contoso-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%5Fcontoso%5Fonmicrosoft%5Fcom%2FDocuments%2FFolder1&ga=1";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "Portal URL with ?id= must resolve to VirtualPath::OneDrive, got: {:?}",
        result
    );
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    // ?id= が展開されて正規のパスになっていること
    assert_eq!(
        url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_onmicrosoft_com/Documents/Folder1"
    );
}

#[test]
fn test_onedrive_portal_url_id_root() {
    // ?id= がルートを指している場合はホストのみのURLになること
    let url = "https://contoso-my.sharepoint.com/my?id=%2F";
    let result = VirtualPath::from_string(url);
    assert!(matches!(result, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    assert_eq!(url, "https://contoso-my.sharepoint.com");
}

#[test]
fn test_address_bar_sharepoint_not_classified_as_onedrive() {
    // -my.sharepoint.com でも /personal/ がなければ SharePoint のまま
    let url = "https://contoso-my.sharepoint.com/sites/Team/Shared Documents";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::SharePoint { .. }),
        "SharePoint URL without /personal/ must not be OneDrive, got: {:?}",
        result
    );
}

#[test]
fn test_address_bar_regular_sharepoint_url() {
    // 通常の SharePoint サイト URL
    let url = "https://contoso.sharepoint.com/sites/Team/Shared Documents";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::SharePoint { .. }),
        "Regular SharePoint URL must resolve to VirtualPath::SharePoint, got: {:?}",
        result
    );
}

#[test]
fn test_address_bar_onedrive_url_decoded() {
    // URL エンコードされた Consumer OneDrive URL は normalize() 後も
    // パスセグメントが正しくエンコードされた形で保持されること。
    // RFC 3986 に従い、URL 内のパスセグメントは常にパーセントエンコードされた
    // 形で格納する（スペース → %20、# → %23 など）。
    let url = "https://onedrive.live.com/Documents/My%20Folder";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "URL-encoded Consumer OneDrive URL must resolve to VirtualPath::OneDrive"
    );
    let normalized = result.normalize();
    let VirtualPath::OneDrive { url: stored } = normalized else {
        panic!("normalize() must preserve VirtualPath::OneDrive variant");
    };
    assert_eq!(stored, "https://onedrive.live.com/Documents/My%20Folder");
}

#[test]
fn test_onedrive_portal_url_with_special_chars_in_folder_name() {
    // フォルダー名に URL 構造文字（#, %, スペース等）を含む場合でも正しく処理されること
    // # はフラグメント区切り文字として誤解釈されてはならない
    let url = "https://contoso-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%5Fcontoso%5Fonmicrosoft%5Fcom%2FDocuments%2FFolder%231&viewid=8a7402a5%2Da843%2D4398%2D8f44%2Dd3d81f8da978";
    let result = VirtualPath::from_string(url);
    assert!(matches!(result, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    assert_eq!(
        url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_onmicrosoft_com/Documents/Folder%231"
    );
    // normalize() 後も # が %23 のままであること（フラグメントとして消えないこと）
    let normalized = result.normalize();
    let VirtualPath::OneDrive { url: stored } = normalized else {
        panic!("normalize() must preserve VirtualPath::OneDrive variant");
    };
    assert!(
        stored.contains("Folder%231"),
        "# in folder name must be preserved as %23, got: {}",
        stored
    );
}

#[test]
fn test_onedrive_personal_vs_business() {
    // Consumer (個人) は onedrive.live.com を含む
    let consumer_url = "https://onedrive.live.com/Documents/folder";
    let consumer = VirtualPath::from_string(consumer_url);
    assert!(matches!(consumer, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = consumer else {
        panic!("Should be OneDrive");
    };
    assert!(
        url.contains("onedrive.live.com"),
        "Consumer URL must contain onedrive.live.com"
    );
    assert!(
        !url.contains("-my.sharepoint.com"),
        "Consumer URL must not contain -my.sharepoint.com"
    );

    // Business は {tenant}-my.sharepoint.com/personal/ を含む
    let business_url =
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
    let business = VirtualPath::from_string(business_url);
    assert!(matches!(business, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = business else {
        panic!("Should be OneDrive");
    };
    assert!(
        url.contains("-my.sharepoint.com"),
        "Business URL must contain -my.sharepoint.com"
    );
    assert!(
        url.contains("/personal/"),
        "Business URL must contain /personal/"
    );

    // Consumer のドライブルート（0 セグメント）は parent() が None を返す（#2790。
    // 1 セグメントはルート直下の項目）
    let consumer_root = VirtualPath::OneDrive {
        url: "https://onedrive.live.com".to_string(),
    };
    assert_eq!(
        consumer_root.parent(),
        None,
        "Consumer zero-segment path has no parent"
    );

    // Business のルート（/personal/username/Documents まで）は parent() が None を返す
    let business_root = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents".to_string(),
    };
    assert_eq!(
        business_root.parent(),
        None,
        "Business 3-segment path has no parent"
    );

    // Consumer の深いパスは parent() が正常に機能する
    let consumer_deep = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/root/sub".to_string(),
    };
    assert!(
        consumer_deep.parent().is_some(),
        "Consumer deeper path should have a parent"
    );

    // Business の深いパスは parent() が正常に機能する
    let business_deep = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/sub"
            .to_string(),
    };
    assert!(
        business_deep.parent().is_some(),
        "Business deeper path should have a parent"
    );
}

// ─────────────────────────────────────────────────────────────────────
// OneDrive パス適正化テスト（特殊文字を含むフォルダー名）
// ─────────────────────────────────────────────────────────────────────

#[test]
fn test_onedrive_parent_preserves_encoding() {
    // parent() はデコード後に再エンコードして URL を構築する。
    // `#` 等の URL 構造文字がフラグメント区切りとして誤解釈されないことを確認する。

    // Consumer: Folder#1/SubFile → parent は Folder%231
    let consumer = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/Folder%231/SubFile.txt".to_string(),
    };
    let Some(VirtualPath::OneDrive { url: parent_url }) = consumer.parent() else {
        panic!("Consumer parent() must return Some(OneDrive)");
    };
    assert_eq!(
        parent_url, "https://onedrive.live.com/Documents/Folder%231",
        "Consumer parent() must preserve %23 encoding"
    );

    // Business: Documents/Folder#1/SubFile → parent は Documents/Folder%231
    let business = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder%231/SubFile.txt".to_string(),
    };
    let Some(VirtualPath::OneDrive { url: parent_url }) = business.parent() else {
        panic!("Business parent() must return Some(OneDrive)");
    };
    assert_eq!(
        parent_url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder%231",
        "Business parent() must preserve %23 encoding"
    );
}

#[test]
fn test_onedrive_file_name_decodes_percent_encoding() {
    // file_name() はエンコードされた最終セグメントをデコードして返す（表示用）。

    let path = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/Folder%231".to_string(),
    };
    assert_eq!(
        path.file_name(),
        Some("Folder#1".to_string()),
        "file_name() must decode %23 to #"
    );

    let path_space = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/My%20Report.xlsx".to_string(),
    };
    assert_eq!(
        path_space.file_name(),
        Some("My Report.xlsx".to_string()),
        "file_name() must decode %20 to space"
    );
}

#[test]
fn test_onedrive_join_encodes_child_name() {
    // join() は子名（デコード済みファイル名）をエンコードして URL に連結する。

    let parent = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    let joined = parent.expect_join("Folder#1");
    let VirtualPath::OneDrive { url } = joined else {
        panic!("join() must return OneDrive variant");
    };
    assert_eq!(
        url, "https://onedrive.live.com/Documents/Folder%231",
        "join() must encode # to %23"
    );

    let parent2 = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    let joined2 = parent2.expect_join("My Report.xlsx");
    let VirtualPath::OneDrive { url } = joined2 else {
        panic!("join() must return OneDrive variant");
    };
    assert_eq!(
        url, "https://onedrive.live.com/Documents/My%20Report.xlsx",
        "join() must encode space to %20"
    );
}

// ─────────────────────────────────────────────────────────────────────
// SharePoint URL 適正化テスト（特殊文字を含むフォルダー名）
// ─────────────────────────────────────────────────────────────────────

#[test]
fn test_sharepoint_url_with_special_chars_stored_encoded() {
    // SharePoint URL は解析後にエンコードされた形で格納される（OneDrive と同じ設計）。
    // # を含む URL を入力した場合でも、%23 として正しく保持されることを確認する。
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result else {
        panic!("Must be SharePoint variant");
    };
    assert_eq!(
        stored, "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231",
        "SharePoint URL must be stored encoded"
    );
}

#[test]
fn test_sharepoint_file_name_is_decoded() {
    // SharePoint URL はエンコード済みで格納されるため、
    // file_name() はデコードして表示名を返す。
    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231".to_string(),
    };
    assert_eq!(
        sp.file_name(),
        Some("Folder#1".to_string()),
        "SharePoint file_name() must return decoded segment"
    );
}

// ─────────────────────────────────────────────────────────────────────
// to_canonical_url → from_string 往復変換テスト（表駆動, #712）
//
// canonical URL は RegisteredFolder の保存・復元や履歴・タブの永続化で使う
// シリアライズ経路で、全バリアントが「値 → URL → 値」で元へ戻る必要がある。
// スキームごとに個別テストをコピペで増やすと検証の粒度がばらつくため、
// 1 行 = 1 ケースの表へ集約する。
//
// 各行は期待 canonical 文字列を必ず持つ。往復だけを見る検証は生成側と解析側が
// 同時に変われば緑のままで、永続化フォーマットの破壊的変更（＝既存の設定
// ファイルが読めなくなる）を素通しするため、文字列そのものも固定する。
//
// 表はバリアントごとのグループで宣言する。新しいスキームを足すと、この表の定義が
// 非網羅の `match` としてコンパイルエラーになり、グループ（＝最低 1 ケース）を
// 足さない限り直せない。詳細は `round_trip_table!` のコメントを参照。
// ─────────────────────────────────────────────────────────────────────

/// canonical URL 往復の 1 ケース。
struct RoundTripCase {
    /// どの行で落ちたかを失敗メッセージに出すための名前。
    name: &'static str,
    /// 検証対象の値。
    path: VirtualPath,
    /// `path.to_canonical_url()` が返すべき文字列。`from_string()` の入力も兼ねる。
    canonical: &'static str,
}

fn rt(name: &'static str, path: VirtualPath, canonical: &'static str) -> RoundTripCase {
    RoundTripCase {
        name,
        path,
        canonical,
    }
}

/// バリアントごとにまとめた往復ケースの表を宣言し、次の 3 つを **同じ 1 つの定義から**
/// 生成する。
///
/// - `round_trip_cases()` … 全グループを平坦化したケース一覧
/// - `variant_key()` … 値 → バリアント名。ワイルドカードを含まない `match` になる
/// - `DECLARED_VARIANT_KEYS` … 表が宣言しているバリアント名の一覧
///
/// `VirtualPath` にバリアントが増えると `variant_key()` の `match` が非網羅になり、
/// **この表の定義そのものがコンパイルエラーになる**。直すには
/// `キー: パターン => [ ケース… ]` のグループを足すしかなく、グループは最低 1 ケースを
/// 要求する（`$(),+`）ので「`match` の arm だけ足して表は据え置く」ができない。
/// 網羅の強制と代表ケースが 1 つの定義から出るため、片方だけ更新して緑になる余地がない。
///
/// パターンに `_` を書くと網羅性の検査が効かなくなるので、必ず具体的なバリアントを書く。
macro_rules! round_trip_table {
    ($($key:ident: $pattern:pat => [$($case:expr),+ $(,)?]),+ $(,)?) => {
        fn round_trip_cases() -> Vec<RoundTripCase> {
            vec![$($($case),+),+]
        }

        fn variant_key(path: &VirtualPath) -> &'static str {
            match path {
                $($pattern => stringify!($key),)+
            }
        }

        const DECLARED_VARIANT_KEYS: &[&str] = &[$(stringify!($key)),+];
    };
}

round_trip_table! {
    Physical: VirtualPath::Physical(..) => [
        rt(
            "physical_directory",
            VirtualPath::Physical(PathBuf::from(r"C:\Users\foo\Documents")),
            "file:///C:/Users/foo/Documents",
        ),
        // スペースは %20 になり、ドライブレターのコロンは保持される。
        rt(
            "physical_space_in_segment",
            VirtualPath::Physical(PathBuf::from(r"C:\Users\foo\My Documents")),
            "file:///C:/Users/foo/My%20Documents",
        ),
        // UNC は authority 形式（`file://server/share`）で表す。
        rt(
            "physical_unc_share",
            VirtualPath::Physical(PathBuf::from(r"\\server\share\folder")),
            "file://server/share/folder",
        ),
    ],
    Archive: VirtualPath::Archive { .. } => [
        rt(
            "archive_internal_file",
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\data.zip"))),
                internal_path: PathBuf::from(r"folder\file.txt"),
            },
            "archive:///C:/data.zip!/folder/file.txt",
        ),
        // ルートは末尾の `/` まで含めて `!/` 境界（#1203）。
        rt(
            "archive_root",
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\data.zip"))),
                internal_path: PathBuf::new(),
            },
            "archive:///C:/data.zip!/",
        ),
        // 親ディレクトリ名が `!` で終わる合法 Windows パスでも、archive_path 側が
        // percent-encode されるため `!/` 区切りと衝突しない。
        rt(
            "archive_bang_in_parent_dir",
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\bang!\data.zip"))),
                internal_path: PathBuf::from("x"),
            },
            "archive:///C:/bang%21/data.zip!/x",
        ),
    ],
    Shell: VirtualPath::Shell(..) => [
        rt(
            "shell_clsid",
            VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()),
            "shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ),
    ],
    SharePoint: VirtualPath::SharePoint { .. } => [
        rt(
            "sharepoint_document_library",
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
                    .to_string(),
            },
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports",
        ),
        rt(
            "sharepoint_site_root",
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team".to_string(),
            },
            "https://contoso.sharepoint.com/sites/Team",
        ),
        // `/:f:/s/` 形式の共有リンクは正規化をスキップして格納される。
        rt(
            "sharepoint_sharing_link",
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/:f:/s/Team/AbCdEfGhIj?e=xxxx".to_string(),
            },
            "https://contoso.sharepoint.com/:f:/s/Team/AbCdEfGhIj?e=xxxx",
        ),
    ],
    OneDrive: VirtualPath::OneDrive { .. } => [
        rt(
            "onedrive_consumer",
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents/folder".to_string(),
            },
            "https://onedrive.live.com/Documents/folder",
        ),
        rt(
            "onedrive_business",
            VirtualPath::OneDrive {
                url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
                    .to_string(),
            },
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder",
        ),
    ],
    GoogleDrive: VirtualPath::GoogleDrive { .. } => [
        // id:表示名 のチェーン。表示名だけがエンコードされる（PartialEq は id で比較）。
        rt(
            "gdrive_id_name_chain",
            VirtualPath::GoogleDrive {
                segments: vec![
                    ("root".to_string(), "Google Drive".to_string()),
                    ("1AbC".to_string(), "年次 報告".to_string()),
                ],
            },
            "gdrive://root:Google%20Drive/1AbC:%E5%B9%B4%E6%AC%A1%20%E5%A0%B1%E5%91%8A",
        ),
    ],
    Dropbox: VirtualPath::Dropbox { .. } => [
        rt(
            "dropbox_home",
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home/Work".to_string(),
            },
            "https://www.dropbox.com/home/Work",
        ),
    ],
    Box: VirtualPath::Box { .. } => [
        rt(
            "box_id_name_chain",
            VirtualPath::Box {
                segments: vec![
                    ("0".to_string(), "Box".to_string()),
                    ("12345".to_string(), "フォルダー1".to_string()),
                ],
            },
            "box://0:Box/12345:%E3%83%95%E3%82%A9%E3%83%AB%E3%83%80%E3%83%BC1",
        ),
    ],
    PCloud: VirtualPath::PCloud { .. } => [
        rt(
            "pcloud_id_name_chain",
            VirtualPath::PCloud {
                segments: vec![
                    ("d0".to_string(), "pCloud".to_string()),
                    ("d12345".to_string(), "フォルダー1".to_string()),
                ],
            },
            "pcloud://d0:pCloud/d12345:%E3%83%95%E3%82%A9%E3%83%AB%E3%83%80%E3%83%BC1",
        ),
        rt(
            "pcloud_file_id",
            VirtualPath::PCloud {
                segments: vec![("f456".to_string(), "a.txt".to_string())],
            },
            "pcloud://f456:a.txt",
        ),
    ],
    Sftp: VirtualPath::Sftp { .. } => [
        rt(
            "sftp_absolute_path",
            sample_sftp("/home/alice/docs"),
            "sftp://alice@example.com:22/home/alice/docs",
        ),
        rt(
            "sftp_root",
            sample_sftp("/"),
            "sftp://alice@example.com:22/",
        ),
        rt(
            "sftp_custom_port",
            VirtualPath::Sftp {
                host: "10.0.0.5".to_string(),
                port: 2222,
                user: "bob".to_string(),
                path: "/srv/data".to_string(),
            },
            "sftp://bob@10.0.0.5:2222/srv/data",
        ),
        rt(
            "sftp_space_and_multibyte",
            sample_sftp("/home/alice/My Docs/資料"),
            "sftp://alice@example.com:22/home/alice/My%20Docs/%E8%B3%87%E6%96%99",
        ),
        // user@ 省略時は空ユーザー。canonical でも `@` を出さない（ユーザー名を書かない入口。
        // 匿名を意味しない）。FTP / WebDAV および `address_bar_path` と同じ扱い（#1232）。
        rt(
            "sftp_empty_user",
            VirtualPath::Sftp {
                host: "example.com".to_string(),
                port: 22,
                user: String::new(),
                path: "/home".to_string(),
            },
            "sftp://example.com:22/home",
        ),
    ],
    Ftp: VirtualPath::Ftp { .. } => [
        rt(
            "ftp_plain",
            sample_ftp("/pub/files", false),
            "ftp://alice@example.com:21/pub/files",
        ),
        rt(
            "ftps_secure",
            sample_ftp("/pub/files", true),
            "ftps://alice@example.com:21/pub/files",
        ),
        rt(
            "ftp_root",
            sample_ftp("/", false),
            "ftp://alice@example.com:21/",
        ),
        // user@ 省略時は空ユーザー。canonical でも `@` を出さない（ユーザー名を書かない入口。
        // 匿名を意味しない。匿名 FTP は `anonymous@` を持つ）。
        rt(
            "ftp_empty_user",
            VirtualPath::Ftp {
                host: "example.com".to_string(),
                port: 21,
                user: String::new(),
                path: "/pub".to_string(),
                secure: false,
            },
            "ftp://example.com:21/pub",
        ),
        rt(
            "ftps_custom_port_and_multibyte",
            VirtualPath::Ftp {
                host: "10.0.0.5".to_string(),
                port: 2121,
                user: "bob".to_string(),
                path: "/data/My Docs/資料".to_string(),
                secure: true,
            },
            "ftps://bob@10.0.0.5:2121/data/My%20Docs/%E8%B3%87%E6%96%99",
        ),
    ],
    WebDav: VirtualPath::WebDav { .. } => [
        rt(
            "webdav_plain",
            sample_webdav("/dav/files", false),
            "webdav://alice@cloud.example.com:80/dav/files",
        ),
        rt(
            "davs_secure",
            sample_webdav("/dav/files", true),
            "davs://alice@cloud.example.com:443/dav/files",
        ),
        rt(
            "davs_root",
            sample_webdav("/", true),
            "davs://alice@cloud.example.com:443/",
        ),
        rt(
            "davs_empty_user",
            VirtualPath::WebDav {
                host: "nas.local".to_string(),
                port: 5006,
                user: String::new(),
                path: "/dav".to_string(),
                secure: true,
            },
            "davs://nas.local:5006/dav",
        ),
        // Nextcloud の深いベースパス（/remote.php/dav/files/USER）もそのまま保持する。
        rt(
            "davs_nextcloud_base_path_and_multibyte",
            VirtualPath::WebDav {
                host: "cloud.example.com".to_string(),
                port: 443,
                user: "alice".to_string(),
                path: "/remote.php/dav/files/alice/My Docs/資料".to_string(),
                secure: true,
            },
            "davs://alice@cloud.example.com:443/remote.php/dav/files/alice/My%20Docs/%E8%B3%87%E6%96%99",
        ),
    ],
    S3: VirtualPath::S3 { .. } => [
        // **短い `s3://` が HTTPS**、平文 HTTP が `s3http://`（FTP / WebDAV とは逆）。
        rt(
            "s3_secure_key",
            sample_s3("/my-bucket/reports/2026", true),
            "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports/2026",
        ),
        rt(
            "s3_plain_http",
            sample_s3("/my-bucket", false),
            "s3http://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:80/my-bucket",
        ),
        // ルート `/` はバケット一覧。
        rt(
            "s3_root_is_bucket_list",
            sample_s3("/", true),
            "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/",
        ),
        // アクセスキー ID 省略（接続時にプロファイルから補完する入口）。
        // MinIO の非既定ポートもそのまま保持する。
        rt(
            "s3_empty_access_key_and_custom_port",
            VirtualPath::S3 {
                host: "localhost".to_string(),
                port: 9000,
                user: String::new(),
                path: "/bucket".to_string(),
                secure: false,
            },
            "s3http://localhost:9000/bucket",
        ),
        // キーのスペース・マルチバイトはパーセントエンコードされる。
        rt(
            "s3_space_and_multibyte_key",
            sample_s3("/my-bucket/My Docs/資料.txt", true),
            "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/My%20Docs/%E8%B3%87%E6%96%99.txt",
        ),
    ],
    Seafile: VirtualPath::Seafile { .. } => [
        // **短い `seafile://` が HTTPS**、平文 HTTP が `seafilehttp://`（S3 と同じ割り当て）。
        // ルート `/` はライブラリ一覧。user はログイン名（メールアドレス）で `@` を含む。
        rt(
            "seafile_root_is_library_list",
            sample_seafile("/", true),
            "seafile://tester@example.com@seafile.example.com:443/",
        ),
        // ライブラリは名前でなく repo_id で識別する。
        rt(
            "seafile_library",
            sample_seafile("/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b", true),
            "seafile://tester@example.com@seafile.example.com:443/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b",
        ),
        rt(
            "seafile_space_and_multibyte_item",
            sample_seafile("/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b/a/日本語 b.txt", true),
            "seafile://tester@example.com@seafile.example.com:443/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b/a/%E6%97%A5%E6%9C%AC%E8%AA%9E%20b.txt",
        ),
        rt(
            "seafile_plain_http",
            sample_seafile("/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b/docs", false),
            "seafilehttp://tester@example.com@seafile.example.com:80/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b/docs",
        ),
        // user 省略（接続時にプロファイルから補完する入口）と非既定ポート。
        rt(
            "seafile_empty_user_and_custom_port",
            VirtualPath::Seafile {
                host: "localhost".to_string(),
                port: 8000,
                user: String::new(),
                path: "/".to_string(),
                secure: false,
            },
            "seafilehttp://localhost:8000/",
        ),
    ],
    Mega: VirtualPath::Mega { .. } => [
        // ホストを持たず、authority 全体がログイン名（`@` を含む）。ルートは `/`。
        rt(
            "mega_root",
            sample_mega("/"),
            "mega://alice@example.com/",
        ),
        // 区間はノードハンドル（base64url 8 文字）。名前ではない。
        rt(
            "mega_handle_chain",
            sample_mega("/AbCd1234/EfGh5678"),
            "mega://alice@example.com/AbCd1234/EfGh5678",
        ),
        // user 省略（登録が 1 つならそれを使う入口）。
        rt(
            "mega_empty_user",
            VirtualPath::Mega {
                user: String::new(),
                path: "/".to_string(),
            },
            "mega:///",
        ),
    ],
    Wpd: VirtualPath::Wpd { .. } => [
        // ルートは `/`。デバイス名の空白はセグメントとして符号化される。
        rt(
            "wpd_device_root",
            sample_wpd("Pixel 8", "/"),
            "wpd://Pixel%208/",
        ),
        // 空白・括弧（連番付きの名前）・日本語を含む名前とパス。
        rt(
            "wpd_space_paren_and_multibyte",
            sample_wpd("Pixel 8 (2)", "/内部共有ストレージ/DCIM/写真 1.jpg"),
            "wpd://Pixel%208%20%282%29/%E5%86%85%E9%83%A8%E5%85%B1%E6%9C%89%E3%82%B9%E3%83%88%E3%83%AC%E3%83%BC%E3%82%B8/DCIM/%E5%86%99%E7%9C%9F%201.jpg",
        ),
    ],
    Search: VirtualPath::Search { .. } => [
        rt(
            "search_local_base_term",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery::new("report"),
            ),
            "search://file:///C:/Users/foo?q=report",
        ),
        // 検索語のスペース・マルチバイトはパーセントエンコードされる。
        rt(
            "search_term_space_and_multibyte",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\My Docs")),
                super::SearchQuery::new("年次 報告"),
            ),
            "search://file:///C:/My%20Docs?q=%E5%B9%B4%E6%AC%A1%20%E5%A0%B1%E5%91%8A",
        ),
        rt(
            "search_term_with_type_and_modified_since",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery::parse_omnibar_text("report type:image after:2026-01-01"),
            ),
            "search://file:///C:/Users/foo?q=report&type=image&modified_since=2026-01-01",
        ),
        // 検索語なし・種類だけの条件でも往復する（`q=` は空で残る）。
        rt(
            "search_type_only",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery {
                    file_type: Some(super::TypeFilter::Extension("pdf".into())),
                    ..Default::default()
                },
            ),
            "search://file:///C:/Users/foo?q=&type=pdf",
        ),
        rt(
            "search_term_with_type_and_content",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\src")),
                super::SearchQuery::parse_omnibar_text("report type:rs content:VirtualPath"),
            ),
            "search://file:///C:/src?q=report&type=rs&content=VirtualPath",
        ),
        rt(
            "search_content_only",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\src")),
                super::SearchQuery {
                    content: "TODO".into(),
                    ..Default::default()
                },
            ),
            "search://file:///C:/src?q=&content=TODO",
        ),
        rt(
            "search_empty_folders_only",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\work")),
                super::SearchQuery {
                    empty_folders: true,
                    ..Default::default()
                },
            ),
            "search://file:///C:/work?q=&empty=folders",
        ),
        rt(
            "search_empty_folders_with_other_filters",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\work")),
                super::SearchQuery::parse_omnibar_text("tmp after:2026-01-01 empty:folders"),
            ),
            "search://file:///C:/work?q=tmp&modified_since=2026-01-01&empty=folders",
        ),
        // タグ絞り込み（#1319）。群ごとに同じキーを繰り返して AND、群の中はカンマで OR。
        rt(
            "search_tag_groups",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\work")),
                super::SearchQuery::parse_omnibar_text("報告 tag:作業中,あとで読む tag:重要"),
            ),
            "search://file:///C:/work?q=%E5%A0%B1%E5%91%8A&tag=%E4%BD%9C%E6%A5%AD%E4%B8%AD%2C%E3%81%82%E3%81%A8%E3%81%A7%E8%AA%AD%E3%82%80&tag=%E9%87%8D%E8%A6%81",
        ),
        // サイズ・更新日時の上限・属性（#1356）。群ごとに同じキーを繰り返して AND、群の中はカンマで OR。
        rt(
            "search_size_before_attr",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery::parse_omnibar_text(
                    "report before:2026-02-01 size:>10MB attr:hidden,system attr:readonly",
                ),
            ),
            "search://file:///C:/Users/foo?q=report&modified_before=2026-02-01&size=%3E10MB&attr=hidden%2Csystem&attr=readonly",
        ),
        // 複数フォルダー基点（in）・除外パターン（exclude, #1400）。in は要素ごとに
        // 同じキーを繰り返す（タグと同じ形）。
        rt(
            "search_in_and_exclude",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery::parse_omnibar_text(
                    r"report in:src;D:\data exclude:node_modules/;*.tmp",
                ),
            ),
            "search://file:///C:/Users/foo?q=report&in=src&in=D%3A%5Cdata&exclude=node_modules%2F%3B%2A.tmp",
        ),
        // base 自身がクエリを持つ場合は `base=` へ退避して境界の衝突を避ける（#1026）。
        rt(
            "search_sharepoint_sharing_link_base",
            search_of(
                VirtualPath::SharePoint {
                    url: "https://contoso.sharepoint.com/:f:/s/Team/XXXX?e=abcd".to_string(),
                },
                super::SearchQuery::new("report"),
            ),
            "search://?base=https%3A%2F%2Fcontoso.sharepoint.com%2F%3Af%3A%2Fs%2FTeam%2FXXXX%3Fe%3Dabcd&q=report",
        ),
        // 退避形式でも詳細フィルター（#650 / #800）が後続する。
        rt(
            "search_sharing_link_base_with_all_filters",
            search_of(
                VirtualPath::SharePoint {
                    url: "https://contoso.sharepoint.com/:f:/s/Team/XXXX?e=abcd".to_string(),
                },
                super::SearchQuery::parse_omnibar_text(
                    "report type:pdf after:2026-01-01 content:VirtualPath",
                ),
            ),
            "search://?base=https%3A%2F%2Fcontoso.sharepoint.com%2F%3Af%3A%2Fs%2FTeam%2FXXXX%3Fe%3Dabcd&q=report&type=pdf&modified_since=2026-01-01&content=VirtualPath",
        ),
        // Dropbox はクエリを**格納時に落とす**ようになったので（#1788）、base 自身が `?` を持つ
        // 実例にはならない。退避形式の縛りは上の共有リンクと下の入れ子 search:// が引き継ぐ。
        // Dropbox の base はクエリ無しで位置指定形式のまま往復する。
        rt(
            "search_dropbox_base",
            search_of(
                VirtualPath::Dropbox {
                    url: "https://www.dropbox.com/home/Work".to_string(),
                },
                super::SearchQuery::new("報告 書"),
            ),
            "search://https://www.dropbox.com/home/Work?q=%E5%A0%B1%E5%91%8A%20%E6%9B%B8",
        ),
        // 入れ子の search:// も base が必ず `?q=` を含むため退避形式になる。
        rt(
            "search_nested_search_base",
            search_of(
                search_of(
                    VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                    super::SearchQuery::new("report"),
                ),
                super::SearchQuery::new("draft"),
            ),
            "search://?base=search%3A%2F%2Ffile%3A%2F%2F%2FC%3A%2FUsers%2Ffoo%3Fq%3Dreport&q=draft",
        ),
    ],
    TagQuery: VirtualPath::TagQuery { .. } => [
        rt(
            "tag_query",
            VirtualPath::TagQuery { id: "t1".into() },
            "tag://t1",
        ),
        // 手編集された `tags.toml` 由来の任意の id も往復する。**エンコードしない**のが
        // 要点で、書き出し側でエスケープすると `from_string`（生の rest をそのまま id に
        // する）と食い違って戻らなくなる（#1318）。
        rt(
            "tag_query_non_ascii_id",
            VirtualPath::TagQuery {
                id: "作業中 2024".into(),
            },
            "tag://作業中 2024",
        ),
    ],
}

fn search_of(base: VirtualPath, query: super::SearchQuery) -> VirtualPath {
    VirtualPath::Search {
        base: Box::new(base),
        query: Box::new(query),
    }
}

#[test]
fn canonical_url_round_trips_for_every_case() {
    // 最初の 1 行で panic すると、URL 形式を変えたときに「直す → 再実行 → 次の行が落ちる」
    // を行数だけ繰り返すことになるため、全行を評価してからまとめて報告する。
    let mut failures = Vec::new();
    for case in round_trip_cases() {
        let canonical = case.path.to_canonical_url();
        if canonical != case.canonical {
            failures.push(format!(
                "{}: to_canonical_url() が {:?}／期待 {:?}（path={:?}）",
                case.name, canonical, case.canonical, case.path
            ));
        }
        let parsed = VirtualPath::from_string(case.canonical);
        if parsed != case.path {
            failures.push(format!(
                "{}: from_string({:?}) が {:?}／期待 {:?}",
                case.name, case.canonical, parsed, case.path
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "canonical URL の往復に失敗した行 ({} 件):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// 表が全バリアントのグループを持つことはコンパイル時に保証される（`round_trip_table!`）。
// ここで見るのは「宣言したグループに実際のケースが入っているか」＝グループを空でなく
// 正しいバリアントの値で埋めたか。行を別グループへ置き違えるとどちらかの集合がずれる。
#[test]
fn round_trip_cases_cover_every_declared_variant() {
    let covered: std::collections::BTreeSet<&str> = round_trip_cases()
        .iter()
        .map(|case| variant_key(&case.path))
        .collect();
    let declared: std::collections::BTreeSet<&str> =
        DECLARED_VARIANT_KEYS.iter().copied().collect();
    assert_eq!(
        covered, declared,
        "表のケースが覆うバリアントと宣言したグループが一致しないこと\
         （左＝ケースの実値から求めたバリアント／右＝表が宣言したグループ）"
    );
}

#[test]
fn round_trip_case_names_are_unique() {
    // 名前が重複すると失敗メッセージから行を特定できなくなる。
    let cases = round_trip_cases();
    let unique: std::collections::BTreeSet<&str> = cases.iter().map(|case| case.name).collect();
    assert_eq!(
        unique.len(),
        cases.len(),
        "round_trip_cases() の name が重複している"
    );
}

#[test]
fn test_from_string_file_url_decodes_percent_encoding() {
    // 標準的な percent-encode された file:// URL がデコードされて Physical になる
    assert_eq!(
        VirtualPath::from_string("file:///C:/My%20Docs"),
        VirtualPath::Physical(std::path::PathBuf::from("C:\\My Docs"))
    );
}

#[test]
fn test_from_string_accepts_scheme_and_native_forms() {
    // ネイティブパスは引き続き Physical へ解決される（入力 UX）
    assert!(matches!(
        VirtualPath::from_string("C:\\Users\\foo"),
        VirtualPath::Physical(_)
    ));
    // file:// canonical も Physical へ解決される
    assert_eq!(
        VirtualPath::from_string("file:///C:/Users/foo"),
        VirtualPath::Physical(std::path::PathBuf::from("C:\\Users\\foo"))
    );
    // shell:// canonical は Shell へ解決される
    assert!(matches!(
        VirtualPath::from_string("shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
        VirtualPath::Shell(_)
    ));
    // archive:// canonical は Archive へ解決される
    assert!(matches!(
        VirtualPath::from_string("archive:///C:/data.zip!/folder"),
        VirtualPath::Archive { .. }
    ));
}

#[test]
fn test_is_smb() {
    // UNCパスは is_smb() == true
    let unc = VirtualPath::Physical(PathBuf::from("\\\\server\\share"));
    assert!(unc.is_smb());

    let unc_sub = VirtualPath::Physical(PathBuf::from("\\\\server\\share\\folder"));
    assert!(unc_sub.is_smb());

    // ローカルパスは false
    let local = VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"));
    assert!(!local.is_smb());

    // ローカルルートは false
    let root = VirtualPath::Physical(PathBuf::from("C:\\"));
    assert!(!root.is_smb());

    // Physical 以外は false
    let shell = VirtualPath::Shell("::{GUID}".to_string());
    assert!(!shell.is_smb());

    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/Team".to_string(),
    };
    assert!(!sp.is_smb());
}

// ─────────────────────────────────────────────────────────────────────
// Issue #278: from_string / is_sharepoint_sharing_url の
// 異常系・特殊文字テスト
// ─────────────────────────────────────────────────────────────────────

// --- パーセントエンコード ---

#[test]
fn test_from_string_encoded_slash_in_item_segment_stays_one_segment() {
    // セグメント内の `%2F` は**名前の一部**であって区切りではない。以前は
    // `parse_sharepoint_url_parts` が item_path を `/` 連結の 1 本の文字列で返し、
    // `build_sharepoint_url` が `split('/')` で割り直していたため、格納した時点で
    // `File/Name.txt` という 1 つの名前が `File` + `Name.txt` の 2 段へ潰れていた（#1794）。
    //
    // このテストは以前**潰れた綴りのほうを契約として固定していた**（「`%2F` は本物の
    // 区切りになる」を assert していた）。SharePoint がファイル名に `/` を許さないことは
    // 「格納値が入力 URL と別の場所を指してよい」理由にならない——実在しない中間フォルダーが
    // 親になり、`file_name()` が名前の後半だけを返す。
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/File%2FName.txt";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result.clone() else {
        panic!("Must be SharePoint, got: {:?}", result);
    };
    assert_eq!(
        stored, "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/File%2FName.txt",
        "`%2F` は 1 セグメントの中に留まること（階層を増やさない）"
    );
    assert_eq!(
        result.file_name(),
        Some("File/Name.txt".to_string()),
        "名前は `/` を含む 1 つの名前として復号されること"
    );
    assert_eq!(
        result.parent(),
        Some(VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
        }),
        "親はライブラリルート——実在しない中間フォルダーを挟まないこと"
    );
}

#[test]
fn test_from_string_double_percent_encoding_idempotent() {
    // %25 (エンコードされた %) は decode→encode サイクルで二重エンコードにならない（冪等）。
    // %2520 → decode → %20 → encode → %2520 のサイクルで保持される。
    let url = "https://contoso.sharepoint.com/sites/Team/Docs/Report%2520Q1.xlsx";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result else {
        panic!("Must be SharePoint, got: {:?}", result);
    };
    assert_eq!(
        stored, "https://contoso.sharepoint.com/sites/Team/Docs/Report%2520Q1.xlsx",
        "%2520 must remain as %2520 (idempotent double-encoding)"
    );
}

#[test]
fn test_normalize_https_url_encoded_slash_idempotent() {
    // normalize_https_url_for_input 自体は %2F を保持する（split は '/' のみで行う）
    let result = super::url_normalizer::normalize_https_url_for_input(
        "https://contoso.sharepoint.com/sites/Team/File%2FName.txt",
    );
    assert_eq!(
        result, "https://contoso.sharepoint.com/sites/Team/File%2FName.txt",
        "normalize_https_url_for_input must preserve %2F within a segment"
    );
}

// --- 日本語・CJK文字 ---

#[test]
fn test_from_string_unencoded_japanese_in_sharepoint_url() {
    // 未エンコードの日本語文字を含む SharePoint URL は格納時にパーセントエンコードされる
    let url = "https://contoso.sharepoint.com/sites/Team/共有ドキュメント";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result else {
        panic!("Must be SharePoint, got: {:?}", result);
    };
    assert!(
        !stored.contains("共有"),
        "Unencoded Japanese chars must be percent-encoded in stored URL, got: {}",
        stored
    );
    // 「共」= U+5171, UTF-8: E5 85 B1
    assert!(
        stored.contains("%E5%85%B1"),
        "「共」must be encoded as %E5%85%B1, got: {}",
        stored
    );
}

#[test]
fn test_from_string_already_encoded_cjk_is_idempotent() {
    // エンコード済み日本語（%E3%83%89 = ド）は decode→encode サイクルで二重エンコードされない
    let url = "https://contoso.sharepoint.com/sites/Team/%E3%83%89%E3%82%AD%E3%83%A5%E3%83%A1%E3%83%B3%E3%83%88";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result else {
        panic!("Must be SharePoint, got: {:?}", result);
    };
    assert_eq!(
        stored, url,
        "Already-encoded CJK chars must not be double-encoded"
    );
}

#[test]
fn test_from_string_unencoded_japanese_in_onedrive_url() {
    // 未エンコードの日本語を含む OneDrive URL → 格納時にパーセントエンコードされる
    let url = "https://onedrive.live.com/ドキュメント/フォルダー";
    let result = VirtualPath::from_string(url);
    let VirtualPath::OneDrive { url: stored } = result else {
        panic!("Must be OneDrive, got: {:?}", result);
    };
    assert!(
        !stored.contains("ドキュメント"),
        "Japanese chars must be percent-encoded, got: {}",
        stored
    );
}

// --- 複数クエリパラメーター ---

#[test]
fn test_from_string_multiple_query_params_id_not_first() {
    // `id` パラメーターが先頭以外にある場合も正しく解析される
    let url = "https://contoso-my.sharepoint.com/my?ga=1&id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1&view=0";
    let result = VirtualPath::from_string(url);
    let VirtualPath::OneDrive { url: stored } = result else {
        panic!("Must be OneDrive, got: {:?}", result);
    };
    assert_eq!(
        stored, "https://contoso-my.sharepoint.com/personal/user/Documents/Folder1",
        "`id` param must be resolved even when not the first query parameter"
    );
}

#[test]
fn test_from_string_query_params_no_id_preserved() {
    // OneDrive URL に `id` 以外のクエリパラメーターのみある場合は
    // normalize 後もクエリが保持されたまま OneDrive として格納される
    let url = "https://contoso-my.sharepoint.com/?foo=bar&baz=qux";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "Must be OneDrive, got: {:?}",
        result
    );
    // id がない場合は id 解決せずクエリを保持
    let VirtualPath::OneDrive { url: stored } = result else {
        panic!("Must be OneDrive");
    };
    assert!(
        stored.contains("foo=bar"),
        "Query param foo=bar must be preserved, got: {}",
        stored
    );
    assert!(
        stored.contains("baz=qux"),
        "Query param baz=qux must be preserved, got: {}",
        stored
    );
    // `id` がないため path へ変換されず、クエリ文字列がそのまま残る
    assert!(
        !stored.ends_with("foo") && !stored.ends_with("bar"),
        "URL must not be incorrectly path-resolved, got: {}",
        stored
    );
}

// --- スキームなし・不完全なURL ---

#[test]
fn test_from_string_no_scheme_is_physical() {
    // https:// スキームなしの SharePoint ドメインは Physical として扱われる
    assert!(
        matches!(
            VirtualPath::from_string("contoso.sharepoint.com/sites/Team/Docs"),
            VirtualPath::Physical(_)
        ),
        "No-scheme URL must be Physical"
    );
    // http:// (非 https) も Physical として扱われる
    assert!(
        matches!(
            VirtualPath::from_string("http://contoso.sharepoint.com/sites/Team/Docs"),
            VirtualPath::Physical(_)
        ),
        "http:// URL must be Physical (only https:// is supported)"
    );
}

/// 不完全な `https://` URL（スキームだけでホストが無い）でも panic せず、**何になるか**
/// まで固定する（#894）。
///
/// 旧テスト（`test_from_string_incomplete_url_does_not_panic`）は戻り値を捨てていたため、
/// スキームだけの入力が別のクラウド variant へ falls through する退行も緑のままだった。
/// ホストのみの入力は `test_from_string_sharepoint_host_only_is_sharepoint` が押さえている。
#[test]
fn test_from_string_scheme_only_url_is_physical() {
    // スキームだけでホストが無い ＝ どのクラウドにも一致しないので Physical へ落ちる。
    let scheme_only = VirtualPath::from_string("https://");
    assert!(
        matches!(scheme_only, VirtualPath::Physical(_)),
        "scheme-only URL must be Physical, got: {scheme_only:?}"
    );
}

#[test]
fn test_from_string_sharepoint_host_only_is_sharepoint() {
    // ホストのみ（パスなし）の SharePoint URL は SharePoint として扱われる
    let result = VirtualPath::from_string("https://contoso.sharepoint.com");
    assert!(
        matches!(result, VirtualPath::SharePoint { .. }),
        "SharePoint host-only URL must be SharePoint variant, got: {:?}",
        result
    );
}

// ─────────────────────────────────────────────────────────────────────
// Issue #279: parent() の Archive内ルート・OneDrive共有リンク境界値テスト
// ─────────────────────────────────────────────────────────────────────

#[test]
fn test_parent_archive_root_level_file() {
    // ルート直下のファイルから parent() → Archive ルート（internal_path が空）が返る
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("file.txt"),
    };
    assert_eq!(
        a.parent(),
        Some(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::new(),
        }),
        "ルート直下ファイルの parent() は Archive ルートを返す"
    );
}

#[test]
fn test_parent_archive_dot_internal_path() {
    // internal_path = "." はルートと同様に扱われ、Physical 親フォルダーが返る
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("."),
    };
    assert_eq!(
        a.parent(),
        Some(VirtualPath::Physical(PathBuf::from("C:\\"))),
        "internal_path='.' は空と同様に Archive ルートとして扱い、Physical 親を返す"
    );
}

/// 書庫ルートの述語は `internal_path` が空か `"."` のときだけ真（#2174）。
/// `Physical` や書庫内のサブフォルダー、ネスト書庫の内側書庫を指す `"x/in.zip"` は偽。
#[test]
fn is_archive_root_is_true_only_for_the_empty_or_dot_internal_path() {
    let outer = || Box::new(VirtualPath::Physical(PathBuf::from("C:\\o.zip")));

    // 真: 書庫ルート（空 / "."）
    assert!(
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::new(),
        }
        .is_archive_root()
    );
    assert!(
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("."),
        }
        .is_archive_root()
    );
    // ネスト書庫のルートも真
    assert!(
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Archive {
                archive_path: outer(),
                internal_path: PathBuf::from("x/in.zip"),
            }),
            internal_path: PathBuf::new(),
        }
        .is_archive_root()
    );

    // 偽: 書庫内のサブフォルダー
    assert!(
        !VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("sub"),
        }
        .is_archive_root()
    );
    // 偽: 内側書庫を「項目として」指す外側のパス（internal_path が空でも "." でもない）
    assert!(
        !VirtualPath::Archive {
            archive_path: outer(),
            internal_path: PathBuf::from("x/in.zip"),
        }
        .is_archive_root()
    );
    // 偽: Archive でない
    assert!(!VirtualPath::Physical(PathBuf::from("C:\\data.zip")).is_archive_root());
}

/// `parent()` が書庫の外へ抜けるのは `is_archive_root()` が真の場所だけ（#2174）。
/// 述語と `parent()` の Archive 枝が別々の判定を持つ変異——片方だけ `"."` を見なくなる等——で落ちる。
#[test]
fn parent_leaves_the_archive_exactly_where_is_archive_root_says() {
    fn leaves_archive(p: &VirtualPath) -> bool {
        let VirtualPath::Archive { archive_path, .. } = p else {
            panic!("test only feeds Archive paths");
        };
        match p.parent() {
            None => false,
            Some(VirtualPath::Archive {
                archive_path: parent_archive_path,
                ..
            }) => parent_archive_path != *archive_path,
            Some(_) => true,
        }
    }

    // 物理書庫の系列
    let physical_archive = || Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip")));
    for internal in ["a/b.txt", "a", "", "."] {
        let p = VirtualPath::Archive {
            archive_path: physical_archive(),
            internal_path: PathBuf::from(internal),
        };
        assert_eq!(
            p.is_archive_root(),
            leaves_archive(&p),
            "internal_path={internal:?} で is_archive_root() と parent() の脱出判定が食い違う"
        );
    }

    // ネスト書庫の系列
    let nested_archive = || {
        Box::new(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\o.zip"))),
            internal_path: PathBuf::from("x/in.zip"),
        })
    };
    for internal in ["sub/f.txt", "sub", "", "."] {
        let p = VirtualPath::Archive {
            archive_path: nested_archive(),
            internal_path: PathBuf::from(internal),
        };
        assert_eq!(
            p.is_archive_root(),
            leaves_archive(&p),
            "ネスト書庫内 internal_path={internal:?} で is_archive_root() と parent() の脱出判定が食い違う"
        );
    }

    // 値の固定: 書庫ルートの parent() は物理親フォルダーへ抜ける
    assert_eq!(
        VirtualPath::Archive {
            archive_path: physical_archive(),
            internal_path: PathBuf::new(),
        }
        .parent(),
        Some(VirtualPath::Physical(PathBuf::from("C:\\"))),
    );
    // 値の固定: ネスト書庫のルートの parent() は親書庫内のフォルダーへ抜ける
    assert_eq!(
        VirtualPath::Archive {
            archive_path: nested_archive(),
            internal_path: PathBuf::new(),
        }
        .parent(),
        Some(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\o.zip"))),
            internal_path: PathBuf::from("x"),
        }),
    );
}

#[test]
fn test_parent_physical_drive_root() {
    // C:\ の parent() は None ではなく「ドライブ」セクション（drives://, #656）が返る
    // → バックナビゲーションがドライブルートで止まらずドライブ一覧へ遷移できることを保証
    let drive_root = VirtualPath::Physical(PathBuf::from("C:\\"));
    let parent = drive_root.parent();
    assert_eq!(
        parent,
        Some(VirtualPath::Physical(PathBuf::from("drives://"))),
        "C:\\ の parent() は drives:// セクションを返す"
    );
    // drives:// からは上に行けない（無限ループしない）
    assert_eq!(
        parent.unwrap().parent(),
        None,
        "drives:// の parent() は None"
    );
}

// #658: WSL ディストリビューションの共有ルートの parent() は「WSL」セクション。
#[test]
fn test_parent_wsl_distribution_share_root() {
    let wsl_section = VirtualPath::Physical(PathBuf::from("wsl://"));
    // UNC 共有ルートは `Path::parent()` が None を返すため、対策が無いとドライブ直下と
    // 同じ枝に落ちて `drives://` が返る。新旧どちらの接頭辞でも WSL セクションへ繋ぐ。
    for raw in [r"\\wsl.localhost\Ubuntu", r"\\wsl$\Ubuntu-24.04"] {
        assert_eq!(
            VirtualPath::Physical(PathBuf::from(raw)).parent(),
            Some(wsl_section.clone()),
            "{raw} の parent() は wsl:// セクション"
        );
    }
    // 共有ルート配下は通常どおり 1 段上のディレクトリ（セクションへ飛ばさない）。
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"\\wsl.localhost\Ubuntu\home")).parent(),
        Some(VirtualPath::Physical(PathBuf::from(
            r"\\wsl.localhost\Ubuntu"
        ))),
    );
}

/// #1489（#2107 を置き換え）: 一般の UNC 共有ルート（`\\server\share`）の親は、その共有を
/// 持つサーバー `\\server`。
///
/// #2107 では `Path::parent()` が `None` を返す絶対パスをドライブ直下とみなして `drives://`
/// （ドライブレターしか含まない「偽の階層」）を返す退行を避けるため親なしにしていた。
/// サーバーの共有一覧ができたので、親は `drives://` ではなくサーバーになる。
#[test]
fn parent_of_unc_share_root_is_its_server() {
    for (raw, server) in [
        (r"\\server\share", r"\\server"),
        (r"\\server\share\", r"\\server"),
        ("//server/share", r"\\server"),
        (r"\\サーバー\共有", r"\\サーバー"),
        (r"\\?\UNC\server\share", r"\\server"),
    ] {
        assert_eq!(
            VirtualPath::Physical(PathBuf::from(raw)).parent(),
            Some(VirtualPath::Physical(PathBuf::from(server))),
            "{raw} の parent() はサーバー {server}（drives:// ではない）"
        );
    }
    // 共有ルート配下は通常どおり 1 段上のディレクトリ。
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"\\server\share\folder")).parent(),
        Some(VirtualPath::Physical(PathBuf::from(r"\\server\share\"))),
        "共有ルート配下の parent() は共有ルート自身"
    );
    // 退行確認: ドライブ直下は従来どおり drives:// セクション。
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"C:\")).parent(),
        Some(VirtualPath::Physical(PathBuf::from("drives://"))),
        "C:\\ の parent() は従来どおり drives:// セクション"
    );
}

/// #1489: サーバーだけの `\\server` の親はツリー末尾のシェル「ネットワーク」ノード。
#[test]
fn parent_of_server_root_is_network_node() {
    for raw in [r"\\server", r"\\server\", "//server", r"\\サーバー"] {
        assert_eq!(
            VirtualPath::Physical(PathBuf::from(raw)).parent(),
            Some(VirtualPath::Shell(
                super::NETWORK_SHELL_PARSING_NAME.to_string()
            )),
            "{raw} の parent() はネットワークノード"
        );
    }
}

/// #1489: WSL ディストリビューション共有ルートの親は、一般の UNC 共有ルートの新しい親
/// （サーバー）に奪われず `wsl://` セクションのまま（判定順の退行検出）。
#[test]
fn wsl_distro_root_parent_still_wsl_section() {
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"\\wsl.localhost\Ubuntu")).parent(),
        Some(VirtualPath::Physical(PathBuf::from("wsl://"))),
        "WSL ディストリビューション共有ルートの parent() は wsl:// セクション"
    );
}

/// #1489: `\\server` の `file_name()` はホスト名（`Path::file_name()` が既に返す）。
#[test]
fn file_name_of_server_root_is_host() {
    for (raw, host) in [(r"\\server", "server"), (r"\\サーバー", "サーバー")] {
        assert_eq!(
            VirtualPath::Physical(PathBuf::from(raw))
                .file_name()
                .as_deref(),
            Some(host),
            "{raw}"
        );
    }
}

/// #2107: 一般の UNC 共有ルートの `file_name()` は `C:\` と同じく `None`。
///
/// 消費側は `None` のとき `address_bar_path()` へフォールバックするので、ここで
/// `server\share` のような別綴りを作らない。
#[test]
fn test_file_name_unc_share_root_is_none_like_a_drive_root() {
    for raw in [r"\\server\share", r"\\server\share\"] {
        let vp = VirtualPath::Physical(PathBuf::from(raw));
        assert_eq!(vp.file_name(), None, "{raw} の file_name() は None");
        assert_eq!(
            vp.address_bar_path(),
            r"\\server\share",
            "{raw} の address_bar_path() は末尾 \\ を落として \\\\server\\share"
        );
    }
    // 対比: ドライブルートも同じく file_name() は None、address_bar_path() は末尾 \ を保持。
    let drive_root = VirtualPath::Physical(PathBuf::from(r"C:\"));
    assert_eq!(drive_root.file_name(), None, "C:\\ の file_name() は None");
    assert_eq!(
        drive_root.address_bar_path(),
        r"C:\",
        "C:\\ の address_bar_path() は末尾 \\ を保持する"
    );
}

/// Business 形式の共有リンク（`/:f:/g/`）に**親は無い**（#1796）。
///
/// このテストは以前、`parent()` が `%3Af%3A/g/personal/user_contoso_com` を返すことを
/// 「完全一致で」固定していた。**それは欠陥を契約として書き写したもの**で、返る値は
/// 開くことも共有リンクと判別することもできない URL だった（`:f:` はライブラリ名でも
/// フォルダー名でもなく、`?e=…` トークンも落ちる）。
#[test]
fn test_parent_onedrive_business_sharing_link_nested() {
    let od = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/:f:/g/personal/user_contoso_com/AbCdEfGh"
            .to_string(),
    };
    assert_eq!(
        od.parent(),
        None,
        "Business 共有リンクは不透明な locator なので上位階層を持たない"
    );
}

#[test]
fn test_parent_onedrive_business_sharing_link_boundary() {
    // Business 形式で segments.len() == 3 のとき parent() は None を返す
    // （Business のルート閾値 = 3）
    let od_at_threshold = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents".to_string(),
    };
    assert_eq!(
        od_at_threshold.parent(),
        None,
        "Business OneDrive: 3セグメントは parent() が None（ルート）"
    );

    // 4セグメントはまだ親がある
    let od_above_threshold = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder"
            .to_string(),
    };
    assert!(
        od_above_threshold.parent().is_some(),
        "Business OneDrive: 4セグメントは parent() が Some"
    );
}

// --- is_sharepoint_sharing_url: 境界値 ---

#[test]
fn test_is_sharepoint_sharing_url_various_type_prefixes() {
    // 各種ファイルタイプのプレフィックス（:u:, :w:, :x:, :p:, :b:）はすべて共有リンクと判定される
    let sharing_urls = [
        "https://contoso.sharepoint.com/:f:/s/Team/AbCdEfGhIj?e=xxxx", // フォルダー
        "https://contoso.sharepoint.com/:u:/s/Team/AbCdEfGhIj?e=xxxx", // ファイル
        "https://contoso.sharepoint.com/:b:/s/Team/AbCdEfGhIj?e=xxxx", // OneNote
        "https://contoso.sharepoint.com/:w:/s/Team/AbCdEfGhIj?e=xxxx", // Word
        "https://contoso.sharepoint.com/:x:/s/Team/AbCdEfGhIj?e=xxxx", // Excel
        "https://contoso.sharepoint.com/:p:/s/Team/AbCdEfGhIj?e=xxxx", // PowerPoint
        "https://contoso-my.sharepoint.com/:f:/g/personal/user/AbCd",  // 個人用 OneDrive
        "https://1drv.ms/f/c/abc123def456",                            // 短縮リンク
    ];
    for url in &sharing_urls {
        assert!(
            VirtualPath::is_sharepoint_sharing_url(url),
            "Must be recognized as sharing URL: {}",
            url
        );
    }
}

#[test]
fn test_is_sharepoint_sharing_url_false_cases() {
    // 共有リンクではない URL は false を返す
    let non_sharing = [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
        "https://contoso.sharepoint.com/sites/:Team/Docs", // /: はあるが :/s/ がない
        "https://contoso.sharepoint.com/:f:/r/Team/AbCdEf", // :/r/ は未対応
        "https://contoso-my.sharepoint.com/personal/user/Documents",
        "C:\\local\\path",
        "",
    ];
    for url in &non_sharing {
        assert!(
            !VirtualPath::is_sharepoint_sharing_url(url),
            "Must NOT be recognized as sharing URL: {}",
            url
        );
    }
}

/// **短縮リンクはホストで判定する**（PR #1814 レビュー P2）。
///
/// `1drv.ms` は OneDrive / SharePoint の**項目名として実在しうる綴り**なので、部分文字列で
/// 拾うと通常のフォルダーが共有リンク扱いになる。実測では `parent()` が `None`・
/// `is_root_location()` が真になり、パンくずが途中で切れて「上へ」が消え、#1164 の転送元
/// ルートガードにも掛かっていた。
///
/// 構造マーカー側（`/:f:/s/`）に同じ穴は無い——`:` は項目名に使えない文字なので、名前と
/// 衝突しない。ここで縛るのはホスト判定の側だけ。
#[test]
fn only_the_1drv_ms_host_is_a_short_sharing_link() {
    for url in [
        "https://1drv.ms/f/s!abcd?e=xyz",
        "https://1drv.ms/f/c/abc123def456",
        // ホストの大小は URL の規約どおり無視する。
        "https://1DRV.MS/f/s!abcd",
    ] {
        assert!(
            VirtualPath::is_onedrive_short_link(url),
            "短縮リンク: {url}"
        );
        assert!(
            VirtualPath::is_sharepoint_sharing_url(url),
            "共有リンク: {url}"
        );
    }

    for url in [
        // `1drv.ms` という名前のフォルダー。ここが本来の欠陥。
        "https://contoso-my.sharepoint.com/personal/u/Documents/1drv.ms/Sub",
        "https://contoso-my.sharepoint.com/personal/u/Documents/1drv.ms",
        "https://contoso.sharepoint.com/sites/Team/Docs/1drv.ms/Sub",
        // クエリの値に出てくる場合も同じ。
        "https://contoso-my.sharepoint.com/personal/u/Documents/Sub?src=1drv.ms",
        // 別ホストのサブドメイン・接尾辞は短縮リンクではない。
        "https://evil.example.com/1drv.ms/x",
        "https://not1drv.ms/f/abc",
    ] {
        assert!(
            !VirtualPath::is_onedrive_short_link(url),
            "短縮リンクではない: {url}"
        );
        assert!(
            !VirtualPath::is_sharepoint_sharing_url(url),
            "共有リンクではない: {url}"
        );
    }

    // **動詞まで見て初めて欠陥が閉じたと言える。** 述語だけ直して合流点の挙動を見ないと、
    // `parent()` / `is_root_location()` の取り違えを取りこぼす。
    let named = VirtualPath::from_string(
        "https://contoso-my.sharepoint.com/personal/u/Documents/1drv.ms/Sub",
    );
    assert!(!named.is_opaque_sharing_location());
    assert_eq!(
        named.parent().map(|p| p.to_canonical_url()),
        Some("https://contoso-my.sharepoint.com/personal/u/Documents/1drv.ms".to_string()),
        "`1drv.ms` という名前のフォルダーの親は従来どおり 1 段上"
    );
    assert!(
        !named.is_root_location(),
        "通常の項目がルート扱い（＝転送元ガードの対象）になってはいけない"
    );
}

#[test]
fn test_from_string_sharing_link_various_prefixes_stored_as_is() {
    // 各種プレフィックスの共有リンクは正規化をスキップしてそのまま格納される
    let urls = [
        "https://contoso.sharepoint.com/:u:/s/Team/AbCdEfGhIj?e=xxxx",
        "https://contoso.sharepoint.com/:w:/s/Team/AbCdEfGhIj?e=xxxx",
        "https://contoso.sharepoint.com/:x:/s/Team/AbCdEfGhIj?e=xxxx",
    ];
    for url in &urls {
        let result = VirtualPath::from_string(url);
        let VirtualPath::SharePoint { url: stored } = result else {
            panic!("Must be SharePoint for: {}", url);
        };
        assert_eq!(
            &stored, url,
            "Sharing link must be stored as-is without normalization"
        );
    }
}

// ─── parse_sharepoint_url_parts デコードテスト ─────────────────────────────

#[test]
fn test_parse_sharepoint_url_parts_decodes_default_site_library() {
    // デフォルトサイト（/sites/ なし）のライブラリ名がデコードされること
    let (site_url, library, item_segments) =
        VirtualPath::parse_sharepoint_url_parts("https://tenant.sharepoint.com/Shared%20Documents")
            .expect("Should parse");
    assert_eq!(site_url, "tenant.sharepoint.com");
    assert_eq!(library, "Shared Documents", "library must be decoded");
    assert!(item_segments.is_empty());
}

#[test]
fn test_parse_sharepoint_url_parts_decodes_normal_site_library() {
    // 通常サイトのライブラリ名がデコードされること
    let (site_url, library, item_segments) = VirtualPath::parse_sharepoint_url_parts(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
    )
    .expect("Should parse");
    assert_eq!(site_url, "contoso.sharepoint.com/sites/Team");
    assert_eq!(library, "Shared Documents", "library must be decoded");
    assert!(item_segments.is_empty());
}

#[test]
fn test_parse_sharepoint_url_parts_decodes_item_path() {
    // アイテムパスのセグメントもデコードされること
    let (_, library, item_segments) = VirtualPath::parse_sharepoint_url_parts(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Report.xlsx",
    )
    .expect("Should parse");
    assert_eq!(library, "Shared Documents");
    assert_eq!(
        item_segments,
        vec!["My Report.xlsx".to_string()],
        "item segments must be decoded"
    );
}

#[test]
fn test_parse_sharepoint_url_parts_decodes_site_name() {
    // サイト名にスペースが含まれる場合もデコードされること
    let (site_url, _, _) = VirtualPath::parse_sharepoint_url_parts(
        "https://contoso.sharepoint.com/sites/Team%20Site/Documents",
    )
    .expect("Should parse");
    assert_eq!(
        site_url, "contoso.sharepoint.com/sites/Team Site",
        "site_url must be decoded"
    );
}

// ─── #1794: アイテム名に含まれる `/`（`%2F`）は階層に化けない ──────────────────
//
// 所在は「セグメント列が正」。`/` 連結の 1 本の文字列にした時点で、`a/b` という 1 つの名前と
// `a` + `b` の 2 段が同じ文字列に潰れ、書き戻すときに割り戻せない（#1645 と同型）。
//
// SharePoint / OneDrive は名前に `/` を許さないので、この綴りが現れる入口は URL の手打ち・
// 貼り付けと外部からコピーした webUrl に限られる。それでも**格納値が入力 URL と別の場所を
// 指す**のは欠陥で、実在しない中間フォルダーが親になり `file_name()` が名前の後半だけを返す。

/// SharePoint の 3 つのサイト形式すべてで、アイテム位置の `%2F` が 1 セグメントに留まること。
///
/// ライブラリ名の位置は `urlencoding::encode(library)` が単一の値に効くので以前から保たれて
/// いた——**壊れていたのはアイテム位置だけ**という対照を、同じ 1 本のテストで押さえる。
#[test]
fn test_sharepoint_encoded_slash_stays_in_one_item_segment_for_all_site_forms() {
    for (url, expected_parent) in [
        // 通常サイト（/sites/）
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb",
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
        ),
        // チームサイト（/teams/）
        (
            "https://contoso.sharepoint.com/teams/Group/Docs/a%2Fb",
            "https://contoso.sharepoint.com/teams/Group/Docs",
        ),
        // 既定サイト（構造セグメントなし）
        (
            "https://contoso.sharepoint.com/Shared%20Documents/a%2Fb",
            "https://contoso.sharepoint.com/Shared%20Documents",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp,
            VirtualPath::SharePoint {
                url: url.to_string()
            },
            "格納値が入力 URL と同じ場所を指すこと: {url}"
        );
        assert_eq!(
            vp.file_name(),
            Some("a/b".to_string()),
            "名前は `a/b` 全体であること: {url}"
        );
        assert_eq!(
            vp.parent(),
            Some(VirtualPath::SharePoint {
                url: expected_parent.to_string()
            }),
            "親に実在しない中間フォルダーを挟まないこと: {url}"
        );
    }
}

/// ライブラリ位置の `%2F` は以前から保たれていた（対照）。アイテム側を直しても、
/// こちらが巻き添えで変わらないことを固定する。
#[test]
fn test_sharepoint_encoded_slash_in_library_position_is_unchanged() {
    let vp = VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/a%2Fb");
    assert_eq!(
        vp,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/a%2Fb".to_string()
        }
    );
    assert_eq!(vp.file_name(), Some("a/b".to_string()));
    assert_eq!(vp.parent(), None, "ライブラリルートからは上に行けない");
}

/// `parent()` は 1 段ずつしか上がらない。`%2F` を含む名前が深い位置にあっても、
/// 親は「その 1 段上のフォルダー」であって名前の途中ではないこと。
#[test]
fn test_sharepoint_parent_pops_exactly_one_segment() {
    let vp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/a%2Fb",
    );
    let parent = vp.parent().expect("親があること");
    assert_eq!(
        parent,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir".to_string()
        }
    );
    assert_eq!(
        parent.parent(),
        Some(VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string()
        }),
        "さらに上はライブラリルート"
    );
    assert_eq!(
        parent.parent().and_then(|p| p.parent()),
        None,
        "ライブラリルートより上は無い"
    );
}

/// `normalize()`（`.` / `..` の解決）が名前を割らないこと。
///
/// **OneDrive にも同じ欠陥があった**——`path_segs.join("/")` してから割り直していたので、
/// `from_string` / `parent()` は無傷なのに `normalize()` だけが `a%2Fb` を 2 段へ潰していた。
/// Issue が挙げたのは SharePoint だけだが、規則を 2 か所に持つと片方だけ直る（#1753）。
#[test]
fn test_normalize_keeps_encoded_slash_in_one_segment() {
    for url in [
        // SharePoint（通常サイト / 既定サイト）
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb",
        "https://contoso.sharepoint.com/Shared%20Documents/a%2Fb",
        // OneDrive for Business / Consumer
        "https://contoso-my.sharepoint.com/personal/u_contoso_com/Documents/a%2Fb",
        "https://onedrive.live.com/Documents/a%2Fb",
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp.normalize(),
            vp,
            "normalize() が場所を変えないこと: {url}"
        );
    }
}

/// `..` は**セグメント 1 個の全体**で判定する。名前の中の `/` を区切りとして割ると、
/// `a%2F..` のような名前が「`a` の親へ上がる指示」に化ける。
#[test]
fn test_normalize_resolves_dotdot_without_splitting_names() {
    // 素直な `..`（1 セグメントとして現れたもの）は解決される。
    let vp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/../Other",
    );
    assert_eq!(
        vp.normalize(),
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Other".to_string()
        }
    );

    // 名前の中の `/..` は解決の対象ではない——1 つの名前として残ること。
    let vp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/a%2F..",
    );
    assert_eq!(
        vp.normalize(),
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/a%2F.."
                .to_string()
        },
        "`a/..` は 1 つの名前であって上へ上がる指示ではない"
    );
}

/// FS 境界の連結／分解の 1 対（[`VirtualPath::join_sharepoint_item_path`] /
/// [`VirtualPath::split_sharepoint_item_path`]）。
///
/// **境界は連結表記が正**（Graph の API パスが `/` 区切り）。そのぶんここは全単射でない
/// ——`/` を含む名前は境界で割れる。それを「うっかり」でなく契約として固定し、ドメイン側
/// （セグメント列が正）と混ぜないようにする。
///
/// なお `/` を含む名前が実際に境界へ届くことは無い。
/// `graph_filesystem::reject_name_containing_a_separator` が `Ctx` を得る入口で弾いており、
/// それが無いと `…/a%2Fb` が実在する `a/b` 階層の**別名**になる（PR #1816 レビュー P1）。
/// ここで固定しているのは「関門が無ければどう壊れるか」＝関門が要る理由のほう。
#[test]
fn test_sharepoint_item_path_boundary_join_split_pair() {
    // `/` を含まない名前は往復する。
    let segments = vec!["Dir".to_string(), "My Report.xlsx".to_string()];
    let joined = VirtualPath::join_sharepoint_item_path(&segments);
    assert_eq!(joined, "Dir/My Report.xlsx");
    assert_eq!(VirtualPath::split_sharepoint_item_path(&joined), segments);

    // 空の列は空文字列（＝ライブラリルート）へ、その逆も。
    assert_eq!(VirtualPath::join_sharepoint_item_path(&[]), "");
    assert!(VirtualPath::split_sharepoint_item_path("").is_empty());

    // 空セグメントは落とす（先頭に `/` が付いた連結を受けても同じ列になる）。
    assert_eq!(
        VirtualPath::split_sharepoint_item_path("/Dir//Sub/"),
        vec!["Dir".to_string(), "Sub".to_string()]
    );

    // `/` を含む名前は境界で割れる——**ここだけがそう**であることを明示的に固定する。
    assert_eq!(
        VirtualPath::split_sharepoint_item_path(&VirtualPath::join_sharepoint_item_path(&[
            "a/b".to_string()
        ])),
        vec!["a".to_string(), "b".to_string()],
        "境界の連結表記は `/` を含む名前を表せない（サーバーがその名前を返せないため許容）"
    );
}

/// `build_sharepoint_url` はセグメント列を受け取り、名前の中の `/` を `%2F` として
/// 1 セグメントに収めること。
#[test]
fn test_build_sharepoint_url_encodes_slash_inside_a_segment() {
    assert_eq!(
        VirtualPath::build_sharepoint_url(
            "contoso.sharepoint.com/sites/Team",
            "Shared Documents",
            &["a/b".to_string()]
        ),
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb"
    );
    assert_eq!(
        VirtualPath::build_sharepoint_url(
            "contoso.sharepoint.com/sites/Team",
            "Shared Documents",
            &["a".to_string(), "b".to_string()]
        ),
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a/b",
        "2 段は 2 段のまま——上の 1 セグメントと別の URL になること"
    );
}

// 疑似パス（`scheme://` を値に持つ `Physical`）は正規化・表示・round-trip が同型なので
// 1 つの表にまとめる。セクションルート（#656/#657/#658）とクラウドサービスのルート
// （#608/#609）とサイトノードで、canonical は入力そのままになる。
#[test]
fn pseudo_paths_normalize_display_and_round_trip() {
    for (raw, display) in [
        // セクションルート。表示名は英語フォールバック（presentation 層で fl! 上書き）。
        ("pinned://", "Pinned"),
        ("drives://", "Drives"),
        ("cloud://", "Cloud Drives"),
        ("sync://", "Synced folders"),
        ("wsl://", "WSL"),
        // クラウドサービスのルート。表示はフレンドリ名。
        ("onedrive-root://", "OneDrive"),
        ("sharepoint-root://", "SharePoint"),
        // SharePoint サイトノードは末尾セグメント（サイト名）を表示する。
        (
            "sharepoint-site://contoso.sharepoint.com/sites/Team",
            "Team",
        ),
    ] {
        let root = VirtualPath::Physical(PathBuf::from(raw));

        // normalize は `//` を畳まず疑似パスを保持する。
        assert_eq!(root.normalize(), root, "normalize: raw={}", raw);

        assert_eq!(
            root.address_bar_path(),
            display,
            "address_bar_path: raw={}",
            raw
        );

        // to_canonical_url は file:// 化せず素通しし、from_string で復元できる（履歴 round-trip）。
        let canonical = root.to_canonical_url();
        assert_eq!(canonical, raw, "to_canonical_url: raw={}", raw);
        assert_eq!(
            VirtualPath::from_string(&canonical),
            root,
            "from_string: raw={}",
            raw
        );
    }
}

// #656/#657/#658: セクションルートに親はない（`PathBuf::parent()` の `Some("")` に落ちない）。
// サービスルート／サイトノードの親は test_service_root_parents_point_to_cloud_section が見る。
#[test]
fn section_pseudo_roots_have_no_parent() {
    for raw in ["pinned://", "drives://", "cloud://", "sync://", "wsl://"] {
        let root = VirtualPath::Physical(PathBuf::from(raw));
        assert_eq!(root.parent(), None, "parent: raw={}", raw);
    }
}

// #656: 各クラウドサービスのルートの parent() はセクション階層（ツリー）と一致する。
#[test]
fn test_service_root_parents_point_to_cloud_section() {
    let cloud = VirtualPath::Physical(PathBuf::from("cloud://"));
    assert_eq!(
        VirtualPath::Physical(PathBuf::from("sharepoint-root://")).parent(),
        Some(cloud.clone())
    );
    assert_eq!(
        VirtualPath::Physical(PathBuf::from("onedrive-root://")).parent(),
        Some(cloud.clone())
    );
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(
            "sharepoint-site://contoso.sharepoint.com/sites/Team"
        ))
        .parent(),
        Some(VirtualPath::Physical(PathBuf::from("sharepoint-root://")))
    );
    assert_eq!(
        VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        }
        .parent(),
        Some(cloud.clone())
    );
    assert_eq!(
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string(),
        }
        .parent(),
        Some(cloud)
    );
}

// ─── Dropbox の綴り（表示は復号 / 入力は再エンコード、#1779）───────────────────

/// アドレスバーは**セグメントを復号して**出す。符号化のまま出すと、日本語のフォルダーが
/// `%E6%97%A5%E6%9C%AC%E8%AA%9E` として並ぶ。
///
/// 正規 URL（永続化・API 側が読む形）は**符号化のまま**であることを同時に固定する。
/// 表示のために正規形まで復号すると、`to_canonical_url()` → `from_string()` の往復と
/// FS 境界のパス（`path_display_to_url` が各セグメントをエンコードする契約）が崩れる。
#[test]
fn dropbox_address_bar_decodes_segments_while_the_canonical_url_stays_encoded() {
    for (url, display) in [
        (
            "https://www.dropbox.com/home/My%20Work",
            "https://www.dropbox.com/home/My Work",
        ),
        (
            "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E/%E8%B3%87%E6%96%99.txt",
            "https://www.dropbox.com/home/日本語/資料.txt",
        ),
        // ルートと符号化の要らない名前は素通し。
        (
            "https://www.dropbox.com/home",
            "https://www.dropbox.com/home",
        ),
        (
            "https://www.dropbox.com/home/Work/Projects",
            "https://www.dropbox.com/home/Work/Projects",
        ),
    ] {
        let vp = VirtualPath::Dropbox {
            url: url.to_string(),
        };
        assert_eq!(vp.address_bar_path(), display, "アドレスバー表示: {url}");
        assert_eq!(vp.to_canonical_url(), url, "正規 URL は符号化のまま: {url}");
    }
}

/// **同じ場所の綴りは 1 通り。** `address_bar_path()` の末尾と `file_name()` が一致する。
///
/// #1779 の欠陥そのもので、パンくず（`file_name()` 由来）が `My Work` を出しているのに
/// アドレス欄（`address_bar_path()` 由来）だけが `My%20Work` を出していた。片側だけ直しても
/// 綴りは 2 通りのままなので、**対で**縛る。`tag://` の「場所」列が空欄になっていたのも
/// この食い違いが原因（`tag_aggregate_filesystem` の照合ガードが落としていた）。
#[test]
fn dropbox_address_bar_and_file_name_spell_the_name_the_same_way() {
    for url in [
        "https://www.dropbox.com/home/My%20Work",
        "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E",
        "https://www.dropbox.com/home/Work/Projects",
    ] {
        let vp = VirtualPath::Dropbox {
            url: url.to_string(),
        };
        let display = vp.address_bar_path();
        let name = vp.file_name().expect("名前が取れる");
        assert!(
            display.ends_with(&name),
            "アドレスバー {display:?} の末尾が名前 {name:?} と綴りが違う"
        );
    }
}

/// **表示値を打ち直すと同じ場所へ戻る。**
///
/// アドレスバーの編集初期値は `address_bar_path()` そのもの（`status_ui_controller`）なので、
/// 無変更の Enter は「表示値の打ち直し」と同じ経路を通る。表示を復号したのに入力側を
/// 揃えないと、ここで `Dropbox { "…/My Work" }` という**別の値**が生まれ、タブ合流（#1712）・
/// 履歴の重複排除・現在パスとの一致判定が揃って外れる。表示と入力は対で塞ぐ。
///
/// エンコード済みを打ち直す経路（「パスをコピー」が返す webUrl、保存済みの履歴）も
/// 同じ値へ落ちることを併せて見る。
#[test]
fn dropbox_input_normalizes_both_spellings_to_the_canonical_url() {
    let canonical = VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home/My%20Work".to_string(),
    };

    // 表示値の打ち直し（復号形）
    assert_eq!(
        VirtualPath::from_string(&canonical.address_bar_path()),
        canonical
    );
    // 正規 URL の打ち直し（符号化形）
    assert_eq!(
        VirtualPath::from_string(&canonical.to_canonical_url()),
        canonical
    );
    // 入力の既定値（アドレスバー履歴・Goto ダイアログ）も同じ場所へ戻る
    assert_eq!(
        VirtualPath::from_string(&canonical.to_input_default()),
        canonical
    );

    // 日本語も同じ。復号形で打っても正規形（`%E6%…`）へ揃う。
    let ja = VirtualPath::from_string("https://www.dropbox.com/home/日本語");
    assert_eq!(
        ja,
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E".to_string(),
        }
    );
}

/// **構造の区切りに化ける 3 文字（`%` / `/` / `?`）は名前の中では `%XX` のまま残す**
/// （PR #1792 レビュー P2）。
///
/// 素通しでデコードすると変換が全単射でなくなり、打ち直しが別の場所を指す。Dropbox は
/// Windows と違ってこれらを名前に置ける（`/` はパス区切りなので実際には現れないが、
/// 手打ち・貼り付けの URL には現れうる）。
///
/// **実クエリを足した形でも見る**のが要点——貼り付けた URL には裸の `?` が 2 個
/// （名前由来のものとクエリ境界）現れうる。クエリだけが落ち（#1788）、名前のエスケープは
/// 残らなければならない。
#[test]
fn dropbox_keeps_structural_delimiters_escaped_in_the_displayed_name() {
    // (名前の正規形, 期待する表示セグメント, その名前が表す実際の文字列)
    for (encoded_name, displayed_name) in [
        // `?` … 裸にするとクエリ境界に化ける
        ("What%3Fnext", "What%3Fnext"),
        // `/` … 裸にすると存在しない階層が 1 段増える
        ("a%2Fb", "a%2Fb"),
        // `%` … 裸にすると後続の 2 桁が別のエスケープとして読み直される（`a%41b` → `aAb`）
        ("a%2541b", "a%2541b"),
    ] {
        let url = format!("https://www.dropbox.com/home/{encoded_name}");
        let vp = VirtualPath::Dropbox { url: url.clone() };
        assert_eq!(
            vp.address_bar_path(),
            format!("https://www.dropbox.com/home/{displayed_name}"),
            "表示: {url}"
        );
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "表示値を打ち直すと同じ場所へ戻ること: {url}"
        );
        // 裸の `?` が 2 個になる形でも、割れるのはクエリ境界の側だけ。
        assert_eq!(
            VirtualPath::from_string(&format!("{url}?role=personal")),
            vp,
            "クエリだけが落ち、名前のエスケープは残ること: {url}"
        );
        assert_eq!(
            VirtualPath::from_string(&format!("{}?role=personal", vp.address_bar_path())),
            vp,
            "表示形 + クエリでも同じ場所へ戻ること: {url}"
        );
    }

    // 日常的に効く側（空白・非 ASCII）は素のまま出る——読みやすさの目的は損なわれない。
    let ja = VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E%3Fx".to_string(),
    };
    assert_eq!(
        ja.address_bar_path(),
        "https://www.dropbox.com/home/日本語%3Fx"
    );
    assert_eq!(VirtualPath::from_string(&ja.address_bar_path()), ja);
}

/// クエリ（`?role=…` / `?preview=…`）は Dropbox Web UI の表示切り替えであって**場所ではない**
/// ので、格納時に落とす（#1788）。
///
/// 保持していた頃は名前の一部として読まれ、`file_name()` が `Work?role=personal` になっていた。
/// #1779 が「落とすと打ち直しが別の場所を指す」としたのは**表示側だけ**落とす非対称な形の話で、
/// 格納時に落とせば表示にも最初からクエリが無く、打ち直しは同じ値へ戻る。
#[test]
fn dropbox_drops_the_query_string_when_stored() {
    let bare = VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home/My%20Work".to_string(),
    };
    for pasted in [
        // ブラウザーの Dropbox Business URL。
        "https://www.dropbox.com/home/My%20Work?role=personal",
        // 自前で組むプレビュー deep link（#858）を貼り直した形。
        "https://www.dropbox.com/home/My%20Work?preview=a.txt",
        // 複数パラメーター。
        "https://www.dropbox.com/home/My%20Work?role=personal&_tk=web",
        // 復号済みの綴り（アドレスバーの表示値）＋クエリ。
        "https://www.dropbox.com/home/My Work?role=personal",
    ] {
        assert_eq!(
            VirtualPath::from_string(pasted),
            bare,
            "クエリを落として格納されること: {pasted}"
        );
    }

    // 表示にもクエリは出ず、その綴りを打ち直すと同じ値へ戻る（#1779 の対を保つ）。
    assert_eq!(
        bare.address_bar_path(),
        "https://www.dropbox.com/home/My Work"
    );
    assert_eq!(VirtualPath::from_string(&bare.address_bar_path()), bare);

    // ルート（`/home?role=…`）も同じ。
    assert_eq!(
        VirtualPath::from_string("https://www.dropbox.com/home?role=personal"),
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string()
        }
    );
}

/// クエリを落とすまで、名前・API パス・ルート判定・`join` が揃ってクエリを名前として読んでいた
/// （#1788 の実測 4 点）。落とす側を外すと 4 つ同時に赤くなる。
#[test]
fn dropbox_query_does_not_leak_into_name_root_or_children() {
    let vp = VirtualPath::from_string("https://www.dropbox.com/home/Work?role=personal");

    // 一覧・タブ・パンくずに出る名前。
    assert_eq!(vp.file_name().as_deref(), Some("Work"));
    // Dropbox API へ送るパス（FS 側の `url_to_api_path` が見る格納形）。
    assert_eq!(vp.to_canonical_url(), "https://www.dropbox.com/home/Work");
    // 子は名前の後ろに付く（クエリの後ろではない）。
    assert_eq!(
        vp.expect_join("a.txt").to_canonical_url(),
        "https://www.dropbox.com/home/Work/a.txt"
    );
    // 親はルートへ戻る。
    assert_eq!(
        vp.parent().map(|p| p.to_canonical_url()),
        Some("https://www.dropbox.com/home".to_string())
    );
    assert!(!vp.is_root_location(), "`/home/Work` は 1 項目");

    // ルートは転送元にできない（#1164）。クエリ付きで貼っても判定が外れないこと。
    let root = VirtualPath::from_string("https://www.dropbox.com/home?role=personal");
    assert!(root.is_root_location(), "`/home?role=…` もルート");
    assert_eq!(root.file_name().as_deref(), Some("Dropbox"));
}

/// ホスト部とルート URL は同じ 1 つのホストを指す（#1800）。
///
/// 入口はホストのみの URL をルートへ潰すためにこの 2 つを別々に見る。片方だけ書き換えると、
/// 「ルートへ潰す判定」と「`/home` 配下かの判定」が別のホストを見ることになる。
#[test]
fn dropbox_home_url_is_the_host_plus_home() {
    assert_eq!(
        crate::domain::virtual_path::DROPBOX_HOME_URL,
        format!("{}/home", crate::domain::virtual_path::DROPBOX_HOST_URL)
    );
}

/// Dropbox の共有リンクは**貼られた綴りのまま**受ける（#1806）。
///
/// `rlkey` は「リンクの一部」——落とすと Dropbox 側でリンクが成立しない。`/home` 配下の
/// クエリ（`?role=…` / `?preview=…`）は場所を表さないので格納時に落とす（#1788）のと
/// **正反対の扱い**で、同じ `dropbox.com` のホストの下で経路を分けている。SharePoint /
/// OneDrive の共有リンクを `normalize_https_url_for_input` に通さないのと同じ理由。
///
/// 表示（アドレスバー）も対で恒等写像でなければ往復しない。復号すると `A%23B` が `A#B` に
/// なり、打ち直すと `#` がフラグメント境界になって `rlkey` ごとクエリでなくなる。
#[test]
fn dropbox_sharing_links_are_stored_verbatim() {
    for url in [
        // ブラウザーの「リンクをコピー」で得られる現行形式（フォルダー / ファイル）。
        "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k1&dl=0",
        "https://www.dropbox.com/scl/fi/abc123/report.xlsx?rlkey=k2&dl=0",
        // 旧形式（ファイル / フォルダー）。
        "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
        "https://www.dropbox.com/sh/hij012/AAB?dl=0",
        // クエリ無し・**符号化済みの通常文字を含む形**。末尾が不透明なトークンだけの例は、
        // 割り方や復号を間違えていても素通しする（#1793 の教訓）。
        "https://www.dropbox.com/scl/fo/def456/A%23B",
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp,
            VirtualPath::Dropbox {
                url: url.to_string()
            },
            "共有リンクは 1 文字も変えずに格納すること: {url}"
        );
        assert!(vp.is_opaque_sharing_location(), "不透明な locator: {url}");
        // 表示 → 打ち直しで同じ値へ戻る（往復）。
        assert_eq!(vp.address_bar_path(), url, "表示も恒等写像: {url}");
        assert_eq!(VirtualPath::from_string(&vp.address_bar_path()), vp);
        assert_eq!(vp.to_canonical_url(), url, "正規 URL も恒等: {url}");
    }
}

/// どの綴りを Dropbox の共有リンクと呼ぶか（#1806）。
///
/// **ドメインと FS 境界がこの 1 本を共有する。** 別に持つと、ドメインが「通常の項目」と
/// 読む URL を FS が共有リンク解決へ投げる食い違いになる（PR #1814 レビュー P2 と同型）。
#[test]
fn dropbox_sharing_link_spellings() {
    for url in [
        "https://www.dropbox.com/scl/fi/abc/x.txt",
        "https://www.dropbox.com/scl/fo/abc/AAA",
        "https://www.dropbox.com/scl/fo/abc/AAA?rlkey=k&dl=0",
        "https://www.dropbox.com/s/abc/x.txt",
        "https://www.dropbox.com/sh/abc/AAB",
    ] {
        assert!(
            VirtualPath::is_dropbox_sharing_url(url),
            "共有リンクとして受けること: {url}"
        );
    }
    for url in [
        // 通常の場所。**`s` / `scl` という名前のフォルダーが実在しても衝突しない**——
        // 利用者のフォルダーは必ず `/home` の下に来る。
        "https://www.dropbox.com/home/Work",
        "https://www.dropbox.com/home/s/x.txt",
        "https://www.dropbox.com/home/scl/fo/AAA",
        "https://www.dropbox.com/home",
        // `/scl/` の下でも `fi` / `fo` 以外は開ける場所ではない（Paper など）。
        "https://www.dropbox.com/scl/pr/abc/paper",
        "https://www.dropbox.com/scl",
        // 先頭セグメントが**似ているだけ**の綴り。
        "https://www.dropbox.com/scloud/abc",
        "https://www.dropbox.com/shared/abc",
        "https://www.dropbox.com/login",
        // ホストのみ / 別ホスト。
        "https://www.dropbox.com",
        "https://www.dropbox.com/",
        "https://dropbox.com/s/abc/x.txt",
        "https://example.com/s/abc/x.txt",
    ] {
        assert!(
            !VirtualPath::is_dropbox_sharing_url(url),
            "共有リンクではない: {url}"
        );
    }
}

/// dropbox.com の URL でも **`/home` 配下でも共有リンクでもないものは Dropbox の場所ではない**
/// （#1800 / #1806）。
///
/// 前方一致だけで受けていた頃は、共有リンクを貼るとエラーも警告も出さずに**アカウントの
/// ルートの中身**が一覧に出た（FS 側の `url_to_api_path` が `/home` を剥がせないと空文字列
/// ＝ Dropbox API のルート指定を返していたため）。実機の対照ビルドでは**ルートを開いたのと
/// 区別が付かない**——一覧・パンくず・タブのいずれも「Dropbox のルート」そのもので、警告は
/// 出ない。つまり利用者からは共有リンクの中身が開けたようにしか見えなかった。
///
/// #1806 で共有リンクは**解決して開く**ようになったので、そちらは
/// [`dropbox_sharing_links_are_stored_verbatim`] の担当。ここに残るのは「解決先を持たない
/// dropbox.com のページ」で、受けないと `Physical` のまま末尾の fallback へ落ち、
/// `UnsupportedSchemeProvider` が「この URL は開けません」で止める（#1302）。
#[test]
fn dropbox_urls_outside_home_are_not_dropbox_locations() {
    for url in [
        // dropbox.com 上の任意のページ。
        "https://www.dropbox.com/login",
        "https://www.dropbox.com/h",
        // 共有リンクに**似た**綴り。`/scl/` の下は `fi` / `fo` だけが共有リンクで、Paper
        // （`/scl/pr/`）などは開ける場所ではない（#1806）。ここを緩めると、解決できない
        // 綴りが `Dropbox` として受け付けられてしまう。
        "https://www.dropbox.com/scl/pr/abc123/paper",
        // `/home` の**隣**。前置に境界が無いと `work/x` という先頭スラッシュ無しの API パスに
        // なる（`/home` を剥がした残りがそのまま送られる）。
        "https://www.dropbox.com/homework/x",
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp,
            VirtualPath::Physical(std::path::PathBuf::from(url)),
            "`/home` 配下でない dropbox.com の URL は Dropbox にしないこと: {url}"
        );
        // #1164 の転送元ガードは**安全な側**へ倒れる。受けていた頃は「実質ルートを指す
        // `Dropbox` なのに `…/home` と一致しないので 1 項目」と判定され、アカウントのルートを
        // 転送元にできてしまった。`Physical` の `scheme://` はまとめて疑似ルート扱いなので、
        // 弾いた先では「項目ではない」＝転送元にできない、に落ち着く。
        assert!(
            vp.is_root_location(),
            "実質ルートを指す値が 1 項目として転送元になれないこと: {url}"
        );
    }
}

/// ルートの綴りは**格納時に 1 つへ潰す**（#1800）。
///
/// `…/home/`（末尾スラッシュ）とホストのみの URL は「ルートを指しているのに `…/home` と
/// 一致しない」値で、値として読む側が軒並み外れていた——API パスが `/`（Dropbox はルートを
/// 空文字列でしか受けない）、`file_name()` が `"home"`、`is_root_location()` が偽で #1164 の
/// 転送元ガードが素通り。読む側を個別に直すと入口の数だけ取りこぼしが再発するので、#1788 の
/// クエリ落としと同じく入口の 1 点で潰す。
#[test]
fn dropbox_root_spellings_collapse_to_the_home_url() {
    let root = VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home".to_string(),
    };
    for spelling in [
        "https://www.dropbox.com/home",
        // 末尾スラッシュ。
        "https://www.dropbox.com/home/",
        // ホストのみ（`.url` ショートカットに保存された Dropbox のブックマークはこの形）。
        "https://www.dropbox.com/",
        "https://www.dropbox.com",
        // クエリ付き（#1788）との合わせ技。
        "https://www.dropbox.com/home/?role=personal",
    ] {
        let vp = VirtualPath::from_string(spelling);
        assert_eq!(vp, root, "ルートの別綴りは `…/home` へ潰すこと: {spelling}");
        assert!(vp.is_root_location(), "ルート判定が効くこと: {spelling}");
        assert_eq!(
            vp.file_name().as_deref(),
            Some("Dropbox"),
            "タブ名が「home」に化けないこと: {spelling}"
        );
    }

    // 項目側の末尾スラッシュも同じ場所へ揃う（`…/Work/` と `…/Work` を別物にしない）。
    assert_eq!(
        VirtualPath::from_string("https://www.dropbox.com/home/Work/"),
        VirtualPath::from_string("https://www.dropbox.com/home/Work")
    );
}

/// **SharePoint / OneDrive も構造の区切りに化ける 3 文字（`%` / `/` / `?`）を `%XX` のまま
/// 残す**（#1793。Dropbox の #1779 と同じ規則）。
///
/// 以前はこの 2 バリアントだけ `url::Url` で組み直しており、復号が素通しだった。読み手
/// （`normalize_https_url_for_input`）はこの 3 文字を構造の区切りとして読むので、裸にすると
/// **表示値の打ち直しが別の場所を指す**。アドレスバーの編集初期値は `address_bar_path()`
/// そのもの（`status_ui_controller`）なので、利用者が何も編集しなくても無変更の Enter で踏む。
///
/// `%2F` は `path_segments()` がセグメントを割らないので安全に見えるが、**割らないだけで復号は
/// 裸にする**——修正前は `a%2Fb` が `a/b` と表示され、打ち直すと存在しない階層が 1 段増えていた。
#[test]
fn onedrive_and_sharepoint_keep_structural_delimiters_escaped_in_the_displayed_name() {
    // (格納値, 期待する表示)。表示は「3 文字だけ `%XX`、他は復号」。
    for (url, display) in [
        // ── OneDrive（個人用サイト）
        // `?` … 裸にすると `next` がクエリに化ける
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext",
            "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext",
        ),
        // `%` … 裸にすると後続 2 桁が別のエスケープとして読み直される（`a%41b` → `aAb`）
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%2541b",
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%2541b",
        ),
        // `/` … 裸にすると存在しない階層が 1 段増える
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%2Fb",
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%2Fb",
        ),
        // ── SharePoint（サイト + ライブラリ）。ライブラリ名の空白は復号され、名前側の
        //    3 文字だけが `%XX` で残る。
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/What%3Fnext",
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/What%3Fnext",
        ),
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2541b",
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/a%2541b",
        ),
        // SharePoint の `%2F` はライブラリ名の位置とアイテムの位置の両方で見る。以前は
        // アイテム側だけ `from_string` の時点で `a/b` へ平坦化されていて、ここは
        // ライブラリ名の位置しか置けなかった（#1794 で解消）。
        (
            "https://contoso.sharepoint.com/sites/Team/a%2Fb",
            "https://contoso.sharepoint.com/sites/Team/a%2Fb",
        ),
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb",
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/a%2Fb",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.address_bar_path(), display, "アドレスバー表示: {url}");
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "表示値を打ち直すと同じ場所へ戻ること: {url}"
        );
    }

    // 日常的に効く側（空白・非 ASCII・`#`）は素のまま出る——読みやすさの目的は損なわれない。
    for (url, display) in [
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/%E6%97%A5%E6%9C%AC%E8%AA%9E",
            "https://contoso-my.sharepoint.com/personal/u/Documents/日本語",
        ),
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%23b",
            "https://contoso-my.sharepoint.com/personal/u/Documents/a#b",
        ),
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Work",
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/My Work",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.address_bar_path(), display, "アドレスバー表示: {url}");
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "表示値を打ち直すと同じ場所へ戻ること: {url}"
        );
    }
}

/// **クエリは名前ではないので表示でも落とさない**（#1793）。
///
/// 修正前は SharePoint / OneDrive だけ `url::Url` で組み直しており、クエリごと消えていた。
/// **共有リンクはトークンをクエリに持つ**（`/:f:/s/…?e=…`・`1drv.ms/f/s!…?e=…`）ので、
/// 表示値を打ち直すとトークンを失ったリンクになる。共有リンクは `from_string` の正規化を
/// 飛ばして生のまま格納される（`:f:` を壊さないため）ので、**表示だけが往復を壊していた**。
/// 共有リンクの表示が復号もしない（恒等写像である）ことは
/// [`sharepoint_sharing_links_are_displayed_verbatim`] が対で縛る。
///
/// すべて `from_string` から作る＝**到達しうる格納値だけを見る**。ライブラリ配下の
/// SharePoint URL は `from_string` の時点でクエリが落ちるため、そもそもこの形にならない。
///
/// クエリを**名前**として扱ってしまう側（`file_name()` がタブ名へ `?e=…` ごと出す・
/// `join()` がクエリの後ろへ子を付ける）は別系統の欠陥で、#1795 で塞いだ
/// （[`onedrive_and_sharepoint_do_not_read_the_query_as_part_of_the_name`]）。
#[test]
fn onedrive_and_sharepoint_keep_the_query_string_through_display_and_input() {
    for (url, display) in [
        // OneDrive（個人用サイト）は正規化後もクエリを保持する。
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
            "https://contoso-my.sharepoint.com/personal/u/Documents/My Work?role=personal",
        ),
        // SharePoint 共有リンク（`?e=` がトークン）。生のまま格納され、表示も生のまま。
        (
            "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
            "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
        ),
        // 個人用 OneDrive の短縮共有リンク。
        (
            "https://1drv.ms/f/s!abcd?e=xyz",
            "https://1drv.ms/f/s!abcd?e=xyz",
        ),
        // サイト直下（ライブラリ名が無い）はライブラリ再構築を通らないのでクエリが残る。
        (
            "https://contoso.sharepoint.com/sites/Team?x=1",
            "https://contoso.sharepoint.com/sites/Team?x=1",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.address_bar_path(), display, "アドレスバー表示: {url}");
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "表示値を打ち直すと同じ場所へ戻ること: {url}"
        );
    }
}

/// **共有リンクは表示も恒等写像**（PR #1797 レビュー P2）。
///
/// `from_string` は共有リンク（`/:f:/s/…`・`/:f:/g/…`・`1drv.ms/…`）を
/// `normalize_https_url_for_input` に通さず**貼られた綴りのまま格納する**——通すと `:f:` が
/// `%3Af%3A` に壊れ、以後 `is_sharepoint_sharing_url` が判別できなくなるため。
///
/// **入力側が恒等写像なら、対になる表示側も恒等写像でなければ往復しない。** 構造の 3 文字
/// （`%` / `/` / `?`）を戻すだけでは足りず、`A%23B` が `A#B` として表示され、無変更 Enter で
/// 別の値になる（さらに URL として読み直すと `#` がフラグメント境界になり `?e=` トークンが
/// クエリでなくなる）。**符号化済みの通常文字を含む共有リンクでしか露見しない**ので、
/// トークンだけの共有リンクを見るテストでは検出できない。
///
/// 復号で失うものは無い——共有リンクの末尾は不透明なトークンで、人間可読な名前ではない。
#[test]
fn sharepoint_sharing_links_are_displayed_verbatim() {
    for url in [
        // `%23`（`#`）… 裸にするとフラグメント境界に化ける
        "https://contoso.sharepoint.com/:f:/s/Team/A%23B?e=abcd",
        // `%20`（空白）… 構造文字ではないが、裸にすると格納値と綴りが変わる
        "https://contoso.sharepoint.com/:f:/s/Team/A%20B?e=abcd",
        // 非 ASCII も同じ。読みやすさより往復を優先する枝。
        "https://contoso.sharepoint.com/:f:/s/Team/%E6%97%A5%E6%9C%AC%E8%AA%9E?e=abcd",
        // クエリ無しの共有リンク。
        "https://contoso.sharepoint.com/:f:/s/Team/A%23B",
        // `/:f:/g/` 形式（個人共有）も同じ枝。
        "https://contoso-my.sharepoint.com/:f:/g/personal/u/A%23B?e=abcd",
        // 短縮共有リンク。
        "https://1drv.ms/f/A%20B?e=xyz",
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp.address_bar_path(),
            url,
            "共有リンクは生のまま表示する: {url}"
        );
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "表示値を打ち直すと同じ場所へ戻ること: {url}"
        );
    }
}

/// **クエリは場所の接尾辞であって最終セグメントの一部ではない**（#1795）。
///
/// クエリは落とせない——OneDrive / SharePoint の共有リンクは**トークンをクエリに持ち**
/// （`/:f:/s/…?e=…`・`1drv.ms/f/s!…?e=…`）、Graph の `GET /shares/{id}` は URL 全体を base64 した
/// ものを取る。#1788（Dropbox）が採った「格納時に 1 点で落とす」形はここでは使えない。
///
/// そこで**読む側を 1 つの規則に寄せる**。パスとして読む操作は
/// [`split_https_url_query`](super::url_normalizer::split_https_url_query) で本体とクエリに割り、
/// 名前は本体の最終セグメント、`join` は本体へ足してクエリを付け直す。修正前は素の
/// `rsplit('/')` と素の連結で、タブ・パンくずに `Ec12345?e=abcd` が出て、`join` は
/// `…?e=abcd/a.txt` という**クエリの後ろに子が付いた** URL を作っていた。
///
/// 共有リンクは [`SharingUrlResolver`](crate::application::navigator::SharingUrlResolver) が
/// 正規 URL へ解決するが、その解決は**キャッシュ参照のみ**でキャッシュを埋めるのは一覧の後
/// （`resolve_canonical_path`）。つまり**共有リンクを開いた初回は必ずこの形を通る**——
/// 未ログインなら常時。#1788 より到達性が高い。
///
/// 表示側の契約（#1793）は変えない。クエリはアドレスバーに残り、打ち直しは往復する。
#[test]
fn onedrive_and_sharepoint_do_not_read_the_query_as_part_of_the_name() {
    // **パス URL**（子を連結できる形）。(格納へ渡す URL, 期待する名前, `join("a.txt")` の期待値)
    for (url, name, joined) in [
        // OneDrive 個人用サイト。`?role=` は場所ではないが落とせない（#1793）ので、
        // 名前と `join` の側が見ない。
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
            "My Work",
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/a.txt?role=personal",
        ),
        // サイト直下（ライブラリ名が無い）＝ライブラリ再構築を通らずクエリが残る形。
        (
            "https://contoso.sharepoint.com/sites/Team?x=1",
            "Team",
            "https://contoso.sharepoint.com/sites/Team/a.txt?x=1",
        ),
        // OneDrive for Business のドライブルート。
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents?x=1",
            "Documents",
            "https://contoso-my.sharepoint.com/personal/u/Documents/a.txt?x=1",
        ),
        // Dropbox は格納時にクエリを落とす（#1788）ので本体しか来ないが、**同じ規則を通る**
        // ことを対で縛る。3 バリアントで割り方を分けると、片方を直したときにもう片方が
        // 取り残される（#1753）。
        (
            "https://www.dropbox.com/home/My%20Work?role=personal",
            "My Work",
            "https://www.dropbox.com/home/My%20Work/a.txt",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.file_name().as_deref(), Some(name), "名前: {url}");
        assert_eq!(
            vp.expect_join("a.txt").to_canonical_url(),
            joined,
            "join: {url}"
        );
        // 表示の契約（#1793）は据え置き——クエリは表示に残り、打ち直しで同じ場所へ戻る。
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "表示値を打ち直すと同じ場所へ戻ること: {url}"
        );
    }

    // **共有リンク**は名前だけを見る。配下を持たないので `join` は `None` を返す（#1808）
    // ——その契約は [`a_sharing_link_has_no_children`] が持つ。タブ・パンくずに出る名前が
    // `?e=…` を含まないこと、が共有リンクで #1795 が担う分。
    for (url, name) in [
        // SharePoint 共有リンク。`?e=` はトークン＝落とせない。
        (
            "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
            "Ec12345",
        ),
        // OneDrive for Business の共有リンク（`/:f:/g/`）。
        (
            "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
            "Ec999",
        ),
        // 個人用 OneDrive の短縮共有リンク。
        ("https://1drv.ms/f/s!abcd?e=xyz", "s!abcd"),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.file_name().as_deref(), Some(name), "名前: {url}");
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "表示値を打ち直すと同じ場所へ戻ること: {url}"
        );
    }
}

/// **共有リンクに配下は無い**（#1808）。`join` は `None` を返す。
///
/// 直前の綴り（#1795 まで）は `…/:f:/s/Team/Ec12345/a.txt?e=abcd`——URL としては整っているのに
/// **解決可能なロケーションではない**値だった。共有リンクは不透明な locator であって、子を
/// 連結できるパス URL ではないため、連結した値は綴りが何であれ `is_sharepoint_sharing_url` に
/// 一致し続け、FS は解決済みの item ではなく**「別の共有 URL」**として `/shares/{id}` へ投げる。
/// Graph の契約でも `/shares/{id}` に渡すのは元の共有 URL そのもので、配下は解決後の item を
/// 基点に辿る。
///
/// **トークンを落とす綴りに変えるのは解ではない**——判定が偽になり、解決できない URL が
/// 「解決できる通常の項目パス」として API へ行く。直しは綴りを変えることではなく、綴りを
/// 作らないこと。`parent()` が同じ理由で `None` を返すのと対（#1796）。
///
/// 「先に canonical な item へ解決してから連結する」も採れない。一覧が成功したタブのパスは
/// `SharingUrlResolver` が正規 URL へ差し替える（#772）ので、`join` に共有リンクが渡るのは
/// **一覧が成功していないとき**だけ——`resolve_canonical_path` のキャッシュを埋めるのは
/// `list_sharing_url` だけなので、そのとき解決材料は存在しない。
#[test]
fn a_sharing_link_has_no_children() {
    for url in [
        // SharePoint 共有リンク（`/:f:/s/`）。`?e=` はトークン。
        "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
        // OneDrive for Business の共有リンク（`/:f:/g/`）。
        "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
        // 個人用 OneDrive の短縮共有リンク。ホストだけで構造を持たない。
        "https://1drv.ms/f/s!abcd?e=xyz",
        // トークンの無い共有リンク。**符号化済みの通常文字を含む形**を必ず入れる——末尾が
        // 不透明なトークンだけの例は、割り方を間違えていても素通しする（#1793 の教訓）。
        "https://contoso.sharepoint.com/:f:/s/Team/A%23B",
        // Dropbox の共有リンク（#1806）。`https_url_join` はクエリの手前へ子を差し込むので、
        // 素通しすると `…/AAA/a.txt?rlkey=k` という**綴りは整っているのに解決できない**値が
        // でき、しかも `is_dropbox_sharing_url` に一致し続けて共有リンクとして再解決される。
        "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k&dl=0",
        "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
    ] {
        let vp = VirtualPath::from_string(url);
        assert!(vp.is_opaque_sharing_location(), "前提: {url}");
        assert_eq!(vp.join("a.txt"), None, "共有リンクに配下は無い: {url}");
        // 綴りを作らないこと自体が本体。何かを返していたら、それは中身が何であれ
        // 「開ける場所」として履歴・タブ・タグのキーへ流れていく。
        assert_eq!(vp.parent(), None, "対になる `parent()` も `None`: {url}");
        // 検索結果の子は基点へ落ちる（`Search::join`）ので、基点が共有リンクなら**そこでも**
        // `None`。共有リンク起点の検索はサーバー検索を引き受けられず（`supports_search` が
        // 偽）走査へ倒れるため、この `Search { base: 共有リンク }` は実際に作られる。
        let searched = VirtualPath::Search {
            base: Box::new(vp.clone()),
            query: Box::new(SearchQuery::new("report")),
        };
        assert_eq!(searched.join("a.txt"), None, "検索の基点越しでも: {url}");
    }
}

/// **共有リンク一覧の行は `join` を通らない**（#1808）。
///
/// `join` が `None` を返すようになった以上、共有リンクを表示中のタブでダブルクリック /
/// 中クリック / `IDM_FILE_OPEN` が行の場所を導けなくなっては困る。共有リンク経由の一覧
/// （`list_sharing_url`）の行は Graph の `webUrl` を持っており、**行の値がそれ自体で完全な
/// ロケーション**なので、[`VirtualPath::child_for_listing_item`] はそちらを使う。
///
/// 分岐 1（`Path::is_absolute()` ならそのまま）で拾えないのが要点——Windows のパス判定なので
/// `https://…` に偽を返す（#1715 / #1774 と同じ取りこぼし方）。
#[test]
fn a_listing_under_a_sharing_link_uses_the_row_location() {
    let share =
        VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd");
    // 行が持つのは Graph の `webUrl`＝解決済みの正規 URL。
    let row = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/Q1.xlsx";
    let child = share.child_for_listing_item(row, "Q1.xlsx");
    assert_eq!(child, VirtualPath::from_string(row));
    // 共有リンクへ名前を連ねた値になっていないこと。等値比較だけだと、期待値を書き換えれば
    // 通ってしまう形なので、共有リンク判定が外れていることも見る。
    assert!(
        !child.is_opaque_sharing_location(),
        "行の場所は解決済みで、共有リンクではない: {child:?}"
    );
}

/// **裸の `?` だけがクエリ境界**（#1795）。
///
/// 名前の中の `?` は格納形でも表示形でも `%3F` のまま残る規約（#1779 / #1793）があるので、
/// 符号化された `?` は最後まで名前として読まれる。
///
/// **符号化済みの通常文字を含む例を必ず入れる**のが要点——末尾が不透明なトークンの共有リンク
/// （`Ec12345?e=abcd`）だけを見るテストは、割り方を間違えていても素通しする（#1793 の教訓）。
/// ここでは実クエリの有無で**裸の `?` が 0 個と 1 個**になり、割れ方まで変わる形を対で見る。
#[test]
fn onedrive_and_sharepoint_split_the_query_at_the_bare_question_mark_only() {
    // (格納へ渡す URL, 期待する名前, `join("a.txt")` の期待値)。`join` が `None` なのは
    // 共有リンク——結果が解決可能なロケーションにならないので期待値に置かない
    // （[`joining_under_a_sharing_link_does_not_produce_a_resolvable_location`]）。
    for (url, name, joined) in [
        // 裸の `?` は 0 個。`%3F` は名前の一部として最後まで残る。
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext",
            "What?next",
            Some("https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext/a.txt"),
        ),
        // 裸の `?` が 1 個。割れるのはそちらだけ。
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext?role=personal",
            "What?next",
            Some(
                "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext/a.txt?role=personal",
            ),
        ),
        // 共有リンクは生格納なので符号化がそのまま残り、`%3F` は名前の一部として読まれる。
        (
            "https://contoso.sharepoint.com/:f:/s/Team/A%3FB?e=abcd",
            "A?B",
            None,
        ),
        // 境界は**最初の**裸の `?`。`?` はクエリの値の中では生のまま置ける（RFC 3986）ので、
        // 裸の `?` が 2 個ある URL が作れる。末尾から探すと本体側にクエリの前半が残り、
        // 名前が `My Work?role=personal&note=a` になる。
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal&note=a?b",
            "My Work",
            Some(
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/a.txt?role=personal&note=a?b",
            ),
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.file_name().as_deref(), Some(name), "名前: {url}");
        // `None` は共有リンク——配下を持たないので `join` 自体が `None`（#1808）。以前は
        // 期待値を置けず**この行を読み飛ばしていた**ので、割り方を間違えても素通りしていた。
        assert_eq!(
            vp.join("a.txt").map(|c| c.to_canonical_url()).as_deref(),
            joined,
            "join: {url}"
        );
    }

    // クエリは**表示でも一切書き換えない**。割る順が「host が先・クエリが後」だと、パスを
    // 持たない URL でクエリの中の `/` が host / path の区切りに使われ、そこから先が
    // パスセグメントとして復号される——実測で `?a=/x%20y` が `?a=/x y` になっていた。
    let vp = VirtualPath::from_string("https://contoso.sharepoint.com?a=/x%20y");
    assert_eq!(
        vp.address_bar_path(),
        "https://contoso.sharepoint.com?a=/x%20y",
        "クエリの中身は復号しない"
    );
}

/// クエリ付きのルートを**ルートと判定し続ける**（#1795 で壊さないこと）。
///
/// #1788（Dropbox）と違い、OneDrive / SharePoint のルート判定は元から壊れていない——
/// `is_root_location` は `parent()` に乗り、そちらは `parse_sharepoint_url_parts` /
/// [`url::Url`] を通るので `path_segments()` がクエリを含まないため。#1164 の転送元ガードが
/// この判定に乗っているので、名前と `join` を直した副作用で外れないことを縛る。
#[test]
fn onedrive_and_sharepoint_roots_stay_roots_with_a_query() {
    for url in [
        "https://contoso.sharepoint.com/sites/Team?x=1",
        "https://contoso-my.sharepoint.com/personal/u/Documents?x=1",
    ] {
        let vp = VirtualPath::from_string(url);
        assert!(vp.is_root_location(), "ルート判定: {url}");
        assert!(vp.parent().is_none(), "ルートに親は無い: {url}");
    }
    // 判定が常に真になっていないことの対。1 段下はルートではない。
    for url in [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Sub?x=1",
        "https://contoso-my.sharepoint.com/personal/u/Documents/Sub?x=1",
    ] {
        assert!(
            !VirtualPath::from_string(url).is_root_location(),
            "1 段下はルートではない: {url}"
        );
    }
}

/// 共有リンクで使う全形。SharePoint（`/:f:/s/`）・OneDrive Business（`/:f:/g/`）・
/// 短縮リンク（`1drv.ms`）・Dropbox（`/scl/fo/` `/scl/fi/` と旧形式の `/s/` `/sh/`）を、
/// クエリ（`?e=…` / `?rlkey=…` トークン）の有無ごと並べたもの。
///
/// **共有リンクの性質を問うテストはこの 1 本のリストを引く**（#1806）。サービスを足したときに
/// 「親は無い」「ルート扱い」「`normalize` は恒等」のどれかだけ確かめ忘れる、を構造で防ぐ。
const SHARING_LINKS: [&str; 10] = [
    "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
    "https://contoso.sharepoint.com/:f:/s/Team/Ec12345",
    "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
    "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999",
    "https://1drv.ms/f/s!abcd?e=xyz",
    // Dropbox。`rlkey` は**リンクの一部**で、落とすとリンクが機能しない（#1806）。
    "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k1&dl=0",
    "https://www.dropbox.com/scl/fi/abc123/report.xlsx?rlkey=k2&dl=0",
    "https://www.dropbox.com/scl/fo/def456/AAA",
    // 旧形式（ファイル / フォルダー）。
    "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
    "https://www.dropbox.com/sh/hij012/AAB?dl=0",
];

/// **共有リンクに親は無い**（#1796）。
///
/// `/:f:/s/Team/Ec12345?e=abcd` は不透明な locator で、`:f:` はライブラリ名でも `s` /
/// `Team` はフォルダーでもない。構造として割って書き戻していたため、`parent()` は
/// `…/%3Af%3A/s/Team`——**開くことも [`VirtualPath::is_sharepoint_sharing_url`] で
/// 判別することもできない値**——を返し、`?e=` トークンまで落としていた。
///
/// Issue が挙げた「サイトルートへ落とす」は採らない。`/:f:/s/Team/` の `Team` がサイト名に
/// 見えるのは SharePoint の一形式にすぎず、`/:f:/g/` は別構造・`1drv.ms` に至っては構造が
/// 無い。招待された相手が上位を見られる保証も無い（#1795 の「不透明な識別子に子を連結しても
/// 場所にならない」と同型で、向きが逆なだけ）。
///
/// **対照が要る**——「常に `None`」にする変異は共有リンクだけ見ていても通ってしまう。
#[test]
fn sharing_links_have_no_parent() {
    for url in SHARING_LINKS {
        let vp = VirtualPath::from_string(url);
        assert!(vp.is_opaque_sharing_location(), "前提: 共有リンク: {url}");
        assert_eq!(vp.parent(), None, "共有リンクに上位階層は無い: {url}");
    }

    // 対照。共有リンクでない SharePoint / OneDrive の 1 段下は従来どおり親を返す
    // （＝ガードが SharePoint / OneDrive 全体を潰していない）。
    for (url, parent) in [
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Sub",
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
        ),
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/Sub",
            "https://contoso-my.sharepoint.com/personal/u/Documents",
        ),
    ] {
        assert_eq!(
            VirtualPath::from_string(url)
                .parent()
                .map(|p| p.to_canonical_url()),
            Some(parent.to_string()),
            "共有リンクでない場所の親は従来どおり: {url}"
        );
    }
}

/// 親を持たない以上、共有リンクは**ルート扱い**になる（#1796 の帰結）。
///
/// SharePoint / OneDrive の [`VirtualPath::is_root_location`] は `parent().is_none()` で
/// 定義されているので、上の変更がそのままここへ伝わる。意味としても正しい——共有リンクは
/// 「リンク 1 本で開いた入れ物そのもの」で、上位から見た 1 項目ではない。
///
/// 影響先は 2 つとも安全側に倒れる:
/// - #1164 の転送元ガード（`selection_contains_root`）は**選択項目**のパスを見る。共有リンク
///   一覧の子は Graph の `webUrl` 由来の解決済みパスなので、そちらは変わらない。
/// - フォルダー存在プローブ（`dir_watcher_controller`）はルートで打ち切る。解決前／失敗時の
///   共有リンクに遡れる祖先は無いので、打ち切りが正しい。
#[test]
fn sharing_links_are_root_locations() {
    for url in SHARING_LINKS {
        assert!(
            VirtualPath::from_string(url).is_root_location(),
            "共有リンクはルート扱い: {url}"
        );
    }
    // 対照。共有リンクでない 1 段下はルートではない。
    for url in [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Sub",
        "https://contoso-my.sharepoint.com/personal/u/Documents/Sub",
    ] {
        assert!(
            !VirtualPath::from_string(url).is_root_location(),
            "共有リンクでない 1 段下はルートではない: {url}"
        );
    }
}

/// `normalize()` も共有リンクを**恒等写像**で返す（#1793 で入れた規約を #1796 の合流点へ
/// 畳んだ後も保つこと）。
///
/// SharePoint と OneDrive を**両方**見るのが要点——ガードは元々バリアントごとに 2 か所へ
/// 書き写されていたので、片方だけ畳む変異は片側しか見ないテストを素通りする。
#[test]
fn normalize_leaves_sharing_links_verbatim() {
    for url in SHARING_LINKS {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp.normalize(),
            vp,
            "normalize は共有リンクを触らない: {url}"
        );
        assert_eq!(
            vp.normalize().to_canonical_url(),
            url,
            "綴りが 1 文字も変わらない（`:f:` も `?e=` も残る）: {url}"
        );
    }
    // 対照。共有リンクでない側は従来どおり `.` / `..` を解決して正規化する。
    assert_eq!(
        VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/Docs/a/../b")
            .normalize()
            .to_canonical_url(),
        "https://contoso.sharepoint.com/sites/Team/Docs/b",
    );
    assert_eq!(
        VirtualPath::from_string("https://contoso-my.sharepoint.com/personal/u/Documents/a/../b")
            .normalize()
            .to_canonical_url(),
        "https://contoso-my.sharepoint.com/personal/u/Documents/b",
    );
}

// ─── Box ────────────────────────────────────────────────────────────────────

#[test]
fn test_box_empty_scheme_is_root() {
    // box:// 単独はルート（id "0", 表示名 "Box"）にパースされる
    let root = VirtualPath::from_string("box://");
    assert_eq!(
        root,
        VirtualPath::Box {
            segments: vec![("0".to_string(), "Box".to_string())]
        }
    );
}

#[test]
fn test_box_id_only_back_compat() {
    // 後方互換: id のみ（表示名なし）。ルート id "0" は "Box" に補完される
    let parsed = VirtualPath::from_string("box://0/12345");
    match parsed {
        VirtualPath::Box { segments } => {
            assert_eq!(segments[0], ("0".to_string(), "Box".to_string()));
            assert_eq!(segments[1].0, "12345");
            assert!(segments[1].1.is_empty());
        }
        other => panic!("expected Box, got {other:?}"),
    }
}

#[test]
fn test_box_address_bar_shows_display_names() {
    let bx = VirtualPath::Box {
        segments: vec![
            ("0".to_string(), "Box".to_string()),
            ("12345".to_string(), "フォルダー1".to_string()),
        ],
    };
    // アドレスバーは人間可読の表示名のみ（id/URL エンコードを出さない）
    assert_eq!(bx.address_bar_path(), "Box/フォルダー1");
}

#[test]
fn test_box_parent_and_file_name() {
    let bx = VirtualPath::Box {
        segments: vec![
            ("0".to_string(), "Box".to_string()),
            ("12345".to_string(), "フォルダー1".to_string()),
        ],
    };
    assert_eq!(bx.file_name().as_deref(), Some("フォルダー1"));
    let parent = bx.parent().expect("parent should exist");
    assert_eq!(
        parent,
        VirtualPath::Box {
            segments: vec![("0".to_string(), "Box".to_string())]
        }
    );
    // ルートの親は「クラウドドライブ」セクション（#656、ツリー階層と一致）
    assert_eq!(
        parent.parent(),
        Some(VirtualPath::Physical(PathBuf::from("cloud://")))
    );
}

#[test]
fn test_box_to_input_default_keeps_canonical_url() {
    let bx = VirtualPath::Box {
        segments: vec![("0".to_string(), "Box".to_string())],
    };
    assert_eq!(bx.to_input_default(), bx.to_canonical_url());
    assert!(bx.to_input_default().starts_with("box://"));
    assert_eq!(VirtualPath::from_string(&bx.to_input_default()), bx);
}

// ─── pCloud（#2534）─────────────────────────────────────────────────────────

#[test]
fn test_pcloud_id_only_back_compat() {
    // 後方互換: id のみ（表示名なし）。ルート id "d0" は "pCloud" に補完される。
    // id は種別の接頭辞込み（フォルダー d / ファイル f）。
    let parsed = VirtualPath::from_string("pcloud://d0/d12345/f678");
    match parsed {
        VirtualPath::PCloud { segments } => {
            assert_eq!(segments[0], ("d0".to_string(), "pCloud".to_string()));
            assert_eq!(segments[1].0, "d12345");
            assert!(segments[1].1.is_empty());
            assert_eq!(segments[2].0, "f678");
        }
        other => panic!("expected PCloud, got {other:?}"),
    }
}

#[test]
fn test_pcloud_address_bar_shows_display_names() {
    let pc = sample_pcloud();
    // アドレスバーは人間可読の表示名のみ（id/URL エンコードを出さない）
    assert_eq!(pc.address_bar_path(), "pCloud/Folder");
    // 正規 URL は id:名前 の往復形。
    assert_eq!(pc.to_canonical_url(), "pcloud://d0:pCloud/d123:Folder");
    assert_eq!(VirtualPath::from_string(&pc.to_canonical_url()), pc);
}

#[test]
fn test_pcloud_parent_and_file_name() {
    let pc = sample_pcloud();
    assert_eq!(pc.file_name().as_deref(), Some("Folder"));
    let parent = pc.parent().expect("parent should exist");
    assert_eq!(
        parent,
        VirtualPath::PCloud {
            segments: vec![("d0".to_string(), "pCloud".to_string())]
        }
    );
    // ルートの親は「クラウドドライブ」セクション（#656、ツリー階層と一致）
    assert_eq!(
        parent.parent(),
        Some(VirtualPath::Physical(PathBuf::from("cloud://")))
    );
}

/// 同一性は id チェーンだけで決まり、表示名は無視される（Box / Google Drive と同じ）。
#[test]
fn test_pcloud_equality_ignores_display_names() {
    let a = VirtualPath::PCloud {
        segments: vec![("d0".into(), "pCloud".into()), ("d1".into(), "Old".into())],
    };
    let b = VirtualPath::PCloud {
        segments: vec![("d0".into(), "pCloud".into()), ("d1".into(), "New".into())],
    };
    let other_id = VirtualPath::PCloud {
        segments: vec![("d0".into(), "pCloud".into()), ("d2".into(), "Old".into())],
    };
    assert_eq!(a, b);
    assert_ne!(a, other_id);
}

#[test]
fn test_pcloud_to_input_default_keeps_canonical_url() {
    let pc = VirtualPath::PCloud {
        segments: vec![("d0".to_string(), "pCloud".to_string())],
    };
    assert_eq!(pc.to_input_default(), pc.to_canonical_url());
    assert!(pc.to_input_default().starts_with("pcloud://"));
    assert_eq!(VirtualPath::from_string(&pc.to_input_default()), pc);
}

/// 子の追加は種別接頭辞込みの id を積む（`join` は表示名なしの id、`id_based_child` は
/// `pcloud://` を剥がして名前を持つ）。
#[test]
fn test_pcloud_child_and_join() {
    let child = sample_pcloud()
        .id_based_child("pcloud://f789", "a.txt")
        .expect("pcloud parent yields child");
    assert_eq!(
        child,
        VirtualPath::PCloud {
            segments: vec![
                ("d0".into(), "pCloud".into()),
                ("d123".into(), "Folder".into()),
                ("f789".into(), "a.txt".into()),
            ],
        }
    );
    assert_eq!(child.to_fs_path(), PathBuf::from("f789"));
    assert_eq!(child.fs_boundary_path(), PathBuf::from("f789"));
    let joined = sample_pcloud().join("d9").expect("join yields child");
    assert_eq!(joined.to_fs_path(), PathBuf::from("d9"));
}

// ─────────────────────────────────────────────────────────────────────
// Search（`search://`, #482）のテスト
// ─────────────────────────────────────────────────────────────────────

#[test]
fn test_from_string_search_native_base_path() {
    // ユーザーがネイティブ表記の base を直接入力しても受け付ける
    let vp = VirtualPath::from_string("search://C:\\Users\\foo?q=report");
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
            query: Box::new(super::SearchQuery::new("report")),
        }
    );
}

#[test]
fn test_from_string_search_without_query() {
    // クエリなしは条件なしとして扱う
    let vp = VirtualPath::from_string("search://file:///C:/Users/foo");
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
            query: Box::new(super::SearchQuery::default()),
        }
    );
}

#[test]
fn test_search_parent_is_base() {
    let base = VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"));
    let vp = VirtualPath::Search {
        base: Box::new(base.clone()),
        query: Box::new(super::SearchQuery::new("report")),
    };
    assert_eq!(vp.parent(), Some(base));
}

#[test]
fn test_search_file_name_is_term() {
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
        query: Box::new(super::SearchQuery::new("report")),
    };
    assert_eq!(vp.file_name().as_deref(), Some("report"));
}

#[test]
fn test_search_file_name_shows_filters_when_term_is_empty() {
    // 検索語なし・種類だけの条件（#650）でも名前が空にならない
    let vp = VirtualPath::from_string("search://file:///C:/Users/foo?q=&type=image");
    assert_eq!(vp.file_name().as_deref(), Some("type:image"));
}

#[test]
fn test_search_normalize_normalizes_base() {
    let vp = VirtualPath::from_string("search://C:/Users/foo/../bar?q=x");
    let normalized = vp.normalize();
    assert_eq!(
        normalized,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\bar"))),
            query: Box::new(super::SearchQuery::new("x")),
        }
    );
}

#[test]
fn test_search_address_bar_path_roundtrips() {
    // アドレスバー表示は正規 URL そのもの（Enter で同じ検索を再実行できる）
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
        query: Box::new(super::SearchQuery::new("report")),
    };
    assert_eq!(vp.address_bar_path(), vp.to_canonical_url());
    assert_eq!(VirtualPath::from_string(&vp.address_bar_path()), vp);
}

/// ワイルドカードマスク（#2217）の検索語は `q=` にパーセントエンコードされて往復する
/// （`*` `?` `;` `[` を含む文字列表現は入力のまま）。
#[test]
fn test_search_url_round_trips_wildcard_term() {
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\Users\foo"))),
        query: Box::new(super::SearchQuery::new("*.docx;re?ort[1]")),
    };
    let url = vp.to_canonical_url();
    // `?` はクエリの区切りとして 1 つだけ。語の中の `*` `?` `;` `[` はエンコードされている。
    assert_eq!(
        url,
        "search://file:///C:/Users/foo?q=%2A.docx%3Bre%3Fort%5B1%5D"
    );
    assert_eq!(VirtualPath::from_string(&url), vp);
    assert_eq!(VirtualPath::from_string(&vp.address_bar_path()), vp);
}

// ─── 詳細フィルター（type / modified_since, #650） ───────────────────────

#[test]
fn test_search_url_omits_unset_filters() {
    // 未指定のフィルターはキーごと省くため、term だけの URL は #482 当時と同一のまま。
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
        query: Box::new(super::SearchQuery::new("report")),
    };
    assert_eq!(
        vp.to_canonical_url(),
        "search://file:///C:/Users/foo?q=report"
    );
}

#[test]
fn test_from_string_search_normalizes_type_value() {
    // `.PDF` は `pdf` へ正規化されるため、書き戻した URL は正規表記になる
    let vp = VirtualPath::from_string("search://file:///C:/foo?q=a&type=.PDF");
    assert_eq!(
        vp.to_canonical_url(),
        "search://file:///C:/foo?q=a&type=pdf"
    );
}

#[test]
fn test_from_string_search_ignores_unknown_and_invalid_query_keys() {
    // 手打ち URL の未知キー・不正な日付は黙って捨て、解決を止めない
    let vp = VirtualPath::from_string(
        "search://file:///C:/foo?q=a&bogus=1&modified_since=32-13-9999&type=",
    );
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\foo"))),
            query: Box::new(super::SearchQuery::new("a")),
        }
    );
}

// ─── 内容検索（content, #800） ─────────────────────────────────────────

#[test]
fn test_from_string_search_decodes_encoded_content_value() {
    // 空白を含む内容語はパーセントエンコードで往復する。
    let vp = VirtualPath::from_string("search://file:///C:/src?q=&content=hello%20world");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert_eq!(query.content, "hello world");
    assert_eq!(
        vp.to_canonical_url(),
        "search://file:///C:/src?q=&content=hello%20world"
    );
}

// ─── 空フォルダー検索（empty, #941） ───────────────────────────────────

#[test]
fn test_from_string_search_ignores_unknown_empty_value() {
    // `folders` 以外の値は条件なし扱い（URL からもキーごと消える）。
    let vp = VirtualPath::from_string("search://file:///C:/work?q=a&empty=files");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(!query.empty_folders);
    assert_eq!(vp.to_canonical_url(), "search://file:///C:/work?q=a");
}

// ─── サブフォルダー平坦化（flatten, #1424） ────────────────────────────

/// `flatten=1` の往復。
#[test]
fn search_flatten_url_round_trip() {
    let vp = VirtualPath::from_string(r"search://C:\x?flatten=1");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(query.flatten);
    let url = vp.to_canonical_url();
    assert!(url.contains("flatten=1"), "url = {url}");
    assert_eq!(VirtualPath::from_string(&url), vp);
}

/// `flatten` の値が `1` 以外なら未指定と同じ扱い（偽）。
#[test]
fn search_flatten_ignores_other_values() {
    let vp = VirtualPath::from_string("search://file:///C:/work?q=a&flatten=0");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(!query.flatten);

    let vp = VirtualPath::from_string("search://file:///C:/work?q=a&flatten=x");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(!query.flatten);
}

/// 平坦化表示の判定はフラグだけを見る。他の条件が付いていても平坦化で、フラグの無い検索・
/// 通常のフォルダーは平坦化でない（メニューのチェックとトグルの向きが共有する判定）。
#[test]
fn is_flattened_search_sees_only_the_flatten_flag() {
    let base = VirtualPath::Physical(PathBuf::from(r"C:\Users\foo"));
    let flat = search_of(
        base.clone(),
        super::SearchQuery {
            flatten: true,
            ..Default::default()
        },
    );
    assert!(flat.is_flattened_search());
    let flat_with_term = search_of(
        base.clone(),
        super::SearchQuery {
            flatten: true,
            term: "a".into(),
            ..Default::default()
        },
    );
    assert!(flat_with_term.is_flattened_search());
    assert!(!search_of(base.clone(), super::SearchQuery::new("a")).is_flattened_search());
    assert!(!base.is_flattened_search());
}

// ─── 複数フォルダー基点（in） / 除外パターン（exclude, #1400） ─────────

/// `in` を複数、`exclude` を持つ URL の往復（`round_trip_cases()` の代表ケースの補完）。
#[test]
fn search_url_round_trips_in_and_exclude() {
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\Users\foo"))),
        query: Box::new(super::SearchQuery::parse_omnibar_text(
            r"report in:src;D:\data exclude:node_modules/;*.tmp",
        )),
    };
    let url = vp.to_canonical_url();
    assert_eq!(VirtualPath::from_string(&url), vp);
}

/// `in` / `exclude` を含まない URL は従来（#482〜#1356）と一字一句同じ。
#[test]
fn search_url_without_in_or_exclude_is_unchanged() {
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\Users\foo"))),
        query: Box::new(super::SearchQuery::parse_omnibar_text(
            "report type:pdf after:2026-01-01",
        )),
    };
    assert_eq!(
        vp.to_canonical_url(),
        "search://file:///C:/Users/foo?q=report&type=pdf&modified_since=2026-01-01"
    );
}

#[test]
fn test_from_string_search_ignores_unreadable_exclude_value() {
    // `/` が末尾以外にある値は不正（#1400 / #1406）。条件なし扱いで URL からも消える。
    let vp = VirtualPath::from_string("search://file:///C:/work?q=a&exclude=a%2Fb");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(query.exclude.is_empty());
    assert_eq!(vp.to_canonical_url(), "search://file:///C:/work?q=a");
}

// ─── base 自身がクエリを持つ場合（#1026） ──────────────────────────────

// base が自分のクエリを持つケースの往復そのものは round_trip_cases() の
// search_sharepoint_sharing_link_base / search_nested_search_base が見る。
// ここでは表が前提にしている 2 点だけを固定する。
//
// Dropbox は #1788 でクエリを格納時に落とすようになったため、この形の実例ではなくなった
// （退避形式そのものは共有リンクと入れ子 search:// が引き続き縛る）。
#[test]
fn test_search_base_with_own_query_is_escaped_into_base_param() {
    // (1) 表の行が直に組み立てている base の値が、パーサーの出力と一致すること。
    //     共有リンクは正規化されず入力文字列のまま保持される。
    let url = "https://contoso.sharepoint.com/:f:/s/Team/XXXX?e=abcd";
    let base = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = &base else {
        panic!("SharePoint として保持されること: {:?}", base);
    };
    assert_eq!(stored, url, "base は入力文字列のまま格納されること");

    // (2) base を `base=` へ退避するので、生の `?` は検索条件の境界の 1 個だけになる
    //     （位置指定のままだと base のクエリが境界と衝突する）。
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::from_string(
            "https://contoso.sharepoint.com/:f:/s/Team/XXXX?e=abcd",
        )),
        query: Box::new(super::SearchQuery::new("report")),
    };
    let url = vp.to_canonical_url();
    assert_eq!(
        url.matches('?').count(),
        1,
        "生の `?` は境界の 1 個だけ: {}",
        url
    );
}

#[test]
fn test_search_url_keeps_positional_form_for_query_free_base() {
    // base にクエリが無ければ従来の位置指定形式のまま（#482 当時の URL と一字一句同じ）。
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
        query: Box::new(super::SearchQuery::parse_omnibar_text("report type:pdf")),
    };
    let url = vp.to_canonical_url();
    assert_eq!(url, "search://file:///C:/Users/foo?q=report&type=pdf");
    assert!(!url.contains("base="), "退避形式に切り替わっていないこと");
}

#[test]
fn test_from_string_search_ignores_base_key_when_positional_base_present() {
    // 手打ち URL の `base=` は位置指定の base を乗っ取らない（未知キーとして捨てる）。
    let vp =
        VirtualPath::from_string("search://file:///C:/foo?base=file%3A%2F%2F%2FC%3A%2Fbar&q=a");
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\foo"))),
            query: Box::new(super::SearchQuery::new("a")),
        }
    );
}

// ─── 構造的判別子・ケイパビリティ（#777） ───────────────────────────────

use crate::domain::auth::ServiceType;

fn sample_sharepoint() -> VirtualPath {
    VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
    }
}
fn sample_onedrive_personal() -> VirtualPath {
    VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/folder".to_string(),
    }
}
fn sample_onedrive_business() -> VirtualPath {
    VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents".to_string(),
    }
}
fn sample_google_drive() -> VirtualPath {
    VirtualPath::GoogleDrive {
        segments: vec![
            ("root".into(), "Google Drive".into()),
            ("abc".into(), "Folder".into()),
        ],
    }
}
fn sample_dropbox() -> VirtualPath {
    VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home/Work".to_string(),
    }
}
fn sample_box() -> VirtualPath {
    VirtualPath::Box {
        segments: vec![("0".into(), "Box".into()), ("123".into(), "Folder".into())],
    }
}
fn sample_pcloud() -> VirtualPath {
    VirtualPath::PCloud {
        segments: vec![
            ("d0".into(), "pCloud".into()),
            ("d123".into(), "Folder".into()),
        ],
    }
}

#[test]
fn test_is_cloud_covers_all_cloud_variants() {
    assert!(sample_sharepoint().is_cloud());
    assert!(sample_onedrive_personal().is_cloud());
    assert!(sample_onedrive_business().is_cloud());
    assert!(sample_google_drive().is_cloud());
    assert!(sample_dropbox().is_cloud());
    assert!(sample_box().is_cloud());
    assert!(sample_pcloud().is_cloud());
    // 非クラウド
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\tmp")).is_cloud());
    assert!(!VirtualPath::Shell("::{GUID}".to_string()).is_cloud());
    assert!(!VirtualPath::from_archive(PathBuf::from("a.zip"), PathBuf::from("x")).is_cloud());
    assert!(!VirtualPath::from_string("search://C:/x?q=y").is_cloud());
}

#[test]
fn is_connection_covers_exactly_connection_variants() {
    assert!(sample_sftp("/home/alice").is_connection());
    assert!(sample_ftp("/home/alice", false).is_connection());
    assert!(sample_ftp("/home/alice", true).is_connection());
    assert!(sample_webdav("/dav", true).is_connection());
    assert!(sample_s3("/my-bucket", true).is_connection());
    // 接続型でないもの。クラウドとは別系統で、どちらも真になるバリアントは無い。
    assert!(!sample_dropbox().is_connection());
    assert!(!sample_pcloud().is_connection());
    assert!(!sample_google_drive().is_connection());
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\tmp")).is_connection());
    assert!(!VirtualPath::Shell("::{GUID}".to_string()).is_connection());
    assert!(!VirtualPath::from_archive(PathBuf::from("a.zip"), PathBuf::from("x")).is_connection());
    assert!(!VirtualPath::from_string("search://C:/x?q=y").is_connection());
    assert!(!sample_sftp("/home/alice").is_cloud());
}

/// 接続型を基点にした検索 URL が、基点を保ったまま往復する（#1388）。
#[test]
fn search_url_round_trips_with_sftp_base() {
    let url = "search://sftp://alice@example.com:22/home/alice?q=report";
    let parsed = VirtualPath::from_string(url);
    match &parsed {
        VirtualPath::Search { base, query } => {
            assert_eq!(**base, sample_sftp("/home/alice"));
            assert_eq!(query.term, "report");
        }
        other => panic!("search バリアントになるべき: {other:?}"),
    }
    assert_eq!(parsed.to_canonical_url(), url);
}

#[test]
fn test_service_type_maps_each_variant() {
    assert_eq!(
        sample_sharepoint().service_type(),
        Some(ServiceType::SharePoint)
    );
    assert_eq!(
        sample_onedrive_personal().service_type(),
        Some(ServiceType::OneDrivePersonal)
    );
    assert_eq!(
        sample_onedrive_business().service_type(),
        Some(ServiceType::OneDriveBusiness)
    );
    assert_eq!(
        sample_google_drive().service_type(),
        Some(ServiceType::GoogleDrive)
    );
    assert_eq!(sample_dropbox().service_type(), Some(ServiceType::Dropbox));
    assert_eq!(sample_box().service_type(), Some(ServiceType::Box));
    assert_eq!(sample_pcloud().service_type(), Some(ServiceType::PCloud));
    // 非クラウドは None
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"C:\tmp")).service_type(),
        None
    );
    assert_eq!(
        VirtualPath::Shell("::{GUID}".to_string()).service_type(),
        None
    );
}

#[test]
fn test_service_type_onedrive_personal_via_1drv_ms() {
    let od = VirtualPath::OneDrive {
        url: "https://1drv.ms/f/c/abc123".to_string(),
    };
    assert_eq!(od.service_type(), Some(ServiceType::OneDrivePersonal));
}

#[test]
fn test_is_id_based_only_gdrive_box_and_pcloud() {
    assert!(sample_google_drive().is_id_based());
    assert!(sample_box().is_id_based());
    assert!(sample_pcloud().is_id_based());
    assert!(!sample_sharepoint().is_id_based());
    assert!(!sample_onedrive_personal().is_id_based());
    assert!(!sample_dropbox().is_id_based());
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\tmp")).is_id_based());
}

#[test]
fn test_id_based_child_appends_segment_and_strips_scheme() {
    // Google Drive: gdrive:// 接頭辞を除去し file_id + 表示名を末尾に足す。
    let gd_child = sample_google_drive()
        .id_based_child("gdrive://xyz", "Child")
        .expect("gdrive parent yields child");
    assert_eq!(
        gd_child,
        VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("abc".into(), "Folder".into()),
                ("xyz".into(), "Child".into()),
            ],
        }
    );
    // Box: box:// 接頭辞を除去。
    let box_child = sample_box()
        .id_based_child("box://789", "Child")
        .expect("box parent yields child");
    assert_eq!(
        box_child,
        VirtualPath::Box {
            segments: vec![
                ("0".into(), "Box".into()),
                ("123".into(), "Folder".into()),
                ("789".into(), "Child".into()),
            ],
        }
    );
    // 接頭辞なしの生 file_id もそのまま採用する（unwrap_or フォールバック）。
    let raw = sample_box()
        .id_based_child("456", "Raw")
        .expect("raw id accepted");
    assert!(matches!(raw, VirtualPath::Box { segments } if segments.last().unwrap().0 == "456"));
    // 非 ID ベース（Dropbox / SharePoint / Physical）は None。
    assert!(sample_dropbox().id_based_child("box://1", "x").is_none());
    assert!(
        sample_sharepoint()
            .id_based_child("gdrive://1", "x")
            .is_none()
    );
    assert!(
        VirtualPath::Physical(PathBuf::from(r"C:\tmp"))
            .id_based_child("gdrive://1", "x")
            .is_none()
    );
}

#[test]
fn test_fs_boundary_path_matches_variant_rules() {
    // Physical はそのまま
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"C:\tmp\a")).fs_boundary_path(),
        PathBuf::from(r"C:\tmp\a")
    );
    // SharePoint は生 URL
    assert_eq!(
        sample_sharepoint().fs_boundary_path(),
        PathBuf::from("https://contoso.sharepoint.com/sites/Team/Shared%20Documents")
    );
    // Archive は internal_path のみ
    assert_eq!(
        VirtualPath::from_archive(PathBuf::from("a.zip"), PathBuf::from(r"dir\x"))
            .fs_boundary_path(),
        PathBuf::from(r"dir\x")
    );
    // ID ベースは最終セグメントの file_id
    assert_eq!(
        sample_google_drive().fs_boundary_path(),
        PathBuf::from("abc")
    );
    assert_eq!(sample_box().fs_boundary_path(), PathBuf::from("123"));
    assert_eq!(sample_pcloud().fs_boundary_path(), PathBuf::from("d123"));
    // その他（Dropbox）は正規 URL
    assert_eq!(
        sample_dropbox().fs_boundary_path(),
        sample_dropbox().to_path_buf()
    );
}

// ─── child_for_listing_item（#485 サブツリー走査のキー導出） ─────────────────

#[test]
fn test_child_for_listing_item_physical_absolute() {
    // 物理項目の path は絶対パス。そのまま Physical として復元する。
    let parent = VirtualPath::Physical(PathBuf::from(r"C:\pics"));
    let child = parent.child_for_listing_item(r"C:\pics\sub", "sub");
    assert_eq!(child, VirtualPath::Physical(PathBuf::from(r"C:\pics\sub")));
}

#[test]
fn test_child_for_listing_item_google_drive_uses_file_id() {
    // GDrive は ID ベース。生パス `gdrive://<id>` から file_id を取り出し child チェーンへ。
    let parent = sample_google_drive();
    let child = parent.child_for_listing_item("gdrive://xyz789", "子フォルダー");
    match child {
        VirtualPath::GoogleDrive { segments } => {
            assert_eq!(segments.last().unwrap().0, "xyz789");
            assert_eq!(segments.last().unwrap().1, "子フォルダー");
        }
        other => panic!("GoogleDrive を期待: {other:?}"),
    }
}

#[test]
fn test_child_for_listing_item_box_uses_file_id() {
    // Box も ID ベース。生パス `box://<id>` から folder_id を取り出す。
    let parent = sample_box();
    let child = parent.child_for_listing_item("box://456", "子");
    match child {
        VirtualPath::Box { segments } => {
            assert_eq!(segments.last().unwrap().0, "456");
        }
        other => panic!("Box を期待: {other:?}"),
    }
}

#[test]
fn test_child_for_listing_item_pcloud_uses_prefixed_id() {
    // pCloud も ID ベース。生パス `pcloud://<id>` から種別接頭辞込みの id を取り出す。
    let parent = sample_pcloud();
    let child = parent.child_for_listing_item("pcloud://f456", "子");
    match child {
        VirtualPath::PCloud { segments } => {
            assert_eq!(segments.last().unwrap().0, "f456");
        }
        other => panic!("PCloud を期待: {other:?}"),
    }
}

#[test]
fn test_child_for_listing_item_url_chain_joins_by_name() {
    // SharePoint / OneDrive / Dropbox は URL チェーン系。表示名で join する
    // （生パスが絶対でも ID ベースでもないため）。
    let parent = sample_dropbox();
    let child =
        parent.child_for_listing_item("https://www.dropbox.com/home/Work/Projects", "Projects");
    assert_eq!(child, parent.expect_join("Projects"));
}

#[test]
fn test_child_for_listing_item_shell_parsing_name() {
    // シェルパス（`::{...}`）はそのまま from_string で復元。
    let parent = VirtualPath::Physical(PathBuf::from(r"C:\"));
    let child = parent.child_for_listing_item("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", "PC");
    assert_eq!(
        child,
        VirtualPath::from_string("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}")
    );
}

/// 検索結果（`search://`）の行は**基点の子ではない**（#1715）。
///
/// クラウド基底の検索（#652）で行が持つのは URL やフラット ID で、`Path::is_absolute()`
/// （Windows のパス判定）は偽になる。ここを分岐 1 で拾えるつもりにしておくと `Search::join`
/// ＝ `base.join(表示名)` へ落ち、`/Work` を基点に `/Work/Sub/Hit` を見つけても `/Work/Hit`
/// を開く。**ローカル基底では分岐 1 でも通ってしまうので、そちらだけを見ても気付けない。**
#[test]
fn child_for_listing_item_of_a_search_hit_is_the_row_location() {
    let search_over = |base: VirtualPath| VirtualPath::Search {
        base: Box::new(base),
        query: Box::new(SearchQuery::new("Hit")),
    };

    // URL 形式のクラウド（Dropbox / OneDrive / SharePoint）。
    let dropbox = search_over(sample_dropbox());
    let hit = dropbox.child_for_listing_item("https://www.dropbox.com/home/Work/Sub/Hit", "Hit");
    assert_eq!(
        hit,
        VirtualPath::from_string("https://www.dropbox.com/home/Work/Sub/Hit"),
        "サブフォルダー配下の実体を指すべき"
    );
    assert_ne!(
        hit,
        sample_dropbox().expect_join("Hit"),
        "基点への連結（`Search::join`）に落ちている"
    );

    // フラット ID のクラウド（Google Drive / Box）。表示名を file_id として積んではならない。
    let gdrive = search_over(sample_google_drive());
    let hit = gdrive.child_for_listing_item("gdrive://xyz789", "子フォルダー");
    assert_eq!(hit, VirtualPath::from_string("gdrive://xyz789"));
    assert_ne!(hit, sample_google_drive().expect_join("子フォルダー"));

    // ローカル基底は従来（分岐 1）と同じ値になる。
    let local = search_over(VirtualPath::Physical(PathBuf::from(r"C:\Work")));
    assert_eq!(
        local.child_for_listing_item(r"C:\Work\Sub\Hit", "Hit"),
        VirtualPath::Physical(PathBuf::from(r"C:\Work\Sub\Hit"))
    );
}

/// サーバーだけの `\\HOST`（#1489）は共有ルートと同じく「ルートの場所」——削除・改名・転送の
/// 対象にしない。std では相対扱いなので、`is_absolute()` 前提の判定だけだと抜ける。
#[test]
fn bare_server_is_a_root_location() {
    for s in [r"\\h", r"\\h\", "//h"] {
        assert!(
            VirtualPath::Physical(PathBuf::from(s)).is_root_location(),
            "{s}"
        );
    }
    assert!(VirtualPath::Physical(PathBuf::from(r"\\h\s")).is_root_location());
    assert!(!VirtualPath::Physical(PathBuf::from(r"\\h\s\sub")).is_root_location());
}

/// シェルの「ネットワーク」一覧の行（`\\HOST`, #1489）は、名前で join せず行の値そのものへ入る。
/// join に落ちるとネットワークノードの下のシェルパスになり、サーバーの共有一覧へ届かない。
#[test]
fn child_for_listing_item_of_a_network_host_is_the_bare_server() {
    let network = VirtualPath::Shell(super::NETWORK_SHELL_PARSING_NAME.to_string());
    assert_eq!(
        network.child_for_listing_item(r"\\NAS", "NAS"),
        VirtualPath::Physical(PathBuf::from(r"\\NAS"))
    );
}

/// 検索ビューの `join` は**名前を基点の直下に置く**だけで、行の所在は組まない（#2249）。
///
/// 前者は移動先ダイアログの相対名・新規フォルダーの予定パスが頼る契約（`parent()` が基点を
/// 返すのと対）。後者を取り違えて `current.join(&item.name)` で行を開くと、基点より深い行が
/// 基点直下に化ける（#1715）。行は `child_for_listing_item` を通すこと——その値は
/// `child_for_listing_item_of_a_search_hit_is_the_row_location` が縛る。
#[test]
fn joining_under_a_search_places_the_name_directly_under_the_base() {
    let base = VirtualPath::Physical(PathBuf::from(r"C:\Work"));
    let search = VirtualPath::Search {
        base: Box::new(base.clone()),
        query: Box::new(SearchQuery::new("Hit")),
    };

    assert_eq!(
        search.expect_join("Hit"),
        base.expect_join("Hit"),
        "基点直下の名前になる"
    );
    assert_eq!(
        search.expect_parent("検索の親"),
        base,
        "親も基点（join と対）"
    );
}

/// 検索結果の行を**開く**とき、基底 FS の境界パスからロケーションを復元する（#1774）。
///
/// SFTP / FTP / WebDAV / S3 / アーカイブの行が持つのはスキームを含まない境界パスなので、
/// `from_string` するだけだと `Physical` に化ける——**実在しないローカルパスを開こうとする**。
/// 通常閲覧で同じ項目を開いたときと同じ値になることを、両者の比較で固定する。
#[test]
fn child_for_listing_item_of_a_search_hit_restores_the_scheme_from_the_base() {
    let search_over = |base: VirtualPath| VirtualPath::Search {
        base: Box::new(base),
        query: Box::new(SearchQuery::new("Hit")),
    };

    // 接続型 FS。境界は `/home/alice/Sub/Hit` というサーバー上の絶対パス。
    let base = sample_sftp("/home/alice");
    let browsing = base
        .expect_join("Sub")
        .child_for_listing_item("/home/alice/Sub/Hit", "Hit");
    let hit = search_over(base).child_for_listing_item("/home/alice/Sub/Hit", "Hit");
    assert_eq!(hit, browsing);
    assert!(matches!(hit, VirtualPath::Sftp { .. }), "{hit:?}");
    assert!(
        matches!(
            VirtualPath::from_string("/home/alice/Sub/Hit"),
            VirtualPath::Physical(_)
        ),
        "素の解釈はローカルパスに化ける（この差が復元の必要性そのもの）"
    );

    // アーカイブ。境界は書庫内の内部パス。
    let archive = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\docs.zip"))),
        internal_path: PathBuf::new(),
    };
    let hit = search_over(archive.clone()).child_for_listing_item("Sub/Hit", "Hit");
    assert_eq!(hit, archive.expect_join("Sub").expect_join("Hit"));
}

// ─── SFTP（#539） ─────────────────────────────────────────────────────────

fn sample_sftp(path: &str) -> VirtualPath {
    VirtualPath::Sftp {
        host: "example.com".to_string(),
        port: 22,
        user: "alice".to_string(),
        path: path.to_string(),
    }
}

#[test]
fn test_sftp_parse_default_port_when_omitted() {
    // :port 省略時は既定 22。
    let parsed = VirtualPath::from_string("sftp://alice@example.com/home");
    assert_eq!(parsed, sample_sftp("/home"));
}

#[test]
fn test_sftp_parse_no_path_is_root() {
    // /path 省略時はサーバールート `/`。
    let parsed = VirtualPath::from_string("sftp://alice@example.com:22");
    assert_eq!(parsed, sample_sftp("/"));
}

#[test]
fn test_sftp_parse_no_user() {
    // user@ 省略時は空ユーザー（接続時に補完する）。
    let parsed = VirtualPath::from_string("sftp://example.com:22/home");
    assert_eq!(
        parsed,
        VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 22,
            user: String::new(),
            path: "/home".to_string(),
        }
    );
}

#[test]
fn test_sftp_parent() {
    let vp = sample_sftp("/home/alice/docs");
    let parent = vp.expect_parent("sftp parent");
    assert_eq!(parent, sample_sftp("/home/alice"));
    // さらに遡る。
    assert_eq!(parent.expect_parent("sftp parent2"), sample_sftp("/home"));
    // 直下 `/home` の親はルート `/`。
    assert_eq!(
        sample_sftp("/home").expect_parent("sftp parent3"),
        sample_sftp("/")
    );
    // ルート `/` に親は無い。
    assert_eq!(sample_sftp("/").parent(), None);
}

#[test]
fn test_sftp_join() {
    // ルートからの join は二重スラッシュを作らない。
    assert_eq!(sample_sftp("/").expect_join("home"), sample_sftp("/home"));
    assert_eq!(
        sample_sftp("/home/alice").expect_join("docs"),
        sample_sftp("/home/alice/docs")
    );
}

#[test]
fn test_sftp_file_name() {
    assert_eq!(
        sample_sftp("/home/alice/docs").file_name().as_deref(),
        Some("docs")
    );
    // ルート `/` の表示名はホスト名（タブ名等に使う）。
    assert_eq!(sample_sftp("/").file_name().as_deref(), Some("example.com"));
}

#[test]
fn test_sftp_normalize_resolves_dot_dot() {
    let vp = sample_sftp("/home/alice/../bob/./docs");
    assert_eq!(vp.normalize(), sample_sftp("/home/bob/docs"));
    // ルートは維持。
    assert_eq!(sample_sftp("/").normalize(), sample_sftp("/"));
}

#[test]
fn test_sftp_predicates_and_classification() {
    let vp = sample_sftp("/home");
    assert!(vp.is_sftp());
    // SFTP はクラウドでも ID ベースでもなく、OAuth ServiceType も持たない。
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
}

#[test]
fn test_sftp_fs_boundary_and_to_fs_path_are_server_path() {
    // FS 操作・転送境界にはサーバー上の絶対パスを渡す（canonical URL ではない）。
    let vp = sample_sftp("/home/alice/docs");
    assert_eq!(vp.to_fs_path(), PathBuf::from("/home/alice/docs"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/home/alice/docs"));
}

#[test]
fn test_sftp_to_input_default_keeps_canonical_url() {
    // 非 Physical は round-trip 可能な正規 URL を初期値にする。
    let vp = sample_sftp("/home/alice");
    assert_eq!(
        vp.to_input_default(),
        "sftp://alice@example.com:22/home/alice"
    );
}

#[test]
fn test_sftp_partial_eq_distinguishes_endpoint() {
    // host / port / user / path のいずれか違えば別パス。
    let base = sample_sftp("/home");
    assert_ne!(
        base,
        VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 2222,
            user: "alice".to_string(),
            path: "/home".to_string(),
        }
    );
    assert_ne!(base, sample_sftp("/home/alice"));
}

// ─── FTP / FTPS（#871） ────────────────────────────────────────────────────

fn sample_ftp(path: &str, secure: bool) -> VirtualPath {
    VirtualPath::Ftp {
        host: "example.com".to_string(),
        port: 21,
        user: "alice".to_string(),
        path: path.to_string(),
        secure,
    }
}

#[test]
fn test_ftp_parse_default_port_when_omitted() {
    // :port 省略時は FTP 既定 21。
    assert_eq!(
        VirtualPath::from_string("ftp://alice@example.com/pub/files"),
        sample_ftp("/pub/files", false)
    );
    assert_eq!(
        VirtualPath::from_string("ftps://alice@example.com/pub/files"),
        sample_ftp("/pub/files", true)
    );
}

#[test]
fn test_ftp_parse_no_path_is_root() {
    assert_eq!(
        VirtualPath::from_string("ftp://alice@example.com:21"),
        sample_ftp("/", false)
    );
}

#[test]
fn test_ftp_parent_join_file_name() {
    let vp = sample_ftp("/pub/files", false);
    assert_eq!(vp.expect_parent("ftp parent"), sample_ftp("/pub", false));
    assert_eq!(
        sample_ftp("/pub", false).expect_parent("ftp parent2"),
        sample_ftp("/", false)
    );
    assert_eq!(sample_ftp("/", false).parent(), None);
    assert_eq!(
        sample_ftp("/pub", false).expect_join("files"),
        sample_ftp("/pub/files", false)
    );
    assert_eq!(
        sample_ftp("/pub/files", false).file_name().as_deref(),
        Some("files")
    );
    // ルート `/` の表示名はホスト名。
    assert_eq!(
        sample_ftp("/", false).file_name().as_deref(),
        Some("example.com")
    );
}

#[test]
fn test_ftp_normalize_resolves_dot_dot() {
    let vp = sample_ftp("/pub/a/../b/./c", true);
    assert_eq!(vp.normalize(), sample_ftp("/pub/b/c", true));
}

#[test]
fn test_ftp_predicates_and_boundary() {
    let vp = sample_ftp("/pub", false);
    assert!(vp.is_ftp());
    assert!(!vp.is_sftp());
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
    // FS 操作・転送境界にはサーバー上の絶対パスを渡す。
    assert_eq!(vp.to_fs_path(), PathBuf::from("/pub"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/pub"));
}

#[test]
fn test_ftp_partial_eq_distinguishes_secure_and_endpoint() {
    // secure（ftp vs ftps）違いは別パス（別エンドポイント）。
    assert_ne!(sample_ftp("/pub", false), sample_ftp("/pub", true));
    // host / port / user / path 違いも別パス。
    assert_ne!(
        sample_ftp("/pub", false),
        VirtualPath::Ftp {
            host: "example.com".to_string(),
            port: 2121,
            user: "alice".to_string(),
            path: "/pub".to_string(),
            secure: false,
        }
    );
    assert_ne!(sample_ftp("/pub", false), sample_ftp("/pub/x", false));
}

// ─── WebDAV（#870）────────────────────────────────────────────────────────

/// `davs://alice@cloud.example.com:443{path}` 相当のサンプルを作る。
fn sample_webdav(path: &str, secure: bool) -> VirtualPath {
    VirtualPath::WebDav {
        host: "cloud.example.com".to_string(),
        port: if secure { 443 } else { 80 },
        user: "alice".to_string(),
        path: path.to_string(),
        secure,
    }
}

/// 往復表用の S3 サンプル。`user` はアクセスキー ID。
fn sample_s3(path: &str, secure: bool) -> VirtualPath {
    VirtualPath::S3 {
        host: "s3.ap-northeast-1.amazonaws.com".to_string(),
        port: if secure { 443 } else { 80 },
        user: "AKIAEXAMPLE".to_string(),
        path: path.to_string(),
        secure,
    }
}

/// 往復表用の Seafile サンプル。`user` はログイン名（メールアドレス＝`@` を含む）。
fn sample_seafile(path: &str, secure: bool) -> VirtualPath {
    VirtualPath::Seafile {
        host: "seafile.example.com".to_string(),
        port: if secure { 443 } else { 80 },
        user: "tester@example.com".to_string(),
        path: path.to_string(),
        secure,
    }
}

fn sample_wpd(device: &str, path: &str) -> VirtualPath {
    VirtualPath::Wpd {
        device: device.to_string(),
        path: path.to_string(),
    }
}

// ─── Seafile（#2537）─────────────────────────────────────────────────

/// ルート（ライブラリ一覧）の行を開くと、**表示名でなく行の境界パス（repo_id）**へ入る。
/// 名前で join すると `/probe-lib` を repo_id として API を叩き 404 になった（実機検証で検出）。
/// 同名ライブラリが別の場所へ入ることも、ライブラリ内の行が従来どおり入ることも見る。
#[test]
fn test_seafile_child_for_listing_item_follows_the_row_path() {
    let root = sample_seafile("/", false);
    let a = root.child_for_listing_item("/92d6b725-ac7d-4183-ab14-715cd3f882cd", "probe-lib");
    let b = root.child_for_listing_item("/f49b15df-fa2a-48fb-8a88-c16fc2134248", "probe-lib");
    assert_eq!(
        a,
        sample_seafile("/92d6b725-ac7d-4183-ab14-715cd3f882cd", false)
    );
    assert_eq!(
        b,
        sample_seafile("/f49b15df-fa2a-48fb-8a88-c16fc2134248", false)
    );
    assert_ne!(a, b, "同名ライブラリは別の場所");

    let lib = sample_seafile("/92d6b725-ac7d-4183-ab14-715cd3f882cd/docs", false);
    let child = lib.child_for_listing_item(
        "/92d6b725-ac7d-4183-ab14-715cd3f882cd/docs/日本 語",
        "日本 語",
    );
    assert_eq!(
        child,
        sample_seafile("/92d6b725-ac7d-4183-ab14-715cd3f882cd/docs/日本 語", false)
    );
}

#[test]
fn test_seafile_parse_default_port_when_omitted() {
    // :port 省略時は seafile=443（HTTPS）/ seafilehttp=80（平文 HTTP）。
    assert_eq!(
        VirtualPath::from_string("seafile://tester@example.com@seafile.example.com/REPO/a"),
        sample_seafile("/REPO/a", true)
    );
    assert_eq!(
        VirtualPath::from_string("seafilehttp://tester@example.com@seafile.example.com/REPO/a"),
        sample_seafile("/REPO/a", false)
    );
}

#[test]
fn test_seafile_parse_splits_user_at_last_at_sign() {
    // user はメールアドレスで `@` を含む。最後の `@` を user/host の境界にする。
    let VirtualPath::Seafile { user, host, .. } =
        VirtualPath::from_string("seafile://tester@example.com@seafile.example.com:443/")
    else {
        panic!("seafile:// must parse into the Seafile variant");
    };
    assert_eq!(user, "tester@example.com");
    assert_eq!(host, "seafile.example.com");
}

#[test]
fn test_seafile_short_scheme_is_https() {
    let VirtualPath::Seafile { secure, .. } = VirtualPath::from_string("seafile://h/") else {
        panic!("seafile:// must parse into the Seafile variant");
    };
    assert!(secure, "seafile:// must mean HTTPS");
    let VirtualPath::Seafile { secure, .. } = VirtualPath::from_string("seafilehttp://h:8000/")
    else {
        panic!("seafilehttp:// must parse into the Seafile variant");
    };
    assert!(!secure, "seafilehttp:// must mean plain HTTP");
}

#[test]
fn test_seafile_parent_join_file_name() {
    assert_eq!(
        sample_seafile("/REPO/a/b", true).expect_parent("seafile parent"),
        sample_seafile("/REPO/a", true)
    );
    // ライブラリ直下の親はルート（ライブラリ一覧）。
    assert_eq!(
        sample_seafile("/REPO", true).expect_parent("seafile parent to root"),
        sample_seafile("/", true)
    );
    assert_eq!(sample_seafile("/", true).parent(), None);
    assert_eq!(
        sample_seafile("/", true).expect_join("REPO"),
        sample_seafile("/REPO", true)
    );
    assert_eq!(
        sample_seafile("/REPO", true).expect_join("a"),
        sample_seafile("/REPO/a", true)
    );
    assert_eq!(
        sample_seafile("/REPO/a", true).file_name().as_deref(),
        Some("a")
    );
    // ルートの表示名はホスト名。
    assert_eq!(
        sample_seafile("/", true).file_name().as_deref(),
        Some("seafile.example.com")
    );
}

#[test]
fn test_seafile_is_root_location_only_for_library_list() {
    assert!(sample_seafile("/", true).is_root_location());
    // ライブラリは一覧の中の 1 項目（ローカルへのダウンロードは通してよい）。
    assert!(!sample_seafile("/REPO", true).is_root_location());
    assert!(!sample_seafile("/REPO/a", true).is_root_location());
}

#[test]
fn test_seafile_normalize_resolves_dot_dot() {
    assert_eq!(
        sample_seafile("/REPO/a/../b", true).normalize(),
        sample_seafile("/REPO/b", true)
    );
}

#[test]
fn test_seafile_predicates_and_boundary() {
    let vp = sample_seafile("/REPO/docs", true);
    assert!(vp.is_seafile());
    assert!(!vp.is_s3());
    assert!(!vp.is_webdav());
    assert!(vp.is_connection());
    // 接続型ファミリーなので OAuth 前提の「クラウド」判定には入らない。
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert!(!vp.is_synthetic_view());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
    // FS 操作・転送境界には `/<repo_id>/<パス>` を渡す（正規 URL ではない）。
    assert_eq!(vp.to_fs_path(), PathBuf::from("/REPO/docs"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/REPO/docs"));
    assert_eq!(
        vp.to_path_buf(),
        PathBuf::from("seafile://tester@example.com@seafile.example.com:443/REPO/docs")
    );
}

#[test]
fn test_seafile_partial_eq_distinguishes_user_secure_port_and_path() {
    assert_ne!(sample_seafile("/R", false), sample_seafile("/R", true));
    assert_ne!(sample_seafile("/R", true), sample_seafile("/S", true));
    assert_ne!(
        sample_seafile("/R", true),
        VirtualPath::Seafile {
            host: "seafile.example.com".to_string(),
            port: 8443,
            user: "tester@example.com".to_string(),
            path: "/R".to_string(),
            secure: true,
        }
    );
    // user（ログイン名）違いは別の接続。
    assert_ne!(
        sample_seafile("/R", true),
        VirtualPath::Seafile {
            host: "seafile.example.com".to_string(),
            port: 443,
            user: "other@example.com".to_string(),
            path: "/R".to_string(),
            secure: true,
        }
    );
    // S3 とは同一フィールドでも等しくない。
    assert_ne!(
        sample_seafile("/R", true),
        VirtualPath::S3 {
            host: "seafile.example.com".to_string(),
            port: 443,
            user: "tester@example.com".to_string(),
            path: "/R".to_string(),
            secure: true,
        }
    );
}

#[test]
fn test_seafile_sibling_from_fs_path_keeps_endpoint() {
    let base = sample_seafile("/REPO/a", true);
    assert_eq!(
        base.sibling_from_fs_path(Path::new("/OTHER/b")),
        sample_seafile("/OTHER/b", true)
    );
}

#[test]
fn test_seafile_address_bar_path_is_human_readable() {
    let vp = sample_seafile("/REPO/My Docs", true);
    assert_eq!(
        vp.address_bar_path(),
        "seafile://tester@example.com@seafile.example.com:443/REPO/My Docs"
    );
}

// ─── MEGA（#2536）────────────────────────────────────────────────────

/// 往復表用の MEGA サンプル。`user` はログイン名（メールアドレス＝`@` を含む、小文字の正規形）。
fn sample_mega(path: &str) -> VirtualPath {
    VirtualPath::Mega {
        user: "alice@example.com".to_string(),
        path: path.to_string(),
    }
}

/// `mega://<ログイン名>/<h>/<h>` ⇄ バリアント。ログイン名は `@` を含み、大文字は小文字に揃う。
/// ログイン名だけ・末尾 `/` はルート。
#[test]
fn mega_url_roundtrip() {
    let vp = VirtualPath::from_string("mega://alice@example.com/AbCd1234/EfGh5678");
    assert_eq!(vp, sample_mega("/AbCd1234/EfGh5678"));
    assert_eq!(
        vp.to_canonical_url(),
        "mega://alice@example.com/AbCd1234/EfGh5678"
    );
    assert_eq!(
        vp.address_bar_path(),
        "mega://alice@example.com/AbCd1234/EfGh5678"
    );

    // ログイン名は MegaConnections::endpoint_profile と同じ正規形（trim + 小文字）。
    // ハンドルは大小を区別するので、パスは小文字にしない。
    assert_eq!(
        VirtualPath::from_string("mega://Alice@Example.COM/AbCd1234"),
        sample_mega("/AbCd1234")
    );

    // ログイン名だけ・末尾 `/` はルート。
    assert_eq!(
        VirtualPath::from_string("mega://alice@example.com"),
        sample_mega("/")
    );
    assert_eq!(
        VirtualPath::from_string("mega://alice@example.com/"),
        sample_mega("/")
    );
    // 末尾 `/` は落ちて、同じ場所は同じ値になる。
    assert_eq!(
        VirtualPath::from_string("mega://alice@example.com/AbCd1234/"),
        sample_mega("/AbCd1234")
    );

    // ログイン名が空なら user は空（登録が 1 つならそれ、複数なら曖昧として扱う）。
    for url in ["mega://", "mega:///", "mega:///AbCd1234"] {
        let VirtualPath::Mega { user, .. } = VirtualPath::from_string(url) else {
            panic!("{url} は Mega に解析されるべき");
        };
        assert_eq!(user, "", "{url}");
    }
}

#[test]
fn mega_parent_and_is_root() {
    assert_eq!(
        sample_mega("/AbCd1234/EfGh5678").parent(),
        Some(sample_mega("/AbCd1234"))
    );
    assert_eq!(sample_mega("/AbCd1234").parent(), Some(sample_mega("/")));
    assert_eq!(sample_mega("/").parent(), None);
    assert!(sample_mega("/").is_root_location());
    assert!(!sample_mega("/AbCd1234").is_root_location());
    assert!(!sample_mega("/AbCd1234/EfGh5678").is_root_location());
}

/// 表示名 "report.txt" の行が持つのは `/<h>` の境界パス。組まれるのが `/<h>` であって、
/// 名前を join した `/report.txt` ではない（MEGA は全階層で表示名≠区間）。
#[test]
fn mega_child_for_listing_item_uses_the_row_path_not_the_name() {
    let root = sample_mega("/");
    assert_eq!(
        root.child_for_listing_item("/AbCd1234", "report.txt"),
        sample_mega("/AbCd1234")
    );
    // 深い階層でも同じ（Seafile はルート直下だけだった）。
    let dir = sample_mega("/AbCd1234");
    assert_eq!(
        dir.child_for_listing_item("/AbCd1234/EfGh5678", "report.txt"),
        sample_mega("/AbCd1234/EfGh5678")
    );
    // 同名の行が並んでも、行ごとに別の場所になる。
    assert_ne!(
        dir.child_for_listing_item("/AbCd1234/EfGh5678", "dup"),
        dir.child_for_listing_item("/AbCd1234/IjKl9012", "dup")
    );
}

#[test]
fn mega_is_connection() {
    let vp = sample_mega("/AbCd1234");
    assert!(vp.is_mega());
    assert!(vp.is_connection());
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert!(vp.service_type().is_none());
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/AbCd1234"));
    assert_eq!(vp.to_fs_path(), PathBuf::from("/AbCd1234"));
    assert!(!sample_seafile("/", true).is_mega());
}

#[test]
fn mega_sibling_from_fs_path_keeps_the_login() {
    assert_eq!(
        sample_mega("/AbCd1234").sibling_from_fs_path(Path::new("/EfGh5678/IjKl9012")),
        sample_mega("/EfGh5678/IjKl9012")
    );
}

// ─── S3 / S3 互換（#407）─────────────────────────────────────────────

#[test]
fn test_s3_parse_default_port_when_omitted() {
    // :port 省略時は s3=443（HTTPS）/ s3http=80（平文 HTTP）。
    assert_eq!(
        VirtualPath::from_string("s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com/my-bucket"),
        sample_s3("/my-bucket", true)
    );
    assert_eq!(
        VirtualPath::from_string("s3http://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com/my-bucket"),
        sample_s3("/my-bucket", false)
    );
}

#[test]
fn test_s3_short_scheme_is_https() {
    // `s3://` を平文へ割り当てると、AWS の実エンドポイントへ平文で繋ごうとして
    // 黙って失敗する。短い綴りが HTTPS であることを固定する（FTP / WebDAV とは逆）。
    let VirtualPath::S3 { secure, .. } = VirtualPath::from_string("s3://s3.amazonaws.com/b") else {
        panic!("s3:// must parse into the S3 variant");
    };
    assert!(secure, "s3:// must mean HTTPS");

    let VirtualPath::S3 { secure, .. } = VirtualPath::from_string("s3http://localhost:9000/b")
    else {
        panic!("s3http:// must parse into the S3 variant");
    };
    assert!(!secure, "s3http:// must mean plain HTTP");
}

#[test]
fn test_s3_parse_no_path_is_bucket_list_root() {
    assert_eq!(
        VirtualPath::from_string("s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443"),
        sample_s3("/", true)
    );
}

#[test]
fn test_s3_parent_join_file_name() {
    // キー階層 → バケット → バケット一覧（ルート）の順に遡る。
    assert_eq!(
        sample_s3("/my-bucket/reports/2026", true).expect_parent("s3 parent"),
        sample_s3("/my-bucket/reports", true)
    );
    assert_eq!(
        sample_s3("/my-bucket", true).expect_parent("s3 parent to root"),
        sample_s3("/", true)
    );
    assert_eq!(sample_s3("/", true).parent(), None);
    assert_eq!(
        sample_s3("/my-bucket", true).expect_join("reports"),
        sample_s3("/my-bucket/reports", true)
    );
    assert_eq!(
        sample_s3("/my-bucket/reports", true).file_name().as_deref(),
        Some("reports")
    );
    // ルート（バケット一覧）の表示名はエンドポイントのホスト名。
    assert_eq!(
        sample_s3("/", true).file_name().as_deref(),
        Some("s3.ap-northeast-1.amazonaws.com")
    );
}

#[test]
fn test_s3_is_root_location_only_for_bucket_list() {
    // ルート（バケット一覧）は転送元にできない（#1164 のガード）。
    assert!(sample_s3("/", true).is_root_location());
    // バケットは一覧の中の 1 項目なので**ここでは弾かない**（ローカルへのダウンロードは
    // 通してよい）。S3 内へのコピーはバケット作成が要るので FS 側が止める。
    assert!(!sample_s3("/my-bucket", true).is_root_location());
    assert!(!sample_s3("/my-bucket/key", true).is_root_location());
}

#[test]
fn test_s3_predicates_and_boundary() {
    let vp = sample_s3("/my-bucket/reports", true);
    assert!(vp.is_s3());
    assert!(!vp.is_webdav());
    assert!(!vp.is_ftp());
    assert!(!vp.is_sftp());
    // 接続型ファミリーなので OAuth 前提の「クラウド」判定には入らない。
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
    // FS 操作・転送境界には `/バケット/キー` を渡す。
    assert_eq!(vp.to_fs_path(), PathBuf::from("/my-bucket/reports"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/my-bucket/reports"));
}

#[test]
fn test_s3_fs_boundary_differs_from_to_path_buf() {
    // WebDAV と同じ回帰防止（#870 で実サーバー検証中に発覚した型）。FS へ渡すのは
    // `fs_boundary_path()`（`/バケット/キー`）で、`to_path_buf()` の正規 URL を渡すと
    // `PUT /s3://AKIA...@host:443/bucket/key` のような不正な要求になる。
    let vp = sample_s3("/my-bucket/reports", true);
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/my-bucket/reports"));
    assert_eq!(
        vp.to_path_buf(),
        PathBuf::from("s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports")
    );
}

#[test]
fn test_s3_partial_eq_distinguishes_secure_endpoint_and_access_key() {
    // secure 違いは別エンドポイント。
    assert_ne!(sample_s3("/b", false), sample_s3("/b", true));
    // ポート違いも別エンドポイント。
    assert_ne!(
        sample_s3("/b", true),
        VirtualPath::S3 {
            host: "s3.ap-northeast-1.amazonaws.com".to_string(),
            port: 9000,
            user: "AKIAEXAMPLE".to_string(),
            path: "/b".to_string(),
            secure: true,
        }
    );
    // **アクセスキー ID 違いも別**（同じエンドポイントを別アカウントで使い分ける）。
    assert_ne!(
        sample_s3("/b", true),
        VirtualPath::S3 {
            host: "s3.ap-northeast-1.amazonaws.com".to_string(),
            port: 443,
            user: "AKIAOTHER".to_string(),
            path: "/b".to_string(),
            secure: true,
        }
    );
    // 他プロトコルとは同一パスでも等しくない。
    assert_ne!(
        sample_s3("/b", true),
        VirtualPath::WebDav {
            host: "s3.ap-northeast-1.amazonaws.com".to_string(),
            port: 443,
            user: "AKIAEXAMPLE".to_string(),
            path: "/b".to_string(),
            secure: true,
        }
    );
}

#[test]
fn test_s3_address_bar_path_is_human_readable() {
    let vp = sample_s3("/my-bucket/My Docs", true);
    assert_eq!(
        vp.address_bar_path(),
        "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/My Docs"
    );
}

#[test]
fn test_webdav_parse_default_port_when_omitted() {
    // :port 省略時は davs=443 / webdav=80（HTTPS / HTTP の既定）。
    assert_eq!(
        VirtualPath::from_string("davs://alice@cloud.example.com/dav/files"),
        sample_webdav("/dav/files", true)
    );
    assert_eq!(
        VirtualPath::from_string("webdav://alice@cloud.example.com/dav/files"),
        sample_webdav("/dav/files", false)
    );
}

#[test]
fn test_webdav_parse_no_path_is_root() {
    assert_eq!(
        VirtualPath::from_string("davs://alice@cloud.example.com:443"),
        sample_webdav("/", true)
    );
}

#[test]
fn test_webdav_parent_join_file_name() {
    let vp = sample_webdav("/dav/files", true);
    assert_eq!(
        vp.expect_parent("webdav parent"),
        sample_webdav("/dav", true)
    );
    assert_eq!(
        sample_webdav("/dav", true).expect_parent("webdav parent2"),
        sample_webdav("/", true)
    );
    assert_eq!(sample_webdav("/", true).parent(), None);
    assert_eq!(
        sample_webdav("/dav", true).expect_join("files"),
        sample_webdav("/dav/files", true)
    );
    assert_eq!(
        sample_webdav("/dav/files", true).file_name().as_deref(),
        Some("files")
    );
    // ルート `/` の表示名はホスト名。
    assert_eq!(
        sample_webdav("/", true).file_name().as_deref(),
        Some("cloud.example.com")
    );
}

#[test]
fn test_webdav_normalize_resolves_dot_dot() {
    let vp = sample_webdav("/dav/a/../b/./c", true);
    assert_eq!(vp.normalize(), sample_webdav("/dav/b/c", true));
}

#[test]
fn test_webdav_predicates_and_boundary() {
    let vp = sample_webdav("/dav", true);
    assert!(vp.is_webdav());
    assert!(!vp.is_ftp());
    assert!(!vp.is_sftp());
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
    // FS 操作・転送境界にはサーバー上の絶対パスを渡す。
    assert_eq!(vp.to_fs_path(), PathBuf::from("/dav"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/dav"));
}

#[test]
fn test_webdav_partial_eq_distinguishes_secure_and_endpoint() {
    // secure（webdav vs davs）違いは別パス（別エンドポイント）。既定ポートも異なる。
    assert_ne!(sample_webdav("/dav", false), sample_webdav("/dav", true));
    // port 違いも別パス。
    assert_ne!(
        sample_webdav("/dav", true),
        VirtualPath::WebDav {
            host: "cloud.example.com".to_string(),
            port: 8443,
            user: "alice".to_string(),
            path: "/dav".to_string(),
            secure: true,
        }
    );
    assert_ne!(sample_webdav("/dav", true), sample_webdav("/dav/x", true));
    // 他プロトコルとは同一パスでも等しくない。
    assert_ne!(
        sample_webdav("/dav", true),
        VirtualPath::Ftp {
            host: "cloud.example.com".to_string(),
            port: 443,
            user: "alice".to_string(),
            path: "/dav".to_string(),
            secure: true,
        }
    );
}

#[test]
fn test_webdav_address_bar_path_is_human_readable() {
    // アドレスバーはデコード済みの人間可読 URL を表示し、Enter で同じパスへ復元できる。
    let vp = VirtualPath::WebDav {
        host: "cloud.example.com".to_string(),
        port: 443,
        user: "alice".to_string(),
        path: "/dav/My Docs".to_string(),
        secure: true,
    };
    assert_eq!(
        vp.address_bar_path(),
        "davs://alice@cloud.example.com:443/dav/My Docs"
    );
}

#[test]
fn test_webdav_fs_boundary_differs_from_to_path_buf() {
    // 回帰防止（#870 GUI 検証で発覚）: 接続型（sftp/ftp/webdav）は
    // `to_path_buf()` が**正規 URL**、`fs_boundary_path()` が**サーバー上の絶対パス**を返す。
    //
    // FS 操作へ渡すのは後者でなければならない。前者を渡すと WebDAV では
    // `MKCOL /webdav://user@host:port/new` のような不正パスになり 409 で失敗する
    // （実サーバーのログで確認済み）。両者が同一だと取り違えても顕在化しないため、
    // **異なること**をここで固定する。
    let vp = sample_webdav("/dav/docs", true);
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/dav/docs"));
    assert_eq!(
        vp.to_path_buf(),
        PathBuf::from("davs://alice@cloud.example.com:443/dav/docs")
    );
    assert_ne!(
        vp.fs_boundary_path(),
        vp.to_path_buf(),
        "FS 境界のパスと表示用の正規 URL は別物である必要がある"
    );

    // FTP / SFTP も同じ性質（同じ取り違えが起こり得る）。
    let ftp = sample_ftp("/pub", false);
    assert_eq!(ftp.fs_boundary_path(), PathBuf::from("/pub"));
    assert_ne!(ftp.fs_boundary_path(), ftp.to_path_buf());
}

// ─── ルート判定（#1164）─────────────────────────────────────────────────────

/// ルートは「それ自体が入れ物」で、コピー/移動の転送元にできない（#1164）。
/// ローカルのドライブ/UNC 共有ルートだけでなく、**クラウドサービスのルート**と
/// **セクション/クラウドの疑似ルート**も対象になる。
#[test]
fn root_locations_cover_every_scheme() {
    let roots: Vec<(VirtualPath, &str)> = vec![
        // ローカル（従来のガードが唯一捕まえていた形）。
        (
            VirtualPath::Physical(PathBuf::from("C:\\")),
            "ドライブルート",
        ),
        (
            VirtualPath::Physical(PathBuf::from("\\\\server\\share")),
            "UNC 共有ルート",
        ),
        (
            VirtualPath::Physical(PathBuf::from("\\\\wsl.localhost\\Ubuntu")),
            "WSL ディストロの共有ルート",
        ),
        // セクション見出し（#656）。
        (
            VirtualPath::Physical(PathBuf::from("drives://")),
            "ドライブセクション",
        ),
        (
            VirtualPath::Physical(PathBuf::from("cloud://")),
            "クラウドドライブセクション",
        ),
        (
            VirtualPath::Physical(PathBuf::from("pinned://")),
            "ピン留めセクション",
        ),
        (
            VirtualPath::Physical(PathBuf::from("wsl://")),
            "WSL セクション",
        ),
        // クラウドの疑似ルート。
        (
            VirtualPath::Physical(PathBuf::from("sharepoint-root://")),
            "SharePoint トップ",
        ),
        (
            VirtualPath::Physical(PathBuf::from(
                "sharepoint-site://contoso.sharepoint.com/sites/team",
            )),
            "SharePoint サイトノード",
        ),
        (
            VirtualPath::Physical(PathBuf::from("onedrive-root://")),
            "OneDrive トップ",
        ),
        // クラウドサービスのルート（本 Issue の実害元）。
        (
            VirtualPath::from_string("https://www.dropbox.com/home"),
            "Dropbox ルート（実測で copy_v2 が HTTP 400 になった形）",
        ),
        (
            VirtualPath::from_string("gdrive://root"),
            "Google Drive ルート",
        ),
        (VirtualPath::from_string("box://0"), "Box ルート"),
        (VirtualPath::from_string("pcloud://d0"), "pCloud ルート"),
        (
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents".to_string(),
            },
            "SharePoint ライブラリルート",
        ),
        (
            VirtualPath::OneDrive {
                url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
                    .to_string(),
            },
            "OneDrive Business ドライブルート",
        ),
        (
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com".to_string(),
            },
            "OneDrive Consumer ドライブルート（0 段。`/Documents` は直下の 1 項目, #2790）",
        ),
        // 接続型 FS のサーバールート。
        (sample_sftp("/"), "SFTP のサーバールート"),
        (sample_ftp("/", false), "FTP のサーバールート"),
        (sample_webdav("/", true), "WebDAV のサーバールート"),
    ];

    for (vp, why) in roots {
        assert!(vp.is_root_location(), "{why}: {vp:?}");
    }
}

/// ルートの配下（＝親の中の 1 項目）は転送できる。ここを取りこぼすと**通常のコピーが
/// 全滅する**ので、ルート判定より事故が大きい。
#[test]
fn non_root_locations_are_transferable() {
    let non_roots: Vec<(VirtualPath, &str)> = vec![
        (
            VirtualPath::Physical(PathBuf::from("C:\\Users\\me")),
            "ドライブ配下のフォルダー",
        ),
        (
            VirtualPath::Physical(PathBuf::from("\\\\server\\share\\dir")),
            "UNC 共有配下のフォルダー",
        ),
        (
            VirtualPath::from_string("https://www.dropbox.com/home/Work"),
            "Dropbox のフォルダー",
        ),
        (
            VirtualPath::from_string("gdrive://root/abc123"),
            "Google Drive のフォルダー（親チェーンあり）",
        ),
        (
            VirtualPath::from_string("box://0/12345"),
            "Box のフォルダー（親チェーンあり）",
        ),
        (
            VirtualPath::from_string("pcloud://d0/d12345"),
            "pCloud のフォルダー（親チェーンあり）",
        ),
        (
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/Reports"
                    .to_string(),
            },
            "SharePoint のフォルダー",
        ),
        (
            VirtualPath::OneDrive {
                url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
                    .to_string(),
            },
            "OneDrive のフォルダー",
        ),
        (
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents".to_string(),
            },
            "OneDrive Consumer のルート直下のフォルダー（#2790）",
        ),
        (sample_sftp("/home/alice"), "SFTP のフォルダー"),
        (sample_ftp("/pub", false), "FTP のフォルダー"),
        (sample_webdav("/dav/docs", true), "WebDAV のフォルダー"),
        (
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
                internal_path: PathBuf::new(),
            },
            "アーカイブのルートは圧縮ファイルそのもの＝親フォルダーの中の 1 項目",
        ),
        (
            VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
            "シェル名前空間",
        ),
    ];

    for (vp, why) in non_roots {
        assert!(!vp.is_root_location(), "{why}: {vp:?}");
    }
}

/// 個人用 OneDrive のドライブルートは `https://onedrive.live.com`（**0 段**）で、ルート直下は
/// 親の中の 1 項目（#2790）。`parent()` が Consumer のルートを 1 段と仮定していたため、
/// ルート直下の項目が親なし＝ルート扱いになり、削除・コピー・移動が「ルートは削除できません」で
/// 止まっていた。綴りは一覧の行と同じく `from_string` で組む（`selection_contains_root` の経路）。
#[test]
fn onedrive_consumer_root_children_are_not_roots() {
    let root = VirtualPath::from_string("https://onedrive.live.com");
    assert!(root.is_root_location(), "ドライブルートはルート: {root:?}");
    assert_eq!(root.parent(), None, "ドライブルートに親は無い");
    assert!(VirtualPath::from_string("https://onedrive.live.com/").is_root_location());

    for url in [
        "https://onedrive.live.com/nf-verify-2781",
        "https://onedrive.live.com/Documents",
        "https://onedrive.live.com/photo.jpg",
    ] {
        let vp = VirtualPath::from_string(url);
        assert!(!vp.is_root_location(), "ルート直下は 1 項目: {url}");
        assert_eq!(
            vp.parent(),
            Some(VirtualPath::OneDrive {
                url: "https://onedrive.live.com".to_string(),
            }),
            "ルート直下の親はドライブルート: {url}"
        );
    }

    // ブラウザーの `?id=` を展開した形は `personal/{cid}` がドライブの入れ物（FS 側の
    // `url_prefix` 解決と同じ境界）。
    let personal_root =
        VirtualPath::from_string("https://onedrive.live.com/personal/351b05e83ae50a44");
    assert!(personal_root.is_root_location(), "{personal_root:?}");
    let personal_child =
        VirtualPath::from_string("https://onedrive.live.com/personal/351b05e83ae50a44/Documents");
    assert!(!personal_child.is_root_location(), "{personal_child:?}");
    assert_eq!(personal_child.parent(), Some(personal_root));
}

/// ルート直下の 1 項目はどのサービスでもルートではない（#2790 の対照）。#2787 の実機検証で
/// 片付けに使った `nf-verify-2781` の綴りそのもので、OneDrive 個人用以外は元から正しいことを
/// 固定する。
#[test]
fn root_children_are_not_roots_across_services() {
    for url in [
        "https://onedrive.live.com/nf-verify-2781",
        "https://www.dropbox.com/home/nf-verify-2781",
        "mega://alice@example.com/AbCd1234",
        "sftp://alice@example.com:22/nf-verify-2781",
        "https://contoso-my.sharepoint.com/personal/u/Documents/nf-verify-2781",
    ] {
        let vp = VirtualPath::from_string(url);
        assert!(
            !vp.is_root_location(),
            "ルート直下は 1 項目: {url} → {vp:?}"
        );
        let parent = vp.parent().unwrap_or_else(|| panic!("親がある: {url}"));
        assert!(parent.is_root_location(), "親はルート: {url} → {parent:?}");
    }
}

/// ID ベース（Google Drive / Box）は**ルート ID との一致**で判定しなければならない（#1164）。
///
/// 一覧の項目パスは `gdrive://{id}` / `box://{id}` の単段で、`from_string` で復元しても
/// 親チェーンを持たない。`segments.len() <= 1` でルートと見なすと**あらゆる GD / Box 項目**が
/// 転送不可になる（`parent()` の実装がこの段数判定なので、そのまま流用すると踏む）。
#[test]
fn id_based_single_segment_is_root_only_for_root_id() {
    for (url, expected, why) in [
        ("gdrive://root", true, "GD のルート ID"),
        (
            "gdrive://abc123",
            false,
            "GD の一覧項目（単段だが子。段数判定だと誤ってルート扱いになる）",
        ),
        ("box://0", true, "Box のルート ID"),
        (
            "box://12345",
            false,
            "Box の一覧項目（単段だが子。段数判定だと誤ってルート扱いになる）",
        ),
        ("pcloud://d0", true, "pCloud のルート ID"),
        (
            "pcloud://f456",
            false,
            "pCloud の一覧項目（単段だが子。段数判定だと誤ってルート扱いになる）",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.is_root_location(), expected, "{why}: {url}");
        // 段数判定では区別できないことを固定する（誤用への警告）。
        assert!(
            vp.parent().is_some(),
            "{url}: ID ベースのルートの親はセクション見出しなので parent() では判定できない"
        );
    }
}

/// `parent().is_none()` はルート判定の代用にならない（#1164）。GD / Box / Dropbox の
/// ルートと `sharepoint-site://` は**ツリー階層に合わせて**上位ノードを親に返すため、
/// 「親がない＝ルート」では取りこぼす。
#[test]
fn parent_is_none_is_not_a_root_test() {
    for (vp, why) in [
        (
            VirtualPath::from_string("https://www.dropbox.com/home"),
            "Dropbox ルートの親は cloud://",
        ),
        (
            VirtualPath::from_string("gdrive://root"),
            "GD ルートの親は cloud://",
        ),
        (
            VirtualPath::from_string("box://0"),
            "Box ルートの親は cloud://",
        ),
        (
            VirtualPath::from_string("pcloud://d0"),
            "pCloud ルートの親は cloud://",
        ),
        (
            VirtualPath::Physical(PathBuf::from("C:\\")),
            "ドライブルートの親は drives://",
        ),
        (
            VirtualPath::Physical(PathBuf::from(
                "sharepoint-site://contoso.sharepoint.com/sites/team",
            )),
            "SharePoint サイトノードの親は sharepoint-root://",
        ),
    ] {
        assert!(vp.is_root_location(), "{why}");
        assert!(
            vp.parent().is_some(),
            "{why}（親を持つのに転送不可であることが本判定の存在理由）"
        );
    }
}

// ─── from_physical_resolving_archives（argv / IPC のアーカイブ内部パス、#1199） ──────────
// 判定述語は注入なので、実ファイルシステムに触らず純粋にテストできる。実在確認を伴う
// 本番の配線（`virtual_path_from_arg`）側は `infrastructure::single_instance` のテストで見る。

/// 「実体としてアーカイブファイル」とみなす候補を並べたテスト用述語。
///
/// `physical` は最外の物理アーカイブ、`internal` は**親アーカイブ内のエントリ**（ネストの
/// 内側）を `internal_path` で指定する。ここに無いものは「アーカイブ拡張子だが実体は
/// ディレクトリ」として扱われる。
fn archive_files(
    physical: &'static [&'static str],
    internal: &'static [&'static str],
) -> impl Fn(&VirtualPath) -> bool {
    move |vp: &VirtualPath| match vp {
        VirtualPath::Physical(p) => physical.iter().any(|s| p == Path::new(s)),
        VirtualPath::Archive { internal_path, .. } => {
            internal.iter().any(|s| internal_path == Path::new(s))
        }
        _ => false,
    }
}

/// アーカイブファイルの先にコンポーネントが続く形は `Archive` になる。ここが `Physical` の
/// ままだと `LocalFileSystem` がアーカイブをディレクトリとして列挙して失敗する（#1199）。
#[test]
fn resolving_archives_builds_archive_for_internal_path() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\src.zip\Report.txt"),
        archive_files(&[r"C:\work\src.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
            internal_path: PathBuf::from("Report.txt"),
        }
    );
}

/// アーカイブ内のサブディレクトリ配下も同じ規則で `internal_path` へ積む。
#[test]
fn resolving_archives_keeps_internal_subdirectories() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\src.zip\docs\spec\Report.txt"),
        archive_files(&[r"C:\work\src.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
            internal_path: PathBuf::from(r"docs\spec\Report.txt"),
        }
    );
}

/// ネスト（アーカイブ内アーカイブ、#526 / #1094）も多段に組み立てる。内側のエントリも
/// 実体で確かめてから昇格する。結果は `archive://` の解析と同形。
#[test]
fn resolving_archives_handles_nested_archives() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\outer.zip\dir\inner.zip\foo.txt"),
        archive_files(&[r"C:\work\outer.zip"], &[r"dir\inner.zip"]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\outer.zip"))),
                internal_path: PathBuf::from(r"dir\inner.zip"),
            }),
            internal_path: PathBuf::from("foo.txt"),
        }
    );
    assert_eq!(
        resolved,
        VirtualPath::from_string("archive:///C:/work/outer.zip!/dir/inner.zip!/foo.txt"),
        "`archive://` を解析した形と一致すべき（経路によって別物になってはいけない）"
    );
}

/// 内側のアーカイブが末尾のときは、それ自体が「外側アーカイブ内の 1 項目」。中へは降りない。
#[test]
fn resolving_archives_treats_trailing_nested_archive_as_an_entry() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\outer.zip\dir\inner.zip"),
        archive_files(&[r"C:\work\outer.zip"], &[r"dir\inner.zip"]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\outer.zip"))),
            internal_path: PathBuf::from(r"dir\inner.zip"),
        }
    );
}

/// アーカイブファイル自身を渡した形は分割しない（`Physical` のまま）。これは「アーカイブと
/// いう 1 項目」を指しており、親フォルダーを開いて選択する従来の扱いが正しい。
#[test]
fn resolving_archives_keeps_archive_file_itself_physical() {
    let path = PathBuf::from(r"C:\work\src.zip");
    assert_eq!(
        VirtualPath::from_physical_resolving_archives(
            path.clone(),
            archive_files(&[r"C:\work\src.zip"], &[]),
        ),
        VirtualPath::Physical(path)
    );
}

/// **実在しない（＝ファイルでない）ものはアーカイブ扱いしない。** `foo.zip` という名前の
/// ディレクトリは作れるので、拡張子だけで判定すると今まで開けていた場所が開けなくなる。
#[test]
fn resolving_archives_ignores_directories_named_like_archives() {
    let path = PathBuf::from(r"C:\work\src.zip\Report.txt");
    assert_eq!(
        VirtualPath::from_physical_resolving_archives(path.clone(), |_| false),
        VirtualPath::Physical(path),
        "実在するアーカイブファイルでなければ Physical のまま通すべき"
    );
}

/// アーカイブ成分を含まない通常のパスは素通し。
#[test]
fn resolving_archives_keeps_plain_paths_physical() {
    for p in [
        r"C:\work\docs\Report.txt",
        r"C:\",
        r"\\server\share\f.txt",
        "drives://",
    ] {
        let path = PathBuf::from(p);
        assert_eq!(
            VirtualPath::from_physical_resolving_archives(path.clone(), |_| true),
            VirtualPath::Physical(path),
            "{p} は Physical のままであるべき"
        );
    }
}

/// 拡張子の判定は大小非区別（`is_archive_extension` と同じ基準）。UNC 配下でも分割できる。
#[test]
fn resolving_archives_is_case_insensitive_and_handles_unc() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"\\server\share\Backup.ZIP\Report.txt"),
        archive_files(&[r"\\server\share\Backup.ZIP"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(
                r"\\server\share\Backup.ZIP"
            ))),
            internal_path: PathBuf::from("Report.txt"),
        }
    );
}

/// **アーカイブ内の「アーカイブ拡張子を持つディレクトリ」をネストへ昇格しない**
/// （PR#1205 レビュー指摘）。ZIP の中に `assets.zip/` というディレクトリは作れる。一覧経路は
/// `entry.is_dir` を拡張子より先に見て `Directory` として扱うので、ここで拡張子だけを見ると
/// **一覧では開けるパスが argv からだけ開けなくなる**。
#[test]
fn resolving_archives_does_not_promote_directories_inside_an_archive() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\outer.zip\assets.zip\Report.txt"),
        // 最外だけがアーカイブファイル。`assets.zip` は外側アーカイブ内のディレクトリ。
        archive_files(&[r"C:\work\outer.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\outer.zip"))),
            internal_path: PathBuf::from(r"assets.zip\Report.txt"),
        },
        "ディレクトリはネストアーカイブへ昇格せず、内部パスとして積み続けるべき"
    );
}

// ─── from_physical_entering_archives（アドレスバーのネイティブ表記、#1212） ──────────
// アドレスバーの編集初期値は address_bar_path() のネイティブ表記なので、Enter 側は
// 「その場所へ行く」規則で再解釈する。argv / IPC 向け（末尾は 1 項目として扱う）との違いは
// 末尾コンポーネントの扱いだけ。

/// 末尾がアーカイブファイル自身（アーカイブのルートを表示中の初期値）なら中身ルートへ入る。
/// `from_physical_resolving_archives` はここを `Physical` のまま返す（親を開いて選択する
/// argv の扱い）ので、アドレスバー経路でそちらを使うと同じエラーが残る。
#[test]
fn entering_archives_enters_trailing_archive_root() {
    let resolved = VirtualPath::from_physical_entering_archives(
        PathBuf::from(r"C:\work\src.zip"),
        archive_files(&[r"C:\work\src.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
            internal_path: PathBuf::new(),
        }
    );
    assert_eq!(
        resolved,
        VirtualPath::from_string("archive:///C:/work/src.zip!/"),
        "`archive://` ルート URL を解析した形と一致すべき（経路によって別物になってはいけない）"
    );
}

/// 内部パスが続く形（`C:\work\src.zip\docs`）は `from_physical_resolving_archives` と同じ規則。
#[test]
fn entering_archives_builds_archive_for_internal_path() {
    let resolved = VirtualPath::from_physical_entering_archives(
        PathBuf::from(r"C:\work\src.zip\docs"),
        archive_files(&[r"C:\work\src.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
            internal_path: PathBuf::from("docs"),
        }
    );
}

/// 末尾がネストアーカイブ（アーカイブ内アーカイブのルートを表示中の初期値）でも、実体が
/// アーカイブファイルなら 1 段深い中身ルートへ入る。
#[test]
fn entering_archives_enters_trailing_nested_archive() {
    let resolved = VirtualPath::from_physical_entering_archives(
        PathBuf::from(r"C:\work\outer.zip\dir\inner.zip"),
        archive_files(&[r"C:\work\outer.zip"], &[r"dir\inner.zip"]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\outer.zip"))),
                internal_path: PathBuf::from(r"dir\inner.zip"),
            }),
            internal_path: PathBuf::new(),
        }
    );
}

/// **`foo.zip` という名前のディレクトリは昇格しない**（#1199 レビュー指摘 P2 と同じ罠）。
/// 実体がアーカイブファイルでなければ `Physical` のままローカル FS がディレクトリとして開く。
#[test]
fn entering_archives_ignores_directories_named_like_archives() {
    let path = PathBuf::from(r"C:\work\src.zip");
    assert_eq!(
        VirtualPath::from_physical_entering_archives(path.clone(), |_| false),
        VirtualPath::Physical(path),
        "実在するアーカイブファイルでなければ Physical のまま通すべき"
    );
}

/// アーカイブ成分を含まない通常のパス・疑似ルート文字列は素通し。
#[test]
fn entering_archives_keeps_plain_paths_physical() {
    for p in [
        r"C:\work\docs\Report.txt",
        r"C:\",
        r"\\server\share\f.txt",
        "drives://",
    ] {
        let path = PathBuf::from(p);
        assert_eq!(
            VirtualPath::from_physical_entering_archives(path.clone(), |_| true),
            VirtualPath::Physical(path),
            "{p} は Physical のままであるべき"
        );
    }
}

/// URL ボディの末尾スラッシュ除去が `archive://` の階層境界 `!/` を壊さない（#1203）。
/// アーカイブルートの正規形は末尾が `!/` で、この `/` は冗長な区切りではなく境界の一部。
#[test]
fn trim_url_body_keeps_the_archive_boundary_slash() {
    const AR: &str = "archive://";
    // アーカイブルート: 境界の `/` は残す。
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/src.zip!/"),
        "/C:/work/src.zip!/"
    );
    // 余分に付けた分だけ削り、境界の 1 個は残す。
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/src.zip!///"),
        "/C:/work/src.zip!/"
    );
    // ネストアーカイブのルートも同じ（最も内側の境界が末尾に来る）。
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/outer.zip!/dir/inner.zip!//"),
        "/C:/work/outer.zip!/dir/inner.zip!/"
    );
    // サブディレクトリ形の末尾スラッシュは従来どおり削る。
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/src.zip!/docs/"),
        "/C:/work/src.zip!/docs"
    );
    // 末尾に `/` が無ければ何もしない（`!` を補って境界を作りはしない）。
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/src.zip!"),
        "/C:/work/src.zip!"
    );
    assert_eq!(trim_url_body_trailing_slashes(AR, "/"), "");
    assert_eq!(trim_url_body_trailing_slashes(AR, ""), "");
}

/// `!/` の保持は `archive://` 限定（PR#1208 レビュー指摘 P2）。
/// **`!` を境界とみなせるのは `archive://` のボディだけ** — 書き出し側がセグメント名の `!` を
/// `%21` へ逃がすのは archive の URL 化だけで、他スキームの `!` はただのディレクトリ名の文字。
/// スキームを見ずに `!` だけで判定すると、`sftp://user@host/dir!/` の path が `/dir!` ではなく
/// `/dir!/` になり、別のリモートパスを指す。
#[test]
fn trim_url_body_strips_every_trailing_slash_for_non_archive_schemes() {
    for scheme in [
        "sftp://",
        "ftp://",
        "ftps://",
        "webdav://",
        "davs://",
        "seafile://",
        "seafilehttp://",
    ] {
        assert_eq!(
            trim_url_body_trailing_slashes(scheme, "user@host/dir!/"),
            "user@host/dir!",
            "scheme={scheme}"
        );
        assert_eq!(
            trim_url_body_trailing_slashes(scheme, "user@host/dir!///"),
            "user@host/dir!",
            "scheme={scheme}"
        );
    }
    assert_eq!(trim_url_body_trailing_slashes("box://", "0:Box//"), "0:Box");
    assert_eq!(
        trim_url_body_trailing_slashes("gdrive://", "root:Google%20Drive!/"),
        "root:Google%20Drive!"
    );

    // 実害の形: 末尾 `/` が残ると `parse_sftp` が別のパスを持つ。
    assert_eq!(
        VirtualPath::from_string("sftp://user@host/dir!"),
        VirtualPath::Sftp {
            host: "host".into(),
            port: 22,
            user: "user".into(),
            path: "/dir!".into(),
        }
    );
    assert_ne!(
        VirtualPath::from_string("sftp://user@host/dir!/"),
        VirtualPath::from_string("sftp://user@host/dir!")
    );
}

/// 境界を保った URL がパーサーでアーカイブルートへ戻ること（#1203 の実害の裏返し）。
/// 孤立した `!` はアーカイブの中身ではなく物理パスへ落ちる、という対照も併せて固定する。
#[test]
fn archive_root_url_round_trips_only_with_the_boundary_slash() {
    let root = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
        internal_path: PathBuf::from(""),
    };
    let url = root.to_input_default();
    assert_eq!(url, "archive:///C:/work/src.zip!/");
    assert_eq!(VirtualPath::from_string(&url), root);

    // 境界の `/` を落とすと `split("!/")` が階層を見失う（修正前の症状）。
    assert_eq!(
        VirtualPath::from_string("archive:///C:/work/src.zip!"),
        VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip!"))
    );
}

// ─── WPD（#1401）─────────────────────────────────────────────────────

/// 空白・括弧・日本語を含むデバイス名とパスが、正規 URL を経由して元に戻る。
/// ルートは末尾の `/` があってもなくても同じ場所。
#[test]
fn test_wpd_roundtrip() {
    for (device, path) in [
        ("Pixel 8 (2)", "/内部共有ストレージ/DCIM/写真 1.jpg"),
        ("私のスマホ", "/"),
        ("Canon EOS", "/SD card/DCIM/100CANON"),
    ] {
        let original = sample_wpd(device, path);
        let url = original.to_canonical_url();
        assert!(url.starts_with("wpd://"), "{url}");
        assert!(!url.contains(' '), "空白は符号化される: {url}");
        assert_eq!(VirtualPath::from_string(&url), original, "{url}");
    }
    // 生の空白・日本語を手で打った入力もそのまま読める。
    assert_eq!(
        VirtualPath::from_string("wpd://Pixel 8 (2)/内部共有ストレージ/DCIM/写真 1.jpg"),
        sample_wpd("Pixel 8 (2)", "/内部共有ストレージ/DCIM/写真 1.jpg"),
    );
    // ルートの綴りゆれ。
    assert_eq!(
        VirtualPath::from_string("wpd://Pixel/"),
        VirtualPath::from_string("wpd://Pixel")
    );
    assert_eq!(
        VirtualPath::from_string("wpd://Pixel"),
        sample_wpd("Pixel", "/")
    );
    // 区切りは `\` でもよく、空の区間は畳まれる。スキームの綴りは大文字小文字を区別しない。
    assert_eq!(
        VirtualPath::from_string(r"WPD://Pixel\a\\b/"),
        sample_wpd("Pixel", "/a/b")
    );
    // デバイス名が空の `wpd://` は Wpd にならない。
    assert!(!VirtualPath::from_string("wpd://").is_wpd());
    assert!(!VirtualPath::from_string("wpd:///a").is_wpd());
}

/// アドレスバーには符号化しない表記が出て、手で打ち直しても同じ場所に戻る。
#[test]
fn test_wpd_address_bar_path() {
    let p = sample_wpd("Pixel 8", "/内部共有ストレージ/DCIM");
    assert_eq!(
        p.address_bar_path(),
        "wpd://Pixel 8/内部共有ストレージ/DCIM"
    );
    assert_eq!(VirtualPath::from_string(&p.address_bar_path()), p);
}

/// 親の鎖は `wpd://dev/a/b` → `wpd://dev/a` → `wpd://dev/` → `devices://` → なし。
#[test]
fn test_wpd_parent_chain() {
    let mut chain = Vec::new();
    let mut cur = Some(VirtualPath::from_string("wpd://dev/a/b"));
    while let Some(p) = cur {
        cur = p.parent();
        chain.push(p);
    }
    assert_eq!(
        chain,
        vec![
            VirtualPath::from_string("wpd://dev/a/b"),
            VirtualPath::from_string("wpd://dev/a"),
            VirtualPath::from_string("wpd://dev/"),
            VirtualPath::Physical(PathBuf::from("devices://")),
        ]
    );
    // ルートだけが「ルート」で、ストレージ直下は一覧の中の 1 項目。
    assert!(VirtualPath::from_string("wpd://dev/").is_root_location());
    assert!(!VirtualPath::from_string("wpd://dev/storage").is_root_location());
}

/// デバイス名は大文字小文字を区別しない（`WpdDevices::resolve` の照合と同じ）。パスは区別する。
#[test]
fn test_wpd_device_case_insensitive_eq() {
    assert_eq!(
        VirtualPath::from_string("wpd://Pixel/a"),
        VirtualPath::from_string("wpd://pixel/a")
    );
    assert_ne!(
        VirtualPath::from_string("wpd://Pixel/A"),
        VirtualPath::from_string("wpd://Pixel/a")
    );
    assert_ne!(
        VirtualPath::from_string("wpd://Pixel/a"),
        VirtualPath::from_string("wpd://Pixel2/a")
    );
}

/// 子の結合は `/` 区切り。ルートでも二重の `/` にならない。表示名はルートがデバイス名。
#[test]
fn test_wpd_join_child() {
    let root = VirtualPath::from_string("wpd://Pixel 8/");
    let storage = root.join("内部共有ストレージ").unwrap();
    assert_eq!(storage, sample_wpd("Pixel 8", "/内部共有ストレージ"));
    let leaf = storage.join("DCIM").unwrap();
    assert_eq!(leaf, sample_wpd("Pixel 8", "/内部共有ストレージ/DCIM"));
    assert_eq!(root.file_name().as_deref(), Some("Pixel 8"));
    assert_eq!(leaf.file_name().as_deref(), Some("DCIM"));
    // 一覧の行（`devices://` の子）は行の値がそのままロケーションになる。
    let section = VirtualPath::Physical(PathBuf::from("devices://"));
    assert_eq!(
        section.child_for_listing_item("wpd://Pixel%208/", "Pixel 8"),
        root
    );
    // FS 境界のパスはデバイス内パス。
    assert_eq!(leaf.to_fs_path(), PathBuf::from("/内部共有ストレージ/DCIM"));
    assert_eq!(
        leaf.sibling_from_fs_path(Path::new("/内部共有ストレージ/DCIM/a.jpg")),
        sample_wpd("Pixel 8", "/内部共有ストレージ/DCIM/a.jpg")
    );
}
