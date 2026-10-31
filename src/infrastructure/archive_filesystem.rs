use crate::domain::archive_provider::{
    ArchiveFileSystemFactory, ArchiveProvider, is_archive_extension,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{ListingSink, ResourceKey};
use crate::domain::{FileItem, FileSystem, FileType};
use crate::infrastructure::transfer_utils::check_cancellation;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

mod writable;

use writable::WriteState;

/// provider へ渡す書庫内パス（先頭・末尾の区切りを落とし `/` 区切りにした形, #1477）。
///
/// 書き込み側（`writable.rs`）と**同じ正規化を読み出し側にも通す**。転送の宛先は
/// `join_child("", name)` で `"/name"` の形に組まれ、その形のまま Undo の記録に残る——移動の
/// Undo は記録した宛先を出所として読むので、読み出し側が先頭の `/` を落とさないと
/// `entry not found: /y.txt` で失敗する（実機で再現）。
fn entry_path(path: &Path) -> PathBuf {
    PathBuf::from(writable::normalize(path))
}

/// アーカイブファイルを `FileSystem` トレイトとして扱うアダプター。
///
/// `ArchiveProvider` に処理を委譲することで、ZIP / RAR / 7z / tar 系など
/// 複数の圧縮形式をファイルシステムとして統一的にナビゲートできる。
///
/// # 書き込み（#1477）
/// 書けるのは**物理書庫の ZIP だけ**（`ArchiveProvider::editor` が `Some` で、一時コピーの
/// ネストでない）。ネストした書庫と ZIP 以外は従来どおり読み取り専用（`as_writable` は `None`）。
/// 圧縮操作（`as_compressible`）は常に `None`。
///
/// 書庫は 1 回の書き換えでしか変えられないので、`begin_write_batch` / `commit_write_batch` の間の
/// 加える系の操作（`open_write` / `create_dir` / `create_file` / `update_timestamps`）は仮置きして
/// commit で 1 回に適用する。バッチの外ではその場で 1 回適用する。書き換える系（改名・削除・複製）は
/// 常にその場で適用する。書庫内の削除はごみ箱が無く戻せない（Undo の対象外）。
///
/// # パス規則
/// アーカイブ内パスは `/` 区切りの相対パスで表現する。
/// ルートは空文字列または `"."` で表す。
pub struct ArchiveFileSystem {
    archive_path: PathBuf,
    provider: Arc<dyn ArchiveProvider>,
    /// ネストしたアーカイブを開くために展開した一時ディレクトリの生存管理ハンドル。
    /// Drop 時に一時ディレクトリごと削除される。物理アーカイブ直開きの場合は空。
    _temp_guards: Vec<tempfile::TempDir>,
    /// 一時パスを書庫の同一性の別名として預かり所へ登録した引換券（#1972）。
    ///
    /// **一時ディレクトリと同じ生存期間で持つ**。provider は `archive_path`（＝一時パス）で
    /// 鍵を引くので、この登録が生きているあいだだけ内側の書庫の鍵が届く。
    _password_alias: Option<crate::application::archive_password::ArchiveAliasGuard>,
    /// 鍵を一時的に預ける先（#2187）。
    ///
    /// [`open_read_with_password`](Self::open_read_with_password) が入力値を provider に届ける
    /// には預かり所へ載せるしかない——provider は `password_for(archive_path)` でしか鍵を
    /// 受け取らない。`None` は鍵を尋ねられない FS（テストの直組み等）。
    password: Option<Arc<crate::application::archive_password::ArchivePassword>>,
    /// 書き込みバッチの状態（#1477）。書き込み手段が FS から独立に生きるので `Arc`。
    writes: Arc<WriteState>,
    /// マークを引き継ぐ根の物理書庫（#2896）。ネストでも外側の物理書庫。`None` は根が分からない。
    zone_origin: Option<PathBuf>,
}

impl ArchiveFileSystem {
    pub fn new(archive_path: PathBuf, provider: Arc<dyn ArchiveProvider>) -> Self {
        Self {
            zone_origin: Some(archive_path.clone()),
            archive_path,
            provider,
            _temp_guards: Vec::new(),
            _password_alias: None,
            password: None,
            writes: Arc::default(),
        }
    }

    /// 一時ディレクトリ guard 付きで生成する（ネストしたアーカイブ用）。
    pub fn with_temp_guards(
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
    ) -> Self {
        Self {
            archive_path,
            provider,
            _temp_guards: temp_guards,
            _password_alias: None,
            password: None,
            writes: Arc::default(),
            zone_origin: None,
        }
    }

    /// 鍵の別名登録つきで生成する（ネストしたアーカイブ用、#1972）。
    pub fn with_password_alias(
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
        alias: crate::application::archive_password::ArchiveAliasGuard,
    ) -> Self {
        Self {
            archive_path,
            provider,
            _temp_guards: temp_guards,
            _password_alias: Some(alias),
            password: None,
            writes: Arc::default(),
            zone_origin: None,
        }
    }

    /// マークを引き継ぐ根の物理書庫を設定する（#2896）。
    pub fn with_zone_origin(mut self, root: Option<PathBuf>) -> Self {
        self.zone_origin = root;
        self
    }

    /// 鍵の預かり所を持たせる（#2187）。`open_read_with_password` がここへ入力値を一時的に
    /// 預けてから provider を開き直す。
    pub fn with_password_store(
        mut self,
        store: Arc<crate::application::archive_password::ArchivePassword>,
    ) -> Self {
        self.password = Some(store);
        self
    }
}

impl FileSystem for ArchiveFileSystem {
    /// `path` 直下のエントリを列挙する。先頭に `".."` エントリを必ず付加する。
    ///
    /// `path` が空文字列または `"."` の場合はルートとみなし、`".."` の `path` フィールドを
    /// `".."` に設定する。それ以外は `path.parent()` を `".."` のパスとして使用する。
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // 読み口（`ArchiveSource`）はトークンが立つと再開せずに元の I/O 失敗を返す。それを
        // そのまま出すと、古いナビゲーションの失敗がエラーモーダルになってしまうため、まず
        // キャンセル済みかを見てから元エラーを返す（展開側 `local_filesystem/archive.rs::write_entry`
        // と同じ規則、#2090）。
        let path = entry_path(path);
        let path = path.as_path();
        let entries = match self
            .provider
            .list_directory(&self.archive_path, path, cancel)
        {
            Ok(entries) => entries,
            Err(e) => {
                check_cancellation(cancel)?;
                return Err(e);
            }
        };

        let mut items = Vec::new();

        // 親ディレクトリ ".." の追加
        // ルートかどうかの判定 (空文字列 or .)
        let is_root = path.as_os_str().is_empty() || path == Path::new(".");

        items.push(FileItem::new(
            "..".to_string(),
            if is_root {
                PathBuf::from("..")
            } else {
                path.parent().unwrap_or(Path::new("")).to_path_buf()
            },
            FileType::ParentDir,
            0,
            None,
            0,
        ));

        for entry in entries {
            let file_type = if entry.is_dir {
                FileType::Directory
            } else if is_archive_extension(&entry.name) {
                // アーカイブ内のアーカイブ（ネスト）も、物理FS と同様に進入可能とする。
                FileType::Archive
            } else {
                FileType::File
            };

            items.push(FileItem::new(
                entry.name,
                PathBuf::from(&entry.path),
                file_type,
                entry.size,
                entry.last_modified,
                0,
            ));
        }

        sink.push_batch(items);
        Ok(())
    }

    /// `path` に対応するエントリが存在するか返す。失敗は `false` に畳む互換形。
    /// 区別が要る側は [`try_exists`](Self::try_exists) を使う。
    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// `path` に対応するエントリが存在するか返す。判定は `ArchiveProvider` に委譲する。書き込みバッチ中は
    /// 仮置きした追加を先に見る（`writable.rs`、#1477）。
    ///
    /// `FileSystem::exists` にトークンの口が無いので `None`（`open_read` の doc を参照）。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        self.try_exists_impl(path)
    }

    /// 書庫内の照合は大小を区別する（provider の照合が厳密一致のため、#1477）。
    fn name_equivalence(&self) -> crate::domain::file_system::NameEquivalence {
        crate::domain::file_system::NameEquivalence::Exact
    }

    /// 物理書庫の編集できる形式（ZIP）だけが書ける（#1477）。ネストした書庫（一時コピー）は
    /// 書き換えても元の書庫へ戻らないので読み取り専用のまま。
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        (self._temp_guards.is_empty() && self.provider.editor().is_some()).then_some(self)
    }

    /// 取得コピーのゾーンは根の物理書庫のマークに従う（#2896）。根にマークが無ければ付けない
    /// （Explorer の展開と同じ）。読めない根（動かされた・ロック中）と解釈できない値は Internet。
    /// 根が分からないときも出所を信頼できないので Internet。
    fn fetched_copy_zone(&self, _path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        use crate::domain::zone_identifier::ZoneId;
        match &self.zone_origin {
            // 読めなかった（根が動かされた・ロック中など）を「マーク無し」と読まない
            // （PR#2905 レビュー P2）。
            Some(root) => crate::infrastructure::zone_identifier::read_as_origin(root),
            None => Some(ZoneId::Internet),
        }
    }

    /// 物理書庫なら書庫ファイルのパス（#1477）。ネストした書庫（一時コピー）は物理の同一性を
    /// 名乗れないので `None`。
    fn backing_file(&self) -> Option<&std::path::Path> {
        self._temp_guards
            .is_empty()
            .then_some(self.archive_path.as_path())
    }

    /// アーカイブ内にドライブの概念はないため、常に空ベクターを返す。
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    /// `path` に対応する `FileItem` を返す。
    ///
    /// `".."` は `ParentDir` として即座に返す。それ以外は**親ディレクトリを列挙して当該名の
    /// エントリを引き**、そのエントリの `is_dir` で `Directory` / `File` を判定する。
    /// `list_directory` は暗黙的ディレクトリも明示的ディレクトリも末尾スラッシュ無しの `path`
    /// で返すため、末尾スラッシュの有無で判定すると暗黙的ディレクトリを File と誤判定する。
    /// 親エントリ参照なら `list_directory` と構造的に一致し、全 provider で齟齬が出ない。
    /// サイズ・更新日時も同じ `ArchiveEntry`（既に列挙済み）から反映するため追加 I/O は無く、
    /// `list_directory` と同一の値を返す。仮想ファイルのドラッグ／クリップボード時に
    /// `FILEDESCRIPTORW` のサイズが埋まる（#1009）。
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // アーカイブ内での ".." は特殊な ParentDir として扱う必要はない（親の物理パスやアーカイブ内フォルダーになる）
        // ただし、list_directory で ".." を作っているのと整合性を取る
        if path == Path::new("..") {
            return Ok(FileItem::new(
                "..".to_string(),
                PathBuf::from(".."),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

        self.get_item_impl(path)
    }

    /// パスの最終コンポーネントを表示名として返す。
    fn get_display_name(&self, path: &Path) -> Option<String> {
        path.file_name().map(|n| n.to_string_lossy().to_string())
    }

    /// アーカイブ内エントリの内容をバイト列として読み出し、読み取りストリームを返す。
    ///
    /// ネストしたアーカイブを開く際、ルーターがこの経路で内側アーカイブのバイトを
    /// 取得して一時ファイルへ展開する。`ArchiveProvider::read_entry` に委譲する。
    ///
    /// `FileSystem::open_read` にトークンの口が無いので `None`（#2108 でも `open_read` 側は
    /// 据え置き。bounded 側だけ通した）。
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let bytes = self
            .provider
            .read_entry(&self.archive_path, &entry_path(path), None)?;
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }

    /// 先頭 `limit` バイトまでを読む（#1091）。
    ///
    /// 既定実装（`open_read()` + `take()`）では防御にならない。`open_read()` は
    /// [`ArchiveProvider::read_entry`] でエントリ全体を `Vec<u8>` へ展開してから `Cursor` を
    /// 返すため、読み側で打ち切っても戻ってきた時点で全量がメモリに載っている。
    /// [`ArchiveProvider::read_entry_bounded`] へ委譲して**展開量そのもの**を抑える。
    ///
    /// `cancel` は `read_entry_bounded` へ渡す。provider の失敗はキャンセル済みなら
    /// `OperationCancelled` へ畳む（`list_directory` と同じ規則、#2090 / #2108）。
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let bytes = match self.provider.read_entry_bounded(
            &self.archive_path,
            &entry_path(path),
            limit,
            cancel,
        ) {
            Ok(bytes) => bytes,
            Err(e) => {
                check_cancellation(cancel)?;
                return Err(e);
            }
        };
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }

    /// [`ArchiveProvider::read_entries_bounded`] へ委譲し、ソリッド書庫を 1 パスで復号する
    /// （#2636）。1 件ずつ `open_read_bounded` を呼ぶと、ソリッド 7z は N 件で O(N²) になる。
    ///
    /// 各件の失敗は `open_read_bounded` と同じ規則——キャンセル済みなら `OperationCancelled`
    /// へ畳む。
    fn read_many_bounded(
        &self,
        paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        let normalized: Vec<PathBuf> = paths.iter().map(|p| entry_path(p)).collect();
        let paths: Vec<&Path> = normalized.iter().map(PathBuf::as_path).collect();
        self.provider.read_entries_bounded(
            &self.archive_path,
            &paths,
            limit,
            cancel,
            &mut |index, result| match result {
                Ok(bytes) => on_entry(index, Ok(bytes)),
                Err(e) => on_entry(index, Err(check_cancellation(cancel).err().unwrap_or(e))),
            },
        );
    }

    /// 暗号化書庫の鍵を尋ねながら開く（#2187）。**鍵を尋ねるのはこの入口だけ**——`open_read` /
    /// `open_read_bounded` は従来どおり黙って失敗する（プレビュー・内容検索・ネスト進入はそちら
    /// を使うので、利用者が始めていない走査からモーダルは飛び出さない）。
    ///
    /// provider は預かり所（`self.password`）からしか鍵を受け取らない（`password_for`）ので、
    /// `source` から得た入力値は**一時的に預けて開き直す**——展開側 `with_archive_password` が
    /// 鍵を直接渡すのと違い、ここは預かり所を経由するしかない。通ったら [`ArchivePasswordSource::accept`]
    /// で確定し、通らなければ捨てる。**通ったと分かっていない鍵を預かりに残すと、その書庫は
    /// 次の読みも黙って失敗し続ける。** 預けてから読み直すまでの間、同じ書庫を読む別の入口
    /// （プレビュー・内容検索）が未検証の鍵を使いうるが、ナビゲーション側の「入力値を検証前に
    /// 預ける」（`open_archive_password`）と同じ窓で、通らなければここで捨てるのも同じ。
    ///
    /// # 何を「拒否された」と見るか
    ///
    /// 1 周目の `read_entry` は、**他の入口が預けていた鍵があればそれを既に使っている**
    /// （展開側が 1 周目を必ず鍵なしで試すのと違う）。その周に鍵が使われていたかを
    /// `key_in_play` で測り、失敗したなら**最初から尋ね直し（`retry = true`）**として扱う——
    /// `retry = false` で尋ねると調達先（`JobArchivePassword`）は覚えている値をそのまま返すので、
    /// 同じ鍵での確定的に無駄な 1 周が利用者への尋ね直しの枠を食う（セルフレビュー medium）。
    ///
    /// 鍵が使われていた周の `ArchiveError` も拒否と同じに扱う。RAR4 の `-p` は誤鍵を検証値で
    /// 弾けず復号結果の CRC 不一致（`BadData` → `ArchiveError`）にしかならない（#2151）ので、
    /// ここで即終了にすると、この経路が「`-p` の rar から中身を取り出す唯一の手段」でありながら
    /// 打ち間違いが「書庫が壊れている」で終わって尋ね直せない。鍵が使われていない周の
    /// `ArchiveError`（RAR4 は鍵なしなら `MissingPassword` → `Required` で返る）は本物の失敗
    /// なので尋ねない。
    ///
    /// 尋ねるのは**エントリごとに 2 回まで**（初回 + 尋ね直し 1 回。預かりが拒否された周は
    /// 初回から尋ね直し）。7z のヘッダー平文と RAR4 は誤鍵と破損を原理的に区別できず（#1397）、
    /// provider 経路には展開側の「尋ね直した鍵か」フラグが無い。ZIP / rar5 は検証値で確定判定
    /// できるが、同じ上限で打ち切る——続きはもう一度コピーすればよい。
    ///
    /// 中断（`source.password` が `None`）は [`AppError::ArchivePasswordRequired`] で終える
    /// （展開側と同じ）。`OperationCancelled` にすると何が足りなかったか出せない。
    fn open_read_with_password(
        &self,
        path: &Path,
        source: crate::domain::file_system::PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (Some(source), Some(store)) = (source, &self.password) else {
            return self.open_read(path);
        };
        let path = entry_path(path);
        let path = path.as_path();
        let identity = store.identity_for(&self.archive_path);
        // この関数が預けた鍵（通ったら `accept`、通らなければ捨てる）。
        let mut tentative: Option<String> = None;
        let mut asks = 0usize;
        loop {
            // この周で provider が使う鍵があるか——自分が預けた `tentative` か、他の入口
            // （ナビゲーション・明示コマンド・別のコピー）が預けていた鍵。
            let key_in_play =
                tentative.is_some() || store.password_for_identity(&identity).is_some();
            let rejected = match self.provider.read_entry(&self.archive_path, path, None) {
                Ok(bytes) => {
                    if let Some(pw) = &tentative {
                        source.accept(&self.archive_path, pw);
                    }
                    return Ok(Box::new(std::io::Cursor::new(bytes)));
                }
                Err(
                    e @ (AppError::ArchivePasswordRequired(_)
                    | AppError::ArchivePasswordIncorrect(_)),
                ) => e,
                // RAR4 の誤鍵は `BadData` → `ArchiveError`（#2151）。鍵を渡していた周なら誤鍵で
                // ありうるので、拒否と同じ枠で 1 度だけ尋ね直す（上の doc）。
                Err(e @ AppError::ArchiveError(_)) if key_in_play => e,
                Err(other) => {
                    if tentative.take().is_some() {
                        store.set(&identity, None);
                    }
                    return Err(other);
                }
            };
            if tentative.take().is_some() {
                store.set(&identity, None);
            }
            if asks >= 2 {
                return Err(rejected);
            }
            // 鍵が使われて拒否されたなら尋ね直し——調達先に覚えている値を返させず、預かりを
            // 捨てさせる（`JobArchivePassword::password` の `retry`）。
            let Some(pw) = source.password(&self.archive_path, key_in_play) else {
                let name = self
                    .archive_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                return Err(AppError::ArchivePasswordRequired(name));
            };
            store.set(&identity, Some(pw.clone()));
            tentative = Some(pw);
            asks += 1;
        }
    }

    /// 書庫が載っているボリュームがキー（#1475）。引数の `path`（書庫内パス）は見ない
    /// ——書庫自身がどのボリュームにあるかだけが並列実行の可否を決める。ネストした書庫は
    /// 一時ディレクトリ（`_temp_guards`）に展開されているので、そのボリュームになる。
    fn resource_key(&self, _path: &Path) -> Option<ResourceKey> {
        Some(
            crate::infrastructure::local_filesystem::resource_key::local_resource_key(
                &self.archive_path,
            ),
        )
    }
}

/// `ArchiveFileSystemFactory` の本番実装。
///
/// `FileSystemRouter` に登録され、アーカイブを開く際に `ArchiveFileSystem` を生成する。
///
/// # 鍵の別名を張るのはここ（#1972）
///
/// ネストした書庫は一時ファイルへ書き出してから provider へ渡すので、provider が鍵を引く
/// パスは**開くたびに変わる**。書庫の同一性を受け取れるのは生成の 1 点だけなので、ここで
/// 一時パスを同一性の別名として登録し、引換券を生成した `FileSystem` に持たせる。
pub struct ArchiveFileSystemFactoryImpl {
    /// アプリで唯一の [`ArchivePassword`](crate::application::archive_password::ArchivePassword)。
    /// 別名を張る（#1972）のと、生成した FS へ持たせる（#2187。`open_read_with_password` が
    /// 入力値を一時的に預ける先）ために持つ。鍵の値をここで読むことはない。
    password: Arc<crate::application::archive_password::ArchivePassword>,
}

impl ArchiveFileSystemFactoryImpl {
    /// アプリで唯一の預かり所を配って構築する。
    pub fn new(password: Arc<crate::application::archive_password::ArchivePassword>) -> Self {
        Self { password }
    }

    /// 誰も見ない預かり所を持つ生成器（**テスト専用**）。
    ///
    /// `Default` にしない——本番でうっかり使うと、ネストした書庫の別名が
    /// **どこからも引かれない預かり所**へ張られ、鍵が届かないまま静かに #1972 へ戻る。
    /// 本番の入口は [`new`](Self::new) だけである。
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self::new(Arc::new(
            crate::application::archive_password::ArchivePassword::new(),
        ))
    }
}

impl ArchiveFileSystemFactory for ArchiveFileSystemFactoryImpl {
    fn create(
        &self,
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
        identity: Option<crate::domain::archive_identity::ArchiveIdentity>,
    ) -> Arc<dyn FileSystem> {
        // マークを引き継ぐ根（#2896）。同一性があればその根、無くて temp_guards も空なら物理書庫の
        // 直開きなのでそのパス、それ以外（出所不明の一時コピー）は `None`。
        let zone_origin = match &identity {
            Some(identity) => Some(identity.root().to_path_buf()),
            None if temp_guards.is_empty() => Some(archive_path.clone()),
            None => None,
        };
        // 物理書庫の直開きなら別名は要らない。provider が受け取るパスがそのまま
        // 同一性なので、張っても増えるのは表の項目だけである。
        let alias = identity
            .filter(|identity| !identity.is_physical())
            .map(|identity| {
                crate::application::archive_password::ArchivePassword::alias(
                    &self.password,
                    &archive_path,
                    &identity,
                )
            });
        // 預かり所は provider と同じ `Arc`（`archive_wiring`）。ここで持たせないと
        // `open_read_with_password` が尋ねられず、コピー元が書庫のときだけ鍵を尋ねなくなる。
        match alias {
            Some(alias) => Arc::new(
                ArchiveFileSystem::with_password_alias(archive_path, provider, temp_guards, alias)
                    .with_zone_origin(zone_origin)
                    .with_password_store(self.password.clone()),
            ),
            None => Arc::new(
                ArchiveFileSystem::with_temp_guards(archive_path, provider, temp_guards)
                    .with_zone_origin(zone_origin)
                    .with_password_store(self.password.clone()),
            ),
        }
    }

    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
        Box::new(Self {
            password: self.password.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockArchiveProvider;

    #[test]
    fn test_list_directory_includes_parent_entry() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // MockArchiveProvider returns empty entries, but ArchiveFileSystem adds ".."
        let items = crate::domain::file_system::collect_directory(&fs, Path::new("folder"))
            .expect("Failed to list");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "..");
        assert_eq!(items[0].file_type, FileType::ParentDir);
    }

    #[test]
    fn test_list_directory_at_root() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        let items = crate::domain::file_system::collect_directory(&fs, Path::new(""))
            .expect("Failed to list");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "..");
        assert_eq!(items[0].path, PathBuf::from(".."));
    }

    #[test]
    fn test_exists_delegates_to_provider() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // MockArchiveProvider::exists always returns true
        assert!(fs.exists(Path::new("any/path")));
    }

    /// editor を持たない provider（ZIP 以外の形式）の書庫は読み取り専用のまま
    /// （`as_writable` / `as_compressible` が `None`）であることを守る。ZIP の書き込み可は
    /// `archive_filesystem/writable.rs` 側のテストが見る。
    #[test]
    fn test_read_only_operations_return_none() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        assert!(fs.as_writable().is_none());
        assert!(fs.as_compressible().is_none());
    }

    /// 明示的ディレクトリエントリ（`folder/`）を持つ ZIP で、`get_item` が
    /// 末尾スラッシュ無しのパスでも Directory / File を正しく判定することを検証する。
    #[test]
    fn test_get_item_directory_distinction() {
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("explicit.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/file.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let fs = ArchiveFileSystem::new(zip_path, Arc::new(ZipArchiveProvider::default()));

        // list_directory はディレクトリのパスを末尾スラッシュ無しで返すため、その形でも Directory 判定。
        let item_dir = fs
            .get_item(Path::new("folder"))
            .expect("Failed to get item");
        assert_eq!(item_dir.file_type, FileType::Directory);
        assert_eq!(item_dir.name, "folder");

        let item_file = fs
            .get_item(Path::new("folder/file.txt"))
            .expect("Failed to get item");
        assert_eq!(item_file.file_type, FileType::File);
        assert_eq!(item_file.name, "file.txt");
    }

    /// 暗黙的ディレクトリ（`a/b/c.txt` のみで `a/`・`a/b/` エントリ無し）の回帰テスト。
    /// `get_item` が暗黙的ディレクトリを Directory として判定する（Issue #601）。
    #[test]
    fn test_get_item_implicit_directory() {
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("implicit.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a/b/c.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let fs = ArchiveFileSystem::new(zip_path, Arc::new(ZipArchiveProvider::default()));

        let item_a = fs.get_item(Path::new("a")).expect("Failed to get item 'a'");
        assert_eq!(item_a.file_type, FileType::Directory);
        assert_eq!(item_a.name, "a");

        let item_ab = fs
            .get_item(Path::new("a/b"))
            .expect("Failed to get item 'a/b'");
        assert_eq!(item_ab.file_type, FileType::Directory);
        assert_eq!(item_ab.name, "b");

        let item_file = fs
            .get_item(Path::new("a/b/c.txt"))
            .expect("Failed to get item 'a/b/c.txt'");
        assert_eq!(item_file.file_type, FileType::File);
        assert_eq!(item_file.name, "c.txt");

        // 存在しないパスはエラー。
        assert!(fs.get_item(Path::new("a/nonexistent")).is_err());
    }

    /// `open_read_bounded()` は `read_entry_bounded()` へ委譲し、**`read_entry()` を呼ばない**
    /// （#1091）。
    ///
    /// 検証は読めたバイト数ではなく**呼び出しの境界**で行う。`read_entry()` は展開しきってから
    /// 返す契約なので、そこを通ってしまうと後段でいくら切り詰めても全量がメモリに載る。
    /// バイト数だけを見るテストではこの違いを検出できない。
    #[test]
    fn bounded_read_delegates_to_bounded_provider_entry_point() {
        use std::sync::Mutex;

        /// `read_entry()` が呼ばれたら失敗させ、`read_entry_bounded()` の上限を記録する provider。
        struct SpyProvider {
            seen_limit: Mutex<Option<u64>>,
        }

        impl ArchiveProvider for SpyProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                panic!(
                    "read_entry() はエントリ全体を展開するので bounded 経路から呼んではならない"
                );
            }
            fn read_entry_bounded(
                &self,
                _: &Path,
                _: &Path,
                limit: u64,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                *self.seen_limit.lock().unwrap() = Some(limit);
                Ok(vec![b'a'; limit as usize])
            }
        }

        let provider = Arc::new(SpyProvider {
            seen_limit: Mutex::new(None),
        });
        let fs = ArchiveFileSystem::new(PathBuf::from("bomb.zip"), provider.clone());

        let mut buf = Vec::new();
        fs.open_read_bounded(Path::new("huge.txt"), 16, None)
            .expect("bounded read failed")
            .read_to_end(&mut buf)
            .expect("read failed");

        assert_eq!(*provider.seen_limit.lock().unwrap(), Some(16));
        assert_eq!(buf.len(), 16);
    }

    /// `read_many_bounded()` は `read_entries_bounded()` を 1 回だけ呼び、1 件ずつの
    /// `read_entry_bounded()` へ分解しない（#2636）。
    ///
    /// 分解するとソリッド書庫が N 件で O(N²) に戻る。バイト列だけを見るテストでは、分解しても
    /// 同じ結果が返るので検出できない。
    #[test]
    fn read_many_bounded_delegates_to_provider() {
        use std::sync::Mutex;

        struct SpyProvider {
            batch_calls: Mutex<Vec<(usize, u64)>>,
        }

        impl ArchiveProvider for SpyProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["7z"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                panic!("read_entry() は呼んではならない");
            }
            fn read_entry_bounded(
                &self,
                _: &Path,
                _: &Path,
                _: u64,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                panic!("read_entry_bounded() へ分解してはならない");
            }
            fn read_entries_bounded(
                &self,
                _: &Path,
                entry_paths: &[&Path],
                limit: u64,
                _: Option<&AtomicBool>,
                on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
            ) {
                self.batch_calls
                    .lock()
                    .unwrap()
                    .push((entry_paths.len(), limit));
                for index in (0..entry_paths.len()).rev() {
                    on_entry(index, Ok(vec![index as u8]));
                }
            }
        }

        let provider = Arc::new(SpyProvider {
            batch_calls: Mutex::new(Vec::new()),
        });
        let fs = ArchiveFileSystem::new(PathBuf::from("solid.7z"), provider.clone());

        let mut got: Vec<(usize, Vec<u8>)> = Vec::new();
        fs.read_many_bounded(
            &[Path::new("a"), Path::new("b"), Path::new("c")],
            16,
            None,
            &mut |index, result| got.push((index, result.expect("entry"))),
        );

        assert_eq!(*provider.batch_calls.lock().unwrap(), vec![(3, 16)]);
        got.sort();
        assert_eq!(got, vec![(0, vec![0]), (1, vec![1]), (2, vec![2])]);
    }

    /// 一括読みを上書きしていない provider（トレイトの既定実装）でも、取り消し済みなら各添字へ
    /// ちょうど 1 回 `OperationCancelled` が届き、読みに行かない（#2636）。
    #[test]
    fn read_many_bounded_default_provider_honours_cancel() {
        let fs = ArchiveFileSystem::new(PathBuf::from("a.zip"), Arc::new(MockArchiveProvider));
        let cancel = AtomicBool::new(true);
        let mut got: Vec<(usize, bool)> = Vec::new();
        fs.read_many_bounded(
            &[Path::new("x"), Path::new("y"), Path::new("z")],
            16,
            Some(&cancel),
            &mut |i, r| got.push((i, matches!(r, Err(AppError::OperationCancelled)))),
        );
        got.sort();
        assert_eq!(got, vec![(0, true), (1, true), (2, true)]);
    }

    /// bounded 未対応の provider でも、`read_entry()` の全量展開へは落ちない（#1091）。
    ///
    /// `MockArchiveProvider` は `read_entry_bounded()` を上書きしていない（＝トレイトの既定
    /// 実装）。既定がエラーであることで、bounded 化を忘れた provider が黙って防御を無効化する
    /// 事故を防ぐ。
    #[test]
    fn bounded_read_errors_instead_of_falling_back_to_full_extraction() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // read_entry() は Ok(vec![]) を返すので、フォールバックしていれば成功してしまう。
        assert!(
            fs.open_read_bounded(Path::new("any.txt"), 16, None)
                .is_err(),
            "既定実装は read_entry() へフォールバックしてはならない"
        );
    }

    fn make_zip(path: &Path) {
        use std::io::Write;
        use zip::write::FileOptions;
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a.txt", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.finish().unwrap();
    }

    fn mark(path: &Path, body: &str) {
        std::fs::write(format!("{}:Zone.Identifier", path.display()), body).unwrap();
    }

    #[test]
    fn fetched_copy_zone_follows_the_physical_archive() {
        use crate::domain::zone_identifier::ZoneId;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        make_zip(&zip_path);
        let fs = ArchiveFileSystem::new(zip_path.clone(), Arc::new(ZipArchiveProvider::default()));
        assert_eq!(fs.fetched_copy_zone(Path::new("a.txt")), None);

        mark(&zip_path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );
    }

    /// 本番の物理書庫は factory を同一性 `None`・一時ディレクトリ無しで通る（scheme_provider の
    /// Physical 腕）。その腕が根を書庫自身に決めないと、マークの無い書庫の中身まで Internet に
    /// なる（保護ビューや SmartScreen が毎回出る）。
    #[test]
    fn factory_takes_the_zone_of_a_physical_archive_from_the_archive_itself() {
        use crate::domain::zone_identifier::ZoneId;

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        make_zip(&zip_path);
        let fs = ArchiveFileSystemFactoryImpl::for_tests().create(
            zip_path.clone(),
            Arc::new(MockArchiveProvider),
            Vec::new(),
            None,
        );
        assert_eq!(fs.fetched_copy_zone(Path::new("a.txt")), None);

        mark(&zip_path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );
    }

    #[test]
    fn fetched_copy_zone_reads_unparsable_mark_as_internet() {
        use crate::domain::zone_identifier::ZoneId;

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        make_zip(&zip_path);
        mark(&zip_path, "[ZoneTransfer]\r\nZoneId=abc\r\n");
        let fs = ArchiveFileSystem::new(zip_path, Arc::new(MockArchiveProvider));
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );
    }

    #[test]
    fn nested_archive_takes_the_zone_of_the_root() {
        use crate::domain::archive_identity::ArchiveIdentity;
        use crate::domain::zone_identifier::ZoneId;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("outer.zip");
        make_zip(&root);
        // 一時コピー側にはマークが無い。
        let temp_dir = tempfile::tempdir().unwrap();
        let temp_path = temp_dir.path().join("inner.zip");
        make_zip(&temp_path);

        let factory = ArchiveFileSystemFactoryImpl::for_tests();
        let fs = factory.create(
            temp_path.clone(),
            Arc::new(MockArchiveProvider),
            vec![temp_dir],
            Some(ArchiveIdentity::nested(
                root.clone(),
                vec!["inner.zip".into()],
            )),
        );
        // 根を見ている（根が分からないときの Internet とは違う答え）ことを、マーク無しの
        // `None` と、Internet 以外のゾーンの両方で確かめる。
        assert_eq!(fs.fetched_copy_zone(Path::new("a.txt")), None);
        mark(&root, "[ZoneTransfer]\r\nZoneId=2\r\n");
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Trusted)
        );
        // 進入後に根が動かされても、読めないことを「マーク無し」と読まない（PR#2905 レビュー
        // P2）。内側は保持した一時コピーから読み続けられるので、ここで None だと警告なしになる。
        std::fs::remove_file(&root).unwrap();
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );

        // 根が分からない一時コピーは出所を信頼しない。
        let temp_dir2 = tempfile::tempdir().unwrap();
        let fs = factory.create(
            temp_path,
            Arc::new(MockArchiveProvider),
            vec![temp_dir2],
            None,
        );
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );
    }

    #[test]
    fn test_factory_creates_archive_filesystem() {
        let factory = ArchiveFileSystemFactoryImpl::for_tests();
        let provider = Arc::new(MockArchiveProvider);
        let fs = factory.create(PathBuf::from("test.zip"), provider, Vec::new(), None);
        assert!(fs.list_drives().is_ok());
    }

    /// `ArchiveFileSystem::list_directory` に渡した `cancel` が、`ArchiveProvider::list_directory`
    /// へそのまま届くことを検証する（#2090）。
    #[test]
    fn list_directory_hands_the_cancel_token_to_the_provider() {
        use crate::domain::file_system::VecSink;
        use std::sync::Mutex;

        struct SpyProvider {
            seen_token: Mutex<Option<usize>>,
        }

        impl ArchiveProvider for SpyProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                cancel: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                *self.seen_token.lock().unwrap() = cancel.map(|c| c as *const AtomicBool as usize);
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
        }

        let provider = Arc::new(SpyProvider {
            seen_token: Mutex::new(None),
        });
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider.clone());

        let token = AtomicBool::new(false);
        let mut sink = VecSink::default();
        fs.list_directory(Path::new(""), &mut sink, Some(&token))
            .expect("list_directory failed");

        let expected = &token as *const AtomicBool as usize;
        assert_eq!(*provider.seen_token.lock().unwrap(), Some(expected));
    }

    /// provider の失敗が**キャンセル後**なら `OperationCancelled` に変換され、**キャンセル前**
    /// なら元の `Io` のまま出ることを検証する（#2090）。読み口（`ArchiveSource`）はトークンが
    /// 立つと再開せずに元の I/O 失敗を返すため、`list_directory` はキャンセル済みかどうかを
    /// エラー変換の合流点で見分ける必要がある。
    #[test]
    fn a_provider_failure_after_cancellation_is_reported_as_cancelled() {
        use crate::domain::file_system::VecSink;

        struct AlwaysFailingProvider;

        impl ArchiveProvider for AlwaysFailingProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Err(AppError::Io(std::io::Error::from_raw_os_error(59)))
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
        }

        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), Arc::new(AlwaysFailingProvider));

        // (a) キャンセル済みなら OperationCancelled へ変換される。
        let cancelled = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = fs.list_directory(Path::new(""), &mut sink, Some(&cancelled));
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "キャンセル後の失敗は OperationCancelled のはず: {result:?}"
        );

        // (b) キャンセルされていなければ、元の Io のまま出る（OperationCancelled に化けない）。
        let not_cancelled = AtomicBool::new(false);
        let mut sink = VecSink::default();
        let result = fs.list_directory(Path::new(""), &mut sink, Some(&not_cancelled));
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "キャンセルされていない失敗は Io のはず: {result:?}"
        );
    }

    /// `ArchiveFileSystem::open_read_bounded` に渡した `cancel` が、
    /// `ArchiveProvider::read_entry_bounded` へそのまま届くことを検証する（#2108）。
    #[test]
    fn bounded_read_hands_the_cancel_token_to_the_provider() {
        use std::sync::Mutex;

        struct SpyProvider {
            seen_token: Mutex<Option<usize>>,
        }

        impl ArchiveProvider for SpyProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                panic!(
                    "read_entry() はエントリ全体を展開するので bounded 経路から呼んではならない"
                );
            }
            fn read_entry_bounded(
                &self,
                _: &Path,
                _: &Path,
                limit: u64,
                cancel: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                *self.seen_token.lock().unwrap() = cancel.map(|c| c as *const AtomicBool as usize);
                Ok(vec![b'a'; limit as usize])
            }
        }

        let provider = Arc::new(SpyProvider {
            seen_token: Mutex::new(None),
        });
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider.clone());

        let token = AtomicBool::new(false);
        fs.open_read_bounded(Path::new("a.txt"), 16, Some(&token))
            .expect("bounded read failed");

        let expected = &token as *const AtomicBool as usize;
        assert_eq!(*provider.seen_token.lock().unwrap(), Some(expected));
    }

    /// `open_read_bounded` の provider 失敗も、`list_directory` と同じ規則で
    /// **キャンセル済みなら** `OperationCancelled` へ畳む（#2108）。
    #[test]
    fn a_bounded_read_failure_after_cancellation_is_reported_as_cancelled() {
        struct AlwaysFailingProvider;

        impl ArchiveProvider for AlwaysFailingProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
            fn read_entry_bounded(
                &self,
                _: &Path,
                _: &Path,
                _: u64,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Err(AppError::Io(std::io::Error::from_raw_os_error(59)))
            }
        }

        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), Arc::new(AlwaysFailingProvider));

        // (a) キャンセル済みなら OperationCancelled へ変換される。
        let cancelled = AtomicBool::new(true);
        let result = fs
            .open_read_bounded(Path::new("a.txt"), 16, Some(&cancelled))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "キャンセル後の失敗は OperationCancelled のはず: {result:?}"
        );

        // (b) キャンセルされていなければ、元の Io のまま出る（OperationCancelled に化けない）。
        let not_cancelled = AtomicBool::new(false);
        let result = fs
            .open_read_bounded(Path::new("a.txt"), 16, Some(&not_cancelled))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "キャンセルされていない失敗は Io のはず: {result:?}"
        );
    }

    /// **`try_exists` は provider の失敗をそのまま伝え、`exists` はそれを `false` に畳む**
    /// （#2127）。`try_exists` が畳む変異、`exists` が `unwrap` 等で panic する変異で落ちる。
    #[test]
    fn try_exists_propagates_the_provider_failure_and_exists_folds_it() {
        struct AlwaysFailingProvider;

        impl ArchiveProvider for AlwaysFailingProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Err(AppError::Io(std::io::Error::from_raw_os_error(59)))
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
        }

        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), Arc::new(AlwaysFailingProvider));

        let result = fs.try_exists(Path::new("a.txt"));
        assert!(
            matches!(&result, Err(AppError::Io(e)) if e.raw_os_error() == Some(59)),
            "try_exists は provider の失敗をそのまま伝えるべき: {result:?}"
        );

        assert!(
            !fs.exists(Path::new("a.txt")),
            "exists は失敗を false に畳むべき"
        );
    }

    // ─── open_read_with_password（#2187）─────────────────────────────

    use crate::application::archive_password::ArchivePassword;
    use crate::domain::file_system::ArchivePasswordSource;
    use std::collections::VecDeque;
    use std::io::Read;
    use std::sync::Mutex;

    /// 預かり所の鍵で読める／読めないを模す provider。鍵を見るのは `read_entry` だけ。
    ///
    /// 鍵ごとの答え: 無し → `Required`、`good` → 本文、`corrupt` → `ArchiveError`（RAR4 の誤鍵と
    /// 同型、#2151）、`io` → `Io`（環境側の失敗）、その他 → `Incorrect`。`broken` を立てると
    /// 鍵に関わらず `ArchiveError`（鍵の要らない壊れた書庫）。
    struct KeyedProvider {
        store: Arc<ArchivePassword>,
        calls: Mutex<usize>,
        broken: AtomicBool,
    }

    impl KeyedProvider {
        fn new(store: Arc<ArchivePassword>) -> Self {
            Self {
                store,
                calls: Mutex::new(0),
                broken: AtomicBool::new(false),
            }
        }
    }

    impl ArchiveProvider for KeyedProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["zip"]
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
            Ok(vec![])
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
            Ok(vec![])
        }
        fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
            Ok(true)
        }
        fn read_entry(
            &self,
            archive_path: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            *self.calls.lock().unwrap() += 1;
            if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(AppError::ArchiveError("broken".to_string().into()));
            }
            match self.store.password_for(archive_path).as_deref() {
                None => Err(AppError::ArchivePasswordRequired("a.zip".to_string())),
                Some("good") => Ok(b"secret".to_vec()),
                Some("corrupt") => Err(AppError::ArchiveError("bad data".to_string().into())),
                Some("io") => Err(AppError::Io(std::io::Error::other("network"))),
                Some(_) => Err(AppError::ArchivePasswordIncorrect("a.zip".to_string())),
            }
        }
    }

    /// 尋ねられた `retry` の履歴を記録し、用意した答えを順に返す source。
    struct ScriptedSource {
        answers: Mutex<VecDeque<Option<String>>>,
        asked: Mutex<Vec<bool>>,
        accepted: Mutex<Vec<(PathBuf, String)>>,
    }

    impl ScriptedSource {
        fn new(answers: Vec<Option<&str>>) -> Self {
            Self {
                answers: Mutex::new(
                    answers
                        .into_iter()
                        .map(|a| a.map(|s| s.to_string()))
                        .collect(),
                ),
                asked: Mutex::new(Vec::new()),
                accepted: Mutex::new(Vec::new()),
            }
        }
    }

    impl ArchivePasswordSource for ScriptedSource {
        fn password(&self, _archive_path: &Path, retry: bool) -> Option<String> {
            self.asked.lock().unwrap().push(retry);
            self.answers.lock().unwrap().pop_front().flatten()
        }

        fn accept(&self, archive_path: &Path, password: &str) {
            self.accepted
                .lock()
                .unwrap()
                .push((archive_path.to_path_buf(), password.to_string()));
        }
    }

    /// **1 度だけ尋ね、通った鍵は預かりに残る。**
    #[test]
    fn open_read_with_password_asks_once_and_keeps_the_accepted_key() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("good")]);

        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("読めるはず")
            .read_to_end(&mut buf)
            .unwrap();

        assert_eq!(buf, b"secret");
        assert_eq!(*source.asked.lock().unwrap(), vec![false]);
        assert_eq!(
            *source.accepted.lock().unwrap(),
            vec![(archive_path.clone(), "good".to_string())]
        );
        assert_eq!(
            store.password_for_identity(
                &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path)
            ),
            Some("good".to_string())
        );
    }

    /// **誤鍵の後は `retry = true` で尋ね直し、成功すれば正しい鍵が残る。**
    #[test]
    fn open_read_with_password_reasks_with_retry_after_incorrect() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("bad"), Some("good")]);

        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("2 回目で読めるはず")
            .read_to_end(&mut buf)
            .unwrap();

        assert_eq!(buf, b"secret");
        assert_eq!(*source.asked.lock().unwrap(), vec![false, true]);
        assert_eq!(
            store.password_for(&PathBuf::from("a.zip")),
            Some("good".to_string())
        );
    }

    /// **尋ね直しは 1 度だけ。** 3 回とも誤鍵なら `ArchivePasswordIncorrect` のまま終わり、
    /// 尋ねた回数は 2 回（初回 + 尋ね直し 1 回）で打ち切る。預かりも残さない。
    #[test]
    fn open_read_with_password_stops_after_one_reask() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("bad"), Some("bad"), Some("bad")]);

        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchivePasswordIncorrect(_))),
            "{result:?}"
        );
        assert_eq!(
            source.asked.lock().unwrap().len(),
            2,
            "尋ね直しは 1 度だけのはず"
        );
        assert_eq!(
            store.password_for(&archive_path),
            None,
            "預かりが残っている"
        );
    }

    /// **中断（`None`）は `ArchivePasswordRequired` で終わり、何も預からない。**
    #[test]
    fn open_read_with_password_cancel_ends_with_required_and_keeps_nothing() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![None]);

        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "{result:?}"
        );
        assert_eq!(store.password_for(&archive_path), None);
        assert!(source.accepted.lock().unwrap().is_empty());
    }

    /// **鍵以外の失敗（環境側の `Io`）でも、通っていない鍵は捨てる。** 尋ね直しもしない
    /// （鍵を変えても直らない）。
    #[test]
    fn open_read_with_password_drops_tentative_key_on_non_password_failure() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("io"), Some("good")]);

        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(matches!(result, Err(AppError::Io(_))), "{result:?}");
        assert_eq!(source.asked.lock().unwrap().len(), 1, "Io で尋ね直している");
        assert_eq!(store.password_for(&archive_path), None);
    }

    /// **鍵を渡していた周の `ArchiveError` は拒否と同じ**（RAR4 の誤鍵は `BadData` →
    /// `ArchiveError` にしかならない、#2151）——1 度だけ `retry = true` で尋ね直し、通れば
    /// 正しい鍵が残る。`ArchiveError` を即終了へ戻すと落ちる（セルフレビュー medium）。
    #[test]
    fn open_read_with_password_reasks_once_after_archive_error_with_a_key() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.rar");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("corrupt"), Some("good")]);

        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("尋ね直した鍵で読めるはず")
            .read_to_end(&mut buf)
            .unwrap();

        assert_eq!(buf, b"secret");
        assert_eq!(*source.asked.lock().unwrap(), vec![false, true]);
        assert_eq!(store.password_for(&archive_path), Some("good".to_string()));

        // 尋ね直した鍵でも同じなら破損として終える（上限は `Incorrect` と共通）。預かりも残さない。
        let store = Arc::new(ArchivePassword::new());
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("corrupt"), Some("corrupt"), Some("corrupt")]);
        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchiveError(_))),
            "{result:?}"
        );
        assert_eq!(source.asked.lock().unwrap().len(), 2);
        assert_eq!(store.password_for(&archive_path), None);
    }

    /// **鍵が使われていない周の `ArchiveError` は本物の失敗**——尋ねずにそのまま返す。
    /// `key_in_play` の条件を外すと落ちる（壊れた書庫のたびに鍵を尋ねる）。
    #[test]
    fn open_read_with_password_does_not_ask_for_archive_error_without_a_key() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        provider
            .broken
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("good")]);

        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchiveError(_))),
            "{result:?}"
        );
        assert!(
            source.asked.lock().unwrap().is_empty(),
            "壊れた書庫で尋ねている"
        );
    }

    /// 実物の調達先（`JobArchivePassword`）を通す UI の代役。答えを順に返し、`retry` を記録する。
    struct ScriptedUi {
        answers: Mutex<VecDeque<Option<String>>>,
        asked: Mutex<Vec<bool>>,
    }

    impl ScriptedUi {
        fn new(answers: Vec<Option<&str>>) -> Self {
            Self {
                answers: Mutex::new(
                    answers
                        .into_iter()
                        .map(|a| a.map(|s| s.to_string()))
                        .collect(),
                ),
                asked: Mutex::new(Vec::new()),
            }
        }
    }

    impl crate::domain::job_ui::JobUiDelegate for ScriptedUi {
        fn ask_overwrite(
            &self,
            _: &crate::domain::job_ui::ConflictInfo,
            _: bool,
        ) -> crate::domain::job_ui::OverwriteChoice {
            crate::domain::job_ui::OverwriteChoice::Overwrite
        }

        fn ask_archive_password(&self, _archive_name: &str, retry: bool) -> Option<String> {
            self.asked.lock().unwrap().push(retry);
            self.answers.lock().unwrap().pop_front().flatten()
        }
    }

    /// **他の入口が預けていた鍵が拒否されたら、最初から尋ね直しとして 2 回尋ねられる。**
    ///
    /// 実物の `JobArchivePassword` は `retry = false` だと覚えている値をそのまま返すので、
    /// 拒否された周を `retry = false` で尋ねると同じ鍵の無駄な 1 周が尋ね直しの枠を食い、
    /// 利用者へは 1 回しか尋ねられない（セルフレビュー medium）。`key_in_play` を `retry` に
    /// 渡さない実装（常に `false` から始める）では `asked` が `[true]` だけになって落ちる。
    #[test]
    fn open_read_with_password_reasks_twice_when_a_stored_key_is_rejected() {
        use crate::application::archive_password::JobArchivePassword;
        use crate::domain::archive_identity::ArchiveIdentity;

        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        // 別の入口（ナビゲーション・明示コマンド）が預けていた、このエントリには通らない鍵。
        store.set(
            &ArchiveIdentity::physical(archive_path.clone()),
            Some("stale".to_string()),
        );
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let ui = ScriptedUi::new(vec![Some("typo"), Some("good")]);
        let source = JobArchivePassword::new(&store, &ui);

        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("2 回目の入力で読めるはず")
            .read_to_end(&mut buf)
            .unwrap();

        assert_eq!(buf, b"secret");
        assert_eq!(
            *ui.asked.lock().unwrap(),
            vec![true, true],
            "預かりが拒否された周は最初から尋ね直し（Retry 文言）で、利用者へ 2 回尋ねる"
        );
        assert_eq!(store.password_for(&archive_path), Some("good".to_string()));
    }

    /// **`source` が無い、または預かり所が無い FS は尋ねない。**
    #[test]
    fn open_read_with_password_without_source_or_store_never_asks() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");

        // (a) store あり・source が None。
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider).with_password_store(store);
        let result = fs
            .open_read_with_password(Path::new("x.txt"), None)
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "{result:?}"
        );

        // (b) 預かり所を持たない FS（`ArchiveFileSystem::new`）・source あり。
        let store2 = Arc::new(ArchivePassword::new());
        let provider2 = Arc::new(KeyedProvider::new(store2));
        let fs2 = ArchiveFileSystem::new(archive_path, provider2);
        let source = ScriptedSource::new(vec![Some("good")]);
        let result = fs2
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "{result:?}"
        );
        assert!(
            source.asked.lock().unwrap().is_empty(),
            "預かり所の無い FS が尋ねている"
        );
    }

    /// **ネストした書庫は一時パスでなく書庫の同一性で鍵を預かる**（#1972 と同じ規律）。
    #[test]
    fn open_read_with_password_keys_nested_archive_by_identity_not_temp_path() {
        use crate::domain::archive_identity::ArchiveIdentity;

        let store = Arc::new(ArchivePassword::new());
        let temp_path = PathBuf::from(r"C:\Temp\abc123\inner.zip");
        let nested_identity = ArchiveIdentity::physical(PathBuf::from(r"C:\outer.zip"))
            .join(std::ffi::OsStr::new("inner.zip"));

        let factory = ArchiveFileSystemFactoryImpl::new(store.clone());
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = factory.create(
            temp_path.clone(),
            provider,
            Vec::new(),
            Some(nested_identity.clone()),
        );

        let source = ScriptedSource::new(vec![Some("good")]);
        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("読めるはず")
            .read_to_end(&mut buf)
            .unwrap();
        assert_eq!(buf, b"secret");

        assert_eq!(
            store.password_for_identity(&nested_identity),
            Some("good".to_string()),
            "書庫の同一性へ鍵が預かられていない"
        );
        assert_eq!(
            store.password_for_identity(&ArchiveIdentity::physical(temp_path)),
            None,
            "一時パスそのものへ鍵が固定されている"
        );
    }
}
