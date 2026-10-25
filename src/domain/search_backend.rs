//! 検索（`search://`）バックエンドのプロバイダーレジストリ（#886）。
//!
//! `search://{base}?q=...` の検索実行を、単一のローカル再帰走査実装
//! （[`SearchFileSystem`](crate::infrastructure::search_filesystem::SearchFileSystem)）へ
//! ハードコードするのをやめ、[`ArchiveProvider`](crate::domain::archive_provider::ArchiveProvider)
//! と同型の「provider 1 つ + レジストリ登録 1 行」で差し替え可能にする。クラウド基底検索
//! （#652）・ごみ箱（#1586）・Everything（#651, [`SearchIndex`] を介する）がこの実装として
//! 差し込まれている。内容検索（#800）は別バックエンドではなく既定の走査の追加条件。
//!
//! バックエンドは「対応する基底スキーム」と「対応するクエリ条件」を [`SearchBackendProvider::supports`]
//! で宣言する（能力宣言）。レジストリは登録順の**先頭一致**で最初に対応したバックエンドを選び、
//! どれも対応しなければ呼び出し元が明示エラーにする。既定は現行の再帰走査バックエンドで、
//! 任意の絶対ローカルフォルダーを基底として受ける。

use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::ListingSink;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// 外部の検索索引（Everything, #651）。
///
/// [`SearchableFileSystem`](crate::domain::file_system::SearchableFileSystem) と形は同じ
/// （「引き受けられるか」と「検索して sink へ流す」）だが、**FS ではない**——結果の行は
/// ローカル FS の境界パスであり、開く・消す・コピーはローカル FS へ委譲される。索引は
/// 「どの行が条件に合うか」を速く答えるだけで、行の実体は持たない。
///
/// 判定を 2 段に分けているのは呼ばれるスレッドが違うため。
///
/// - [`supports_query`](Self::supports_query) は**静的**で、外部プロセスに触れない。
///   `SearchBackendProvider::supports`（UI スレッド・レジストリの先頭一致）から呼ぶ。
/// - [`covers`](Self::covers) と [`search`](Self::search) は**外部プロセスと往復する**。
///   列挙ワーカー（`SearchFileSystem::list_directory`）からだけ呼ぶ。Everything の返信は
///   自分のウィンドウへ `WM_COPYDATA` で届くのでメッセージポンプが要り、UI スレッドで回すと
///   無関係なメッセージまで捌くことになる。
pub trait SearchIndex: Send + Sync {
    /// 条件 `query` を索引の構文で**正確に**表せるか（表せない条件は黙って落とさず偽を返す）。
    ///
    /// 偽ならレジストリは次のバックエンド（再帰走査）へ進む。基点は見ない——基点が索引に
    /// 載っているかは外部プロセスに聞かないと分からず、それは [`covers`](Self::covers) の仕事。
    fn supports_query(&self, query: &SearchQuery) -> bool;

    /// いまこの基点 `base`（FS 境界の絶対パス）について索引が答えられるか。
    ///
    /// 外部プロセスが居ない・基点が索引に載っていない（索引対象外のドライブ・ネットワーク
    /// パス）・締切までに返信が無い、のいずれでも偽。呼び出し元はそのまま再帰走査へ落ちる
    /// ——**索引が無いことは結果を変えず、速さだけを変える**。
    ///
    /// `cancel` がセットされたら待たずに偽を返してよい（呼び出し元の走査が直後に
    /// `OperationCancelled` を返す）。外部プロセスへの往復は締切まで数秒かかりうるので、
    /// ここで見ないと取り消しがその間だけ効かない。
    fn covers(&self, base: &Path, cancel: Option<&AtomicBool>) -> bool;

    /// `base` 配下を索引で検索し、一致した行を `sink` へ流す。
    ///
    /// 契約は [`SearchableFileSystem::search`] と同じ: ページごとに push してキャンセルを見る、
    /// 行の `path` はローカル FS へそのまま渡せる絶対パス、`relative_dir` は基点から見た
    /// 所在（起点直下は `None`）。メタデータ条件の最終判定は呼び出し元が行うので、索引で
    /// 絞れるだけ絞ればよい。呼び出し元は [`covers`](Self::covers) が真のときだけ呼ぶ。
    ///
    /// 途中で返信が途絶えたら `Err` を返す。既に流した行があるので、呼び出し元は走査へ
    /// 落とさずエラーとして見せる（落とすと同じ行が二重に出る）。
    ///
    /// [`SearchableFileSystem::search`]: crate::domain::file_system::SearchableFileSystem::search
    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;
}

/// 外部索引（Everything）を使うかどうかの共有スイッチ（#651）。
///
/// [`ExportFormatCell`](crate::domain::google_export::ExportFormatCell) と同じ作り: 起動時と
/// 設定適用時に [`set`](Self::set) で書き、検索 FS が列挙のたびに（`SearchStrategy::Index`）
/// [`is_enabled`](Self::is_enabled) で読む——`EverythingSearchBackend::supports` では読まない
/// （開いたままのタブにもオフ→オンの両方向で効かせるため）。検索バックエンドのレジストリはタブごとに組まれる
/// ので、値でなく**このハンドル**を渡し、設定変更が組み直しなしで全タブに届くようにする。
///
/// [`Clone`] は同じスイッチを指すハンドルの複製で、値の複製ではない。既定は**有効**。
#[derive(Debug, Clone)]
pub struct SearchIndexToggle(Arc<AtomicBool>);

impl Default for SearchIndexToggle {
    fn default() -> Self {
        Self::new(true)
    }
}

impl SearchIndexToggle {
    pub fn new(enabled: bool) -> Self {
        Self(Arc::new(AtomicBool::new(enabled)))
    }

    pub fn is_enabled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// 設定を適用したときに呼ぶ。
    pub fn set(&self, enabled: bool) {
        self.0.store(enabled, Ordering::Relaxed);
    }
}
