//! ショートカット（`.lnk` / `.url`）のリンク先解決の抽象（#1054 / #1055）。
//!
//! 解決は `IShellLinkW` + ファイルシステム走査（`.lnk`）やリンクファイルの読み取り（`.url`）を
//! 伴い、応答しないネットワーク共有では長時間ブロックしうる。そのため UI スレッドでは実行せず、
//! [`ShortcutResolver`] を背景ジョブ（`ShortcutResolveJob`）から呼ぶ。実装は infrastructure 層に置く。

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
    /// 参照先パスは読めたが実体が存在しない（リンク切れ）。`0` は表示用の参照先パス。
    Broken(String),
    /// 参照先が NextFiler でブラウズできる場所（クラウドのフォルダー）。`.url` 由来（#1055）。
    ///
    /// ローカル参照先（`Directory`）と分けるのは、遷移の可否が**設定と認証状態に依存する**ため。
    /// 対象サービスが無効／未ログインなら遷移できないので、呼び出し側がその判定を行ったうえで
    /// 遷移かシェル委譲（＝ブラウザ）かを決める。
    Location(crate::domain::virtual_path::VirtualPath),
    /// 参照先がクラウド上の**ファイル**で、外部で開くための URI が確定した。`.url` 由来（#1063）。
    ///
    /// `uri` はデスクトップ Office の URI（`ms-excel:ofe|u|<url>` 等）かブラウザ URL の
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
    /// リンクファイルとして読めない、またはシェル名前空間項目／一般 Web URL を指していて
    /// ペイン内で開く先が得られない。呼び出し側は従来経路（リンク項目をそのままシェルへ
    /// 委譲）へフォールバックする。
    Unresolved,
}

/// パスが参照先解決の対象となるリンクファイル（`.lnk` / `.url`）か。
///
/// 「開く」時に解決を挟むかを決める [`FileExecuteController`](crate::presentation) 側の判定と、
/// 実際にどう読むかを決める [`ShortcutResolver`] 実装側の振り分けが、同じ拡張子集合を見るための
/// 単一ソース。片方だけに拡張子を足すと、解決ジョブへ投げたのに `Unresolved` しか返らない
/// （＝無駄な往復）か、逆に解決されないまま従来経路へ落ちる。
pub fn is_link_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("url"))
}

/// リンクファイル（`.lnk` / `.url`）の参照先解決バックエンド。背景ジョブ（Concurrent レーン）
/// から呼ばれる。
///
/// 実装は COM（アパートメントスレッド）初期化済みのスレッドで動く前提でよい
/// （ジョブ実行スレッドは `ComScope` で初期化済み）。
pub trait ShortcutResolver: Send + Sync {
    fn resolve(&self, link_path: &Path) -> ShortcutTarget;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解決対象の拡張子は大小を問わない。それ以外は素通しする。
    #[test]
    fn detects_link_files_case_insensitively() {
        assert!(is_link_file(Path::new("C:\\a.lnk")));
        assert!(is_link_file(Path::new("C:\\A.LNK")));
        assert!(is_link_file(Path::new("C:\\a.url")));
        assert!(is_link_file(Path::new("C:\\A.Url")));
        assert!(!is_link_file(Path::new("C:\\a.txt")));
        assert!(!is_link_file(Path::new("C:\\a")));
        // 拡張子ではなく名前に含むだけのものを拾わない。
        assert!(!is_link_file(Path::new("C:\\url")));
        assert!(!is_link_file(Path::new("C:\\a.url.txt")));
    }
}
