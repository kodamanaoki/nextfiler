//! 場所入力のエイリアス展開（#1461）。
//!
//! アドレス欄・移動ダイアログに打たれた次の 3 形を「展開後の場所文字列」へ変換する純粋規則。
//!
//! - `/名前[\残り]` — 登録フォルダーの `alias`、無ければ内蔵フォルダー名（`/downloads` など）
//! - `/$ボリュームラベル[\残り]` — ボリュームラベルが一致するドライブのルート
//! - `~[\残り]` — ホームフォルダー
//!
//! ここは文字列の規則だけを持つ。登録一覧・既知フォルダー・ボリューム列挙は
//! [`AliasSources`] 越しに受け取る（列挙は I/O を伴うため、domain/application に実装を
//! 置かず呼び出し側が差し込む）。展開結果は通常の場所入力として解釈され直す。

use crate::domain::config::RegisteredFolder;
use crate::domain::error::AppError;
use crate::domain::virtual_path::{VirtualPath, encode_segment, url_scheme};

/// 内蔵フォルダー。`/home` `/desktop` のように名前で引ける。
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

    /// `/名前` で引くときの綴り（小文字。照合は大文字小文字を無視する）。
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

/// 列挙されたボリューム 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// ルート（`"E:\\"` 形式）。
    pub root: String,
    pub label: String,
}

/// 展開に必要な外部情報の供給元。
pub trait AliasSources {
    /// 登録フォルダー（`alias` を持つもの）。並び順がそのまま優先順位になる。
    fn registered(&self) -> Vec<RegisteredFolder>;
    /// 内蔵フォルダーの実パス。解決できなければ `None`。
    fn builtin(&self, folder: BuiltinFolder) -> Option<String>;
    /// ボリューム一覧。`/$` で始まる入力のときだけ呼ばれる（列挙は I/O を伴うため、
    /// 他の入力でドライブの応答待ちを起こさない）。
    fn volumes(&self) -> Vec<Volume>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum AliasOutcome {
    /// エイリアスではない。呼び出し側が従来の解釈（ルート相対パスなど）へ落とす。
    NotAlias,
    /// 展開後の場所文字列。
    Expanded(String),
}

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// 入力が [`expand`] の「エイリアスの候補」とする形のとき、その名前（`~` を含む）を返す。
///
/// 宛先ダイアログ（#2706）が、`NotAlias` になった入力がエイリアスの形だったか
/// （＝一致する登録・内蔵名が無かっただけか）を見分けるのに使う。`expand` もこの判定を通る。
/// `/$`（ラベルが空）は形としては `Some("$")` だが、`expand` は `NotAlias` にする。
///
/// - `~` 単独、または `~\` / `~/` 始まり → `Some("~")`（`~user` は `None`）
/// - 先頭が `/` ちょうど 1 本で 2 文字目が区切りでない → 最初の区切りまでの名前
/// - `/` 単独・`//srv/share`・`/\x`・それ以外 → `None`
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

/// 入力をエイリアスとして展開する。
///
/// `input` は呼び出し側で前後の空白を落とし済みの前提で、ここでは整えない
/// （空白の扱いは入口ごとに契約が違う。#1894）。
///
/// - `~` 単独、または `~\` / `~/` で始まるときだけホームを指す。`~user` のような
///   他の `~` 始まりは通常の名前なので `NotAlias`。
/// - 先頭が `/` ちょうど 1 本で 2 文字目が区切りでないときだけ候補になる。`//srv/share`
///   （UNC 風）や `/` 単独、`/\x` をエイリアスと見なさない。
/// - `/$ラベル` 以外では `volumes()` を呼ばない。
/// - 名前の解決はユーザー定義（登録順の先頭）が内蔵名より優先。どちらにも無ければ
///   `NotAlias`（ルート相対パスだった可能性を潰さない）。
pub fn expand(input: &str, sources: &impl AliasSources) -> Result<AliasOutcome, AppError> {
    // 形の判定は `alias_form_name` が唯一持つ（宛先ダイアログの「一致しない」判定とずらさない）。
    let Some(name) = alias_form_name(input) else {
        return Ok(AliasOutcome::NotAlias);
    };
    // `~`: 直後が終端か区切りのときだけ（`/~` は `/名前` の側）。
    if let Some(rest) = input.strip_prefix('~') {
        let Some(base) = sources.builtin(BuiltinFolder::Home) else {
            return Ok(AliasOutcome::NotAlias);
        };
        return join_rest(&base, rest, "~").map(AliasOutcome::Expanded);
    }
    // `/` + 名前の後ろが残り（先頭の区切りごと）。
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

/// 基底の場所へ残りを継ぎ足す。`rest` は先頭に区切りを持っていてよい。
///
/// 残りが空（`/proj` `/proj\` `/proj/`）なら基底そのまま。継ぎ足し方は基底の種類で違う:
/// ローカルは `\` 区切りで素直に連結し、URL 型で子を名前で指せる FS はセグメントを
/// 符号化して `/` で連結する（解析側がパーセントデコードするため。#1377）。それ以外
/// （URL 型クラウドは ID ベースで名前から子を作れない、シェル・書庫は別規則）は
/// 連結した結果が別物になるので `alias_name` つきで拒否する。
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
        // WPD（#1401）もデバイス内のパスを URL に継げる。
        | VirtualPath::Wpd { .. } => true,
        // Seafile はライブラリの**中**だけ。サーバールート（ライブラリ一覧）の直下の区間は
        // ライブラリ名ではなく repo_id（#2537）で、名前を継ぐと `Documents` を ID として
        // 問い合わせて失敗する。補完の `parent_location` と同じ線引き。
        VirtualPath::Seafile { path, .. } => !path.trim_matches('/').is_empty(),
        // MEGA は**全階層で**区間がノードハンドル（表示名ではない、#2536）。名前を継ぐと
        // ハンドルでない区間になるので、エイリアスの継ぎ足しは常に拒否する。
        VirtualPath::Mega { .. } => false,
        _ => false,
    };
    match location {
        // `home://` などの疑似ルートやシェルの解析名も `Physical` で返るが、`\` で名前を継ぐと
        // `home:\sub` のような別物になる。継げるのは素のローカルパス・UNC だけ。
        VirtualPath::Physical(_)
            if url_scheme(base).is_none() && !VirtualPath::is_shell_parsing_name(base) =>
        {
            // ドライブルート `E:\` でも `E:\sub` になるよう、末尾の区切りを落としてから足す。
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

/// エイリアス名として使える綴りか。
///
/// 空でなく 64 文字以下で、空白・制御文字・`\` `/` `:` を含まず、先頭が `$` でも `~`
/// でもないこと。区切りと `:` は入力側の分割・ドライブ表記と衝突し、`$` `~` 始まりは
/// ボリュームラベル・ホームの記法と衝突する。空白は入口が前後を落とすため名前に
/// 持てない。日本語などは許可する。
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

    /// `volumes()` を呼ぶと落ちる供給元。
    struct NoVolumes(Fake);

    impl AliasSources for NoVolumes {
        fn registered(&self) -> Vec<RegisteredFolder> {
            self.0.registered()
        }
        fn builtin(&self, folder: BuiltinFolder) -> Option<String> {
            self.0.builtin(folder)
        }
        fn volumes(&self) -> Vec<Volume> {
            panic!("volumes() は /$ で始まる入力以外では呼ばれない");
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
        expand(input, s).expect("展開は成功する")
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
        // Fake は Music を返さない。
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
            other => panic!("曖昧エラーのはず: {other:?}"),
        }
    }

    #[test]
    fn volumes_are_not_enumerated_unless_dollar() {
        let s = NoVolumes(proj());
        for input in ["/proj", "~", "/nope", "/proj\\a", "/", "plain"] {
            expand(input, &s).expect("volumes() に触れず成功する");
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

    /// Seafile はライブラリの中なら名前を継げるが、サーバールート（ライブラリ一覧）の直下は
    /// repo_id の区間なので継がない（PR#2705 レビュー P2）。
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

    /// MEGA は全階層で区間がノードハンドル（#2536）。名前を継ぐエイリアスは常に拒否する。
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

    /// WPD デバイスの登録フォルダーは、デバイス内のパスを継げる（#1401）。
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
