//! ショートカット（`.lnk`）の参照先解決の抽象（#1054）。
//!
//! 解決は `IShellLinkW` + ファイルシステム走査を伴い、応答しないネットワーク共有では長時間
//! ブロックしうる。そのため UI スレッドでは実行せず、[`ShortcutResolver`] を背景ジョブ
//! （`ShortcutResolveJob`）から呼ぶ。実装は infrastructure 層に置く。

use std::path::{Path, PathBuf};

/// `.lnk` の参照先を解決した結果。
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
    /// `.lnk` として読めない、またはシェル名前空間項目を指していてパスが得られない。
    /// 呼び出し側は従来経路（`.lnk` をそのままシェルへ委譲）へフォールバックする。
    Unresolved,
}

/// `.lnk` の参照先解決バックエンド。背景ジョブ（Concurrent レーン）から呼ばれる。
///
/// 実装は COM（アパートメントスレッド）初期化済みのスレッドで動く前提でよい
/// （ジョブ実行スレッドは `ComScope` で初期化済み）。
pub trait ShortcutResolver: Send + Sync {
    fn resolve(&self, lnk_path: &Path) -> ShortcutTarget;
}
