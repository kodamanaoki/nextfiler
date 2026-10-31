use crate::domain::archive_format::{ArchiveFormat, CompressOptions, CompressionLevel};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, CompressibleFileSystem, DeleteOutcome, FileIdentity, FileItem, FileSystem,
    FileType, ListingSink, NameEquivalence, ProgressInfo, RestoreOutcome, ShellActionFileSystem,
    TimestampSupport, TransferDest, TrashRestoreOutcome, TrashedItem, WebOpenableFileSystem,
    WritableFileSystem,
};
use crate::domain::watcher::{DirectoryWatch, FsEvent, WatchableFileSystem};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// [`MockFileSystem::rename_batch_script`] の中身: `(改名できた添字, エラー文言)`。
pub type RenameBatchScript = (Vec<usize>, String);

/// [`MockFileSystem::attribute_errors`] に注入するエラーの作り方（`AppError` は `Clone` でない）。
pub type MakeError = fn() -> AppError;

/// [`MockFileSystem::script_get_item`] の 1 回分（#2362）。
#[derive(Debug, Clone)]
pub enum GetItemStep {
    /// 在る。作成日時をこの値にした項目を返す。
    Created(std::time::SystemTime),
    /// 確かに無い（`PathNotFound`）。
    NotFound,
    /// 照会自体が失敗する（判定不能）。
    Fail(String),
}

pub struct MockFileSystem {
    pub existing_paths: Vec<PathBuf>,
    pub calls: Arc<Mutex<Vec<CallLog>>>,
    pub should_fail: Arc<Mutex<bool>>,
    /// 恒久削除に対応すると宣言するか（#862）。既定は `true`（ローカル FS 相当）。
    /// クラウド相当（ごみ箱送り）の挙動を再現したいテストは `set_permanent_delete_support(false)`。
    pub permanent_delete_supported: Arc<Mutex<bool>>,
    /// `create_file` が排他的な新規作成だと宣言するか（#1391）。既定は `true`（ローカル FS 相当）。
    /// SFTP / クラウド相当（既存を上書きする作成）を再現したいテストは `set_exclusive_create_support(false)`。
    pub exclusive_create_supported: Arc<Mutex<bool>>,
    /// 仮想ごみ箱（#1434）の対象だと宣言するか。既定は `false`（既定実装と同じ）。
    pub virtual_trash_supported: Arc<Mutex<bool>>,
    /// `supports_trash_restore`（#2712）の宣言。既定は `false`（既定実装と同じ）。
    /// `true` のとき `restore_trashed` が [`CallLog::RestoreTrashed`] を記録して成功する。
    pub trash_restore_supported: Arc<Mutex<bool>>,
    /// `restore_trashed` が「ごみ箱にも無い」(`PathNotFound`) と返すパス(#2712)。既定は空＝全件戻る。
    pub trash_restore_gone: Arc<Mutex<Vec<PathBuf>>>,
    /// `restore_trashed` が受け取った `TrashedItem` 列の記録（呼び出し 1 回につき 1 要素。#2713）。
    pub restored_items: Arc<Mutex<Vec<Vec<TrashedItem>>>>,
    /// `item_location`（#2714）の基準。`Some(base)` なら `base.sibling_from_fs_path(path)` を返す。
    /// 既定は `None`（既定実装と同じ）。
    pub item_location_base: Arc<Mutex<Option<crate::domain::virtual_path::VirtualPath>>>,
    /// ごみ箱へ送れないと宣言するパス（#1706）。既定は空＝全部送れる。
    ///
    /// **名前の形から自分で判定させない。** 判定そのものは実 FS
    /// （`LocalFileSystem::can_move_to_trash`）の検査が持っており、モックが同じ規則を
    /// 持つと UI の検査がモックの賢さで緑になる。ここは「この項目は送れない」という
    /// 事実だけをテストが宣言する。
    pub untrashable_paths: Arc<Mutex<Vec<PathBuf>>>,
    /// `try_exists` が `Err(AppError::Io(os error 59))` を返すパス（#2140）。ローカル FS が
    /// NAS の瞬断で「分からない」を返す状態を模す。`exists` は登録が無いので `false`＝本番の
    /// `exists` が `Err` を畳むのと同じ答えになる。
    pub unknown_presence: Arc<Mutex<Vec<PathBuf>>>,
    /// `delete_items` がごみ箱内パスを捕捉して返すか（#563 / #1757）。既定は `false`
    /// ＝捕捉非対応（クラウド相当）で空 Vec を返す。`true` にすると 1 件ごとに
    /// `$Recycle.Bin` 風のパスを作って返し、ローカル FS 相当の「可逆な削除」を模す。
    ///
    /// 捕捉するパスの綴りに意味は無い（呼び出し側は往復させるだけ）。ここで作るのは
    /// **件数と対応関係**だけで、実 FS の捕捉規則はローカル FS 側の検査が持つ。
    pub trash_capture: Arc<Mutex<bool>>,
    pub errors: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// `rename` / `rename_batch` が受け取った `owner`（呼び出しごとに 1 要素、#2346）。
    /// `rename_batch` の既定実装は項目ごとに `rename` を呼ぶので、そちらの分も入る。
    pub rename_owners: Arc<Mutex<Vec<Option<isize>>>>,
    /// `create_file` が受け取った `owner`（呼び出しごとに 1 要素、#2344）。
    pub create_file_owners: Arc<Mutex<Vec<Option<isize>>>>,
    /// 仕込むと `rename_batch` が既定実装の代わりにこの結果を返す（#2346）。
    /// `(改名できた添字, エラー文言)`。ローカル FS の「失敗しても止まらず一部だけ改名」を模す。
    pub rename_batch_script: Arc<Mutex<Option<RenameBatchScript>>>,
    /// `rename_batch` が受け取った `intent`（呼び出しごとに 1 要素、#2366）。
    pub rename_batch_intents: Arc<Mutex<Vec<crate::domain::file_system::RenameIntent>>>,
    /// `set_attributes_masked` が受け取った `(パス, mask)`（呼び出しごとに 1 要素、#1464）。
    /// 値の側は従来どおり [`CallLog::SetAttributes`] に積む——「呼ばれていない」を表明する
    /// 既存のテストが、記録先が変わって素通りにならないため。
    pub attribute_masks: Arc<Mutex<Vec<(PathBuf, u32)>>>,
    /// `set_attributes_masked` を項目別に失敗させる（#2668）。呼び出しの記録の後でその関数の
    /// 結果を `Err` で返す。`should_fail` の全体失敗とは独立。
    pub attribute_errors: Arc<Mutex<HashMap<PathBuf, MakeError>>>,
    /// `update_timestamps` を項目別に失敗させる（#2672）。`attribute_errors` と同じ形で、
    /// 呼び出しの記録の後に `Err` を返す。型を持てるので `Io` の種別などを注入できる。
    pub timestamp_errors: Arc<Mutex<HashMap<PathBuf, MakeError>>>,
    /// `execute`（既定の動作で開く）を項目別に失敗させる（#2904）。`attribute_errors` と同じ形で、
    /// 呼び出しの記録の後に `Err` を返す。型を持てるので、セキュリティ警告のキャンセル
    /// （`OperationCancelled`）と本物の起動失敗（`Io`）を打ち分けられる。
    pub execute_errors: Arc<Mutex<HashMap<PathBuf, MakeError>>>,
    /// `get_item(path)` を失敗させるパス（#1984）。
    ///
    /// [`errors`](Self::errors) と**別の枠**にしてあるのは、あちらを `get_item` にも効かせると
    /// 既存 22 か所の `set_error` 呼び出しの意味が変わるため（多くは書き込み側を失敗させる
    /// 意図で、出所の `get_item` は成功する前提で書かれている）。
    pub get_item_errors: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// `delete_items_permanently(path)` だけを失敗させるパス（#2362）。
    ///
    /// [`errors`](Self::errors) は同じパスの改名にも効くので、「改名はできるが恒久削除は
    /// できない」（作成はできるが削除できない ACL の下で作ったリンク）を表せない。
    pub permanent_delete_errors: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// `get_item(path)` が呼ばれるたびに先頭から 1 つずつ返す結果（#2362）。尽きたら通常の
    /// 振る舞いへ戻る。同じパスの項目が途中で入れ替わる・消える・照会できなくなる、を演じる。
    pub get_item_script: Arc<Mutex<HashMap<PathBuf, std::collections::VecDeque<GetItemStep>>>>,
    /// `list_directory` が**中断トークンを渡されたか**（呼び出しごとに 1 要素、#1984）。
    ///
    /// 渡されたかだけを記録して、モック側では見ない。「トークンを FS まで届けているか」は
    /// 呼び出し側の責任で、**届いた後にどう効かせるかは各 FS の契約**だから
    /// （`local_filesystem::query` は列挙ループの中で見ている）。
    pub list_cancel_supplied: Arc<Mutex<Vec<bool>>>,
    /// `open_read_bounded` が中断トークンを渡されたか（呼び出しごとに 1 要素、#2108）。
    ///
    /// 渡されたかだけを記録して、モック側では見ない。
    pub open_read_bounded_cancel_supplied: Arc<Mutex<Vec<bool>>>,
    /// Pre-populated byte data served by `open_read()`.
    pub read_data: Arc<Mutex<HashMap<PathBuf, Vec<u8>>>>,
    /// `open_read_bounded()` が [`AppError::ArchiveEntryTooLarge`] を返すパス（#1094）。
    ///
    /// 逐次読みできない形式（RAR）は上限を超えるエントリの先頭だけを取り出せず、この型で
    /// 「先頭だけは読めない」と伝える契約。**「読めない」ではない**ので、呼び出し側が
    /// 全体読みへフォールバックするかどうかはここを仕込まないと検証できない。
    pub bounded_too_large: Arc<Mutex<Vec<PathBuf>>>,
    /// `open_read()` が [`AppError::Unsupported`] を返すパス（#1878）。
    ///
    /// 本体バイトを持たない項目——Box の `web_link`（#1864）や Google Drive のネイティブ形式
    /// （#1868）——を模す。`read_data` を仕込まないだけでも `open_read` は失敗するが、それは
    /// 「テストの仕込み漏れ」と区別が付かない。**意図した失敗であること**を綴りで示すために
    /// 別の口にしてある。
    pub open_read_unsupported: Arc<Mutex<Vec<PathBuf>>>,
    /// Byte data written via `open_write()` / `MockWriter::flush()`.
    pub write_data: Arc<Mutex<HashMap<PathBuf, Vec<u8>>>>,
    /// When true, `open_write()` returns a `PermissionDenied` error.
    pub open_write_fail: Arc<Mutex<bool>>,
    /// When true, `begin_write_batch()` fails (#1477).
    pub begin_batch_fail: Arc<Mutex<bool>>,
    /// `begin_write_batch()` / `commit_write_batch()` の呼び出し回数（#1477）。`calls` へ積むと
    /// 呼び出し列を厳密に比べる既存テストが崩れるので別枠。
    pub begin_batch_calls: Arc<Mutex<usize>>,
    pub commit_batch_calls: Arc<Mutex<usize>>,
    /// When true, `commit_write_batch()` fails (#1477).
    pub commit_batch_fail: Arc<Mutex<bool>>,
    /// Custom directory listings returned by `list_directory()`.
    /// When set for a path, the exists() check is bypassed.
    pub directory_listings: Arc<Mutex<HashMap<PathBuf, Vec<FileItem>>>>,
    /// Paths that `get_item()` should report as `FileType::Dir`.
    pub dir_paths: Arc<Mutex<Vec<PathBuf>>>,
    /// `get_item()` が `FileType::Symlink` を返すパス（#2879）。リンクをたどらない FS
    /// （FTP の `stat` は親の LIST から引く）を再現する。
    pub symlink_paths: Arc<Mutex<Vec<PathBuf>>>,
    /// `get_item()` が返す**表示名**の上書き（#1855）。
    ///
    /// 既定は `path.file_name()` だが、それでは**パスの綴りに書けない名前**を持つ FS を模せない
    /// ——Google Drive は項目名に `/` と `\` を許す一方、Windows の `Path` はどちらも区切りとして
    /// 割る。名前とパスが 1 対 1 でない FS（フラット id 系）が出所になる経路は、ここを仕込んで
    /// 初めて再現できる。
    pub item_names: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// `file_identity()` が返す実体の識別子（#1466）。仕込んでいないパスは `None`（クラウド等、
    /// 識別子を取れない FS 相当）。別パスに同じ値を仕込むと「別名」を模せる。
    pub file_identities: Arc<Mutex<HashMap<PathBuf, FileIdentity>>>,
    /// When true, `as_shell_actionable()` returns `Some(self)`（ローカル FS 相当の
    /// ごみ箱能力を持つとみなす）。Undo 基盤（#560）の可逆判定テスト用。
    pub shell_actionable: bool,
    /// When true, ごみ箱の恒久削除（`empty_recycle_bin` / `delete_recycle_bin_items`）が
    /// **実体を 1 件も消さずに `Ok` で返る**（#1765）。実機ではシェルの確認ダイアログを
    /// 「いいえ」で閉じたときがこれで、戻り値からは成功と区別できない。
    pub shell_delete_cancelled: bool,
    /// 0 でなければ `delete_recycle_bin_items` が「**渡した分は消えたが n 件はごみ箱に
    /// 見つからなかった**」を返す（#1765）。実績（消えた分）と `Err` が同時に返る形で、
    /// どちらか一方しか運べない実装だと消えた分が履歴から落ちる（#1764 と同じ失敗）。
    ///
    /// どの項目が見つからなかったかまではモデル化しない（実装は突き合わせで決める）。
    pub shell_delete_missing: usize,
    /// When true, ごみ箱からの復元（`restore_items` / `restore_all_items`）が**実体を 1 件も
    /// 戻さずに `Ok` で返る**（#1784）。実機では空のごみ箱で「すべて元に戻す」を実行した場合と、
    /// 衝突ダイアログを「キャンセル」で閉じた場合がこれで、戻り値からは成功と区別できない。
    pub shell_restore_nothing: bool,
    /// When true, `as_web_openable()` returns `Some(self)`（クラウド相当、#857）。
    /// `document_url()` / `browser_url()` は対応するマップに登録が無ければ
    /// `PathNotFound` を返す。
    ///
    /// 注意: URL を登録して実行経路を通すと、presentation 側は実際に `ShellExecuteW`
    /// を呼ぶ。CI で外部アプリを起動しないよう、分岐の検証は**未登録（＝失敗）**の
    /// まま行うこと。
    pub web_openable: bool,
    /// `as_exportable()` を `Some` にするか（#1874）。
    pub exportable: bool,
    /// 書き出し形式の選択（#1885）。既定は Drive 自身のダウンロード既定（＝#1874 の固定値）。
    pub export_formats: crate::domain::google_export::GoogleExportFormats,
    /// `document_url()` が返す URL。パス→URL（#858）。
    pub document_urls: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// `browser_url()` が返す URL。パス→URL（#858）。
    pub browser_urls: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// フラットID系クラウド(Box/GD)模擬（#774）: `dir` → その直下に存在する名前の集合。
    /// `resolve_existing` がこの集合を名前照合し、一致すれば実 id 相当のパスを返す。合成パスは
    /// 有効な id にならないため、フラットID系では `exists` は（別途登録しない限り）false のまま。
    pub flat_id_children: Arc<Mutex<HashMap<PathBuf, Vec<String>>>>,
    /// `requires_create_before_write()` の戻り値。フラットID系模擬では `true`。
    pub requires_create: bool,
    /// `list_drives()` が返すドライブ一覧。既定は本番ローカル FS と同じ**末尾 `\` 付き**の
    /// 1 台構成（`"C:\"`）。複数台やホットプラグ後の一覧は `with_drives` で差し替える。
    pub drives: Arc<Mutex<Vec<String>>>,
    /// `get_display_name` が返す表示名（パス → 名前）。登録の無いパスはトレイト既定と同じ答え（`file_name()`）。
    /// Shell の表示名（`shell:Desktop` → 「デスクトップ」）を引く経路の結線を見るテストが使う（#2415）。
    pub display_names: HashMap<PathBuf, String>,
    /// `timestamp_change_support()` の戻り値。既定は `None`（非対応）。
    ///
    /// 「更新日時だけ対応」（Google Drive 相当）は `read_timestamps` を持たないため、
    /// ダイアログ初期値も Undo の旧値も `get_item` の `last_modified` だけが供給元になる。
    /// その経路の分岐（#1527）を固定するために差し替えられるようにしてある。
    pub timestamp_support: TimestampSupport,
    /// `get_item()` が返す `last_modified`。既定は `None`（＝更新日時を持たない FS 相当）。
    pub item_last_modified: Option<std::time::SystemTime>,
    /// `supports_attribute_change()` の戻り値。既定は `false`（非対応）。
    pub attribute_change: bool,
    /// `supports_zone_identifier_removal()` の戻り値。既定は `false`（非対応、#1373）。
    pub zone_identifier_removal: bool,
    /// `fetched_copy_zone()` の戻り値。`None`（未設定）なら trait 既定（Internet、#2896）。
    pub fetched_copy_zone: Option<Option<crate::domain::zone_identifier::ZoneId>>,
    /// `as_watchable()` が `Some(self)` を返すか（ローカル FS 相当、#1375）。既定は `false`。
    ///
    /// 既定を偽にしてあるのは、ディレクトリ監視を持つのが本番でもローカル FS だけで、
    /// 監視と無関係なテストの挙動を変えないため。監視の装着そのものを観測したいテストが
    /// [`watchable`](Self::watchable) で開く。
    pub watchable: bool,
    /// `watch()` が受け取った `(パス, デバウンス窓)`（#1375）。
    ///
    /// **監視を張ったかどうかは呼び出し側の状態だけでは分からない**（張らなかったときも
    /// スロットは `None` のまま）ため、装着の有無・回数・渡されたデバウンス窓はここで観測する。
    pub watch_log: Arc<Mutex<Vec<(PathBuf, std::time::Duration)>>>,
    /// `watch_subtree()` が受け取った `(パス, デバウンス窓)`（#2250 M1）。`watch_log` とは別に
    /// 記録することで、テストが「再帰監視が要求されたか」を非再帰と区別して観測できる。
    pub watch_subtree_log: Arc<Mutex<Vec<(PathBuf, std::time::Duration)>>>,
    /// `get_item()` が返す `attributes`。既定は 0。
    ///
    /// ツリー入口の属性変更（#1620）では `FileItem` が無いため、ここが Undo の旧属性の唯一の
    /// 供給元になる。その経路を固定するために差し替えられるようにしてある。
    pub item_attributes: u32,
    /// `copy_items` が受け取った `ConflictResolver` が事前承認済みだったか（#940）。
    ///
    /// 本番のローカル FS はこの宣言で OS の上書き確認 UI を出すかどうかを決める。ここを
    /// 記録しておかないと「同期が承認済みとして転送しているか」をテストで固定できず、
    /// 実機でしか気付けない（承認したはずの上書きで OS ダイアログが出て同期が止まる）。
    pub copy_preapproved: Arc<Mutex<Vec<bool>>>,
    /// `native_move_rewrites_data` の答え（#2621）。既定 `false`（同一ボリュームの付け替え相当）。
    /// 真にするとボリュームをまたぐローカル移動の振る舞い（検証つきならコピー → 照合 → 削除）を測れる。
    pub native_move_rewrites: Arc<Mutex<bool>>,
    /// `copy_items_partial(.., collect_verify_pairs = true)` で、着いたトップレベルの対を
    /// `verify_pairs` へ返すか（#2621）。既定 `false`（控えない FS＝`None`）。ローカル FS の
    /// シェル転送の捕捉を模す。
    pub reports_verify_pairs: Arc<Mutex<bool>>,
    /// `copy_items_partial` が返す運ばれなかった行（#2621）。シェル転送の項目別の結末
    /// （フォルダーの子のスキップ等）を模す。既定は空。
    pub copy_unfinished: Arc<Mutex<Vec<crate::domain::file_system::UnfinishedItem>>>,
    /// `copy_items_partial` が返す着地を差し替える（#2621）。`Some` ならこれを返す——無人
    /// モードが衝突したフォルダーへ降りて、頂点でなく子の着地だけを返す形を模す。
    pub copy_dests_override: Arc<Mutex<Option<Vec<TransferDest>>>>,
    /// `copy_items` / `move_items` が受け取ったリゾルバの**無人モードの方針**
    /// （`ConflictResolver::unattended()`）の列（#2017）。呼び出し 1 回につき 1 つ積む。
    ///
    /// 設定の値でもダイアログの選択でも、ジョブへ届く形はこの 1 つなので、「どちらが勝った
    /// か」はここで測る。`copy_preapproved` と同じく [`CallLog`] へ足さない（既存の突き合わせ
    /// に方針まで主張させない）。
    pub transfer_unattended: Arc<Mutex<Vec<Option<crate::domain::job_ui::UnattendedPolicy>>>>,
    /// `copy_items` / `move_items` が受け取った**宛先で名乗る名前**の列（#1479）。呼び出し
    /// 1 回につき 1 本積む（`None` で呼ばれたら空の列）。
    ///
    /// [`CallLog`] へ足さずに別の口にしてあるのは、`CallLog::CopyItems` を突き合わせている
    /// 既存のテストが**改名を渡していないこと**まで主張してしまわないようにするため——
    /// 集中複写（#1479）と関係の無い経路の期待値を書き換えると、そちらの変異が見えなくなる。
    pub transfer_dest_names: Arc<Mutex<Vec<Vec<Option<String>>>>>,
    /// `copy_items` / `move_items` が実宛先（[`TransferDest`]）を捕捉して返すか（#1645）。
    ///
    /// 既定は `false`（クラウド相当＝捕捉非対応で空 `Vec`）。`true` にするとローカル FS 相当に
    /// なり、src と同数の `TransferDest` を返す。**Undo の可逆判定（`clean`）は件数の一致で
    /// 決まる**ので、捕捉しないままではその判定を検証できない。
    pub capture_transfer_dests: bool,
    /// `remove_empty_dir` を `Err` で拒むパス（#2029）。
    ///
    /// 実 FS では「空でない」が失敗理由だが、モックは `directory_listings` を転送で更新しない
    /// ので、そこから判定させると全部が失敗する。ここは「このフォルダーは空でない」という
    /// 事実だけをテストが宣言する。
    pub nonempty_dirs: Arc<Mutex<Vec<PathBuf>>>,
    /// `duplicate_item` が受け取った `cancellation_token` へ旗を立てるか（#2066）。
    ///
    /// 受け取った旗が本物かを測るためのレバー。`true` にすると `duplicate_item` の呼び出し
    /// 自身が成功しつつ、渡された旗を立てて次の項目の前で止まるかを検証できる。
    pub raise_cancel_on_duplicate: Arc<Mutex<bool>>,
    /// `duplicate_item` が**部分生成物を残して** `OperationCancelled` を返すか（#2066。
    /// PR#2067 レビュー P1 で帰属を FS の戻り値へ移した）。
    ///
    /// 立てると `(Some(合成できない実 id を含むパス), Err(OperationCancelled))` を返す——
    /// 合成パス（`join_child`）では表せない「FS が実際に作った器」を戻り値がそのまま運ぶ形を
    /// 測るためのレバー。ジョブ層が `exists` の前後比較でなく戻り値をそのまま使うことを縛る。
    pub cancel_inside_duplicate_leaving_partial: Arc<Mutex<bool>>,
    /// `supports_link_creation()` の戻り値（#1342）。既定は `true`。
    pub link_creation_supported: Arc<Mutex<bool>>,
    /// `name_equivalence()` が返す値（既定は `IgnoreCase`、#1459 セルフレビュー）。
    ///
    /// 逆ペイン転写（`mark_copy_controller`）のような「両ペインの FS の厳しい方に従う」照合を
    /// 検査するとき、片方のペインだけ [`NameEquivalence::Exact`] を宣言させるために使う。
    pub name_equivalence: Arc<Mutex<NameEquivalence>>,
    /// `filesystem_location()` の戻り値（`from` → `to`、#2299）。既定は空＝全て `None`
    /// （実フォルダーへ解決しない Shell の場所を模す）。`with_filesystem_location` で登録した
    /// パスだけ `Some` を返す。
    pub filesystem_locations: Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
    /// [`FileSystem::namespace_parsing_name`] が返す正規の解析名（#2416）。既定は空
    /// （別名を持たない場所を模す）。`with_namespace_parsing_name` で登録したパスだけ `Some`。
    pub namespace_parsing_names: Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallLog {
    ListDirectory(PathBuf),
    /// 存在確認 1 回。`exists` と `try_exists` の**どちらも**積む（#2138）——「存在を確かめて
    /// いない」を固定するテストが、被テストがどちらの口を引くかに依存しないため。
    Exists(PathBuf),
    SetAttributes(PathBuf, u32),
    /// `WritableFileSystem::remove_zone_identifier`（#1373）。
    RemoveZoneIdentifier(PathBuf),
    /// `(親, 名前)`（#1855）。`CreateFile` と同じ対で記録する——連結した 1 本で持つと、
    /// 名前に区切りを含むときにどちらの綴りだったかがログから消える。
    CreateDir(PathBuf, String),
    CreateFile(PathBuf, String),
    Rename(PathBuf, String),
    /// `WritableFileSystem::rename_without_elevation`（#2347）。[`Rename`](Self::Rename) と分けて
    /// 記録するのは、昇格の UI を出しうる改名を使っていないことをテストで言うため。
    RenameWithoutElevation(PathBuf, String),
    DeleteItems(Vec<PathBuf>),
    /// ごみ箱を経由しない恒久削除（#862）。
    DeleteItemsPermanently(Vec<PathBuf>),
    /// `WritableFileSystem::delete_permanently_without_elevation`（#2368）。
    /// [`DeleteItemsPermanently`](Self::DeleteItemsPermanently) と分けて記録するのは、昇格の
    /// UI を出しうる恒久削除を使っていないことをテストで言うため。
    DeletePermanentlyWithoutElevation(Vec<PathBuf>),
    /// `WritableFileSystem::remove_empty_dir`（#2029）。呼ばれた順が深い順であることを
    /// テストで見る。
    RemoveEmptyDir(PathBuf),
    CopyItems(Vec<PathBuf>, PathBuf),
    MoveItems(Vec<PathBuf>, PathBuf),
    /// `WritableFileSystem::duplicate_item`。`(複製元, 複製先ディレクトリ, 生成する名前)`。
    /// 宛先まで記録する（#2261）のは、項目ごとに違う宛先が実際に FS へ届いたことを見るため。
    DuplicateItem(PathBuf, PathBuf, String),
    /// `WritableFileSystem::create_link`（#1342）。`(宛先ディレクトリ, 名前, リンク先, 種別)`。
    /// **種別まで記録する**のは、`LinkMode` → `LinkKind` の落とし方がジョブを通って FS まで
    /// 届いたことをテストで突き合わせるため。
    CreateLink(PathBuf, String, PathBuf, crate::domain::link::LinkKind),
    UpdateTimestamps(PathBuf),
    /// 圧縮要求（元パス群, 宛先, 形式, パスワード, 圧縮レベル）。**形式・鍵・レベルまで
    /// 記録する**のは、UI で選んだ指定がジョブを通って FS まで届いたことをテストで
    /// 突き合わせるため（#866 / #1650 / #1454）。記録しない引数は取り違えても素通りする。
    CompressItems(
        Vec<PathBuf>,
        PathBuf,
        ArchiveFormat,
        Option<String>,
        CompressionLevel,
    ),
    /// 展開要求（書庫, 展開先, UI で選ばれた指定）。**指定まで記録する**のは
    /// [`CallLog::CompressItems`] と同じ理由——記録しない引数は取り違えても素通りするので、
    /// 「ダイアログのチェックが FS まで届いたか」（#1364）をテストから区別できなくなる。
    ExtractItems(
        PathBuf,
        PathBuf,
        crate::domain::archive_format::ExtractOptions,
    ),
    OpenRead(PathBuf),
    /// `FileSystem::open_read_bounded`（上限付き読み取り、#1091）。上限を検証できるよう
    /// `OpenRead` とは別に記録する（呼び出し側が上限を FS へ渡しているかは、読んだバイト数
    /// だけでは区別できない）。
    OpenReadBounded(PathBuf, u64),
    /// `(宛先, サイズヒント)`。**ヒントまで記録する**のは、これが誤ると宛先のクラウドが
    /// 誤った総量で `Content-Range` を組むため（#1874。変換して書き出す項目では一覧の
    /// `size` が本体バイトの量ではない）。宛先のパスだけでは取り違えを区別できない。
    OpenWrite(PathBuf, Option<u64>),
    /// `ShellActionFileSystem::execute`（実行経路の分岐検証用、#857）。
    Execute(PathBuf),
    /// `ShellActionFileSystem::edit`（`E` の分岐検証用、#1886）。[`CallLog::Execute`] と
    /// **別に記録する**——`E` と `X` はどちらもシェルへ渡すが、対象の FS を決める経路が
    /// 分かれていたのが本 Issue なので、同じ記録に畳むと取り違えが素通りする。
    Edit(PathBuf),
    /// `ShellActionFileSystem::show_properties`（入口ガードの検証用、#1113）。呼び出しは
    /// 戻り値を捨てる（`let _ =`）ので、記録しないと「シェルのプロパティシートを開いたか」を
    /// テストから区別できない。
    ShowProperties(PathBuf),
    /// `ShellActionFileSystem::restore_items`（ごみ箱からの復元、#1326）。
    RestoreItems(Vec<PathBuf>),
    /// `ShellActionFileSystem::restore_all_items`（ごみ箱の全復元、#1326）。パスを取らない
    /// 呼び出しなので、記録しないと「呼ばれたか」をテストから区別できない。
    RestoreAllItems,
    /// `ShellActionFileSystem::empty_recycle_bin`（ごみ箱を空にする、#1326）。
    EmptyRecycleBin,
    /// `ShellActionFileSystem::delete_recycle_bin_items`（ごみ箱の項目の恒久削除、#1600）。
    /// [`CallLog::DeleteItemsPermanently`] とは別物——あちらは `WritableFileSystem` 経由で
    /// ごみ箱を経由せず消す操作で、ごみ箱の中では成立しない（`ShellFileSystem` は
    /// `as_writable()` を持たない）。どちらが呼ばれたかを取り違えないよう別の記録にする。
    RecycleBinDelete(Vec<PathBuf>),
    /// `WritableFileSystem::restore_trashed`（サーバー側ごみ箱の復元、#2712）。`(paths, names)`。
    RestoreTrashed(Vec<PathBuf>, Option<Vec<String>>),
    /// `WebOpenableFileSystem::document_url`（実行経路の分岐検証用、#858）。
    DocumentUrl(PathBuf),
    /// `WebOpenableFileSystem::browser_url`（実行経路の分岐検証用、#858）。
    BrowserUrl(PathBuf),
}

/// 本物の FS と同じく、処理した項目ごとに進捗を 1 回ずつ通知する。
///
/// 進捗を流さないと、進捗をジョブ全体の通し番号へ組み直しているか（#940）のような
/// 「呼び出しの積み重ね方」をテストから確かめられない。件数のみで、バイト量は扱わない。
fn report_item_progress(
    progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    paths: &[PathBuf],
) {
    let Some(progress) = progress else {
        return;
    };
    for (index, path) in paths.iter().enumerate() {
        progress(ProgressInfo {
            total_items: paths.len(),
            processed_items: index + 1,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

/// In-memory writer that accumulates bytes and commits them to `MockFileSystem::write_data`
/// on `flush()`.
struct MockWriter {
    buf: Vec<u8>,
    storage: Arc<Mutex<HashMap<PathBuf, Vec<u8>>>>,
    path: PathBuf,
}

impl std::io::Write for MockWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.storage
            .lock()
            .unwrap()
            .insert(self.path.clone(), self.buf.clone());
        Ok(())
    }
}

impl MockFileSystem {
    /// `rename_batch` が受け取った `intent` の履歴（呼び出し順。#2366）。
    pub fn rename_batch_intents(&self) -> Vec<crate::domain::file_system::RenameIntent> {
        self.rename_batch_intents.lock().unwrap().clone()
    }

    pub fn new(paths: Vec<&str>) -> Self {
        Self {
            existing_paths: paths.iter().map(PathBuf::from).collect(),
            calls: Arc::new(Mutex::new(Vec::new())),
            should_fail: Arc::new(Mutex::new(false)),
            permanent_delete_supported: Arc::new(Mutex::new(true)),
            virtual_trash_supported: Arc::new(Mutex::new(false)),
            trash_restore_supported: Arc::new(Mutex::new(false)),
            trash_restore_gone: Arc::new(Mutex::new(Vec::new())),
            restored_items: Arc::new(Mutex::new(Vec::new())),
            item_location_base: Arc::new(Mutex::new(None)),
            exclusive_create_supported: Arc::new(Mutex::new(true)),
            untrashable_paths: Arc::new(Mutex::new(Vec::new())),
            unknown_presence: Arc::new(Mutex::new(Vec::new())),
            trash_capture: Arc::new(Mutex::new(false)),
            errors: Arc::new(Mutex::new(HashMap::new())),
            rename_owners: Arc::new(Mutex::new(Vec::new())),
            create_file_owners: Arc::new(Mutex::new(Vec::new())),
            rename_batch_script: Arc::new(Mutex::new(None)),
            rename_batch_intents: Arc::new(Mutex::new(Vec::new())),
            attribute_masks: Arc::new(Mutex::new(Vec::new())),
            attribute_errors: Arc::new(Mutex::new(HashMap::new())),
            timestamp_errors: Arc::new(Mutex::new(HashMap::new())),
            execute_errors: Arc::new(Mutex::new(HashMap::new())),
            get_item_errors: Arc::new(Mutex::new(HashMap::new())),
            permanent_delete_errors: Arc::new(Mutex::new(HashMap::new())),
            get_item_script: Arc::new(Mutex::new(HashMap::new())),
            list_cancel_supplied: Arc::new(Mutex::new(Vec::new())),
            open_read_bounded_cancel_supplied: Arc::new(Mutex::new(Vec::new())),
            read_data: Arc::new(Mutex::new(HashMap::new())),
            bounded_too_large: Arc::new(Mutex::new(Vec::new())),
            open_read_unsupported: Arc::new(Mutex::new(Vec::new())),
            write_data: Arc::new(Mutex::new(HashMap::new())),
            open_write_fail: Arc::new(Mutex::new(false)),
            begin_batch_fail: Arc::new(Mutex::new(false)),
            begin_batch_calls: Arc::new(Mutex::new(0)),
            commit_batch_calls: Arc::new(Mutex::new(0)),
            commit_batch_fail: Arc::new(Mutex::new(false)),
            directory_listings: Arc::new(Mutex::new(HashMap::new())),
            dir_paths: Arc::new(Mutex::new(Vec::new())),
            symlink_paths: Arc::new(Mutex::new(Vec::new())),
            item_names: Arc::new(Mutex::new(HashMap::new())),
            file_identities: Arc::new(Mutex::new(HashMap::new())),
            fetched_copy_zone: None,
            shell_actionable: false,
            shell_delete_cancelled: false,
            shell_delete_missing: 0,
            shell_restore_nothing: false,
            web_openable: false,
            exportable: false,
            export_formats: crate::domain::google_export::GoogleExportFormats::default(),
            document_urls: Arc::new(Mutex::new(HashMap::new())),
            browser_urls: Arc::new(Mutex::new(HashMap::new())),
            flat_id_children: Arc::new(Mutex::new(HashMap::new())),
            requires_create: false,
            drives: Arc::new(Mutex::new(vec!["C:\\".to_string()])),
            display_names: HashMap::new(),
            timestamp_support: TimestampSupport::None,
            item_last_modified: None,
            attribute_change: false,
            zone_identifier_removal: false,
            item_attributes: 0,
            watchable: false,
            watch_log: Arc::new(Mutex::new(Vec::new())),
            watch_subtree_log: Arc::new(Mutex::new(Vec::new())),
            copy_preapproved: Arc::new(Mutex::new(Vec::new())),
            native_move_rewrites: Arc::new(Mutex::new(false)),
            reports_verify_pairs: Arc::new(Mutex::new(false)),
            copy_unfinished: Arc::new(Mutex::new(Vec::new())),
            copy_dests_override: Arc::new(Mutex::new(None)),
            transfer_unattended: Arc::new(Mutex::new(Vec::new())),
            transfer_dest_names: Arc::new(Mutex::new(Vec::new())),
            capture_transfer_dests: false,
            nonempty_dirs: Arc::new(Mutex::new(Vec::new())),
            raise_cancel_on_duplicate: Arc::new(Mutex::new(false)),
            cancel_inside_duplicate_leaving_partial: Arc::new(Mutex::new(false)),
            link_creation_supported: Arc::new(Mutex::new(true)),
            name_equivalence: Arc::new(Mutex::new(NameEquivalence::IgnoreCase)),
            filesystem_locations: Arc::new(Mutex::new(HashMap::new())),
            namespace_parsing_names: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// `filesystem_location(from)` が `Some(to)` を返すよう登録する（#2299）。実フォルダーへ
    /// 解決する Shell の場所（`shell:Downloads` 等）を模すためのノブ——登録が無いパスは
    /// `None`（デスクトップのような名前空間のルートを模す既定）のまま。
    pub fn with_filesystem_location(self, from: &str, to: &str) -> Self {
        self.filesystem_locations
            .lock()
            .unwrap()
            .insert(PathBuf::from(from), PathBuf::from(to));
        self
    }

    /// `namespace_parsing_name(from)` が `Some(to)` を返すよう登録する（#2416）。名前空間の
    /// 場所の別名（`shell:RecycleBinFolder` 等）を模すためのノブ。
    pub fn with_namespace_parsing_name(self, from: &str, to: &str) -> Self {
        self.namespace_parsing_names
            .lock()
            .unwrap()
            .insert(PathBuf::from(from), PathBuf::from(to));
        self
    }

    /// [`FileSystem::name_equivalence`] の戻り値を差し替える（#1459 セルフレビュー）。
    pub fn set_name_equivalence(&self, value: NameEquivalence) {
        *self.name_equivalence.lock().unwrap() = value;
    }

    /// このフォルダーは空でない、と `remove_empty_dir` に宣言させる（#2029）。
    pub fn set_nonempty_dir(&self, path: PathBuf) {
        self.nonempty_dirs.lock().unwrap().push(path);
    }

    /// `copy_items` / `move_items` に実宛先を捕捉させる（ローカル FS 相当, #1645）。
    pub fn capture_transfer_dests(mut self) -> Self {
        self.capture_transfer_dests = true;
        self
    }

    /// `timestamp_change_support()` の戻り値を差し替える（#1527）。
    pub fn timestamp_support(mut self, support: TimestampSupport) -> Self {
        self.timestamp_support = support;
        self
    }

    /// `get_item()` が返す `last_modified` を差し替える（#1527）。
    pub fn item_last_modified(mut self, t: std::time::SystemTime) -> Self {
        self.item_last_modified = Some(t);
        self
    }

    /// `supports_attribute_change()` を `true` にする（#1620）。
    pub fn attribute_change(mut self) -> Self {
        self.attribute_change = true;
        self
    }

    /// `fetched_copy_zone()` の戻り値を固定する（#2896）。
    pub fn with_fetched_copy_zone(
        mut self,
        zone: Option<crate::domain::zone_identifier::ZoneId>,
    ) -> Self {
        self.fetched_copy_zone = Some(zone);
        self
    }

    /// `supports_zone_identifier_removal()` を `true` にする（#1373）。
    pub fn zone_identifier_removal(mut self) -> Self {
        self.zone_identifier_removal = true;
        self
    }

    /// `get_item()` が返す `attributes` を差し替える（#1620）。
    pub fn item_attributes(mut self, attributes: u32) -> Self {
        self.item_attributes = attributes;
        self
    }

    /// `list_drives()` が返す一覧を差し替える。値は供給元の実装（`LocalFileSystem`）に
    /// 合わせて `"C:\"` 形式で渡すこと（#972 はこの末尾 `\` の不一致で起きた）。
    pub fn with_drives(self, drives: Vec<&str>) -> Self {
        *self.drives.lock().unwrap() = drives.into_iter().map(String::from).collect();
        self
    }

    /// `get_display_name(path)` が `name` を返すようにする（#2415）。
    pub fn with_display_name(mut self, path: &str, name: &str) -> Self {
        self.display_names
            .insert(PathBuf::from(path), name.to_string());
        self
    }

    /// `as_shell_actionable()` が `Some` を返す（ローカル FS 相当）モックにする。
    pub fn shell_actionable(mut self) -> Self {
        self.shell_actionable = true;
        self
    }

    /// これらのパスの存在確認を「分からない」（#2140）にする。`try_exists` が
    /// `Err(AppError::Io(os error 59))` を返すようになる。NAS の瞬断を模すためのノブ。
    pub fn presence_unknown(self, paths: Vec<&str>) -> Self {
        *self.unknown_presence.lock().unwrap() = paths.iter().map(PathBuf::from).collect();
        self
    }

    /// ごみ箱の恒久削除が**キャンセルされた**（`Ok` だが実体は 1 件も消えていない）モックに
    /// する（#1765）。シェルの確認ダイアログを「いいえ」で閉じた状態に相当する。
    pub fn shell_delete_cancelled(mut self) -> Self {
        self.shell_delete_cancelled = true;
        self
    }

    /// ごみ箱の恒久削除が**部分的に失敗する**（消えた分はあるが `n` 件はごみ箱に見つからず
    /// `Err` も返る）モックにする（#1765）。
    pub fn shell_delete_missing(mut self, count: usize) -> Self {
        self.shell_delete_missing = count;
        self
    }

    /// ごみ箱からの復元が**1 件も戻さない**（`Ok` だが実績は空）モックにする（#1784）。
    /// 空のごみ箱で「すべて元に戻す」を実行した状態に相当する。
    pub fn shell_restore_nothing(mut self) -> Self {
        self.shell_restore_nothing = true;
        self
    }

    /// 復元の実績（#1784）。選択復元も全復元も同じノブで決める——どちらも「1 件でも戻ったか」
    /// しか返さないので、経路ごとに別の規則を持たせる理由がない。
    fn restore_outcome(&self) -> RestoreOutcome {
        if self.shell_restore_nothing {
            RestoreOutcome::none()
        } else {
            RestoreOutcome::restored()
        }
    }

    /// `as_watchable()` が `Some` を返す（ローカル FS 相当）モックにする（#1375）。
    /// 実際の監視は張らず、要求を [`watch_log`](Self::watch_log) へ記録するだけ。
    pub fn watchable(mut self) -> Self {
        self.watchable = true;
        self
    }

    /// これまでに要求された監視の `(パス, デバウンス窓)`（#1375）。
    pub fn watch_requests(&self) -> Vec<(PathBuf, std::time::Duration)> {
        self.watch_log.lock().unwrap().clone()
    }

    /// これまでに要求された**再帰**監視の `(パス, デバウンス窓)`（#2250 M1）。
    pub fn watch_subtree_requests(&self) -> Vec<(PathBuf, std::time::Duration)> {
        self.watch_subtree_log.lock().unwrap().clone()
    }

    /// `as_web_openable()` が `Some` を返す（クラウド相当）モックにする（#857）。
    /// URL は既定で未登録＝`document_url()` / `browser_url()` は失敗するため、
    /// 実行経路が外部アプリを起動しないまま分岐だけを検証できる。
    pub fn web_openable(mut self) -> Self {
        self.web_openable = true;
        self
    }

    /// `as_exportable()` が `Some` を返す（Google Drive 相当）モックにする（#1874）。
    ///
    /// 変換するかは項目ごとに `subkind` が決める——`Some` を返すこと自体は「必ず変換する」
    /// ではない。名前の作り方は実装と同じ単一ソース（`GoogleNativeKind::plan`）を通す。
    pub fn exportable(mut self) -> Self {
        self.exportable = true;
        self
    }

    /// 書き出し形式の選択を差し替える（#1885）。`exportable()` と併せて使う。
    ///
    /// 実装（`GoogleDriveProvider`）が `ExportFormatCell` から読むのと同じ値をここに置くので、
    /// 「設定を変えたときに宛先の名前がどう変わるか」を FS 越しに測れる。
    pub fn with_export_formats(
        mut self,
        formats: crate::domain::google_export::GoogleExportFormats,
    ) -> Self {
        self.export_formats = formats;
        self
    }

    /// フラットID系クラウド(Box/GD)を模擬する（#774）。`dir` 直下に `names` が存在するとみなし、
    /// `resolve_existing` で名前照合・`requires_create_before_write()` を `true` にする。
    /// `exists()` は（フラット id では合成パスを引けないため）別途登録しない限り false のまま。
    pub fn with_flat_id_children(self, dir: &str, names: Vec<&str>) -> Self {
        self.flat_id_children.lock().unwrap().insert(
            PathBuf::from(dir),
            names.into_iter().map(String::from).collect(),
        );
        Self {
            requires_create: true,
            ..self
        }
    }

    pub fn get_calls(&self) -> Vec<CallLog> {
        self.calls.lock().unwrap().clone()
    }

    /// 存在確認を [`CallLog::Exists`] として 1 回積む（`exists` / `try_exists` 共通）。
    fn record_exists(&self, path: &Path) {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Exists(path.to_path_buf()));
    }

    /// 登録済みパスか（ルート相当の空パス・`.` は常に在る）。記録はしない。
    fn presence_of(&self, path: &Path) -> bool {
        let p = path.to_path_buf();
        let normalized_p = crate::domain::virtual_path::normalize_path_buf(&p);
        self.existing_paths.contains(&normalized_p)
            || p.as_os_str().is_empty()
            || p == Path::new(".")
    }

    pub fn set_should_fail(&self, fail: bool) {
        *self.should_fail.lock().unwrap() = fail;
    }

    /// `duplicate_item` へ渡された `cancellation_token` を立てさせる（#2066）。
    pub fn set_raise_cancel_on_duplicate(&self, v: bool) {
        *self.raise_cancel_on_duplicate.lock().unwrap() = v;
    }

    /// `duplicate_item` に「宛先を途中まで作ってから中止」を演じさせる（#2066）。
    pub fn set_cancel_inside_duplicate_leaving_partial(&self, v: bool) {
        *self.cancel_inside_duplicate_leaving_partial.lock().unwrap() = v;
    }

    /// 恒久削除の対応可否を切り替える（#862）。
    pub fn set_permanent_delete_support(&self, supported: bool) {
        *self.permanent_delete_supported.lock().unwrap() = supported;
    }

    /// 仮想ごみ箱（#1434）の対象かを切り替える。
    pub fn set_virtual_trash_support(&self, supported: bool) {
        *self.virtual_trash_supported.lock().unwrap() = supported;
    }

    /// `restore_trashed` が「ごみ箱にも無い」と返す項目を設定する（#2712）。
    pub fn set_trash_restore_gone(&self, paths: Vec<PathBuf>) {
        *self.trash_restore_gone.lock().unwrap() = paths;
    }

    /// サーバー側ごみ箱の復元（#2712）に対応すると宣言するかを切り替える。
    pub fn set_trash_restore_support(&self, supported: bool) {
        *self.trash_restore_supported.lock().unwrap() = supported;
    }

    /// `item_location`（#2714）が返す場所の基準を設定する。`base` の identity に境界パスを載せる。
    pub fn set_item_location_base(&self, base: Option<crate::domain::virtual_path::VirtualPath>) {
        *self.item_location_base.lock().unwrap() = base;
    }

    /// 排他的な新規作成の対応可否を切り替える（#1391）。
    pub fn set_exclusive_create_support(&self, supported: bool) {
        *self.exclusive_create_supported.lock().unwrap() = supported;
    }

    /// この項目はごみ箱へ送れない、と宣言する（#1706）。
    pub fn set_untrashable(&self, path: PathBuf) {
        self.untrashable_paths.lock().unwrap().push(path);
    }

    /// `delete_items` にごみ箱内パスを捕捉させる（#563 / #1757）。ローカル FS 相当。
    pub fn set_trash_capture(&self, capture: bool) {
        *self.trash_capture.lock().unwrap() = capture;
    }

    pub fn set_error(&self, path: PathBuf, error: String) {
        self.errors.lock().unwrap().insert(path, error);
    }

    /// `get_item(path)` だけを失敗させる（#1984）。理由は
    /// [`get_item_errors`](Self::get_item_errors) を参照。
    pub fn set_get_item_error(&self, path: PathBuf, error: String) {
        self.get_item_errors.lock().unwrap().insert(path, error);
    }

    /// `get_item(path)` の結果を呼び出し順に仕込む（#2362）。理由は
    /// [`get_item_script`](Self::get_item_script) を参照。
    pub fn script_get_item(&self, path: PathBuf, steps: Vec<GetItemStep>) {
        self.get_item_script
            .lock()
            .unwrap()
            .insert(path, steps.into());
    }

    /// 恒久削除（`delete_items_permanently` と、昇格しない
    /// `delete_permanently_without_elevation`（#2368））の `path` だけを失敗させる（#2362）。
    /// 理由は [`permanent_delete_errors`](Self::permanent_delete_errors) を参照。
    pub fn set_permanent_delete_error(&self, path: PathBuf, error: String) {
        self.permanent_delete_errors
            .lock()
            .unwrap()
            .insert(path, error);
    }

    /// 恒久削除の共通の振る舞い。`log` を記録し、`should_fail` を見て、`errors` と
    /// `permanent_delete_errors` で失敗させ、1 件目の失敗で止まる。`delete_items_permanently*` と
    /// `delete_permanently_without_elevation`（#2368）の違いは記録する variant だけ。
    fn permanent_delete_outcome(
        &self,
        paths: &[PathBuf],
        log: CallLog,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        // 失敗の文言でどちらの経路かを切り分けられるよう、呼ばれた variant を添える。
        let which = match &log {
            CallLog::DeletePermanentlyWithoutElevation(_) => "delete_permanently_without_elevation",
            _ => "delete_items_permanently",
        };
        self.calls.lock().unwrap().push(log);

        if *self.should_fail.lock().unwrap() {
            return (
                DeleteOutcome::none(),
                Err(AppError::Unknown(format!("Mock error: {which}").into())),
            );
        }

        let errors = self.errors.lock().unwrap();
        let permanent_errors = self.permanent_delete_errors.lock().unwrap();
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut result = Ok(());
        for path in paths {
            if let Some(err) = errors.get(path).or_else(|| permanent_errors.get(path)) {
                result = Err(AppError::Unknown(err.clone().into()));
                break;
            }
            deleted.push(path.clone());
        }
        drop(permanent_errors);
        drop(errors);
        (
            DeleteOutcome::without_material(paths, deleted, false, &result),
            result,
        )
    }

    /// Pre-populate a file's byte content so that `open_read()` can serve it.
    pub fn set_read_data(&self, path: PathBuf, data: Vec<u8>) {
        self.read_data.lock().unwrap().insert(path, data);
    }

    /// Retrieve bytes written to `path` by a `MockWriter`.
    pub fn get_write_data(&self, path: &Path) -> Option<Vec<u8>> {
        self.write_data.lock().unwrap().get(path).cloned()
    }

    /// `open_read_bounded(path, _)` を [`AppError::ArchiveEntryTooLarge`] で失敗させる（#1094）。
    /// `open_read()` は成功したままなので、「先頭だけ読めない」形式（RAR）を再現できる。
    pub fn set_bounded_read_too_large(&self, path: PathBuf) {
        self.bounded_too_large.lock().unwrap().push(path);
    }

    /// `open_read(path)` を [`AppError::Unsupported`] で失敗させる（#1878）。本体バイトを
    /// 持たない項目（Box の `web_link` / Google Drive のネイティブ形式）を模す。
    pub fn set_open_read_unsupported(&self, path: PathBuf) {
        self.open_read_unsupported.lock().unwrap().push(path);
    }

    /// Set a custom listing returned by `list_directory()` for `path`.
    /// Bypasses the `exists()` check, allowing pipe-format SharePoint paths.
    pub fn set_directory_listing(&self, path: PathBuf, items: Vec<FileItem>) {
        self.directory_listings.lock().unwrap().insert(path, items);
    }

    /// Mark `path` so that `get_item()` returns `FileType::Dir`.
    pub fn mark_as_dir(&self, path: PathBuf) {
        self.dir_paths.lock().unwrap().push(path);
    }

    /// `get_item()` が `path` に対して `FileType::Symlink` を返すようにする（#2879）。
    pub fn mark_as_symlink(&self, path: PathBuf) {
        self.symlink_paths.lock().unwrap().push(path);
    }

    /// `get_item()` が `path` に対して返す名前を `name` にする（#1855）。
    ///
    /// 詳細は [`item_names`](Self::item_names)。
    pub fn set_file_identity(&self, path: PathBuf, identity: FileIdentity) {
        self.file_identities.lock().unwrap().insert(path, identity);
    }

    pub fn set_item_name(&self, path: PathBuf, name: &str) {
        self.item_names
            .lock()
            .unwrap()
            .insert(path, name.to_string());
    }
}

impl FileSystem for MockFileSystem {
    fn item_location(&self, path: &Path) -> Option<crate::domain::virtual_path::VirtualPath> {
        self.item_location_base
            .lock()
            .unwrap()
            .as_ref()
            .map(|base| base.sibling_from_fs_path(path))
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ListDirectory(path.to_path_buf()));
        self.list_cancel_supplied
            .lock()
            .unwrap()
            .push(cancel.is_some());

        // Return custom listing if set — bypasses exists() to support pipe-format paths.
        let custom = self.directory_listings.lock().unwrap().get(path).cloned();
        let items = if let Some(items) = custom {
            items
        } else {
            if !self.exists(path) {
                return Err(AppError::PathNotFound(path.display().to_string()));
            }

            if let Some(err) = self.errors.lock().unwrap().get(path) {
                return Err(AppError::Unknown(err.clone().into()));
            }

            if *self.should_fail.lock().unwrap() {
                return Err(AppError::Unknown(
                    "Mock error: list_directory".to_string().into(),
                ));
            }

            vec![FileItem::new(
                "dummy.txt".to_string(),
                path.join("dummy.txt"),
                FileType::File,
                100,
                None,
                0,
            )]
        };

        sink.push_batch(items);
        Ok(())
    }

    fn file_identity(&self, path: &Path) -> Option<FileIdentity> {
        self.file_identities.lock().unwrap().get(path).copied()
    }

    fn name_equivalence(&self) -> NameEquivalence {
        *self.name_equivalence.lock().unwrap()
    }

    fn filesystem_location(&self, path: &Path) -> Option<PathBuf> {
        self.filesystem_locations.lock().unwrap().get(path).cloned()
    }

    fn namespace_parsing_name(&self, path: &Path) -> Option<PathBuf> {
        self.namespace_parsing_names
            .lock()
            .unwrap()
            .get(path)
            .cloned()
    }

    fn exists(&self, path: &Path) -> bool {
        self.record_exists(path);
        self.presence_of(path)
    }

    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        self.record_exists(path);
        let normalized_p = crate::domain::virtual_path::normalize_path_buf(path);
        if self
            .unknown_presence
            .lock()
            .unwrap()
            .contains(&normalized_p)
        {
            return Err(AppError::Io(std::io::Error::from_raw_os_error(59)));
        }
        Ok(self.presence_of(path))
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: list_drives".to_string().into(),
            ));
        }
        Ok(self.drives.lock().unwrap().clone())
    }

    fn get_display_name(&self, path: &Path) -> Option<String> {
        if let Some(name) = self.display_names.get(path) {
            return Some(name.clone());
        }
        // 登録が無ければトレイト既定と同じ答え（既存のテストの前提を変えない）。
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .or_else(|| {
                path.is_absolute()
                    .then(|| path.to_string_lossy().to_string())
            })
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: get_item".to_string().into()));
        }

        if let Some(err) = self.get_item_errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        let step = self
            .get_item_script
            .lock()
            .unwrap()
            .get_mut(path)
            .and_then(|q| q.pop_front());
        let created = match step {
            Some(GetItemStep::NotFound) => {
                return Err(AppError::PathNotFound(path.display().to_string()));
            }
            Some(GetItemStep::Fail(err)) => return Err(AppError::Unknown(err.into())),
            Some(GetItemStep::Created(t)) => Some(t),
            None => None,
        };

        let is_dir = self.dir_paths.lock().unwrap().contains(&path.to_path_buf());

        // Report the actual size of pre-populated read_data if present.
        let size = self
            .read_data
            .lock()
            .unwrap()
            .get(path)
            .map(|d| d.len() as u64)
            .unwrap_or(0);

        // For pipe-format SharePoint paths ("site|drive|item/path"), Rust's Path
        // treats '/' as a separator so file_name() correctly returns the last segment.
        // 明示的に仕込まれた名前があればそれを優先する（#1855。`item_names` 参照）。
        let name = self
            .item_names
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .or_else(|| path.file_name().map(|s| s.to_string_lossy().to_string()))
            .unwrap_or_else(|| "mock".to_string());

        let mut item = FileItem::new(
            name,
            path.to_path_buf(),
            if is_dir {
                FileType::Directory
            } else if self
                .symlink_paths
                .lock()
                .unwrap()
                .contains(&path.to_path_buf())
            {
                FileType::Symlink
            } else {
                FileType::File
            },
            size,
            self.item_last_modified,
            self.item_attributes,
        );
        if created.is_some() {
            item.created = created;
        }
        Ok(item)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::OpenRead(path.to_path_buf()));

        if self
            .open_read_unsupported
            .lock()
            .unwrap()
            .contains(&path.to_path_buf())
        {
            return Err(AppError::Unsupported);
        }

        let data = self
            .read_data
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| {
                AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("MockFileSystem: no read_data for {}", path.display()),
                ))
            })?;

        Ok(Box::new(std::io::Cursor::new(data)))
    }

    /// 上限付き読み取り（#1091）。`OpenRead` ではなく `OpenReadBounded` を記録し、実体は
    /// 既定実装と同じく `take(limit)`（モックの `open_read` は Cursor なので遅延で足りる）。
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::OpenReadBounded(path.to_path_buf(), limit));
        self.open_read_bounded_cancel_supplied
            .lock()
            .unwrap()
            .push(cancel.is_some());

        if self
            .bounded_too_large
            .lock()
            .unwrap()
            .contains(&path.to_path_buf())
        {
            return Err(AppError::ArchiveEntryTooLarge(path.display().to_string()));
        }

        let data = self
            .read_data
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| {
                AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("MockFileSystem: no read_data for {}", path.display()),
                ))
            })?;

        Ok(Box::new(std::io::Read::take(
            std::io::Cursor::new(data),
            limit,
        )))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        Some(self)
    }

    fn fetched_copy_zone(&self, _path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        self.fetched_copy_zone
            .unwrap_or(Some(crate::domain::zone_identifier::ZoneId::Internet))
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        self.shell_actionable
            .then_some(self as &dyn ShellActionFileSystem)
    }

    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        self.web_openable
            .then_some(self as &dyn WebOpenableFileSystem)
    }

    fn as_exportable(&self) -> Option<&dyn crate::domain::file_system::ExportableFileSystem> {
        self.exportable
            .then_some(self as &dyn crate::domain::file_system::ExportableFileSystem)
    }

    fn as_watchable(&self) -> Option<&dyn WatchableFileSystem> {
        self.watchable.then_some(self as &dyn WatchableFileSystem)
    }
}

/// 監視の**要求**だけを記録するスタブ（#1375）。実際のファイル監視は行わない。
///
/// 装着の可否（一時停止・除外・項目数閾値）と、渡されたデバウンス窓の検証に使う。イベントは
/// 発生しないので `on_change` は呼ばれず、`events` にも何も積まれない。
impl WatchableFileSystem for MockFileSystem {
    fn watch(
        &self,
        path: &Path,
        _on_change: Box<dyn Fn() + Send + 'static>,
        _events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: std::time::Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        self.watch_log
            .lock()
            .unwrap()
            .push((path.to_path_buf(), debounce));
        Ok(Box::new(StubDirectoryWatch))
    }

    fn watch_subtree(
        &self,
        path: &Path,
        _on_change: Box<dyn Fn() + Send + 'static>,
        _events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: std::time::Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        self.watch_subtree_log
            .lock()
            .unwrap()
            .push((path.to_path_buf(), debounce));
        Ok(Box::new(StubDirectoryWatch))
    }
}

/// [`MockFileSystem::watch`] が返す稼働ハンドル。停止も arming も何もしない。
struct StubDirectoryWatch;

impl DirectoryWatch for StubDirectoryWatch {
    fn wait_until_armed(&self, _timeout: std::time::Duration) -> bool {
        true
    }
}

/// 変換して書き出す能力（#1874）。判定は Google Drive の実装と同じく `subkind` だけを見る。
impl crate::domain::file_system::ExportableFileSystem for MockFileSystem {
    fn export_plan(
        &self,
        name: &str,
        subkind: Option<crate::domain::file_system::ItemSubkind>,
    ) -> Option<crate::domain::file_system::ExportPlan> {
        match subkind {
            Some(crate::domain::file_system::ItemSubkind::GoogleNative(kind)) => {
                Some(kind.plan(name, self.export_formats))
            }
            _ => None,
        }
    }

    fn open_export(
        &self,
        path: &Path,
        _plan: &crate::domain::file_system::ExportPlan,
    ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError> {
        let data = self
            .read_data
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .unwrap_or_default();
        let len = data.len() as u64;
        Ok((Box::new(std::io::Cursor::new(data)), Some(len)))
    }
}

/// 実行経路（#857 / #858）テスト用。登録された URL を返し、未登録なら失敗する。
impl WebOpenableFileSystem for MockFileSystem {
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::BrowserUrl(path.to_path_buf()));
        Self::lookup_url(&self.browser_urls, path)
    }

    fn document_url(&self, path: &Path) -> Result<String, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::DocumentUrl(path.to_path_buf()));
        Self::lookup_url(&self.document_urls, path)
    }
}

impl MockFileSystem {
    /// 転送の実宛先（#1645）。捕捉すると宣言していなければ空 `Vec`（クラウド相当＝Undo 対象外）。
    /// 転送が受け取った宛先名の列を控える（#1479）。`None` は空の列として積む——
    /// 「呼ばれたが改名を渡されなかった」と「そもそも呼ばれていない」は別の主張なので、
    /// 呼ばれた回数だけは必ず 1 本残す。
    fn record_dest_names(&self, dest_names: Option<&[Option<String>]>) {
        self.transfer_dest_names.lock().unwrap().push(
            dest_names
                .map(<[Option<String>]>::to_vec)
                .unwrap_or_default(),
        );
    }

    /// 実宛先を組む。**`dest_names` が指す名前で置く**（#1479）——本番の FS が改名して置く
    /// のと同じ結果にしておかないと、Undo が記録する宛先だけがモックでは元の名前になり、
    /// 集中複写の往復をテストで測れない。
    fn transfer_dests(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
    ) -> Vec<TransferDest> {
        if !self.capture_transfer_dests {
            return Vec::new();
        }
        srcs.iter()
            .enumerate()
            .map(|(i, src)| TransferDest {
                dest: crate::domain::fs_boundary_path::join_child(
                    dest,
                    &crate::domain::file_system::dest_name_at(
                        dest_names,
                        i,
                        &src.file_name().unwrap_or_default().to_string_lossy(),
                    ),
                ),
                src: src.clone(),
                overwrote: false,
            })
            .collect()
    }

    fn lookup_url(
        urls: &Arc<Mutex<HashMap<PathBuf, String>>>,
        path: &Path,
    ) -> Result<String, AppError> {
        urls.lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| AppError::PathNotFound(path.to_string_lossy().to_string()))
    }
}

/// 可逆判定（#560）テスト用の no-op 実装。実際のシェル操作は行わない。
impl ShellActionFileSystem for MockFileSystem {
    fn execute(&self, path: &Path, _window: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Execute(path.to_path_buf()));
        match self.execute_errors.lock().unwrap().get(path).copied() {
            Some(make) => Err(make()),
            None => Ok(()),
        }
    }

    fn edit(&self, path: &Path, _window: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Edit(path.to_path_buf()));
        // 起動失敗（本番では `edit` 動詞に応えるアプリが無く `SE_ERR_NOASSOC`, #1886）を
        // 再現できるようにする。呼び出し側が失敗を握り潰していないかは、記録だけでは
        // 区別できない（`show_properties` と同じ理由, #1123）。
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }
        Ok(())
    }

    fn show_properties(&self, path: &Path, _window: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ShowProperties(path.to_path_buf()));
        // 起動失敗（本番では `ShellExecuteExW` が FALSE を返す, #1514）を再現できるようにする。
        // 呼び出し側が失敗を握り潰していないかは、記録だけでは区別できない（#1123）。
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }
        Ok(())
    }

    fn restore_items(
        &self,
        paths: &[PathBuf],
        _window: Option<isize>,
    ) -> (RestoreOutcome, Result<(), AppError>) {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RestoreItems(paths.to_vec()));
        (self.restore_outcome(), Ok(()))
    }

    fn restore_all_items(&self, _window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>) {
        self.calls.lock().unwrap().push(CallLog::RestoreAllItems);
        (self.restore_outcome(), Ok(()))
    }

    fn empty_recycle_bin(&self, _window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>) {
        self.calls.lock().unwrap().push(CallLog::EmptyRecycleBin);
        // 対象を名指ししない操作なので、実績に載るのは印だけ（#1765）。
        let outcome = DeleteOutcome {
            deleted_any: !self.shell_delete_cancelled,
            ..DeleteOutcome::none()
        };
        (outcome, Ok(()))
    }

    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        _window: Option<isize>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RecycleBinDelete(paths.to_vec()));
        let outcome = if self.shell_delete_cancelled {
            DeleteOutcome::none()
        } else {
            DeleteOutcome {
                deleted: paths.to_vec(),
                deleted_any: true,
                ..DeleteOutcome::none()
            }
        };
        let result = if self.shell_delete_missing > 0 {
            Err(AppError::RecycleBinDeleteFailed(self.shell_delete_missing))
        } else {
            Ok(())
        };
        (outcome, result)
    }
}

impl WritableFileSystem for MockFileSystem {
    fn begin_write_batch(&self) -> Result<(), AppError> {
        *self.begin_batch_calls.lock().unwrap() += 1;
        if *self.begin_batch_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock begin_write_batch failure".into()));
        }
        Ok(())
    }

    fn commit_write_batch(&self) -> Result<(), AppError> {
        *self.commit_batch_calls.lock().unwrap() += 1;
        if *self.commit_batch_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock commit_write_batch failure".into()));
        }
        Ok(())
    }

    fn requires_create_before_write(&self) -> bool {
        self.requires_create
    }

    fn native_move_rewrites_data(&self, _srcs: &[PathBuf], _dest: &Path) -> bool {
        *self.native_move_rewrites.lock().unwrap()
    }

    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        collect_verify_pairs: bool,
    ) -> (
        crate::domain::file_system::NativeCopyOutcome,
        Result<(), AppError>,
    ) {
        // 既定実装と同じ変換（`split_transfer_result`）。違うのは対を返せることだけ。
        let (mut dests, result) =
            crate::domain::file_system::split_transfer_result(self.copy_items(
                srcs,
                names,
                dest_names,
                dest,
                owner,
                conflict,
                progress_callback,
                cancellation_token,
            ));
        if let Some(over) = self.copy_dests_override.lock().unwrap().clone() {
            dests = over;
        }
        let pairs =
            (collect_verify_pairs && *self.reports_verify_pairs.lock().unwrap()).then(|| {
                dests
                    .iter()
                    .map(|d| {
                        crate::domain::file_system::VerifyPair::from_paths(
                            d.src.clone(),
                            d.dest.clone(),
                        )
                    })
                    .collect()
            });
        let mut outcome = crate::domain::file_system::NativeCopyOutcome::from_dests(dests);
        outcome.verify_pairs = pairs;
        outcome.unfinished = self.copy_unfinished.lock().unwrap().clone();
        (outcome, result)
    }

    fn timestamp_change_support(&self) -> TimestampSupport {
        self.timestamp_support
    }

    fn supports_attribute_change(&self) -> bool {
        self.attribute_change
    }

    fn supports_zone_identifier_removal(&self) -> bool {
        self.zone_identifier_removal
    }

    fn remove_zone_identifier(&self, path: &Path) -> Result<bool, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RemoveZoneIdentifier(path.to_path_buf()));

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: remove_zone_identifier".to_string().into(),
            ));
        }
        Ok(true)
    }

    /// `nonempty_dirs` に登録されたパスだけ `Err` を返す（#2029）。それ以外は常に
    /// `Ok(EmptyDirRemoval::Removed)`——`should_fail` は見ない（#2029 のテストは
    /// `should_fail` を使う既存の失敗系テストと独立させたい）。
    fn remove_empty_dir(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::EmptyDirRemoval, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RemoveEmptyDir(path.to_path_buf()));

        if self
            .nonempty_dirs
            .lock()
            .unwrap()
            .contains(&path.to_path_buf())
        {
            return Err(AppError::Unknown(
                "Mock error: remove_empty_dir: not empty".to_string().into(),
            ));
        }
        Ok(crate::domain::file_system::EmptyDirRemoval::Removed)
    }

    /// フラットID系クラウド(Box/GD)模擬（#774）: `flat_id_children` に登録した名前一致を実 id
    /// 相当のパスで返す。未登録なら `None`（階層パス系＝デフォルト挙動）。
    fn resolve_existing(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        let map = self.flat_id_children.lock().unwrap();
        let hit = map
            .get(dir)
            .is_some_and(|names| names.iter().any(|n| n == name));
        Ok(hit.then(|| dir.join(format!("__id__{}", name))))
    }

    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::SetAttributes(path.to_path_buf(), attributes));

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: set_attributes".to_string().into(),
            ));
        }
        Ok(())
    }

    fn set_attributes_masked(
        &self,
        path: &Path,
        attributes: u32,
        mask: u32,
    ) -> Result<(), AppError> {
        self.attribute_masks
            .lock()
            .unwrap()
            .push((path.to_path_buf(), mask));
        let result = self.set_attributes(path, attributes);
        let injected = self.attribute_errors.lock().unwrap().get(path).copied();
        match injected {
            Some(make) => Err(make()),
            None => result,
        }
    }

    fn create_dir_impl(
        &self,
        path: &Path,
        name: &str,
        _: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateDir(path.to_path_buf(), name.to_string()));

        // 連結は `join_child`（`Path::join` ではない）。このモックはローカルの物理パスにも
        // FS 境界の URL / ID チェーンにも使われるので、後者に Windows の `\` を挿してはいけない。
        let path = &crate::domain::fs_boundary_path::join_child(path, name);
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: create_dir".to_string().into(),
            ));
        }
        Ok(path.to_path_buf())
    }

    fn create_file(
        &self,
        path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.create_file_owners.lock().unwrap().push(owner);
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateFile(path.to_path_buf(), name.to_string()));

        let target_path = path.join(name);
        // 排他的な新規作成を宣言しているなら、宣言どおり既存を拒否する（#1391）。宣言だけで
        // 実装が既存を素通りすると、「既存なら止まる」ことに頼るジョブのテストが何も守らない。
        if *self.exclusive_create_supported.lock().unwrap() && self.presence_of(&target_path) {
            return Err(AppError::AlreadyExists(name.to_string()));
        }
        if let Some(err) = self.errors.lock().unwrap().get(&target_path) {
            return Err(AppError::Unknown(err.clone().into()));
        }
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: create_file".to_string().into(),
            ));
        }
        Ok(target_path)
    }

    fn rename(&self, path: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.rename_owners.lock().unwrap().push(owner);
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Rename(path.to_path_buf(), new_name.to_string()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: rename".to_string().into()));
        }
        Ok(())
    }

    fn rename_without_elevation(&self, path: &Path, new_name: &str) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RenameWithoutElevation(
                path.to_path_buf(),
                new_name.to_string(),
            ));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: rename".to_string().into()));
        }
        Ok(())
    }

    fn rename_batch(
        &self,
        items: &[(PathBuf, String)],
        intent: crate::domain::file_system::RenameIntent,
        owner: Option<isize>,
        cancel: Option<&AtomicBool>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> crate::domain::file_system::RenameBatchOutcome {
        use crate::domain::file_system::RenameBatchOutcome;
        self.rename_batch_intents.lock().unwrap().push(intent);
        if let Some((renamed, message)) = self.rename_batch_script.lock().unwrap().clone() {
            self.rename_owners.lock().unwrap().push(owner);
            return RenameBatchOutcome {
                renamed,
                actual_paths: Default::default(),
                error: Some(AppError::Unknown(message.into())),
            };
        }
        // 仕込みが無ければ既定実装そのもの（挙動を写さず本体へ委ねる）。
        crate::domain::file_system::rename_batch_sequentially(self, items, owner, cancel, progress)
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        let (outcome, result) = self.delete_items_partial(paths, names, owner, progress, cancel);
        result.map(|()| outcome.trashed)
    }

    /// 実体はこちら（`delete_items` は薄い包み）。**1 件ずつ独立に成否が決まる**形にしてある
    /// ——名指しのエラーに当たったらそこで止め、**そこまでの実績**を返す（#1764）。
    ///
    /// 実 FS もそう振る舞う（シェルは 1 件でも積めれば `PerformOperations()` が成功し、
    /// クラウドは 1 件ずつ消していく途中で落ちる）。全件まとめて `Err` にするモックだと、
    /// 部分失敗の欠陥をテストで再現できない。
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return (DeleteOutcome::none(), Err(AppError::OperationCancelled));
        }

        self.calls
            .lock()
            .unwrap()
            .push(CallLog::DeleteItems(paths.to_vec()));

        if *self.should_fail.lock().unwrap() {
            // FS 全体が使えない（1 件も消えない）。
            return (
                DeleteOutcome::none(),
                Err(AppError::Unknown(
                    "Mock error: delete_items".to_string().into(),
                )),
            );
        }

        let errors = self.errors.lock().unwrap();
        // ローカル FS 相当（捕捉対応）なら `(元パス, ごみ箱内パス)` を返す＝可逆。捕捉非対応の
        // モックはごみ箱内パスを持たないので空のまま（Undo 対象外）。
        let capture = *self.trash_capture.lock().unwrap();
        let mut trashed: Vec<TrashedItem> = Vec::new();
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut result = Ok(());
        for (i, path) in paths.iter().enumerate() {
            if let Some(err) = errors.get(path) {
                result = Err(AppError::Unknown(err.clone().into()));
                break;
            }
            deleted.push(path.clone());
            if capture {
                trashed.push(TrashedItem {
                    src: path.clone(),
                    trash: PathBuf::from(format!("C:\\$Recycle.Bin\\mock\\$R{i}")),
                });
            }
        }
        drop(errors);
        report_item_progress(_progress, &paths[..deleted.len()]);
        let outcome = DeleteOutcome::from_progress(paths, deleted, false, trashed, &result);
        (outcome, result)
    }

    fn supports_permanent_delete(&self) -> bool {
        *self.permanent_delete_supported.lock().unwrap()
    }

    fn supports_exclusive_create(&self) -> bool {
        *self.exclusive_create_supported.lock().unwrap()
    }

    fn supports_virtual_trash(&self, _path: &Path) -> bool {
        *self.virtual_trash_supported.lock().unwrap()
    }

    fn supports_trash_restore(&self) -> bool {
        *self.trash_restore_supported.lock().unwrap()
    }

    fn restore_trashed(
        &self,
        items: &[TrashedItem],
        names: Option<&[String]>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        self.restored_items.lock().unwrap().push(items.to_vec());
        // 実績と記録は鍵（`trash`）で扱う。
        let paths: Vec<PathBuf> = items.iter().map(|i| i.trash.clone()).collect();
        self.calls.lock().unwrap().push(CallLog::RestoreTrashed(
            paths.to_vec(),
            names.map(<[String]>::to_vec),
        ));
        let gone_set = self.trash_restore_gone.lock().unwrap().clone();
        let (gone, restored): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.iter().cloned().partition(|p| gone_set.contains(p));
        let result = match gone.first() {
            Some(p) => Err(AppError::PathNotFound(p.to_string_lossy().into_owned())),
            None => Ok(()),
        };
        (TrashRestoreOutcome { restored, gone }, result)
    }

    fn can_move_to_trash(&self, path: &Path) -> bool {
        !self
            .untrashable_paths
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == path)
    }

    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.delete_items_permanently_partial(paths, names, owner, progress, cancel)
            .1
    }

    /// 実体はこちら（`delete_items_permanently` は薄い包み）。恒久削除も
    /// [`Self::delete_items_partial`] と同じく**1 件ずつ独立に成否が決まる**（#1764）。
    /// 復元の材料は生まれないので、返るのは「消えたか」の印だけ。
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return (DeleteOutcome::none(), Err(AppError::OperationCancelled));
        }

        self.permanent_delete_outcome(paths, CallLog::DeleteItemsPermanently(paths.to_vec()))
    }

    /// 昇格しない恒久削除（#2368）。記録する variant が違うだけで、失敗の仕込みは
    /// [`Self::delete_items_permanently_partial`] と同じ。
    fn delete_permanently_without_elevation(&self, paths: &[PathBuf]) -> Result<(), AppError> {
        self.permanent_delete_outcome(
            paths,
            CallLog::DeletePermanentlyWithoutElevation(paths.to_vec()),
        )
        .1
    }

    fn copy_items(
        &self,
        driver_srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        // 本番のローカル FS はこの宣言で OS の確認 UI の有無を決めるため、記録して
        // テストから検証できるようにする（#940）。
        self.copy_preapproved
            .lock()
            .unwrap()
            .push(conflict.is_preapproved());
        self.transfer_unattended
            .lock()
            .unwrap()
            .push(conflict.unattended());
        self.record_dest_names(dest_names);
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CopyItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone().into()));
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone().into()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: copy_items".to_string().into(),
            ));
        }
        report_item_progress(_progress, driver_srcs);
        Ok(self.transfer_dests(driver_srcs, dest_names, dest))
    }

    fn move_items(
        &self,
        driver_srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        self.transfer_unattended
            .lock()
            .unwrap()
            .push(conflict.unattended());
        self.record_dest_names(dest_names);
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::MoveItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone().into()));
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone().into()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: move_items".to_string().into(),
            ));
        }
        Ok(self.transfer_dests(driver_srcs, dest_names, dest))
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.calls.lock().unwrap().push(CallLog::DuplicateItem(
            src.to_path_buf(),
            dest_dir.to_path_buf(),
            new_name.to_string(),
        ));

        // 部分生成物を残して止められた形（#2066。PR#2067 レビュー P1）。合成パス
        // （`join_child`）では表せない「FS が実際に作った器の実 id」を戻り値がそのまま
        // 運ぶことを測るため、合成では作れない綴りを返す。
        if *self.cancel_inside_duplicate_leaving_partial.lock().unwrap() {
            return (
                Some(PathBuf::from(format!("mock-real-id:{new_name}"))),
                Err(AppError::OperationCancelled),
            );
        }

        if let Some(err) = self.errors.lock().unwrap().get(src) {
            return (None, Err(AppError::Unknown(err.clone().into())));
        }
        // 生成先（`join_child(dest_dir, new_name)`）に仕込んだ失敗（#2677）。同じ複製元から
        // 作る連番の**途中の 1 個だけ**を失敗させるために、複製元とは別に引く。
        let dest = crate::domain::fs_boundary_path::join_child(dest_dir, new_name);
        if let Some(err) = self.errors.lock().unwrap().get(&dest) {
            return (None, Err(AppError::Unknown(err.clone().into())));
        }

        if *self.should_fail.lock().unwrap() {
            return (
                None,
                Err(AppError::Unknown(
                    "Mock error: duplicate_item".to_string().into(),
                )),
            );
        }

        // 受け取った旗が本物か測るためのレバー（#2066）。`DuplicateJob` が `ctx.cancellation_token`
        // を渡していれば、ここで立てた旗を次の項目の前で見て止まる。
        if *self.raise_cancel_on_duplicate.lock().unwrap()
            && let Some(token) = cancellation_token
        {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        (
            Some(crate::domain::fs_boundary_path::join_child(
                dest_dir, new_name,
            )),
            Ok(()),
        )
    }

    fn supports_link_creation(&self) -> bool {
        *self.link_creation_supported.lock().unwrap()
    }

    fn create_link(
        &self,
        dest_dir: &Path,
        name: &str,
        target: &Path,
        kind: crate::domain::link::LinkKind,
    ) -> Result<PathBuf, AppError> {
        self.calls.lock().unwrap().push(CallLog::CreateLink(
            dest_dir.to_path_buf(),
            name.to_string(),
            target.to_path_buf(),
            kind,
        ));

        if let Some(err) = self.errors.lock().unwrap().get(target) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        Ok(crate::domain::fs_boundary_path::join_child(dest_dir, name))
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<std::time::SystemTime>,
        _modified: Option<std::time::SystemTime>,
        _accessed: Option<std::time::SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::UpdateTimestamps(path.to_path_buf()));

        let injected = self.timestamp_errors.lock().unwrap().get(path).copied();
        if let Some(make) = injected {
            return Err(make());
        }

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: update_timestamps".to_string().into(),
            ));
        }
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::OpenWrite(path.to_path_buf(), size_hint));

        if *self.open_write_fail.lock().unwrap() {
            return Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Mock open_write failure",
            )));
        }

        Ok(Box::new(MockWriter {
            buf: Vec::new(),
            storage: self.write_data.clone(),
            path: path.to_path_buf(),
        }))
    }
}

/// A read-only wrapper around `MockFileSystem`.
/// `as_writable()` and `as_compressible()` always return `None`,
/// making this useful for testing "unsupported write" code paths.
pub struct MockReadOnlyFs(pub MockFileSystem);

impl FileSystem for MockReadOnlyFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &Path) -> bool {
        self.0.exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.0.get_item(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(path)
    }

    /// 委譲先へ転送する（#1091）。既定実装にすると内側の記録が `OpenRead` になってしまう。
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read_bounded(path, limit, cancel)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        None
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        None
    }
}

impl CompressibleFileSystem for MockFileSystem {
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        options: &CompressOptions,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls.lock().unwrap().push(CallLog::CompressItems(
            srcs.to_vec(),
            dest.to_path_buf(),
            options.format(),
            options.password().map(|p| p.to_string()),
            options.level(),
        ));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone().into()));
            }
            for src in srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone().into()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: compress_items".to_string().into(),
            ));
        }
        Ok(())
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        _: Option<isize>,
        _password_source: crate::domain::file_system::PasswordSource<'_>,
        options: crate::domain::archive_format::ExtractOptions,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls.lock().unwrap().push(CallLog::ExtractItems(
            src.to_path_buf(),
            dest.to_path_buf(),
            options,
        ));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(src) {
                return Err(AppError::Unknown(err.clone().into()));
            }
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone().into()));
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: extract_items".to_string().into(),
            ));
        }
        Ok(())
    }
}

/// 能力を基底 FS へ丸ごと委譲するラッパー（検索結果の `SearchFileSystem` と同じ形, #1763）。
///
/// 「同一 FS か」を見る述語（`is_same_filesystem` とその上に載る冗長ガード・自己/子孫判定・
/// ネイティブ転送の振り分け）が、**ラッパー越しでも基底で答えるか**を測るために使う。
///
/// `SearchFileSystem` と同じく、読み取りと `as_writable` はそのまま基底へ流し、
/// [`FileSystem::delegation_base`] で基底を名乗る。**それ以上のことはしない**
/// ——「検索かどうか」をモック自身に見分けさせると、被テスト側の判定を外してもモックが
/// 肩代わりして緑になる。
pub struct MockDelegatingFs {
    base: Arc<dyn FileSystem>,
}

impl MockDelegatingFs {
    pub fn new(base: Arc<dyn FileSystem>) -> Self {
        Self { base }
    }
}

impl FileSystem for MockDelegatingFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.base.list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &Path) -> bool {
        self.base.exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.base.list_drives()
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.base.get_item(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base.open_read(path)
    }

    /// 委譲先へそのまま転送する（#2187）。既定実装（`open_read()`）のままだと、鍵を尋ねる経路
    /// ごと消える。
    fn open_read_with_password(
        &self,
        path: &Path,
        source: crate::domain::file_system::PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base.open_read_with_password(path, source)
    }

    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        Some(self.base.as_ref())
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.base.as_writable()
    }
}

/// 物理ファイルの上に載った FS のモック（#1477）。物理書庫の書庫 FS が名乗る
/// [`FileSystem::backing_file`] だけを足し、読み書きは基底へそのまま流す。
///
/// 「同じ書庫を 2 つのペインで別インスタンスとして開いた」状況を、実書庫なしで作るために使う。
pub struct MockBackedFs {
    base: MockFileSystem,
    backing: PathBuf,
}

impl MockBackedFs {
    pub fn new(backing: &str) -> Self {
        Self::with_base(backing, MockFileSystem::new(vec![]))
    }

    /// 中身（項目・読み取りデータ）と呼び出し記録を持たせた基底の上に載せる。
    pub fn with_base(backing: &str, base: MockFileSystem) -> Self {
        Self {
            base,
            backing: PathBuf::from(backing),
        }
    }
}

impl FileSystem for MockBackedFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.base.list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &Path) -> bool {
        self.base.exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.base.list_drives()
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.base.get_item(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base.open_read(path)
    }

    fn backing_file(&self) -> Option<&Path> {
        Some(self.backing.as_path())
    }

    /// 書き込みを基底へ委譲するので、同一性も基底を名乗る（#1763 の規約）。同じ書庫かどうかは
    /// 自分の `backing_file` で答える（`is_same_store` は剥がす前の名乗りも見る）。
    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        Some(&self.base)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.base.as_writable()
    }
}

#[cfg(test)]
mod zone_identifier_tests {
    use super::*;

    /// `WritableFileSystem::remove_zone_identifier` を呼ぶと `CallLog::RemoveZoneIdentifier` に
    /// 積まれること（#1373）。`UnblockJob` のテストはこの記録経路の上に立つので、モック単体で先に
    /// 固定しておく。
    #[test]
    fn remove_zone_identifier_is_recorded_in_call_log() {
        let fs = MockFileSystem::new(vec![]).zone_identifier_removal();
        let path = PathBuf::from("C:\\downloads\\a.txt");

        assert!(fs.supports_zone_identifier_removal());
        assert!(fs.remove_zone_identifier(&path).unwrap());

        let calls = fs.calls.lock().unwrap();
        assert_eq!(calls.as_slice(), &[CallLog::RemoveZoneIdentifier(path)]);
    }
}
