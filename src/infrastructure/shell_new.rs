//! シェルの「新規作成」テンプレート（`ShellNew`）の列挙と、そこからのファイル生成（#884）。
//!
//! Explorer の「新規作成」サブメニューは、レジストリ `HKCR\<拡張子>\ShellNew`（および
//! `HKCR\<拡張子>\<ProgID>\ShellNew`）に登録された値からテンプレートを組み立てている。値の型は
//! 4 種類あり、本モジュールが扱うのは実体をその場で作れる 3 種類:
//!
//! | 値名 | 意味 |
//! | --- | --- |
//! | `NullFile` | 0 バイトのファイルを作る |
//! | `FileName` | ひな形ファイルをコピーする（`.docx` / `.xlsx` 等） |
//! | `Data` | `REG_BINARY` のバイト列をそのまま書き出す（`.zip` 等） |
//! | `Command` | **対象外**。アプリを起動して作らせる方式（`.contact` 等） |
//! | `Handler` | **対象外**。COM ハンドラーに作らせる方式（`.lnk` / `.library-ms`） |
//!
//! `Command` / `Handler` の 2 つは生成そのものを外へ委ねる方式で、生成物の名前もパスもこちらで
//! 決められない。**同居する `NullFile` を拾って空ファイルを作ってはいけない**——`.lnk` は空だと
//! ただの壊れたショートカット（`.library-ms` は `Config\NoEmptyFile` で明示的に禁じられている）。
//!
//! 列挙は `HKCR` 直下の全キー走査を伴うため [`templates`] がプロセス内で 1 回だけ実行して
//! キャッシュする（右クリックのたびに走らせると数百キーの `RegOpenKeyEx` が UI スレッドに乗る）。
//! セッション中にアプリを新規インストールしても一覧へ反映されないが、Explorer 自身も同種の
//! キャッシュを持つため実用上の差は無い。

use crate::domain::error::AppError;
use crate::infrastructure::registry::{RegKey, enum_subkeys};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;
use windows::core::PCWSTR;

use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};

/// 登録済みテンプレートの一覧（表示名の昇順）。初回呼び出しでレジストリを走査し、以降は
/// キャッシュを返す。
pub fn templates() -> &'static [ShellNewTemplate] {
    static CACHE: OnceLock<Vec<ShellNewTemplate>> = OnceLock::new();
    CACHE.get_or_init(enumerate_templates)
}

/// テンプレートから `dest` を作る。
///
/// **3 種類とも宛先を `create_new` で排他的に確保してから中身を書く**。既存ファイルは上書きしない
/// （呼び出し側が一意名・プレビューで名前を決めてから渡す規約で、こちらは最後の砦）。`FileName` を
/// 「`exists` で確かめてから `std::fs::copy`」にすると、確かめてからコピーするまでに他のプロセスが
/// 作った同名を上書きし、それを自分の生成物として履歴へ載せる（次の Undo がそのファイルをごみ箱へ
/// 送る。PR#2694 レビュー P2）。
///
/// **中身の書き込みに失敗したら、確保した宛先を消してから失敗を返す**。容量不足や SMB の書き込み
/// エラーで空や途中までのファイルが残ると、呼び出し側は失敗としか知らないので履歴に載らず、取り消せ
/// ないまま残る（同 P2）。消すのは `create_new` で自分が作ったファイルだけなので、他人の物は消さない。
///
/// **消せなかったら、そのことを失敗に添えて返す**（[`TemplateCreateError::left_behind`]）。SMB の
/// 切断が書き込みと後始末の両方を落とす、削除だけが拒否される場所で容量不足になる、などで作りかけは
/// 残りうる。呼び出し側はそれを生成物として履歴へ載せる——載せないと変更が履歴から漏れ、全件が
/// この形で失敗したときに次の Undo が 1 つ前の別の操作を取り消す（PR#2694 レビュー P2 の再指摘）。
pub fn create_from_template(
    template: &ShellNewTemplate,
    dest: &Path,
) -> Result<(), TemplateCreateError> {
    match &template.content {
        ShellNewContent::NullFile => create_and_fill(dest, |_| Ok(())),
        ShellNewContent::Data(bytes) => {
            use std::io::Write;
            create_and_fill(dest, |f| f.write_all(bytes))
        }
        ShellNewContent::FileName(src) => {
            // テンプレートの読み取りの拒否を書き込みの拒否と取り違えないよう、宛先を作る前に開く
            // （開けなければ何も作らない）。
            let mut input = std::fs::File::open(src).map_err(|e| TemplateCreateError {
                error: AppError::Io(e),
                left_behind: false,
            })?;
            create_and_fill(dest, |f| std::io::copy(&mut input, f).map(|_| ()))
        }
    }
}

/// [`create_from_template`] の失敗。
#[derive(Debug)]
pub struct TemplateCreateError {
    pub error: AppError,
    /// 作りかけの宛先を消せずに残したか。真なら宛先は実在しうる（自分が `create_new` で作ったもの）
    /// ので、呼び出し側は生成物として履歴へ載せる。
    pub left_behind: bool,
}

impl From<TemplateCreateError> for AppError {
    fn from(e: TemplateCreateError) -> Self {
        e.error
    }
}

/// `dest` を排他的に新規作成し、`fill` で中身を書く。`fill` が失敗したら作ったファイルを消して
/// その失敗を返す（[`create_from_template`] の doc）。
fn create_and_fill(
    dest: &Path,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), TemplateCreateError> {
    create_and_fill_with(dest, fill, |p| std::fs::remove_file(p))
}

/// [`create_and_fill`] の後始末（`remove`）を差し替えられる本体。後始末の失敗はテストで作り
/// にくいので、ここを縫い目にする。
fn create_and_fill_with(
    dest: &Path,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
    remove: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), TemplateCreateError> {
    // 直接の書き込みなので昇格できない。宛先を作る呼び出しのアクセス拒否だけを専用の文言へ写す（#2343）。
    let mut file = std::fs::File::create_new(dest).map_err(|e| TemplateCreateError {
        error: crate::infrastructure::local_filesystem::write_denied::admin_required_or(
            AppError::Io(e),
            dest,
        ),
        left_behind: false,
    })?;
    if let Err(e) = fill(&mut file) {
        drop(file);
        let left_behind = match remove(dest) {
            Ok(()) => false,
            Err(remove_err) => {
                log::warn!(
                    "テンプレートの書き込みに失敗した生成物を消せませんでした: {} ({remove_err})",
                    dest.display()
                );
                true
            }
        };
        return Err(TemplateCreateError {
            error: AppError::Io(e),
            left_behind,
        });
    }
    Ok(())
}

// ============================================================
// レジストリ走査
// ============================================================

/// `HKCR` 直下の拡張子キーを走査してテンプレートを集める。
fn enumerate_templates() -> Vec<ShellNewTemplate> {
    let mut out: Vec<ShellNewTemplate> = Vec::new();
    for ext in enum_subkeys(HKEY_CLASSES_ROOT, "") {
        // 拡張子キーだけが対象（`.txt`）。ProgID キー（`txtfile`）や CLSID は対象外。
        if !ext.starts_with('.') || ext.len() < 2 {
            continue;
        }
        let Some(found) = find_shell_new_content(&ext) else {
            continue;
        };
        out.push(ShellNewTemplate {
            display_name: display_name_for(&ext, &found),
            item_name: item_name_for(&found),
            extension: ext,
            content: found.content,
        });
    }
    // 同じ拡張子が二重に載ることは無い（キー名は一意）。表示名で並べるとメニューが安定する。
    out.sort_by(|a, b| {
        a.display_name
            .cmp(&b.display_name)
            .then_with(|| a.extension.cmp(&b.extension))
    });
    out
}

/// 拡張子キー配下から `ShellNew` の中身を探す。
///
/// 直下（`.txt\ShellNew`）だけでなく **ProgID を挟んだ位置**（`.docx\Word.Document.12\ShellNew`）も
/// 見る。Office 系はこちらにしか登録しないため、直下だけを見ると主要なテンプレートが出ない。
fn find_shell_new_content(ext: &str) -> Option<FoundShellNew> {
    let direct = format!("{ext}\\ShellNew");
    if let Some(content) = read_shell_new_values(&direct) {
        return Some(FoundShellNew {
            content,
            key: direct,
            owner_progid: None,
        });
    }
    enum_subkeys(HKEY_CLASSES_ROOT, ext)
        .into_iter()
        .find_map(|sub| {
            let key = format!("{ext}\\{sub}\\ShellNew");
            read_shell_new_values(&key).map(|content| FoundShellNew {
                content,
                key,
                owner_progid: Some(sub),
            })
        })
}

/// 見つかった `ShellNew` の在り処と中身。表示名の解決に「どのキーだったか」が要るためまとめて返す。
struct FoundShellNew {
    content: ShellNewContent,
    /// 採用した `ShellNew` キーのパス（`MenuText` / `ItemName` を読む先）。
    key: String,
    /// ProgID を挟んだ位置で見つかったときのその ProgID（`.zip\CompressedFolder\ShellNew` の
    /// `CompressedFolder`）。**拡張子の既定 ProgID とは限らない**——`.zip` の既定は第三者アプリに
    /// 奪われていることがあり、そちらの型名を出すとテンプレートの出所と食い違う。
    owner_progid: Option<String>,
}

/// `ShellNew` キーの値を読んで中身を決める。
///
/// `Command` / `Handler` は生成をアプリ・COM ハンドラーに委ねる方式なので、**その ShellNew ごと
/// 対象外**にする（他の値が同居していても採用しない）。実機の `.lnk` / `.library-ms` は
/// `Handler` と `NullFile` を併記しており、後者を拾うと壊れた空ファイルができる。
fn read_shell_new_values(subkey: &str) -> Option<ShellNewContent> {
    let key = RegKey::open(HKEY_CLASSES_ROOT, subkey)?;
    if key.value_exists("Command") || key.value_exists("Handler") {
        return None;
    }
    // 優先順は「実体のあるひな形 > 埋め込みバイト列 > 空ファイル」。複数登録は稀だが、
    // より情報量の多い方を採る。
    if let Some(raw) = key.read_string("FileName")
        && let Some(path) = resolve_template_path(&raw)
    {
        return Some(ShellNewContent::FileName(path));
    }
    if let Some(bytes) = key.read_binary("Data") {
        return Some(ShellNewContent::Data(bytes));
    }
    if key.value_exists("NullFile") {
        return Some(ShellNewContent::NullFile);
    }
    None
}

/// メニューに出す種別名を引く。Explorer と同じ順で候補を辿り、どれも引けなければ拡張子から
/// 組み立てた汎用名（「TXT ファイル」）へ落とす。
///
/// 1. `ShellNew\MenuText` — Explorer がメニューに出す文言そのもの
/// 2. **テンプレートを登録した ProgID** の型名（`.zip\CompressedFolder` → 「圧縮フォルダー」）
/// 3. 拡張子の既定 ProgID の型名 — 直下登録（`.ext\ShellNew`）で 2 が無いときはこちら
///
/// 型名はどちらの ProgID でも `FriendlyTypeName` → キーの既定値の順に見る。前者は
/// `@shell32.dll,-30318` 形式の**間接参照**なので [`resolve_indirect_string`] で実体へ解決する
/// （解決できなければ次の候補へ送る。間接参照のまま画面に出さない）。
///
/// `ShellNew\ItemName` は**ここでは見ない**。あれは生成物の既定名（[`item_name_for`]）で、
/// `.zip` では「新しい圧縮された (ZIP) フォルダー」とメニュー向けでない文言が入る。
fn display_name_for(ext: &str, found: &FoundShellNew) -> String {
    if let Some(name) = RegKey::open(HKEY_CLASSES_ROOT, &found.key)
        .and_then(|k| k.read_string("MenuText"))
        .and_then(|s| resolve_indirect_string(&s))
    {
        return name;
    }
    let default_progid = RegKey::open(HKEY_CLASSES_ROOT, ext).and_then(|k| k.read_string(""));
    let candidates = [found.owner_progid.as_deref(), default_progid.as_deref()];
    for progid in candidates.into_iter().flatten() {
        if let Some(name) = progid_type_name(progid) {
            return name;
        }
    }
    crate::fl!(
        "shellnew-generic-type",
        ext = ext.trim_start_matches('.').to_uppercase()
    )
}

/// ProgID の型名（`FriendlyTypeName` → キーの既定値）。
fn progid_type_name(progid: &str) -> Option<String> {
    let key = RegKey::open(HKEY_CLASSES_ROOT, progid)?;
    key.read_string("FriendlyTypeName")
        .and_then(|s| resolve_indirect_string(&s))
        .or_else(|| {
            key.read_string("")
                .and_then(|s| resolve_indirect_string(&s))
        })
}

/// 生成物の既定名（`ShellNew\ItemName`）を引く。拡張子込みで登録されていることがあるので、
/// 末尾の拡張子は落として「基底名」に揃える（呼び出し側が拡張子を付け直す）。
fn item_name_for(found: &FoundShellNew) -> Option<String> {
    let ext = found.key.split('\\').next().unwrap_or_default();
    let raw = RegKey::open(HKEY_CLASSES_ROOT, &found.key)?.read_string("ItemName")?;
    let stem = strip_trailing_extension(&resolve_indirect_string(&raw)?, ext);
    (!stem.is_empty()).then_some(stem)
}

/// `name` の末尾が `ext` ならそれを落とす（大小無視）。落とさない場合は入力をそのまま返す。
fn strip_trailing_extension(name: &str, ext: &str) -> String {
    // 切る位置は文字境界であることを確かめる（非 ASCII の拡張子でバイト数が食い違うと panic する）。
    match name.len().checked_sub(ext.len()) {
        Some(cut)
            if !ext.is_empty()
                && name.is_char_boundary(cut)
                && name[cut..].eq_ignore_ascii_case(ext) =>
        {
            name[..cut].trim_end().to_string()
        }
        _ => name.to_string(),
    }
}

/// `@<dll>,-<id>` 形式の間接参照を実体の文字列へ解決する。`@` で始まらない値はそのまま返す。
/// 解決できない（リソースが無い・DLL が読めない）場合は `None`——間接参照のまま画面へ出すより、
/// 呼び出し側で次の候補へ送った方がよい。
fn resolve_indirect_string(raw: &str) -> Option<String> {
    use windows::Win32::UI::Shell::SHLoadIndirectString;

    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if !raw.starts_with('@') {
        return Some(raw.to_string());
    }
    let src: Vec<u16> = raw.encode_utf16().chain(std::iter::once(0)).collect();
    // シェルのリソース文字列はメニュー 1 行に収まる長さ。上限を切っても切り詰まるだけで害は無い。
    let mut buf = [0u16; 512];
    unsafe {
        SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut buf, None).ok()?;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// `FileName` の値をひな形ファイルの実パスへ解決する。
///
/// 値は「ファイル名だけ」（`winword.doc`）で登録されるのが通例で、実体は `%SystemRoot%\ShellNew`
/// 配下にある。絶対パスや環境変数入りで登録されている場合もあるため、展開してから判断する。
/// 実在しないひな形は列挙時点で捨てる（メニューに出してから作成で失敗するより良い）。
fn resolve_template_path(raw: &str) -> Option<PathBuf> {
    let expanded = expand_env(raw);
    let candidate = PathBuf::from(&expanded);
    if candidate.is_absolute() {
        return candidate.is_file().then_some(candidate);
    }
    let system_root = std::env::var_os("SystemRoot")?;
    let under_shell_new = PathBuf::from(system_root).join("ShellNew").join(&expanded);
    under_shell_new.is_file().then_some(under_shell_new)
}

/// `%VAR%` を展開する。未定義の変数は `%VAR%` のまま残す（`ExpandEnvironmentStringsW` と同じ規則）。
pub(crate) fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('%') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        // 対になる `%` が無ければ以降は素通し（`50%` のような文字列を壊さない）。
        let Some(close) = after.find('%') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = &after[..close];
        match std::env::var(name) {
            Ok(v) if !name.is_empty() => out.push_str(&v),
            _ => {
                out.push('%');
                out.push_str(name);
                out.push('%');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// テンプレート（`FileName`）が読めないときの失敗は、書き込みのアクセス拒否ではないので
    /// `WriteAccessDenied` に写さず、生の `Io` のまま返ること（#2343）。
    #[test]
    fn unreadable_file_name_template_is_not_write_access_denied() {
        let dir = tempfile::tempdir().unwrap();
        let template = ShellNewTemplate {
            display_name: "t".into(),
            item_name: None,
            extension: ".t".into(),
            content: ShellNewContent::FileName(dir.path().to_path_buf()),
        };
        let dest = dir.path().join("new.t");
        let err = create_from_template(&template, &dest).expect_err(
            "読めないテンプレート（ディレクトリは File::open がアクセス拒否 5 になる）",
        );
        assert!(
            matches!(&err.error, AppError::Io(e) if e.raw_os_error() == Some(5)),
            "{err:?}"
        );
        assert!(!dest.exists());
    }

    /// 実レジストリの列挙が不変条件を満たすこと。件数や特定の拡張子の有無は環境
    /// （インストール済みアプリ）に依存するため主張しない。
    #[test]
    fn enumerated_templates_are_well_formed() {
        for t in templates() {
            assert!(
                t.extension.starts_with('.') && t.extension.len() >= 2,
                "拡張子キーだけを拾う: {:?}",
                t.extension
            );
            assert!(!t.display_name.is_empty(), "種別名が空: {:?}", t.extension);
            if let ShellNewContent::FileName(p) = &t.content {
                assert!(
                    p.is_absolute(),
                    "ひな形は解決済みの絶対パス: {}",
                    p.display()
                );
            }
        }
    }

    /// 生成を外部へ委ねる `Handler` / `Command` 型は列挙に載せないこと。
    ///
    /// `.lnk` と `.library-ms` は Windows 標準の `Handler` 型で、`NullFile` を**併記している**。
    /// 値の有無だけで拾うと「空の壊れたショートカット」を作るテンプレートがメニューに並ぶ
    /// （実機のレジストリで確認した実際の落とし穴）。
    #[test]
    fn handler_backed_extensions_are_excluded() {
        for ext in [".lnk", ".library-ms", ".contact"] {
            assert!(
                !templates().iter().any(|t| t.extension == ext),
                "{ext} は Handler / Command 型なので載せない"
            );
        }
    }

    /// `ItemName` に拡張子が含まれていても基底名へ揃えること（付け直しで二重にならない）。
    #[test]
    fn strip_trailing_extension_trims_only_matching_suffix() {
        let cases = [
            ("新しいフォルダー.zip", ".zip", "新しいフォルダー"),
            ("新しいフォルダー.ZIP", ".zip", "新しいフォルダー"),
            ("新しいフォルダー", ".zip", "新しいフォルダー"),
            ("archive.tar.gz", ".gz", "archive.tar"),
            // 拡張子が空なら何も落とさない。
            ("名前", "", "名前"),
            // 末尾がマルチバイトで、切る位置が文字境界にならない場合も壊れない。
            ("あ", ".z", "あ"),
        ];
        for (name, ext, expected) in cases {
            assert_eq!(
                strip_trailing_extension(name, ext),
                expected,
                "{name} / {ext}"
            );
        }
    }

    /// キャッシュが同じ実体を返すこと（右クリックのたびに走査しない）。
    #[test]
    fn templates_are_cached() {
        assert!(std::ptr::eq(templates(), templates()));
    }

    /// `%VAR%` を含まない文字列はそのまま返り、含む場合は展開される。
    #[test]
    fn expand_env_expands_only_when_needed() {
        assert_eq!(expand_env("winword.doc"), "winword.doc");
        let expanded = expand_env("%SystemRoot%\\ShellNew");
        assert!(
            !expanded.contains('%'),
            "環境変数が展開されていない: {expanded}"
        );
    }

    /// 実在しないひな形は捨てる（メニューに出してから作成で失敗させない）。
    #[test]
    fn resolve_template_path_rejects_missing_file() {
        assert_eq!(resolve_template_path("no-such-template-file.xyz"), None);
        assert_eq!(
            resolve_template_path("C:\\no-such-dir\\no-such-template.xyz"),
            None
        );
    }

    /// 実在する絶対パスはそのまま採る。
    #[test]
    fn resolve_template_path_accepts_existing_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("template.txt");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(
            resolve_template_path(&file.to_string_lossy()),
            Some(file.clone())
        );
    }

    /// 3 種類の中身がそれぞれ意図どおりのファイルを作ること。
    #[test]
    fn create_from_template_writes_expected_content() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"template body").unwrap();

        let cases: Vec<(ShellNewContent, &str, &[u8])> = vec![
            (ShellNewContent::NullFile, "null.txt", b""),
            (ShellNewContent::Data(vec![1, 2, 3]), "data.bin", &[1, 2, 3]),
            (
                ShellNewContent::FileName(src.clone()),
                "copied.txt",
                b"template body",
            ),
        ];
        for (content, name, expected) in cases {
            let t = ShellNewTemplate {
                extension: ".txt".to_string(),
                item_name: None,
                display_name: "T".to_string(),
                content,
            };
            let dest = dir.path().join(name);
            create_from_template(&t, &dest).unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), expected, "{name}");
        }
    }

    /// 既存ファイルは上書きしない（一意名の解決は呼び出し側の責務で、こちらは最後の砦）。
    #[test]
    fn create_from_template_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"new").unwrap();
        let dest = dir.path().join("existing.txt");
        std::fs::write(&dest, b"old").unwrap();

        for content in [
            ShellNewContent::NullFile,
            ShellNewContent::Data(vec![9]),
            ShellNewContent::FileName(src.clone()),
        ] {
            let t = ShellNewTemplate {
                extension: ".txt".to_string(),
                item_name: None,
                display_name: "T".to_string(),
                content,
            };
            assert!(create_from_template(&t, &dest).is_err());
            assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        }
    }

    /// 中身の書き込みに失敗したら、作りかけの宛先を消して失敗を返す（PR#2694 レビュー P2）。
    /// 残すと呼び出し側は失敗としか知らず、履歴に載らない空／途中までのファイルが取り消せずに残る。
    #[test]
    fn create_and_fill_removes_the_file_when_writing_fails() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("partial.bin");
        let result = create_and_fill(&dest, |f| {
            f.write_all(b"half")?;
            Err(std::io::Error::other("disk full"))
        });
        let err = result.expect_err("書き込みの失敗を返すべき");
        assert!(!err.left_behind, "消せたので残していない");
        assert!(!dest.exists(), "書きかけのファイルが残ってはならない");
    }

    /// 後始末の削除まで失敗したら、作りかけを残したことを失敗に添える（呼び出し側が履歴へ載せる。
    /// PR#2694 レビュー P2 の再指摘）。
    #[test]
    fn create_and_fill_reports_a_file_it_could_not_remove() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("stuck.bin");
        let err = create_and_fill_with(
            &dest,
            |f| {
                f.write_all(b"half")?;
                Err(std::io::Error::other("disk full"))
            },
            |_| Err(std::io::Error::other("delete denied")),
        )
        .expect_err("書き込みの失敗を返すべき");
        assert!(err.left_behind, "消せなかったことを返すべき");
        assert!(
            dest.exists(),
            "実際に残っている（だから履歴へ載せる必要がある）"
        );
    }

    /// 宛先が既にあれば `fill` を呼ばずに失敗し、既存を消さない（作っていない物は後始末しない）。
    #[test]
    fn create_and_fill_leaves_an_existing_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("taken.bin");
        std::fs::write(&dest, b"theirs").unwrap();
        let mut called = false;
        let result = create_and_fill(&dest, |_| {
            called = true;
            Err(std::io::Error::other("unreachable"))
        });
        assert!(result.is_err());
        assert!(!called, "既存なら中身を書きに行かない");
        assert_eq!(std::fs::read(&dest).unwrap(), b"theirs");
    }

    /// `FileName` のテンプレートが読めなければ、宛先を作らずに失敗する（空のファイルを残さない）。
    #[test]
    fn unreadable_file_name_template_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let t = ShellNewTemplate {
            extension: ".txt".to_string(),
            item_name: None,
            display_name: "T".to_string(),
            content: ShellNewContent::FileName(dir.path().join("missing.txt")),
        };
        let dest = dir.path().join("out.txt");
        assert!(create_from_template(&t, &dest).is_err());
        assert!(!dest.exists());
    }
}
