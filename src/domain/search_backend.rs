//! 検索（`search://`）バックエンドのプロバイダーレジストリ（#886）。
//!
//! `search://{base}?q=...` の検索実行を、単一のローカル再帰走査実装
//! （[`SearchFileSystem`](crate::infrastructure::search_filesystem::SearchFileSystem)）へ
//! ハードコードするのをやめ、[`ArchiveProvider`](crate::domain::archive_provider::ArchiveProvider)
//! と同型の「provider 1 つ + レジストリ登録 1 行」で差し替え可能にする。将来の
//! Everything（#651）/ 内容検索（#800）/ クラウド基底検索（#652）は、このトレイトの実装として
//! 差し込む。
//!
//! バックエンドは「対応する基底スキーム」と「対応するクエリ条件」を [`SearchBackendProvider::supports`]
//! で宣言する（能力宣言）。レジストリは登録順の**先頭一致**で最初に対応したバックエンドを選び、
//! どれも対応しなければ呼び出し元が明示エラーにする。既定は現行の再帰走査バックエンドで、
//! 任意の絶対ローカルフォルダーを基底として受ける。

use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use std::sync::Arc;

/// 検索バックエンドのプロバイダー。
///
/// 各バックエンド（再帰走査 / Everything / 内容検索 / クラウド …）がこのトレイトを実装し、
/// 検索スキーム解決のレジストリ（`build_search_backends`）へ登録される。新バックエンドの
/// 追加は実装 1 つ + 登録 1 行で完結する。
///
/// レジストリは**先頭一致**で評価するため、より特殊なバックエンドを前に、汎用の
/// フォールバックを後ろに置く。
pub trait SearchBackendProvider: Send + Sync {
    /// このバックエンドが基底 `base` と条件 `query` の組を扱えるか（能力宣言）。
    ///
    /// 「対応する基底スキーム」（`base` の種別・絶対性）と「対応するクエリ条件」（`query` の
    /// 内容）の双方をここで判定する。真を返した最初のバックエンドが選ばれる。
    ///
    /// **認証状態を見てはならない。** 未ログインのクラウドを「非対応」にすると、どのバックエンドも
    /// 一致しない経路（＝「この場所では検索できません」）へ落ちてしまい、フォルダーを直接開いた
    /// ときの「ログインしてください」と別の説明になる。認証は
    /// [`create`](Self::create) が基底 FS を解決する時点で通常のナビゲーションと同じエラーとして
    /// 現れる。
    fn supports(&self, base: &VirtualPath, query: &SearchQuery) -> bool;

    /// 基底 `base` と条件 `query` に対応する検索結果 `FileSystem` を生成する。
    /// 呼び出し元は [`supports`](Self::supports) が真のときのみ呼ぶ。
    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError>;
}

/// 検索起点 `base` を、その場所を実際に読める [`FileSystem`] へ解決する（#652）。
///
/// ローカル基底のバックエンドは `local_fs` を直接持てば済むが、クラウド基底
/// （Google Drive / OneDrive / SharePoint / Dropbox / Box）の走査には、認証済みトークンを
/// 抱えたそのサービスの FS が要る。生成は遅延・認証依存で、その配線は既に
/// `SchemeProvider` レジストリが持っている。**そこへ戻って解決するための一方向の入口**が
/// このトレイトで、infrastructure 側のバックエンドが application 層の具体レジストリに
/// 依存しないようにする。
///
/// 解決は「まだどこにも居ない時点」の解決と同じ扱い（現在地の文脈は渡さない）。検索起点は
/// 現在地と無関係に URL から復元されるためで、アーカイブ FS の再利用のような文脈依存の
/// 最適化は効かせない。
pub trait SearchBaseResolver: Send + Sync {
    /// `base` の場所を読める `FileSystem` を返す。未ログイン・未設定のクラウドでは、その
    /// フォルダーへ直接ナビゲートしたときと**同じエラー**を返す。
    fn resolve_base(&self, base: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError>;
}
