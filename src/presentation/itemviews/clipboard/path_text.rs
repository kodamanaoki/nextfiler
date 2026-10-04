//! 選択項目を「クリップボードへ載せるテキスト」へ変換する純粋ロジック（#863）。
//!
//! [`PathTextKind`] の 3 種（フルパス / 名前のみ / 親フォルダーのパス）ごとに、選択エントリ群を
//! CRLF 区切りの 1 本の文字列へまとめる。**Win32 API を呼ばない**ため、全 FS バリアントを
//! ユニットテストで検証できる（実際のクリップボード投入は
//! [`set_clipboard_text`](super::set_clipboard_text)）。唯一 API を要する 8.3 短縮名だけは
//! 解決関数を [`PathFormatter`] が外から受け取る（#1413）。`\\?\` 化に使う
//! [`exact_path`](crate::infrastructure::win32_path::exact_path) は純粋な文字列変換なので
//! そのまま呼ぶ。
//!
//! ## 文字列化の方針
//!
//! 「貼り付け先で実際に使えること」を最優先し、FS の種類ごとに表現を変える。
//!
//! | バリアント | 出力 | 主な貼り付け先 |
//! |---|---|---|
//! | ローカル / UNC | ネイティブ物理パス（`C:\dir\a.txt`） | Explorer・コマンドライン |
//! | アーカイブ | `archive:///C:/a.zip!/dir/f.txt` | NextFiler のアドレスバー |
//! | OneDrive / SharePoint / Dropbox | 保持している `https://…`（元々 webUrl） | ブラウザー・アドレスバー |
//! | Google Drive | `https://drive.google.com/open?id=…` | ブラウザー |
//! | Box | `https://app.box.com/{file,folder,web_link}/…` | ブラウザー |
//! | WebDAV | `https://host/path`（`davs://` を素の HTTP(S) URL へ） | ブラウザー |
//! | SFTP / FTP / FTPS | `sftp://user@host:22/path` 等のスキーム URL | NextFiler のアドレスバー |
//!
//! Google Drive と Box は ID から Web URL を**合成**するため、ブラウザーでは開けるが NextFiler の
//! アドレスバーへは貼り戻せない（`https://drive.google.com/open?id=…` → `gdrive://` の復元には
//! API 往復が要る）。逆にアーカイブと SFTP/FTP はブラウザーで開ける形式が存在しないため、
//! アドレスバーへ貼り戻せる正規表現を採る。OneDrive / SharePoint / Dropbox は
//! [`VirtualPath`] が保持している値がそもそも webUrl なので両立する。
//!
//! ## 種別は往復せず、列挙が運んでくる（#1873）
//!
//! Box の一覧には `web_link`（ブックマーク）が並び、その Web URL は `/web_link/{id}` で、
//! `/file/{id}` と取り違えると Box 内の 404 を指す。**ここで API 往復して訊く道は無い**
//! ——`V` 押下から同期で走る UI スレッドの処理なので、複数選択なら 1 件ごとに往復すること
//! になる（実行経路 `browser_url` が 1 往復を払えるのは、利用者が明示的に開いた 1 項目に
//! 対する 1 要求だから）。
//!
//! そこで種別は列挙のときに一緒に運ぶ。`FileItem::subkind`
//! （[`ItemSubkind`]）を [`SelectedEntry`] がそのまま持ち、[`BoxItemKind::from_item`] が
//! URL の経路へ写す。**この射影は [`SelectedEntry::from_file_item`] 1 か所**で、呼び出し側
//! （`file_operation_controller`）が組み立て直さないようにしてある——落とすと壊れるのが
//! 「貼り付けたテキストが 404 を指す」という、テストを持たない側の症状だったため（#1859）。

use crate::application::navigator::row_location_of;
use crate::domain::cloud_web_url::{
    BoxItemKind, box_web_url, google_drive_web_url, webdav_web_url,
};
use crate::domain::file_system::{FileItem, ItemSubkind};
use crate::domain::virtual_path::{VirtualPath, is_pseudo_root_path};
use std::path::{Path, PathBuf};

/// クリップボードへ載せるパステキストの種類（#863）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathTextKind {
    /// 項目自身のフルパス。
    Full,
    /// 項目の名前のみ（拡張子を含む）。
    Name,
    /// 項目が属するフォルダーのパス。
    Parent,
}

/// パス文字列の書式（#1413）。
///
/// [`PathTextKind`] が「**何を**出すか」なのに対し、こちらは「**どう綴るか**」。組み合わせるのは
/// [`PathTextKind::Full`] だけで、名前 / 親フォルダーのパスは常に [`Native`](Self::Native)。
///
/// # 物理パス以外は基底表現のまま
///
/// 区切りの入れ替え・`\\?\`・8.3 は **Windows のローカル / UNC パスにしか意味が無い**。
/// クラウドの Web URL やアーカイブの正規 URL は形式を変えると壊れるだけなので、
/// [`VirtualPath::Physical`] 以外では変換せず基底表現（モジュール冒頭の表）をそのまま出す。
/// 唯一 [`Quoted`](Self::Quoted) だけは全 FS へ効く——空白を含む URL を貼るときにも要るため。
///
/// **行を落とさない**のは意図的で、混在選択（ローカル + クラウド）で「頼んだ形式にできない
/// 項目だけ黙って消える」ほうが害が大きい。件数トーストは常に選択と一致する。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PathFormat {
    /// そのまま（`C:\dir\a.txt`）。既存の「フルパスのコピー」（#863）の綴り。
    #[default]
    Native,
    /// 二重引用符で囲む（`"C:\dir\a.txt"`）。空白を含むパスをコマンドラインへ貼る用。
    ///
    /// 名前に `"` を含む項目（ローカルでは作れないがクラウドでは作れる）でも**エスケープは
    /// しない**。Windows のコマンドライン引数に `"` を含めるエスケープ規則はシェルごとに
    /// 違い、ここで 1 つに決めると別のシェルでは壊れるため。
    Quoted,
    /// 区切りをフォワードスラッシュへ（`C:/dir/a.txt`）。Git Bash・WSL・多くのツールが受ける。
    ForwardSlash,
    /// 区切りを二重バックスラッシュへ（`C:\\dir\\a.txt`）。ソースコード / JSON への埋め込み用。
    DoubleBackslash,
    /// extended-length 形式（`\\?\C:\dir\a.txt` / `\\?\UNC\server\share\a.txt`）。
    /// 変換は [`exact_path`](crate::infrastructure::win32_path::exact_path) が持つ
    /// （二重付与しない・相対は触らない）。
    Extended,
    /// 8.3 短縮形式（`C:\PROGRA~1\a.txt`）。**唯一 Win32 API を要する**形式で、解決は
    /// [`PathFormatter::short_name`] へ注入する。取得できなければその項目は
    /// [`Native`](Self::Native) のまま出し、[`CopiedText::short_name_missing`] で数える。
    Short83,
}

/// 8.3 短縮名の解決関数。実体は
/// [`win32_path::short_path`](crate::infrastructure::win32_path::short_path) で、テストは
/// スタブを渡す。取得できないとき（8.3 生成が無効なボリューム / 実在しないパス）は `None`。
pub type ShortNameResolver = fn(&Path) -> Option<PathBuf>;

/// [`PathFormatter::native`] が持つ解決関数。[`PathFormat::Short83`] 以外からは呼ばれないので
/// 到達しない（到達しても `None` で 8.3 を諦めるだけ）。
fn no_short_name(_: &Path) -> Option<PathBuf> {
    None
}

/// 書式と、その適用に要る外部依存（8.3 の解決）を 1 つにまとめたもの（#1413）。
///
/// 解決関数を [`build_text`] の引数に平置きせず束ねるのは、**8.3 以外の書式では使わない**
/// 引数が常に見えていると、呼び出し側が「何か渡さないといけない」と考えて別の関数を
/// 生やす誘因になるため。[`native`](Self::native) を既定として置き、8.3 を使う経路だけが
/// 解決関数を意識する。
#[derive(Clone, Copy)]
pub struct PathFormatter {
    format: PathFormat,
    short_name: ShortNameResolver,
}

impl PathFormatter {
    /// 変換しない書式（既存経路の既定）。
    pub const fn native() -> Self {
        Self {
            format: PathFormat::Native,
            short_name: no_short_name,
        }
    }

    /// 書式と 8.3 の解決関数を指定する。
    pub const fn new(format: PathFormat, short_name: ShortNameResolver) -> Self {
        Self { format, short_name }
    }

    /// 基底表現 `base`（[`path_text`] の出力）を書式へ写す。
    ///
    /// 戻り値の `bool` は「8.3 を求められたのに取得できなかった」——呼び出し側が数えて
    /// 利用者へ知らせる。物理パス以外で 8.3 を選んだ場合は**偽**（そもそも 8.3 が
    /// 存在し得ない表現なので、取得の失敗として数えると常時警告になる）。
    fn apply(&self, vpath: &VirtualPath, base: String) -> (String, bool) {
        // 引用符だけは表現の種類に依らず効く（空白を含む URL にも要る）。
        if self.format == PathFormat::Quoted {
            return (format!("\"{base}\""), false);
        }
        let VirtualPath::Physical(path) = vpath else {
            return (base, false);
        };
        match self.format {
            // `Quoted` は上で処理済み（網羅のためだけにここへ並ぶ）。
            PathFormat::Native | PathFormat::Quoted => (base, false),
            PathFormat::ForwardSlash => (base.replace('\\', "/"), false),
            PathFormat::DoubleBackslash => (base.replace('\\', "\\\\"), false),
            PathFormat::Extended => (
                crate::infrastructure::win32_path::exact_path(path)
                    .to_string_lossy()
                    .into_owned(),
                false,
            ),
            PathFormat::Short83 => match (self.short_name)(path) {
                Some(short) => (short.to_string_lossy().into_owned(), false),
                None => (base, true),
            },
        }
    }
}

/// 1 選択エントリ。`path` は項目の位置、`name` は一覧に出ている**実名**、`is_dir` は
/// フォルダーか。
///
/// `name` をパスから導かないのは、Google Drive / Box のパス末尾が ID（表示名が空のことがある）
/// で、パス由来だと `0B1x…` のような ID が名前として出てしまうため。`is_dir` と `subkind` は
/// Box の Web URL が種別ごとに別形式（`/file/{id}` / `/folder/{id}` / `/web_link/{id}`）な
/// ことにだけ効く。
pub struct SelectedEntry {
    pub path: VirtualPath,
    pub name: String,
    pub is_dir: bool,
    /// [`FileItem::subkind`] をそのまま。種別を知り得ない選択元（ツリーのノード＝常に
    /// フォルダー）は `None`。
    pub subkind: Option<ItemSubkind>,
}

impl SelectedEntry {
    /// 一覧の選択（[`FileItem`]）を貼り付け用の 1 エントリへ射影する（#1873）。
    ///
    /// **`FileItem` から落として良い情報をここで決める。** 呼び出し側で組み立てると、
    /// 種別を運び忘れても壊れるのは「貼り付けたテキストのリンク先」だけで、コンパイラも
    /// 既存のテストも黙る（#1859 で実際にそうなった）。
    ///
    /// `FileItem::path` は FS **境界パス**（SFTP の `/home/alice/a.txt`、書庫内の `sub/f.txt`）で、
    /// そのスキーム・ホストを持たない。所在は一覧を表示しているカレント `current` から
    /// [`row_location_of`] で組む（`from_string` で読むと `Physical` に化ける, #2434）。
    ///
    /// `is_dir` は [`FileType::is_dir`]——`..`（`FileType::ParentDir`）も真になるが、
    /// 呼び出し側の `get_selected_file_items` が先に除いているので届かない。
    ///
    /// [`FileType::is_dir`]: crate::domain::file_system::FileType::is_dir
    pub fn from_file_item(item: FileItem, current: &VirtualPath) -> Self {
        Self {
            path: row_location_of(current, &item.path),
            name: item.name,
            is_dir: item.file_type.is_dir(),
            subkind: item.subkind,
        }
    }
}

/// クリップボードへ載せる文字列と、実際にコピーした件数。
pub struct CopiedText {
    /// クリップボードへ載せる CRLF 区切りの文字列。
    pub text: String,
    /// コピーした項目数（トーストの表示に使う）。`text` の改行を数え直すと、名前に改行を
    /// 含む項目（クラウド FS では作れてしまう）や空文字の名前で件数が狂うため、行を組み立てた
    /// 時点の数をそのまま持つ。
    pub count: usize,
    /// [`PathFormat::Short83`] を求められたのに短縮名を取得できず、元のパスのまま出した
    /// 項目の数（#1413）。他の書式では常に 0。
    ///
    /// 呼び出し側はこれが 0 でないときだけ別の文言で知らせる。**黙って別の形式を貼るのが
    /// 一番まずい**——利用者は 8.3 のつもりで受け取った文字列を、8.3 でしか通らない場所へ
    /// 貼ろうとする。
    pub short_name_missing: usize,
}

/// 選択エントリ群をクリップボード用の 1 本のテキストにする。
///
/// 区切りは **CRLF**（Windows のテキスト貼り付け先に合わせる）、末尾改行は付けない（引用符の
/// 有無は [`PathFormat`] 次第）。[`PathTextKind::Parent`] は順序を保ったまま重複を除く（同一フォルダー内の複数選択で
/// 同じパスが並ぶのを避ける。`search://` の結果のように複数フォルダーへまたがる選択では
/// 複数行になる）。親を持たない項目（ルート）は行を作らない。
///
/// パスとして出す 2 種（[`PathTextKind::Full`] / [`PathTextKind::Parent`]）は
/// [`is_navigation_pseudo_path`] に当たる項目を飛ばす。名前は表示ラベルとして意味を持つので
/// [`PathTextKind::Name`] は飛ばさない。
///
/// 綴りは `formatter` が決める（#1413）。[`PathTextKind::Name`] は**書式の対象外**——名前は
/// パスではないので、区切りの入れ替えも `\\?\` も 8.3 も意味を持たない。
///
/// 生成できる行が 1 つも無いときは `None`（呼び出し側はクリップボードを触らない）。
pub fn build_text(
    entries: &[SelectedEntry],
    kind: PathTextKind,
    formatter: &PathFormatter,
) -> Option<CopiedText> {
    let mut lines: Vec<String> = Vec::with_capacity(entries.len());
    let mut short_name_missing = 0usize;
    for entry in entries {
        match kind {
            PathTextKind::Full => {
                if !is_navigation_pseudo_path(&entry.path) {
                    let base = path_text(&entry.path, entry.is_dir, entry.subkind);
                    let (text, missing) = formatter.apply(&entry.path, base);
                    short_name_missing += usize::from(missing);
                    lines.push(text);
                }
            }
            PathTextKind::Name => lines.push(entry.name.clone()),
            PathTextKind::Parent => {
                if let Some(parent) = entry.path.parent()
                    && !is_navigation_pseudo_path(&parent)
                {
                    // 親は必ずフォルダー（細分種別も持たない）。
                    let text = path_text(&parent, true, None);
                    if !lines.contains(&text) {
                        lines.push(text);
                    }
                }
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(CopiedText {
        count: lines.len(),
        text: lines.join("\r\n"),
        short_name_missing,
    })
}

/// ツリーのナビゲーション階層専用の疑似パス（`drives://` / `cloud://` / `pinned://` /
/// `onedrive-root://` / `sharepoint-root://` / `sharepoint-site://`）か。
///
/// [`VirtualPath::parent`] が返すのは**ファイルシステム上の親ではなくツリー階層の親**で、
/// `C:\` の親は `drives://`、クラウドのサービスルートの親は `cloud://` になる（#656 のセクション
/// 階層）。これらはセクション見出しであってパスではないため、貼り付けても使えない文字列が
/// クリップボードへ入ってしまう。`V` / `Shift+V` を `Scope::Any` にしてツリー選択も対象にした
/// 結果、ツリーで「ドライブ」等を選ぶだけで到達できるので、パスとして出す経路から除外する。
fn is_navigation_pseudo_path(vpath: &VirtualPath) -> bool {
    matches!(vpath, VirtualPath::Physical(p) if is_pseudo_root_path(p))
}

/// 1 つの [`VirtualPath`] を貼り付け用の文字列にする。`is_dir`（フォルダーか）と `subkind`
/// （細分種別）は Box のみ使用。
///
/// 方針はモジュール冒頭の表を参照。
pub fn path_text(vpath: &VirtualPath, is_dir: bool, subkind: Option<ItemSubkind>) -> String {
    match vpath {
        // ローカル / UNC はネイティブ物理パス。Explorer やコマンドラインへそのまま貼れる形が
        // 圧倒的に多い用途なので、`file:///C:/…` にはしない。ナビゲーション用の疑似パス
        // （`pinned://` 等）はここへ来る前に [`build_text`] が弾く。
        VirtualPath::Physical(p) => p.to_string_lossy().to_string(),
        // アーカイブ内はネイティブ表記（`C:\a.zip\f.txt`）にすると存在しないパスになるため、
        // アドレスバーへ貼り戻せる正規 URL を使う。
        VirtualPath::Archive { .. } => vpath.to_canonical_url(),
        // これらは VirtualPath が保持している値がそもそも webUrl。ブラウザーでもアドレスバーでも
        // そのまま通る。
        VirtualPath::OneDrive { url }
        | VirtualPath::SharePoint { url }
        | VirtualPath::Dropbox { url } => url.clone(),
        VirtualPath::GoogleDrive { segments } => google_drive_web_url(last_segment_id(segments)),
        // 種別ごとに経路が違う（`/file` / `/folder` / `/web_link`）。ブックマークは列挙が
        // 運んできた `subkind` でしか判別できない（#1873）。
        VirtualPath::Box { segments } => box_web_url(
            last_segment_id(segments),
            BoxItemKind::from_item(is_dir, subkind),
        ),
        // WebDAV は中身が素の HTTP(S) なので、ブラウザーで開ける URL へ戻す。
        VirtualPath::WebDav {
            host,
            port,
            path,
            secure,
            ..
        } => webdav_web_url(host, *port, path, *secure),
        // SFTP / FTP / FTPS はブラウザーで開ける形式が無い。人間可読でアドレスバーへ貼り戻せる
        // スキーム URL をそのまま使う。検索ロケーション（`search://`）も同様。
        _ => vpath.address_bar_path(),
    }
}

/// ID チェーン（`(id, 表示名)` の並び）の末尾＝その項目自身の ID。空なら `""`
/// （URL 合成側がサービスごとのルート扱いへ落とす）。
fn last_segment_id(segments: &[(String, String)]) -> &str {
    segments.last().map(|(id, _)| id.as_str()).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(path: &str, name: &str, is_dir: bool) -> SelectedEntry {
        SelectedEntry {
            path: VirtualPath::from_string(path),
            name: name.to_string(),
            is_dir,
            subkind: None,
        }
    }

    fn local(path: &str, name: &str) -> SelectedEntry {
        entry(path, name, false)
    }

    /// 生成テキストだけを見るテスト用ヘルパー（件数は個別に検証する）。
    fn text(entries: &[SelectedEntry], kind: PathTextKind) -> String {
        build_text(entries, kind, &PathFormatter::native())
            .unwrap()
            .text
    }

    /// 細分種別を持たない項目の [`path_text`]。Box 以外の FS は `subkind` を見ないので、
    /// バリアントごとの表現を確かめるテストはこちらを使う（Box の 3 種別は
    /// [`path_text`] を直に呼んで確かめる）。
    fn item_text(vpath: &VirtualPath, is_dir: bool) -> String {
        path_text(vpath, is_dir, None)
    }

    #[test]
    fn local_paths_stay_native() {
        // Explorer / コマンドラインへ貼る用途が主なので `file://` 化しない。
        assert_eq!(
            item_text(
                &VirtualPath::Physical(PathBuf::from("C:\\dir\\a.txt")),
                false
            ),
            "C:\\dir\\a.txt"
        );
        // UNC も物理表記のまま。
        assert_eq!(
            item_text(
                &VirtualPath::Physical(PathBuf::from("\\\\srv\\share\\f.txt")),
                false
            ),
            "\\\\srv\\share\\f.txt"
        );
        // ドライブルートは末尾の `\` を保つ（address_bar_path と違い加工しない）。
        assert_eq!(
            item_text(&VirtualPath::Physical(PathBuf::from("C:\\")), true),
            "C:\\"
        );
    }

    #[test]
    fn archive_uses_canonical_url() {
        // `C:\a.zip\dir\f.txt` は実在しないパスになるため、アドレスバーへ貼り戻せる URL を出す。
        let vp = VirtualPath::from_string("archive:///C:/a.zip!/dir/f.txt");
        assert!(matches!(vp, VirtualPath::Archive { .. }), "前提: {:?}", vp);
        assert_eq!(item_text(&vp, false), "archive:///C:/a.zip!/dir/f.txt");
    }

    #[test]
    fn google_drive_becomes_browser_url() {
        // 末尾セグメントの ID から `open?id=` を作る。ファイル / フォルダーの区別は要らない。
        let vp = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("0B1x".into(), "Docs".into()),
                ("0B2y".into(), "memo.txt".into()),
            ],
        };
        assert_eq!(
            item_text(&vp, false),
            "https://drive.google.com/open?id=0B2y"
        );
        // ルートは ID を持たないのでマイドライブの固定 URL。
        let root = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        assert_eq!(
            item_text(&root, true),
            "https://drive.google.com/drive/my-drive"
        );
    }

    #[test]
    fn box_web_url_distinguishes_file_and_folder() {
        // Box の Web URL はファイルとフォルダーで経路が違うため is_dir で分ける。
        let vp = VirtualPath::Box {
            segments: vec![
                ("0".into(), "Box".into()),
                ("123".into(), "memo.txt".into()),
            ],
        };
        assert_eq!(item_text(&vp, false), "https://app.box.com/file/123");
        assert_eq!(item_text(&vp, true), "https://app.box.com/folder/123");
        // ルート（ID = 0）は is_dir に依らずフォルダー。
        let root = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        assert_eq!(item_text(&root, false), "https://app.box.com/folder/0");
    }

    /// ブックマーク（`web_link`）は 3 つ目の経路（#1873）。実測 2026-08-26（#1859）:
    /// `/file/{web_link の id}` は Box 内の 404 で、`/web_link/{id}` は Box 側が参照先へ
    /// リダイレクトする。
    #[test]
    fn box_bookmark_uses_web_link_route() {
        let vp = VirtualPath::Box {
            segments: vec![
                ("0".into(), "Box".into()),
                ("48284096920".into(), "Folder1 へのリンク".into()),
            ],
        };
        assert_eq!(
            path_text(&vp, false, Some(ItemSubkind::Bookmark)),
            "https://app.box.com/web_link/48284096920"
        );
        // 種別が届かなければ従来どおりファイル URL。**この違いが #1873 の症状そのもの**。
        assert_eq!(
            path_text(&vp, false, None),
            "https://app.box.com/file/48284096920"
        );
    }

    /// 選択行の射影で細分種別が落ちないこと（#1873）。ここが `None` に潰れると、URL の
    /// 綴りだけが静かに 404 へ戻る。
    #[test]
    fn selected_entry_carries_subkind_from_the_listing() {
        use crate::domain::file_system::{FileItem, FileType};

        let item = FileItem::new(
            "Folder1 へのリンク".to_string(),
            PathBuf::from("box://48284096920"),
            FileType::File,
            0,
            None,
            0,
        )
        .with_subkind(Some(ItemSubkind::Bookmark));
        let selected = SelectedEntry::from_file_item(item, &box_root());
        assert_eq!(selected.subkind, Some(ItemSubkind::Bookmark));
        assert!(!selected.is_dir);
        assert_eq!(
            text(&[selected], PathTextKind::Full),
            "https://app.box.com/web_link/48284096920"
        );

        // 通常のファイルは種別を持たないまま（退行の見張り）。
        let plain = FileItem::new(
            "memo.txt".to_string(),
            PathBuf::from("box://123"),
            FileType::File,
            0,
            None,
            0,
        );
        assert_eq!(
            text(
                &[SelectedEntry::from_file_item(plain, &box_root())],
                PathTextKind::Full
            ),
            "https://app.box.com/file/123"
        );
    }

    fn box_root() -> VirtualPath {
        VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        }
    }

    fn row(name: &str, path: &str) -> FileItem {
        use crate::domain::file_system::FileType;
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// 接続型 FS の行は境界パスを持つ。`from_string` で読むと Physical になり、貼り付けた
    /// テキストからスキーム・ホスト・ポートが落ちる（#2434）。
    #[test]
    fn from_file_item_on_sftp_keeps_scheme_host_port() {
        let current = VirtualPath::from_string("sftp://alice@host:22/home/alice");
        let entry = SelectedEntry::from_file_item(row("a.txt", "/home/alice/a.txt"), &current);
        assert_eq!(
            text(std::slice::from_ref(&entry), PathTextKind::Full),
            VirtualPath::from_string("sftp://alice@host:22/home/alice/a.txt").address_bar_path()
        );
        let full = text(std::slice::from_ref(&entry), PathTextKind::Full);
        assert!(full.starts_with("sftp://"), "{full}");
        assert!(full.contains("host"), "{full}");
        // 親フォルダーのコピーも SFTP の URL になる。
        let parent = text(&[entry], PathTextKind::Parent);
        assert!(parent.starts_with("sftp://"), "{parent}");
        assert!(parent.ends_with("/home/alice"), "{parent}");
    }

    #[test]
    fn from_file_item_in_an_archive_becomes_a_canonical_url() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\a.zip"))),
            internal_path: PathBuf::from("sub"),
        };
        let entry = SelectedEntry::from_file_item(row("f.txt", "sub/f.txt"), &current);
        let full = text(&[entry], PathTextKind::Full);
        assert!(full.starts_with("archive://"), "{full}");
        assert!(full.contains("f.txt"), "{full}");
    }

    #[test]
    fn graph_and_dropbox_pass_through_their_web_url() {
        // これらは VirtualPath が保持している値がそのまま webUrl。
        let od = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/u/Documents/r.xlsx".into(),
        };
        assert_eq!(
            item_text(&od, false),
            "https://contoso-my.sharepoint.com/personal/u/Documents/r.xlsx"
        );
        let db = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/work".into(),
        };
        assert_eq!(item_text(&db, true), "https://www.dropbox.com/home/work");
    }

    #[test]
    fn webdav_becomes_plain_http_url() {
        // `davs://` はブラウザーが解釈できないので素の HTTPS へ。ユーザー名は落とす。
        let vp = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 8443,
            user: "alice".into(),
            path: "/dav/f.txt".into(),
            secure: true,
        };
        assert_eq!(item_text(&vp, false), "https://example.com:8443/dav/f.txt");
        // 既定ポートは省く。
        let default_https = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 443,
            user: "alice".into(),
            path: "/dav/f.txt".into(),
            secure: true,
        };
        assert_eq!(
            item_text(&default_https, false),
            "https://example.com/dav/f.txt"
        );
        // 平文は http。
        let plain = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 80,
            user: String::new(),
            path: "/dav/f.txt".into(),
            secure: false,
        };
        assert_eq!(item_text(&plain, false), "http://example.com/dav/f.txt");
        // path はデコード済みなので、URL として壊れないようセグメント単位で再エンコードする。
        let spaced = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 443,
            user: String::new(),
            path: "/dav/my file.txt".into(),
            secure: true,
        };
        assert_eq!(
            item_text(&spaced, false),
            "https://example.com/dav/my%20file.txt"
        );
    }

    #[test]
    fn sftp_keeps_scheme_url() {
        // ブラウザーで開ける形式が無いので、アドレスバーへ貼り戻せるスキーム URL のまま。
        let vp = VirtualPath::Sftp {
            host: "example.com".into(),
            port: 22,
            user: "alice".into(),
            path: "/srv/f.txt".into(),
        };
        assert_eq!(
            item_text(&vp, false),
            "sftp://alice@example.com:22/srv/f.txt"
        );
    }

    #[test]
    fn multiple_entries_join_with_crlf() {
        let entries = vec![
            local("C:\\dir\\a.txt", "a.txt"),
            local("C:\\dir\\b.txt", "b.txt"),
        ];
        assert_eq!(
            text(&entries, PathTextKind::Full),
            "C:\\dir\\a.txt\r\nC:\\dir\\b.txt"
        );
        assert_eq!(text(&entries, PathTextKind::Name), "a.txt\r\nb.txt");
    }

    #[test]
    fn count_is_line_count_not_derived_from_text() {
        // 件数はテキストの改行から数え直さない。クラウド FS では名前に改行を含む項目を作れ、
        // 数え直すと 2 件が 3 件に化ける。
        let entries = vec![
            local("C:\\dir\\a.txt", "a\nb.txt"),
            local("C:\\dir\\c.txt", "c.txt"),
        ];
        assert_eq!(
            build_text(&entries, PathTextKind::Name, &PathFormatter::native())
                .unwrap()
                .count,
            2
        );
        // 空の名前でも 1 件として数える（数え直すと 0 件になる）。
        let empty_name = vec![local("C:\\dir\\a.txt", "")];
        assert_eq!(
            build_text(&empty_name, PathTextKind::Name, &PathFormatter::native())
                .unwrap()
                .count,
            1
        );
        // 親の重複除去後は「行数」＝実際にコピーしたフォルダー数。
        let same_dir = vec![
            local("C:\\dir\\a.txt", "a.txt"),
            local("C:\\dir\\b.txt", "b.txt"),
        ];
        assert_eq!(
            build_text(&same_dir, PathTextKind::Parent, &PathFormatter::native())
                .unwrap()
                .count,
            1
        );
    }

    #[test]
    fn name_uses_real_name_not_path_tail() {
        // Google Drive のパス末尾は ID。一覧に出ている実名を使う。
        let entries = vec![SelectedEntry {
            path: VirtualPath::GoogleDrive {
                segments: vec![
                    ("root".into(), String::new()),
                    ("0B2y".into(), String::new()),
                ],
            },
            name: "memo.txt".into(),
            is_dir: false,
            subkind: None,
        }];
        assert_eq!(text(&entries, PathTextKind::Name), "memo.txt");
    }

    #[test]
    fn parent_dedupes_preserving_order() {
        // 同一フォルダー内の複数選択は 1 行。複数フォルダーにまたがる選択（search:// の結果等）は
        // 出現順で複数行。
        let entries = vec![
            local("C:\\x\\a.txt", "a.txt"),
            local("C:\\y\\b.txt", "b.txt"),
            local("C:\\x\\c.txt", "c.txt"),
        ];
        assert_eq!(text(&entries, PathTextKind::Parent), "C:\\x\r\nC:\\y");
    }

    #[test]
    fn parent_of_google_drive_item_is_parent_folder_url() {
        // 親は必ずフォルダーなので Box のような種別分岐の曖昧さが無い。
        let entries = vec![SelectedEntry {
            path: VirtualPath::GoogleDrive {
                segments: vec![
                    ("root".into(), "Google Drive".into()),
                    ("0B1x".into(), "Docs".into()),
                    ("0B2y".into(), "memo.txt".into()),
                ],
            },
            name: "memo.txt".into(),
            is_dir: false,
            subkind: None,
        }];
        assert_eq!(
            text(&entries, PathTextKind::Parent),
            "https://drive.google.com/open?id=0B1x"
        );
    }

    #[test]
    fn parent_of_drive_root_is_not_copied() {
        // `VirtualPath::parent()` はツリー階層を返すため、`C:\` の親は `drives://`（セクション
        // 見出し）。貼り付け先で使えないので行を作らない。
        let drive_root = vec![SelectedEntry {
            path: VirtualPath::Physical(PathBuf::from("C:\\")),
            name: "C:\\".into(),
            is_dir: true,
            subkind: None,
        }];
        assert!(
            VirtualPath::Physical(PathBuf::from("C:\\"))
                .parent()
                .is_some(),
            "前提: ドライブルートはツリー階層上の親を持つ"
        );
        assert!(build_text(&drive_root, PathTextKind::Parent, &PathFormatter::native()).is_none());
    }

    #[test]
    fn parent_of_cloud_service_root_is_not_copied() {
        // クラウドのサービスルートの親も `cloud://` セクション。
        let gdrive_root = vec![SelectedEntry {
            path: VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            },
            name: "Google Drive".into(),
            is_dir: true,
            subkind: None,
        }];
        assert!(build_text(&gdrive_root, PathTextKind::Parent, &PathFormatter::native()).is_none());

        let box_root = vec![SelectedEntry {
            path: VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            },
            name: "Box".into(),
            is_dir: true,
            subkind: None,
        }];
        assert!(build_text(&box_root, PathTextKind::Parent, &PathFormatter::native()).is_none());

        let dropbox_root = vec![SelectedEntry {
            path: VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".into(),
            },
            name: "Dropbox".into(),
            is_dir: true,
            subkind: None,
        }];
        assert!(
            build_text(
                &dropbox_root,
                PathTextKind::Parent,
                &PathFormatter::native()
            )
            .is_none()
        );
    }

    #[test]
    fn section_pseudo_root_itself_is_not_copied_as_path() {
        // ツリーで「ドライブ」「クラウドドライブ」等のセクションを選んだ場合、その "パス" は
        // 内部トークンなのでフルパスコピーの対象にしない。名前は表示ラベルとして意味を持つので残す。
        for pseudo in ["drives://", "cloud://", "pinned://", "onedrive-root://"] {
            let entries = vec![SelectedEntry {
                path: VirtualPath::Physical(PathBuf::from(pseudo)),
                name: "セクション".into(),
                is_dir: true,
                subkind: None,
            }];
            assert!(
                build_text(&entries, PathTextKind::Full, &PathFormatter::native()).is_none(),
                "{pseudo} がフルパスとしてコピーされている"
            );
            assert_eq!(text(&entries, PathTextKind::Name), "セクション");
        }
    }

    #[test]
    fn pseudo_paths_are_skipped_without_dropping_real_ones() {
        // 疑似パスと実パスが混在する選択では、実パスだけが残る（件数もその数になる）。
        let entries = vec![
            SelectedEntry {
                path: VirtualPath::Physical(PathBuf::from("C:\\")),
                name: "C:\\".into(),
                is_dir: true,
                subkind: None,
            },
            local("C:\\dir\\a.txt", "a.txt"),
        ];
        let copied = build_text(&entries, PathTextKind::Parent, &PathFormatter::native()).unwrap();
        assert_eq!(copied.text, "C:\\dir");
        assert_eq!(copied.count, 1);
    }

    #[test]
    fn empty_selection_yields_none() {
        assert!(build_text(&[], PathTextKind::Full, &PathFormatter::native()).is_none());
        assert!(build_text(&[], PathTextKind::Parent, &PathFormatter::native()).is_none());
    }

    // ===== 書式（#1413）=====

    /// 8.3 が常に引ける世界。短縮名は「セグメントを `~1` へ潰す」だけの見せかけで、
    /// ここで確かめたいのは**解決結果がそのまま出ること**（実際の綴りは Win32 の担当）。
    fn short_ok(path: &Path) -> Option<PathBuf> {
        Some(PathBuf::from(
            path.to_string_lossy().replace("Program Files", "PROGRA~1"),
        ))
    }

    /// 8.3 を引けない世界（生成が無効なボリューム / 実在しないパス）。
    fn short_unavailable(_: &Path) -> Option<PathBuf> {
        None
    }

    thread_local! {
        /// [`short_recording`] が訊かれたパス。`ShortNameResolver` は捕捉を持てない素の関数
        /// ポインターなので、記録はここへ置く（テストは 1 本ずつ別スレッドで走る）。
        static ASKED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// 「誰について訊かれたか」を記録する解決器。物理パス以外へ書式の適用経路が伸びていないかを
    /// **直接**測るために使う。
    fn short_recording(path: &Path) -> Option<PathBuf> {
        ASKED.with(|a| a.borrow_mut().push(path.to_path_buf()));
        None
    }

    fn formatted(entries: &[SelectedEntry], format: PathFormat) -> CopiedText {
        build_text(
            entries,
            PathTextKind::Full,
            &PathFormatter::new(format, short_ok),
        )
        .unwrap()
    }

    fn formatted_text(entries: &[SelectedEntry], format: PathFormat) -> String {
        formatted(entries, format).text
    }

    #[test]
    fn separators_are_rewritten_for_local_and_unc_paths() {
        let entries = [
            local("C:\\dir\\a.txt", "a.txt"),
            local("\\\\server\\share\\b.txt", "b.txt"),
        ];
        assert_eq!(
            formatted_text(&entries, PathFormat::ForwardSlash),
            "C:/dir/a.txt\r\n//server/share/b.txt"
        );
        assert_eq!(
            formatted_text(&entries, PathFormat::DoubleBackslash),
            "C:\\\\dir\\\\a.txt\r\n\\\\\\\\server\\\\share\\\\b.txt"
        );
    }

    #[test]
    fn quoting_wraps_every_representation() {
        // 引用符だけは物理パス以外にも効く（空白を含む URL を貼るときに要る）。
        let entries = [
            local("C:\\Program Files\\a.txt", "a.txt"),
            entry("sftp://user@host:22/srv/b.txt", "b.txt", false),
        ];
        assert_eq!(
            formatted_text(&entries, PathFormat::Quoted),
            "\"C:\\Program Files\\a.txt\"\r\n\"sftp://user@host:22/srv/b.txt\""
        );
    }

    #[test]
    fn extended_form_prefixes_local_and_unc_paths() {
        assert_eq!(
            formatted_text(&[local("C:\\dir\\a.txt", "a.txt")], PathFormat::Extended),
            "\\\\?\\C:\\dir\\a.txt"
        );
        assert_eq!(
            formatted_text(
                &[local("\\\\server\\share\\b.txt", "b.txt")],
                PathFormat::Extended
            ),
            "\\\\?\\UNC\\server\\share\\b.txt"
        );
        // 既に verbatim なパスへ二重に付けない（変換は `exact_path` が持つ）。
        assert_eq!(
            formatted_text(
                &[local("\\\\?\\C:\\dir\\a.txt", "a.txt")],
                PathFormat::Extended
            ),
            "\\\\?\\C:\\dir\\a.txt"
        );
    }

    #[test]
    fn short_form_uses_the_injected_resolver() {
        let copied = formatted(
            &[local("C:\\Program Files\\a.txt", "a.txt")],
            PathFormat::Short83,
        );
        assert_eq!(copied.text, "C:\\PROGRA~1\\a.txt");
        assert_eq!(copied.short_name_missing, 0);
    }

    /// 短縮名を引けなかった項目は**元のパスのまま出し、数える**。
    ///
    /// 行ごと落とすと件数トーストが選択と食い違い、黙って元のパスを出すと利用者は 8.3 の
    /// つもりの文字列を 8.3 でしか通らない場所へ貼る。どちらでもない第 3 の振る舞いとして
    /// 「出すが数える」を選んである。
    #[test]
    fn short_form_falls_back_and_counts_what_it_could_not_resolve() {
        let entries = [
            local("C:\\dir\\a.txt", "a.txt"),
            local("C:\\dir\\b.txt", "b.txt"),
        ];
        let copied = build_text(
            &entries,
            PathTextKind::Full,
            &PathFormatter::new(PathFormat::Short83, short_unavailable),
        )
        .unwrap();
        assert_eq!(copied.text, "C:\\dir\\a.txt\r\nC:\\dir\\b.txt");
        assert_eq!(copied.count, 2);
        assert_eq!(copied.short_name_missing, 2);
    }

    /// 書式の適用経路は**物理パスにしか伸びない**（#1413）。
    ///
    /// # なぜ出力の比較では測れないか
    ///
    /// 素直に「非物理の項目を各書式へ通しても文字列が変わらない」と書くと、**門番を外しても
    /// 緑のまま**になる（実測: `let VirtualPath::Physical(path) = vpath else` を消して
    /// 全項目を物理として扱っても、この形の検査は通った）。非物理の基底表現は URL なので
    /// 置換する `\` を 1 つも含まず、絶対パスでもないため `exact_path` も素通りする——
    /// **変換が噛む材料が無いだけ**で、門番が効いていることの証拠にならない。
    ///
    /// そこで唯一「呼ばれたかどうか」が観測できる 8.3 の解決器で測る。門番を外すと
    /// クラウドやアーカイブの項目についても解決器が訊かれ、この検査が落ちる。
    #[test]
    fn the_format_pipeline_is_never_entered_for_non_physical_paths() {
        ASKED.with(|a| a.borrow_mut().clear());
        let entries = [
            entry("gdrive://folder-id/file-id", "doc", false),
            entry("archive:///C:/a.zip!/dir/f.txt", "f.txt", false),
            entry("sftp://user@host:22/srv/b.txt", "b.txt", false),
            local("C:\\dir\\a.txt", "a.txt"),
        ];
        let copied = build_text(
            &entries,
            PathTextKind::Full,
            &PathFormatter::new(PathFormat::Short83, short_recording),
        )
        .unwrap();

        let asked = ASKED.with(|a| a.borrow().clone());
        assert_eq!(
            asked,
            vec![PathBuf::from("C:\\dir\\a.txt")],
            "解決器へ渡ってよいのは物理パスだけ"
        );
        // 行は落とさない（混在選択で「その形式にできない項目だけ消える」ほうが害が大きい）。
        assert_eq!(copied.count, 4);
        // 8.3 が存在し得ない表現を「取れなかった」と数えると、クラウドを選んでいるだけで
        // 毎回警告トーストが出る。数えるのは物理パスの失敗だけ。
        assert_eq!(copied.short_name_missing, 1);
    }

    /// 非物理の表現は基底表現のまま出る（引用符を除く全書式）。
    ///
    /// 上の検査が「経路に入らない」ことを測るのに対し、こちらは**出てくる文字列**を固定する
    /// 回帰の柵。単独では門番の有無を判別できない（理由は上のとおり）。
    #[test]
    fn non_physical_representations_are_left_alone() {
        let cases = [
            (
                "archive:///C:/a.zip!/dir/f.txt",
                "archive:///C:/a.zip!/dir/f.txt",
            ),
            (
                "sftp://user@host:22/srv/b.txt",
                "sftp://user@host:22/srv/b.txt",
            ),
        ];
        for (input, expected) in cases {
            for format in [
                PathFormat::ForwardSlash,
                PathFormat::DoubleBackslash,
                PathFormat::Extended,
                PathFormat::Short83,
            ] {
                let entries = [entry(input, "f.txt", false)];
                assert_eq!(
                    formatted_text(&entries, format),
                    expected,
                    "{input} を {format:?} で変換してはいけない"
                );
            }
        }
    }

    /// 名前 / 親フォルダーのパスは書式の対象外。
    ///
    /// 名前はパスではないので綴りを替える意味が無く、親フォルダーのパスは書式違いの
    /// コマンドを持たない（書式を渡せる形にはなっているので、無視することを固定する）。
    #[test]
    fn name_and_parent_ignore_the_format() {
        let entries = [local("C:\\dir\\a.txt", "a.txt")];
        let formatter = PathFormatter::new(PathFormat::ForwardSlash, short_ok);
        assert_eq!(
            build_text(&entries, PathTextKind::Name, &formatter)
                .unwrap()
                .text,
            "a.txt"
        );
        assert_eq!(
            build_text(&entries, PathTextKind::Parent, &formatter)
                .unwrap()
                .text,
            "C:\\dir"
        );
    }

    /// 既定の書式は既存の綴りを 1 文字も変えない（#863 の回帰防止）。
    #[test]
    fn the_native_format_matches_the_pre_existing_spelling() {
        let entries = [
            local("C:\\dir\\a.txt", "a.txt"),
            entry("box://12345", "bookmark", false),
        ];
        assert_eq!(
            formatted_text(&entries, PathFormat::Native),
            text(&entries, PathTextKind::Full)
        );
    }
}
