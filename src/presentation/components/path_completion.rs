//! パス入力のサブフォルダー補完（#1377）の純粋な規則。
//!
//! 入力を「親」と「打ちかけの末尾セグメント」に分け、親の子フォルダー名を照合して候補を並べる。
//! 子の列挙（I/O）と COMBOBOX への投入は呼び出し側（Omnibar の `Edit` モード）の責務で、ここは
//! 文字列と [`VirtualPath`] だけを扱う。移動先ダイアログなど別の入力欄へ広げるときも、この規則を
//! そのまま使う。
//!
//! 候補の文字列は**利用者が打った親の綴り＋フォルダー名**で作る。表示形（`address_bar_path`）へ
//! 組み直さないのは、利用者の綴りを書き換えずに済むから。ただし URL 型の親（`sftp://` など）では
//! 解析がセグメントをパーセントデコードするので、名前は表示形の書き出しと同じ
//! [`encode_segment`] で符号化してから継ぐ（生で継ぐと `a%20b` という名前が `a b` を指す）。

use crate::domain::FileItem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::{
    VirtualPath, encode_segment, trim_url_body_trailing_slashes, url_scheme,
};
use std::path::{Component, Path, Prefix};

/// 候補として並べる上限。
///
/// 照合語を打ち足せば絞れるので、超過分を示す行は置かない（COMBOBOX の行は選ぶとそのまま
/// EDIT へ写るため、「他 N 件」の行は選べる偽の候補になる）。
pub const CANDIDATE_LIMIT: usize = 500;

/// 入力を `(親の綴り, 打ちかけの部分)` に分ける。
///
/// 親は最後の区切り（`\` / `/`）までを含む。スキーム付きの入力では `scheme://` の内側で
/// 分けない（`sftp://ho` はホスト名を打っている途中で、親は無い）。区切りが無ければ `None`。
pub fn split_input(text: &str) -> Option<(&str, &str)> {
    let body_start = url_scheme(text).map_or(0, |scheme| scheme.len() + 3);
    let sep = text[body_start..].rfind(['\\', '/'])? + body_start;
    Some((&text[..=sep], &text[sep + 1..]))
}

/// 親の綴りを、子を列挙してよい場所へ解決する。補完しない親なら `None`。
///
/// 補完するのは**名前を継ぎ足せば辿れる場所**だけ——絶対の物理パス（ドライブか共有名つきの
/// UNC）と、パス型の接続先（SFTP / FTP / WebDAV / S3 / Seafile のライブラリ内）。MEGA は全階層で補完しない。ID ベースのクラウド
/// （Google Drive / Box）や URL 型のクラウド・シェル・検索結果は、名前を継いでもどこも指さない
/// ので対象外にする。
///
/// 書庫（`archive://`）も対象外。書庫の FS は**解決そのもの**が書庫を開く（入れ子なら内側を一時
/// ファイルへ展開する）同期処理で、呼び出し側は UI スレッドで解決するため、区切りを打つたびに
/// 画面が止まる。`\\server\` 止まり（共有の列挙）も外す。
pub fn parent_location(parent_text: &str) -> Option<VirtualPath> {
    let trimmed = parent_text.trim_start();
    if let Some(scheme) = url_scheme(trimmed) {
        let prefix_len = scheme.len() + 3;
        let (prefix, body) = trimmed.split_at(prefix_len);
        let location = VirtualPath::from_string(&format!(
            "{prefix}{}",
            trim_url_body_trailing_slashes(prefix, body)
        ));
        return match location {
            VirtualPath::Sftp { ref host, .. }
            | VirtualPath::Ftp { ref host, .. }
            | VirtualPath::WebDav { ref host, .. }
            | VirtualPath::S3 { ref host, .. }
                if !host.is_empty() =>
            {
                Some(location)
            }
            // Seafile はライブラリの**中**だけ。ルート（ライブラリ一覧）の子は表示名がライブラリ名で
            // 境界パスの区間が repo_id（#2537）なので、名前を継ぐと repo_id でない区間を組んで 404 に
            // なる。ライブラリ内は名前と区間が一致する。
            VirtualPath::Seafile {
                ref host, ref path, ..
            } if !host.is_empty() && !path.trim_matches('/').is_empty() => Some(location),
            // MEGA は**全階層で**補完しない。子の表示名を継ぐと、区間がノードハンドルの境界パスに
            // ハンドルでない区間を組んでしまう（#2536。Seafile はルート直下だけ）。
            VirtualPath::Mega { .. } => None,
            _ => None,
        };
    }
    is_absolute_local_parent(Path::new(trimmed)).then(|| VirtualPath::Physical(trimmed.into()))
}

/// ドライブのルート以下か、共有名まで揃った UNC か。
fn is_absolute_local_parent(path: &Path) -> bool {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    let rooted = matches!(components.next(), Some(Component::RootDir));
    match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => rooted,
        Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) => !share.is_empty(),
        _ => false,
    }
}

/// 親の綴りがフォルダーエイリアス（`/名前\` `~\`、#1461）の形をしているか。登録一覧を
/// 見ない文字の形だけの判定で、一覧を持たない入力欄の状態機械（ダイアログ側）が
/// 「主窓へ列挙を頼む価値があるか」を決めるのに使う。展開できるかは主窓側が
/// [`resolve_parent`] で決める。
///
/// `/$ラベル` は含めない——ラベルの照合はボリュームの列挙（ドライブへの問い合わせ）を伴い、
/// 打鍵を引き金にしない。`//srv`（UNC 風）・`/` 単独も含めない。
pub fn is_alias_parent_form(parent_text: &str) -> bool {
    if parent_text.starts_with("~\\") || parent_text.starts_with("~/") {
        return true;
    }
    let mut chars = parent_text.chars();
    chars.next() == Some('/') && chars.next().is_some_and(|c| !matches!(c, '/' | '\\' | '$'))
}

/// 親の綴りを、子を列挙してよい場所へ解決する。[`parent_location`] に加えて、エイリアスの
/// 親（[`is_alias_parent_form`]）は展開してから同じ判定に掛ける。
///
/// 候補の文字列は利用者の綴り（`/proj\名前`）のまま作るので（[`candidate_text`]）、展開は
/// 列挙する場所を決めるためだけに使う。確定（Enter）でもう一度展開される。
pub fn resolve_parent(
    parent_text: &str,
    sources: &impl crate::application::location_alias::AliasSources,
) -> Option<VirtualPath> {
    use crate::application::location_alias::{AliasOutcome, expand};
    if let Some(location) = parent_location(parent_text) {
        return Some(location);
    }
    if !is_alias_parent_form(parent_text) {
        return None;
    }
    match expand(parent_text, sources).ok()? {
        AliasOutcome::Expanded(path) => parent_location(&path),
        AliasOutcome::NotAlias => None,
    }
}

/// 列挙結果からフォルダー名の一覧を取り出す。
///
/// 列挙には親を指す `..`（と `.`）が混ざるので名前で除く（実機で `C:\Windows\..` が候補に並び、
/// `Tab` で親へ戻る偽の「子フォルダー」になった）。失敗は空一覧として持つ——打っている最中の
/// 入力欄へ割り込むほどの事象ではなく、確定して移動すればそこで通常のエラーとして出る。
pub fn folder_names(result: Result<Vec<FileItem>, AppError>) -> Vec<String> {
    result
        .map(|items| {
            items
                .into_iter()
                .map(|item| item.name)
                .filter(|name| name != "." && name != "..")
                .collect()
        })
        .unwrap_or_default()
}

/// 子フォルダー名を照合して候補の順に並べる（大文字小文字は区別しない）。
///
/// - 打ちかけが空 … 全部。
/// - 1 文字 … 前方一致だけ（1 文字の部分一致はほぼ全件に当たって絞れない）。
/// - 2 文字以上 … 前方一致を先に、続けて部分一致。
///
/// 群の中は名前の大文字小文字を無視した順。`limit` 件で切る。
pub fn rank(names: &[String], partial: &str, limit: usize) -> Vec<String> {
    let needle = partial.to_lowercase();
    let mut prefix = Vec::new();
    let mut inner = Vec::new();
    for name in names {
        let key = name.to_lowercase();
        if key.starts_with(&needle) {
            prefix.push((key, name));
        } else if needle.chars().nth(1).is_some() && key.contains(&needle) {
            inner.push((key, name));
        }
    }
    prefix.sort();
    inner.sort();
    prefix
        .into_iter()
        .chain(inner)
        .take(limit)
        .map(|(_, name)| name.clone())
        .collect()
}

/// 候補の文字列（EDIT へ写る形）。親の綴りへ名前を継ぐ（URL 型の親なら名前を符号化して）。
pub fn candidate_text(parent_text: &str, name: &str) -> String {
    if url_scheme(parent_text.trim_start()).is_some() {
        format!("{parent_text}{}", encode_segment(name))
    } else {
        format!("{parent_text}{name}")
    }
}

/// 候補を確定した後の文字列。末尾へ親と同じ種類の区切りを足し、次の階層の補完へ続ける。
pub fn accept_text(parent_text: &str, name: &str) -> String {
    let sep = parent_text
        .chars()
        .rev()
        .find(|c| matches!(c, '\\' | '/'))
        .unwrap_or('\\');
    format!("{}{sep}", candidate_text(parent_text, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn splits_at_the_last_separator() {
        let cases: &[(&str, Option<(&str, &str)>)] = &[
            (r"C:\Us", Some((r"C:\", "Us"))),
            (r"C:\Users\", Some((r"C:\Users\", ""))),
            ("C:/Users/ko", Some(("C:/Users/", "ko"))),
            (r"\\nas\share\Doc", Some((r"\\nas\share\", "Doc"))),
            ("sftp://h/a/b", Some(("sftp://h/a/", "b"))),
            ("archive://C:/x.zip!/d", Some(("archive://C:/x.zip!/", "d"))),
            // スキームの内側では分けない（ホスト名の入力途中）。
            ("sftp://ho", None),
            ("foo", None),
            ("C:", None),
        ];
        for (input, expected) in cases {
            assert_eq!(split_input(input), *expected, "{input}");
        }
    }

    #[test]
    fn local_parents_must_be_absolute() {
        for ok in [
            r"C:\",
            r"C:\Users\",
            "C:/Users/",
            r"\\nas\share\",
            r"\\nas\share\a\",
        ] {
            assert!(
                matches!(parent_location(ok), Some(VirtualPath::Physical(_))),
                "{ok}"
            );
        }
        for ng in [r"foo\", r"C:foo\", r"\\nas\", r"\Users\", r".\"] {
            assert!(parent_location(ng).is_none(), "{ng}");
        }
    }

    #[test]
    fn path_shaped_connections_are_completable_but_archives_are_not() {
        assert!(matches!(
            parent_location("sftp://user@host/home/"),
            Some(VirtualPath::Sftp { .. })
        ));
        // 書庫は解決が書庫を開く同期処理なので、打鍵を引き金にしない。
        assert!(parent_location("archive://C:/x.zip!/dir/").is_none());
        assert!(parent_location("archive://C:/").is_none());
    }

    /// URL 型の親へ継ぐ名前は、解析（パーセントデコード）を通って同じ名前へ戻る形で継ぐ。
    #[test]
    fn names_under_url_parents_round_trip_through_the_parser() {
        for name in ["a%20b", "My Docs", "x!y", "100%"] {
            let text = accept_text("sftp://user@host/home/", name);
            let VirtualPath::Sftp { path, .. } =
                VirtualPath::from_string(text.trim_end_matches('/'))
            else {
                panic!("{text}");
            };
            assert_eq!(path, format!("/home/{name}"), "{text}");
        }
        // 物理パスは生のまま継ぐ。
        assert_eq!(candidate_text("C:\\", "a%20b"), "C:\\a%20b");
    }

    /// Seafile のルート（ライブラリ一覧）は補完しない。子の表示名（ライブラリ名）を継ぐと
    /// repo_id でない区間になり 404 になる（#2537、PR レビュー P2）。ライブラリ内は補完する。
    #[test]
    fn seafile_completes_inside_a_library_but_not_at_the_library_list() {
        assert!(parent_location("seafile://u@example.com@host:443/").is_none());
        assert!(parent_location("seafilehttp://u@example.com@127.0.0.1:8000/").is_none());
        assert!(matches!(
            parent_location(
                "seafile://u@example.com@host:443/92d6b725-ac7d-4183-ab14-715cd3f882cd/"
            ),
            Some(VirtualPath::Seafile { .. })
        ));
        assert!(matches!(
            parent_location(
                "seafile://u@example.com@host:443/92d6b725-ac7d-4183-ab14-715cd3f882cd/docs/"
            ),
            Some(VirtualPath::Seafile { .. })
        ));
    }

    /// MEGA は**全階層で**補完しない。子の表示名を継ぐと、区間がノードハンドルの境界パスに
    /// ハンドルでない区間を組んでしまう（#2536。Seafile はルート直下だけ）。
    #[test]
    fn mega_never_completes() {
        assert!(parent_location("mega://alice@example.com/").is_none());
        assert!(parent_location("mega://alice@example.com/AbCd1234/").is_none());
        assert!(parent_location("mega://alice@example.com/AbCd1234/EfGh5678/").is_none());
    }

    /// ID ベースのクラウドは名前を継いでもどこも指さない（#1366 と同じ理由）。
    #[test]
    fn id_based_cloud_parent_is_not_completable() {
        assert!(parent_location("gdrive://root/").is_none());
        assert!(parent_location("box://0/").is_none());
        assert!(parent_location("search://x/").is_none());
    }

    #[test]
    fn single_char_is_prefix_only() {
        let got = rank(&names(&["Nodes", "Docs", "data"]), "d", 10);
        assert_eq!(got, names(&["data", "Docs"]));
    }

    #[test]
    fn two_or_more_chars_put_prefix_matches_first() {
        let got = rank(
            &names(&["MyDocs", "Documents", "old-docs", "Other"]),
            "doc",
            10,
        );
        assert_eq!(got, names(&["Documents", "MyDocs", "old-docs"]));
    }

    #[test]
    fn matching_ignores_case() {
        let got = rank(&names(&["WINDOWS", "windows.old"]), "Win", 10);
        assert_eq!(got, names(&["WINDOWS", "windows.old"]));
    }

    #[test]
    fn empty_partial_lists_everything_up_to_the_limit() {
        let all = names(&["b", "A", "c"]);
        assert_eq!(rank(&all, "", 10), names(&["A", "b", "c"]));
        assert_eq!(rank(&all, "", 2), names(&["A", "b"]));
    }

    /// `..` / `.` は除き、失敗（`Err`）は空一覧として持つ。
    #[test]
    fn folder_names_drops_dot_entries_and_errors() {
        let item = |name: &str| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(name),
                crate::domain::FileType::Directory,
                0,
                None,
                0,
            )
        };
        assert_eq!(
            folder_names(Ok(vec![item(".."), item("."), item("System32")])),
            names(&["System32"])
        );
        assert_eq!(
            folder_names(Err(AppError::PermissionDenied("x".into()))),
            Vec::<String>::new()
        );
    }

    #[test]
    fn candidate_and_accept_text_follow_the_typed_parent() {
        assert_eq!(candidate_text(r"C:\", "Users"), r"C:\Users");
        assert_eq!(accept_text(r"C:\", "Users"), r"C:\Users\");
        assert_eq!(accept_text("C:/", "Users"), "C:/Users/");
        assert_eq!(accept_text("sftp://h/a/", "b"), "sftp://h/a/b/");
    }

    /// エイリアスの供給元。`proj` → `C:\p`、ホーム → `C:\Users\u`。ボリュームは列挙させない。
    struct AliasFake;

    impl crate::application::location_alias::AliasSources for AliasFake {
        fn registered(&self) -> Vec<crate::domain::config::RegisteredFolder> {
            let mut folder = crate::domain::config::RegisteredFolder::new(r"C:\p".to_string());
            folder.alias = Some("proj".to_string());
            vec![folder]
        }
        fn builtin(
            &self,
            folder: crate::application::location_alias::BuiltinFolder,
        ) -> Option<String> {
            (folder == crate::application::location_alias::BuiltinFolder::Home)
                .then(|| r"C:\Users\u".to_string())
        }
        fn volumes(&self) -> Vec<crate::application::location_alias::Volume> {
            panic!("打鍵の補完でボリュームを列挙してはいけない")
        }
    }

    /// エイリアスの親（#1461）は展開した先を列挙の親にし、候補は利用者の綴りのまま継ぐ。
    #[test]
    fn alias_parent_resolves_to_the_expanded_location() {
        use std::path::PathBuf;
        let at = |text: &str| resolve_parent(text, &AliasFake).map(|l| l.to_fs_path());
        assert_eq!(at(r"/proj\"), Some(PathBuf::from(r"C:\p")));
        assert_eq!(at("/PROJ/sub/"), Some(PathBuf::from(r"C:\p\sub")));
        assert_eq!(at("~/"), Some(PathBuf::from(r"C:\Users\u")));
        // 通常の親はそのまま。展開できない・ラベル・UNC 風は補完しない。
        assert_eq!(at(r"C:\"), Some(PathBuf::from(r"C:\")));
        for text in [r"/nope\", "/", r"/$USB\", r"//srv\", r"~user\"] {
            assert_eq!(at(text), None, "{text}");
        }
        assert_eq!(candidate_text(r"/proj\", "src"), r"/proj\src");
    }
}
