//! ショートカット（`.lnk` / `.url`）のリンク先解決の抽象（#1054 / #1055 / #1062）。
//!
//! 解決は `IShellLinkW` + ファイルシステム走査（`.lnk`）やリンクファイルの読み取り（`.url`）を
//! 伴い、応答しないネットワーク共有では長時間ブロックしうる。そのため UI スレッドでは実行せず、
//! [`ShortcutResolver`] を背景ジョブ（`ShortcutResolveJob`）から呼ぶ。実装は infrastructure 層に置く。
//!
//! リンクファイルは**どの FS 上にも置かれうる**（#1062）。ローカル物理パスは
//! [`ShortcutResolver::resolve`] がそのまま読めるが、クラウド／アーカイブ／リモートの実体は
//! シェル API へパスを渡せないため [`ShortcutResolver::resolve_remote`] が担当する。

use crate::domain::file_system::FileSystem;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// リンクファイルの参照先を解決した結果。
///
/// 「開く」の分岐は呼び出し側（`FileExecuteController`）が行う。解決側は判定材料だけを返す。
/// `Unresolved`（＝判定できないので従来どおりシェルへ委ねるべき）と `Broken`（＝参照先は判るが
/// 実体が無い）を明確に分ける。両者を混ぜるとリンク切れをシェルへ渡してしまい、抑止したい
/// 修復ダイアログが出る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutTarget {
    /// 参照先がディレクトリ。ファイラーとしてはペイン内で遷移する対象。
    Directory(PathBuf),
    /// 参照先がファイル。`.lnk` は引数・作業ディレクトリ・表示状態を保持しているため、
    /// 解決後のパスではなく **`.lnk` 自体**をシェルで実行するのが正しい（＝パスは返さない）。
    File,
    /// 参照先がファイルで、**リンクファイル自体はシェルへ渡せない**ため解決後のパスを直接
    /// 実行する（#1062）。クラウド／アーカイブ／リモート上の `.lnk` 専用。
    ///
    /// [`File`](Self::File) と分けるのは、そちらが「`.lnk` 自体を実行する」指示だから。
    /// リモート上の `.lnk` はシェルが開けないパス（`https://…` 等）に置かれており、同じ扱いを
    /// すると無反応になる。`.lnk` が保持する引数・作業ディレクトリ・表示状態は失われるが、
    /// リモートのリンクファイル由来のコマンドラインをそのまま走らせないという意味でもある。
    ///
    /// `.lnk` が保持する参照先は常にローカル物理パス（`C:\…` / UNC）なので、実行は
    /// ペインの FS ではなくローカル FS のシェル経路で行う。
    LocalFile(PathBuf),
    /// 参照先パスは読めたが実体が存在しない（リンク切れ）。`0` は表示用の参照先パス。
    Broken(String),
    /// 参照先が NextFiler でブラウズできる場所（クラウドのフォルダー）。`.url` 由来（#1055）。
    ///
    /// ローカル参照先（`Directory`）と分けるのは、遷移の可否が**設定と認証状態に依存する**ため。
    /// 対象サービスが無効／未ログインなら遷移できないので、呼び出し側がその判定を行ったうえで
    /// 遷移かシェル委譲（＝ブラウザー）かを決める。
    Location(crate::domain::virtual_path::VirtualPath),
    /// 参照先がクラウド上の**ファイル**で、外部で開くための URI が確定した。`.url` 由来（#1063）。
    ///
    /// `uri` はデスクトップ Office の URI（`ms-excel:ofe|u|<url>` 等）かブラウザー URL の
    /// どちらかで、**振り分けは解決側で済んでいる**。個人用 OneDrive の直リンク取得は API 往復を
    /// 伴い UI スレッドで呼べないため、URI の組み立てまで背景ジョブで行う
    /// （[`web_open_uri`](crate::application::web_open::web_open_uri) が唯一の判断箇所）。
    ///
    /// `location` を併せて運ぶのは、呼び出し側が [`Location`](Self::Location) と**同じ条件**
    /// （設定で有効かつログイン済み）で可否を判定するため。無効なサービスはペイン内で開いても
    /// 到達できないので、`.url` だけを特別扱いしない。
    CloudFile {
        location: crate::domain::virtual_path::VirtualPath,
        uri: String,
    },
    /// 参照先が一般 Web URL で、そのままブラウザーへ渡す。リモート FS 上の `.url` 由来（#1062）。
    ///
    /// ローカルの `.url` がこれを持たないのは、[`Unresolved`](Self::Unresolved) から `.url` 自体を
    /// シェルへ渡せば埋め込み URL がブラウザーで開くため。リモートでは `.url` 自体をシェルへ
    /// 渡せず、従来経路が開くのは**リンクファイルその物**（クラウドならその `browser_url()`、
    /// アーカイブなら「開く先が無い」）になってしまうので、解析した URL をここまで運ぶ。
    WebUrl(String),
    /// リンクファイルとして読めない、またはシェル名前空間項目／一般 Web URL を指していて
    /// ペイン内で開く先が得られない。呼び出し側は従来経路（リンク項目をそのままシェルへ
    /// 委譲）へフォールバックする。
    Unresolved,
}

/// リンクファイルの種類（#1054 / #1055）。読み方が根本的に違うので型で分ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// Windows ショートカット（`.lnk`）。`IShellLinkW` で読む。
    Shell,
    /// インターネットショートカット（`.url`）。INI テキストとして読む。
    Internet,
}

impl LinkKind {
    /// 拡張子（ドット無し・小文字）。
    ///
    /// リモートの実体を一時ファイルへ書き出すとき（#1062）の名前もここから採る。表示名や
    /// エントリ名のような**外から来た文字列を使わない**ため、`..\\..\\` のようなパス成分で
    /// 一時ディレクトリの外へ書き出される余地が無い。
    pub fn extension(self) -> &'static str {
        match self {
            Self::Shell => "lnk",
            Self::Internet => "url",
        }
    }

    fn from_extension(ext: &OsStr) -> Option<Self> {
        if ext.eq_ignore_ascii_case("lnk") {
            Some(Self::Shell)
        } else if ext.eq_ignore_ascii_case("url") {
            Some(Self::Internet)
        } else {
            None
        }
    }
}

/// パスの拡張子からリンクファイルの種類を判定する。リンクファイルでなければ `None`。
pub fn link_kind_of_path(path: &Path) -> Option<LinkKind> {
    path.extension().and_then(LinkKind::from_extension)
}

/// 項目が参照先解決の対象となるリンクファイル（`.lnk` / `.url`）かを、**パスと表示名の両方**から
/// 判定する（#1062）。
///
/// 「開く」時に解決を挟むかを決める [`FileExecuteController`](crate::presentation) 側の判定と、
/// 実際にどう読むかを決める [`ShortcutResolver`] 実装側の振り分けが、同じ拡張子集合を見るための
/// 単一ソース。片方だけに拡張子を足すと、解決ジョブへ投げたのに `Unresolved` しか返らない
/// （＝無駄な往復）か、逆に解決されないまま従来経路へ落ちる。ここで判定した [`LinkKind`] は
/// そのまま解決側へ渡し、拡張子を見直させない。
///
/// パスだけでは足りないのは、Google Drive / Box のようにパスが不透明 ID
/// （`gdrive://<id>`）でファイル名を含まない FS があるため。項目の表示名は必ず実名なので、
/// そちらを先に見てからパスへフォールバックする（プレビューの `logical_extension` と同じ順）。
pub fn link_kind(path: &Path, display_name: &str) -> Option<LinkKind> {
    link_kind_of_path(Path::new(display_name)).or_else(|| link_kind_of_path(path))
}

/// リンクファイル（`.lnk` / `.url`）の参照先解決バックエンド。背景ジョブ（Concurrent レーン）
/// から呼ばれる。
///
/// 実装は COM（アパートメントスレッド）初期化済みのスレッドで動く前提でよい
/// （ジョブ実行スレッドは `ComScope` で初期化済み）。
pub trait ShortcutResolver: Send + Sync {
    /// **ローカル物理パス**上のリンクファイルを解決する。シェル API へパスをそのまま渡せる
    /// FS（ローカル／シェル名前空間／検索結果）専用。
    fn resolve(&self, link_path: &Path) -> ShortcutTarget;

    /// **シェルへパスを渡せない FS**（クラウド／WebDAV／FTP／SFTP／アーカイブ）上のリンク
    /// ファイルを解決する（#1062）。
    ///
    /// 実装は `fs.open_read()` で実体を読み、一時ファイルへ書き出してから
    /// [`resolve`](Self::resolve) と同じ解釈にかける。読めない・大きすぎる場合は
    /// [`ShortcutTarget::Unresolved`] を返し、呼び出し側が従来経路（クラウドならブラウザー）へ
    /// フォールバックできるようにする。無反応にはしない。
    ///
    /// `kind` は投入側（`FileExecuteController`）が判定した種類をそのまま受け取る。ここで
    /// 拡張子を見直すと、パスが不透明 ID の FS で判定が食い違う。
    fn resolve_remote(
        &self,
        fs: &dyn FileSystem,
        link_path: &Path,
        kind: LinkKind,
    ) -> ShortcutTarget;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解決対象の拡張子は大小を問わない。それ以外は素通しする。
    #[test]
    fn detects_link_files_case_insensitively() {
        let is_link = |p: &str| link_kind_of_path(Path::new(p)).is_some();
        assert!(is_link("C:\\a.lnk"));
        assert!(is_link("C:\\A.LNK"));
        assert!(is_link("C:\\a.url"));
        assert!(is_link("C:\\A.Url"));
        assert!(!is_link("C:\\a.txt"));
        assert!(!is_link("C:\\a"));
        // 拡張子ではなく名前に含むだけのものを拾わない。
        assert!(!is_link("C:\\url"));
        assert!(!is_link("C:\\a.url.txt"));
    }

    /// 種類は `.lnk` / `.url` で分かれる。読み方が違うので混同すると必ず解決に失敗する。
    #[test]
    fn classifies_link_kind_by_extension() {
        assert_eq!(
            link_kind_of_path(Path::new("C:\\a.lnk")),
            Some(LinkKind::Shell)
        );
        assert_eq!(
            link_kind_of_path(Path::new("C:\\a.URL")),
            Some(LinkKind::Internet)
        );
        assert_eq!(link_kind_of_path(Path::new("C:\\a.txt")), None);
        assert_eq!(LinkKind::Shell.extension(), "lnk");
        assert_eq!(LinkKind::Internet.extension(), "url");
    }

    /// パスが不透明 ID の FS（Google Drive / Box）では**表示名**で判定する（#1062）。
    /// パスだけを見ると `gdrive://<id>` に拡張子が無く、`.lnk` が素通りしてしまう。
    #[test]
    fn classifies_link_kind_by_display_name_for_opaque_paths() {
        assert_eq!(
            link_kind(Path::new("gdrive://abc123"), "folder.lnk"),
            Some(LinkKind::Shell)
        );
        assert_eq!(
            link_kind(Path::new("box://42"), "team.url"),
            Some(LinkKind::Internet)
        );
        assert_eq!(link_kind(Path::new("gdrive://abc123"), "notes.txt"), None);
        // 表示名に拡張子が無ければパスへフォールバックする。
        assert_eq!(
            link_kind(Path::new("C:\\a.lnk"), "a"),
            Some(LinkKind::Shell)
        );
    }
}
