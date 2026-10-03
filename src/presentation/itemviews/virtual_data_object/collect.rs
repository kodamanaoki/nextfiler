//! 仮想エントリ（`FILEGROUPDESCRIPTORW` に載せる記述子列）の収集を UI スレッドから外す（#1521）。
//!
//! 外部 D&D（#597）／クリップボードコピー（#874）は、選択項目を平坦化した
//! [`VirtualEntry`] 列を必要とする。フォルダーを含む選択ではその収集が配下の**再帰列挙**に
//! なるため、非ローカル FS（SFTP / FTP / WebDAV / S3 / クラウド / アーカイブ）では往復のたびに
//! 数秒〜数十秒かかりうる。これを UI スレッドで行うと、その間アプリ全体が固まる
//! （`presentation/utils.rs` の `fs_path_presence` に書いてある「ネットワーク往復を UI スレッドから
//! 呼ばない」方針と同じ理由）。
//!
//! そこで収集は [`EntrySet`] が背景スレッドで行い、**結果を要求した側のスレッドが待つ**。
//! 待つのは実際には
//!
//! - 外部ドロップ先（Explorer 等）が `GetData(CFSTR_FILEDESCRIPTORW)` を呼ぶスレッド
//! - 貼り付け側アプリが同じ形式を要求するスレッド
//!
//! であって、NextFiler の UI スレッドではない（`#[implement]` の既定はアジャイル＝フリー
//! スレッドマーシャラなので、クロスプロセスの呼び出しは OS の RPC ワーカー上で実行される）。
//! ドラッグ開始／クリップボード投入の時点では収集を待たないため、UI スレッドは止まらない。
//!
//! # `get_item` は曖昧な種別にだけ撃つ
//!
//! 旧実装は選択項目ごとに `FileSystem::get_item` を呼び、さらに再帰の各段でも子 1 件ごとに
//! `get_item` を呼んでいた。**種別とサイズはたいてい呼び出し側が既に持っている**——上位項目は
//! 一覧ビューのモデル（[`FileItem`]）、配下は `list_directory` が返す [`FileItem`] そのもの——ので、
//! `File` / `Directory` / `Archive` はそれをそのまま使う。ファイルのみの選択なら往復は 1 回も
//! 発生しない。
//!
//! 例外は「列挙の種別だけでは決まらないもの」（`Symlink` など。[`resolve_kind`] に詳しい）で、
//! そこだけ `get_item` で確かめる。この往復もワーカースレッドで起きる。
//!
//! [`FileItem`]: crate::domain::FileItem

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::VirtualEntry;
use crate::domain::error::AppError;
use crate::domain::file_system::ItemSubkind;
use crate::domain::{FileSystem, FileType, VecSink};

/// 収集の状態。`Failed` は失敗とキャンセルの両方を含む（どちらも「エントリは出せない」）。
enum EntryState {
    Pending,
    Ready(Arc<Collected>),
    Failed,
}

/// 収集の結果。
#[derive(Debug)]
pub struct Collected {
    /// 記述子に載せるエントリ列（pre-order DFS で平坦化済み）。
    pub entries: Vec<VirtualEntry>,
    /// **外部 MOVE の完了で出所を消してはいけない上位項目**の添字（`top` の index。昇順・
    /// 重複なし）。
    ///
    /// 名前が理由でなく**結論**なのは、理由が 2 つあって増えうるから。1 つの答えを 2 本の
    /// リストで持つと、判定する側（[`deletable_move_sources`]）が片方を見落とす
    /// ——`copy_one_item` が `skipped_descendant` と `converted` を最後に 1 か所で畳んで
    /// いるのと同じ形に揃える。
    ///
    /// - **配下のリンクを省略した**（#1535）。リンク自体は宛先に作られないため、消すと
    ///   リンク先の実体が無傷でもリンクが黙って失われる
    /// - **変換して書き出した項目を含む**（#1874）。宛先の `.docx` は Drive のネイティブ文書と
    ///   同一物ではなく、コメント・変更履歴・共同編集の状態が落ちる。消すと復元できない
    ///   （application 側は `ItemOutcomeKind::Converted` で同じ不変条件を守っているが、
    ///   **外部 D&D はそこを通らない**——削除の判断点が別なので、対で塞ぐ必要がある。
    ///   PR#1884 レビュー P1）
    ///
    /// [`deletable_move_sources`]: super::deletable_move_sources
    pub retained_tops: Vec<usize>,
}

/// 仮想エントリ列の共有ハンドル。収集済み（[`ready`](Self::ready)）か、背景スレッドで収集中
/// （[`spawn`](Self::spawn)）のいずれか。
///
/// 収集中に結果を要求すると [`wait`](Self::wait) が完了までブロックする。**UI スレッドから
/// `wait` を呼んではいけない**（このモジュールの存在理由がそれ）。
pub struct EntrySet {
    state: Mutex<EntryState>,
    ready: Condvar,
    /// 収集の打ち切り要求。`list_directory` へそのまま渡す（細粒度キャンセル）。
    cancel: Arc<AtomicBool>,
    /// 上位項目（選択そのもの）の件数。収集の完了を待たずに「載せるものがあるか」を判定するため。
    top_len: usize,
}

impl EntrySet {
    /// 収集済みのエントリ列から作る。フォルダーを含まない選択（＝往復が要らない）と、テスト用。
    ///
    /// **`retained_tops` を空で作らない**（#1874 / PR#1884 レビュー P1）。この経路はフォルダーを
    /// 含まない選択専用で、エントリの並びがそのまま上位項目の並びになる——だから変換の有無を
    /// ここで読める。空にすると、**ファイルだけを選んで外へドラッグしたときにだけ**
    /// 出所の Google ドキュメントが消える、という経路依存の穴が残る
    /// （[`collect_entries`] 側だけ直しても閉じない）。リンクの省略はこの経路では起こり得ない。
    pub fn ready(entries: Vec<VirtualEntry>) -> Arc<Self> {
        let top_len = entries.len();
        let retained_tops = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.export.is_some())
            .map(|(i, _)| i)
            .collect();
        Arc::new(Self {
            state: Mutex::new(EntryState::Ready(Arc::new(Collected {
                entries,
                retained_tops,
            }))),
            ready: Condvar::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            top_len,
        })
    }

    /// 上位項目 `top` を背景スレッドで平坦化する。**呼び出しは即座に返る**。
    ///
    /// フォルダーは配下を再帰列挙する。種別が曖昧な項目の確認（`get_item`）もこのスレッドで行う。
    ///
    /// `notify` はメインウィンドウ（`isize` 化した `HWND`。`HWND` は `Send` でない）。収集が
    /// **失敗**したらここへ [`AppMessage::VirtualEntriesFailed`] を投函して警告トーストを出す。
    /// 同期実装では呼び出し側がその場で `Err` を見て警告できたが、非同期化で失敗の観測点が
    /// ここしか無くなるため（#1214 で学んだ「非同期化で失敗が観測できなくなると回復性も消える」）。
    /// キャンセルは失敗ではないので通知しない。
    ///
    /// [`AppMessage::VirtualEntriesFailed`]: crate::presentation::windows::main_window::app_message::AppMessage::VirtualEntriesFailed
    pub fn spawn(
        fs: Arc<dyn FileSystem>,
        top: Vec<SourceItem>,
        notify: Option<isize>,
    ) -> Arc<Self> {
        let set = Arc::new(Self {
            state: Mutex::new(EntryState::Pending),
            ready: Condvar::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            top_len: top.len(),
        });
        let worker = set.clone();
        let cancel = set.cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("virtual-entry-collect".into())
            .spawn(move || {
                // パニックで抜けても待ち手を起こす（`Pending` のままだと `wait` が永久に待つ）。
                let _guard = FinishGuard(worker.clone());
                let result = collect_entries(fs.as_ref(), &top, &cancel);
                if let Err(e) = &result {
                    log::warn!("#1521: 仮想エントリの収集に失敗: {e:?}");
                    // キャンセルは失敗ではない（ドロップされずに終わったドラッグなど）。
                    if !matches!(e, AppError::OperationCancelled) {
                        notify_failure(notify);
                    }
                }
                worker.finish(result.ok());
            });
        if spawned.is_err() {
            // スレッドを起こせなかった: 失敗として確定させ、**収集中の失敗と同じ通知を出す**。
            // ここを黙って落とすと、クリップボード投入自体は成功しているので、貼り付け側の
            // `GetData` が `E_FAIL` になるだけで利用者には何も伝わらない。
            log::warn!("#1521: 仮想エントリ収集スレッドを起こせなかった");
            notify_failure(notify);
            set.finish(None);
        }
        set
    }

    /// 収集の完了を待って結果を返す。失敗・キャンセルなら `None`。
    ///
    /// **UI スレッドから呼ばないこと。**
    pub fn wait(&self) -> Option<Arc<Collected>> {
        let mut state = lock(&self.state);
        loop {
            match &*state {
                EntryState::Ready(collected) => return Some(collected.clone()),
                EntryState::Failed => return None,
                EntryState::Pending => {
                    state = self
                        .ready
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        }
    }

    /// 収集が**完了していれば**その結果を返す。まだ収集中／失敗なら `None`（待たない）。
    ///
    /// 外部 MOVE の完了時に「どの上位項目を消してよいか」を決めるために使う（#1535）。ここで
    /// [`wait`](Self::wait) を使うと、収集が終わっていない場合にドロップ完了通知のスレッドを
    /// 止めてしまう。`None` は「運びきったと確認できていない」なので、呼び出し側は削除しない。
    pub fn finished(&self) -> Option<Arc<Collected>> {
        match &*lock(&self.state) {
            EntryState::Ready(collected) => Some(collected.clone()),
            _ => None,
        }
    }

    /// 収集を打ち切る。既に完了していれば何もしない（結果はそのまま使える）。
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// 「載せるものが 1 件も無い」か。収集の完了は待たない（上位項目の件数で判定する）。
    pub fn is_empty(&self) -> bool {
        self.top_len == 0
    }

    /// 収集が進行中か（テストと観測用）。
    pub fn is_pending(&self) -> bool {
        matches!(&*lock(&self.state), EntryState::Pending)
    }

    /// 打ち切りが要求されたか（テストと観測用）。要求済みでも、既に終わっていた収集の結果は残る。
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// 結果を確定させ、待ち手を全員起こす。二度目以降は無視する（`FinishGuard` との競合）。
    fn finish(&self, collected: Option<Collected>) {
        let mut state = lock(&self.state);
        if !matches!(&*state, EntryState::Pending) {
            return;
        }
        *state = match collected {
            Some(collected) => EntryState::Ready(Arc::new(collected)),
            None => EntryState::Failed,
        };
        drop(state);
        self.ready.notify_all();
    }
}

/// 収集の失敗を UI スレッドへ伝える（`notify` が無ければ何もしない）。
///
/// **収集が始まらなかった場合も含めて、失敗の経路はすべてここを通す。** 通らない経路があると、
/// クリップボード投入／ドラッグ開始は成功しているのに相手側の `GetData` だけが `E_FAIL` になり、
/// 利用者には何も伝わらない（非同期化で失敗の観測点がここしか無くなるため）。
fn notify_failure(notify: Option<isize>) {
    let Some(hwnd) = notify else {
        return;
    };
    crate::presentation::windows::main_window::app_message::post_app_message(
        windows::Win32::Foundation::HWND(hwnd as *mut _),
        crate::presentation::windows::main_window::app_message::AppMessage::VirtualEntriesFailed,
    );
}

/// ワーカーがパニックで抜けたときに `Pending` を `Failed` へ落とす番人。
struct FinishGuard(Arc<EntrySet>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.finish(None);
    }
}

/// 毒された `Mutex` でも中身を使う。保持しているのは収集状態だけで、パニックで不変条件が
/// 壊れる余地が無い（`FinishGuard` が `Failed` を書いて抜ける）。
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 収集の入力になる 1 項目。`file_type` は一覧モデル／列挙が返した**そのままの種別**で、
/// フォルダーかどうかの最終判断は [`collect_entries`] が行う（[`resolve_kind`] 参照）。
#[derive(Clone, Debug)]
pub struct SourceItem {
    pub path: std::path::PathBuf,
    /// ドラッグ内でのこの項目の**所在**。上位項目は空、配下は `"親"` / `"親\\子"`。
    ///
    /// **名前と別に持つ**のは、変換して書き出す項目（#1874）で名前だけが変わるため。
    /// 相対表示名を 1 本の文字列で持つと、末尾の名前を差し替えるのに「相対名は名前で
    /// 終わっている」という**暗黙の前提**へ寄りかかることになる。
    pub rel_dir: String,
    /// ドラッグ内での表示名（所在を含まない）。
    pub name: String,
    pub size: u64,
    pub file_type: FileType,
    /// 変換して書き出す項目かの判定材料（#1874）。列挙が運んできた値をそのまま持つ。
    pub subkind: Option<ItemSubkind>,
}

impl SourceItem {
    /// 一覧モデル／列挙が返した [`FileItem`] と、その項目の所在から作る。
    pub fn new(item: crate::domain::FileItem, rel_dir: String) -> Self {
        Self {
            path: item.path,
            rel_dir,
            name: item.name,
            size: item.size,
            file_type: item.file_type,
            subkind: item.subkind,
        }
    }

    /// 記述子に載せる相対表示名（`"親\\子"`）。
    fn rel_name_of(&self, name: &str) -> String {
        if self.rel_dir.is_empty() {
            name.to_string()
        } else {
            format!("{}\\{}", self.rel_dir, name)
        }
    }

    /// 変換して書き出す項目なら**名前が変わり、サイズが分からなくなる**（#1874）。
    ///
    /// サイズを `None` にするのは、`export` の実バイト数が応答ヘッダーまで分からないため。
    /// ここで一覧の値を載せると、記述子の `nFileSize` が桁違いの嘘になる（Drive の
    /// ネイティブ形式では約 119 倍のずれ）。ドロップ先はその値で進捗や空き容量を見る。
    /// 事前に確かめる形は採らない——選択 1 件ごとに `export` を撃つことになり、
    /// ドラッグを始めた時点で全部ダウンロードするのと変わらない。
    pub fn into_entry(self, fs: &dyn FileSystem, is_dir: bool) -> VirtualEntry {
        let export = (!is_dir)
            .then(|| fs.as_exportable())
            .flatten()
            .and_then(|e| e.export_plan(&self.name, self.subkind));
        let rel_name = match &export {
            Some(plan) => self.rel_name_of(&plan.file_name),
            None => self.rel_name_of(&self.name),
        };
        VirtualEntry {
            path: self.path,
            rel_name,
            size: match export {
                Some(_) => None,
                None => Some(self.size),
            },
            is_dir,
            export,
        }
    }
}

/// 「この上位項目の出所は消せない」を記録する。理由は問わず**同じ 1 本**へ入れる
/// （[`Collected::retained_tops`] の説明を参照）。重複は入れない。
fn retain_top(retained: &mut Vec<usize>, top_index: usize) {
    if !retained.contains(&top_index) {
        retained.push(top_index);
    }
}

/// 走査スタックの 1 要素。`top_index` は**どの上位項目から降りてきたか**（`top` の添字）で、
/// 省略したリンクを上位項目へ帰属させるために持ち回る（#1535）。
struct Pending {
    item: SourceItem,
    top_index: usize,
}

/// 種別からフォルダーか否かを決める。列挙の種別だけでは決まらないものは `fs.get_item` で確かめる。
///
/// **`Symlink` を「ファイル」と決めつけてはいけない。** SFTP の列挙は `lstat` 相当でリンク自体を
/// 返すが、`get_item`（`stat`）はリンクを辿るので、**フォルダーへのリンクは辿った先が
/// `Directory`**。旧実装は全項目に `get_item` を撃っていたため辿った側を見ており、種別を列挙の
/// 値だけで判断すると、フォルダーへのリンクが「中身の無いファイル」になって配下が渡らなくなる。
///
/// 曖昧なのは `Symlink` / `Unknown` / `ShellNamespace` だけなので、往復もその分だけ発生する
/// （しかもこの関数はワーカースレッドで動く）。サイズも辿った先の値を採る。
///
/// なお `Symlink` がここへ来るのは**上位項目（`top`）だけ**である。配下のリンクは
/// [`collect_entries`] が stack へ積む手前で落としている（#1535）。
fn resolve_kind(fs: &dyn FileSystem, item: &mut SourceItem) -> Result<bool, AppError> {
    match item.file_type {
        FileType::Directory => Ok(true),
        FileType::File | FileType::Archive => Ok(false),
        _ => {
            let resolved = fs.get_item(&item.path)?;
            item.size = resolved.size;
            Ok(resolved.file_type == FileType::Directory)
        }
    }
}

/// 上位項目 `top` を「ディレクトリ記述子 → その配下」の順（pre-order DFS）に平坦化する。
///
/// 子の相対名は `"<親の相対名>\\<子の名前>"`（`FILEGROUPDESCRIPTORW` の `cFileName` は
/// バックスラッシュ区切りで、ドロップ先が階層を再現する）。
///
/// 再帰ではなく明示スタックで降りる。深い階層でもワーカースレッドのスタックを溢れさせないため。
/// `cancel` が立ったら `Err(AppError::OperationCancelled)` で即座に降りる。
///
/// **配下のリンク（reparse point / `Symlink`）には降りない**（#1535）。降りないのは配下だけで、
/// `top` は 1 段降りる——利用者がリンクそのものを選んで掴んだケースを壊さないため。`top` から
/// 1 段降りた先の子は再びこのガードを通るので、祖先を指すジャンクションを `top` に与えても
/// 有限で終わる。省略したリンクを抱えた上位項目と、変換して書き出す項目を含む上位項目は
/// [`Collected::retained_tops`] に載せて返す（#1535 / #1874）。
pub fn collect_entries(
    fs: &dyn FileSystem,
    top: &[SourceItem],
    cancel: &AtomicBool,
) -> Result<Collected, AppError> {
    let mut out = Vec::with_capacity(top.len());
    let mut retained_tops: Vec<usize> = Vec::new();
    // pop 順を top の順序に合わせるため逆順に積む。
    let mut stack: Vec<Pending> = top
        .iter()
        .enumerate()
        .rev()
        .map(|(top_index, item)| Pending {
            item: item.clone(),
            top_index,
        })
        .collect();
    while let Some(Pending {
        mut item,
        top_index,
    }) = stack.pop()
    {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        if !resolve_kind(fs, &mut item)? {
            let entry = item.into_entry(fs, false);
            if entry.export.is_some() {
                retain_top(&mut retained_tops, top_index);
            }
            // 変換して書き出す項目を含む上位項目は、外部 MOVE で出所を消してはいけない
            // （#1874）。上位項目そのものが変換対象のときも、その配下に混ざっているときも
            // 同じ添字がここへ来る。
            out.push(entry);
            continue;
        }
        // ディレクトリは先に記述子を出してから配下を積む（ドロップ先がディレクトリを先に作る）。
        let dir_path = item.path.clone();
        let dir_rel = item.rel_name_of(&item.name);
        out.push(item.into_entry(fs, true));

        let mut sink = VecSink::default();
        fs.list_directory(&dir_path, &mut sink, Some(cancel))?;
        let base = stack.len();
        for child in sink.items {
            // `.` / `..` は列挙に混ざると同じ場所を降り直す（`..` は親へ戻るので終わらない）。
            // 種別だけでなく**名前でも**落とす: `FileType::ParentDir` を付けずに `..` を返す FS が
            // あっても巻き込まれないため。どちらの名前も宛先の FS で作れないので、落として損は無い。
            if child.file_type == FileType::ParentDir || child.name == ".." || child.name == "." {
                continue;
            }
            // リンク（ジャンクション / シンボリックリンク）には降りない（#1535）。
            //
            // ここへ来る FS は非ローカル（`is_same_filesystem` でローカルは `CF_HDROP` 経路へ
            // 分岐する）だが、**ローカル実体を読む別インスタンス**は素通りする。`SearchFileSystem`
            // は検索結果項目の列挙を基底 FS へそのまま委譲するので、ローカル検索結果から
            // フォルダーを外部へドラッグすると `LocalFileSystem` の列挙結果がそのまま流れ込む。
            // ローカル FS はディレクトリのジャンクションを `FileType::Directory` + 属性ビットで
            // 返すため `resolve_kind` が true を返し、自分の祖先を指すジャンクション
            // （例: `C:\Users\<user>\Application Data`）を辿るとこの stack が際限なく深くなる。
            // 唯一の歯止めは `MAX_PATH` という偶然である（#1516 の実測では 42 階層）。
            //
            // **属性ビットとドメインの種別を両方見る。** `FILE_ATTRIBUTE_REPARSE_POINT` を立てる
            // のはローカル FS だけで、SFTP / FTP はリンクを `FileType::Symlink` +
            // `attributes = 0` で返す。属性だけを見ると SFTP のリンクが素通りし、`resolve_kind`
            // が `get_item`（`stat`）で辿った先の `Directory` を返してそのまま降りるため、
            // この入口で**実際に効くのは種別の側**である。逆にローカルのジャンクションは
            // `FileType::Directory` なので属性の側でしか止まらない。どちらか片方では穴が残る。
            //
            // 辿れる場合でも降りてはいけない: リンク先の実体を二重に転送することになる
            // （#1516 / duplicate_finder / folder_sync と同じ規則）。記述子を「空フォルダー」や
            // 「ファイル」として出すのではなく丸ごと落とすのも同じで、前者は宛先にゴミの
            // フォルダーが残り、後者は `GetData(CFSTR_FILECONTENTS)` がディレクトリを
            // `open_read` して失敗する。
            //
            // 省略した事実は由来する上位項目に記録して返す。これを伝えないと、外部 MOVE の完了で
            // その上位項目が削除され、宛先に作られていないリンクが黙って失われる
            // （`post_move_delete_if_needed` が読む。`copy_one_item` の `skipped_descendant` と同じ）。
            //
            // 中身を透過的に読める tag（重複除去など）は実体なので運ぶ（#2402）。
            if child.file_type == FileType::Symlink || child.is_opaque_reparse_point() {
                retain_top(&mut retained_tops, top_index);
                continue;
            }
            stack.push(Pending {
                item: SourceItem::new(child, dir_rel.clone()),
                top_index,
            });
        }
        // 積んだぶんだけ反転して、pop 順を列挙順に戻す。
        stack[base..].reverse();
    }
    retained_tops.sort_unstable();
    Ok(Collected {
        entries: out,
        retained_tops,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{FileItem, ListingSink};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// テスト用 FS が返す木。`path` → 直下の項目（name, 列挙が返す種別, size）。
    type Tree = Vec<(&'static str, Vec<(&'static str, FileType, u64)>)>;

    /// `get_item`（stat）が返す解決結果。`path` → (辿った先の種別, size)。
    type Stats = Vec<(&'static str, FileType, u64)>;

    /// 列挙と stat の回数を数え、キャンセルに応じ、任意の遅さを持たせられる FS。
    ///
    /// 共通の `MockFileSystem` を使わないのは、このテストが見たい 3 つの観測点を持たないため:
    /// `cancel` トークンを無視する・`get_item` の呼び出しを記録しない・列挙を遅くできない。
    ///
    /// `stats` に無いパスへの `get_item` は panic する。#1521 の要点は「決まっている種別に stat を
    /// 撃たない」ことなので、撃ったら赤くする。
    struct CountingFs {
        tree: Tree,
        stats: Stats,
        list_calls: AtomicUsize,
        stat_calls: AtomicUsize,
        /// 列挙 1 回あたりの擬似的な遅さ。
        delay: Duration,
        /// 名前 → reparse tag。該当する子は `REPARSE_POINT | ARCHIVE` 属性とその tag を付けて返す。
        tags: Vec<(&'static str, u32)>,
    }

    impl CountingFs {
        fn new(tree: Tree) -> Arc<Self> {
            Self::build(tree, Vec::new(), Duration::ZERO)
        }

        fn with_stats(tree: Tree, stats: Stats) -> Arc<Self> {
            Self::build(tree, stats, Duration::ZERO)
        }

        fn with_tags(tree: Tree, tags: Vec<(&'static str, u32)>) -> Arc<Self> {
            Arc::new(Self {
                tree,
                stats: Vec::new(),
                list_calls: AtomicUsize::new(0),
                stat_calls: AtomicUsize::new(0),
                delay: Duration::ZERO,
                tags,
            })
        }

        fn slow(tree: Tree, delay: Duration) -> Arc<Self> {
            Self::build(tree, Vec::new(), delay)
        }

        fn build(tree: Tree, stats: Stats, delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                tree,
                stats,
                list_calls: AtomicUsize::new(0),
                stat_calls: AtomicUsize::new(0),
                delay,
                tags: Vec::new(),
            })
        }
    }

    impl FileSystem for CountingFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            // 遅い FS の模擬。細粒度キャンセルの観測点でもある（本物の FS と同じく、待っている
            // 途中でトークンを見て降りる）。
            let deadline = std::time::Instant::now() + self.delay;
            loop {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let key = path.to_string_lossy().to_string();
            let Some((_, children)) = self.tree.iter().find(|(p, _)| *p == key) else {
                return Err(AppError::PathNotFound(key));
            };
            let items = children
                .iter()
                .map(|(name, file_type, size)| {
                    let tag = self.tags.iter().find(|(n, _)| n == name).map(|(_, t)| *t);
                    let item = FileItem::new(
                        (*name).to_string(),
                        PathBuf::from(format!("{key}/{name}")),
                        *file_type,
                        *size,
                        None,
                        if tag.is_some() { 0x420 } else { 0 },
                    );
                    match tag {
                        Some(tag) => item.with_reparse_tag(tag),
                        None => item,
                    }
                })
                .collect();
            sink.push_batch(items);
            Ok(())
        }

        fn exists(&self, path: &Path) -> bool {
            let key = path.to_string_lossy().to_string();
            self.tree.iter().any(|(p, _)| *p == key)
        }

        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }

        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.stat_calls.fetch_add(1, Ordering::SeqCst);
            let key = path.to_string_lossy().to_string();
            let (_, file_type, size) = self
                .stats
                .iter()
                .find(|(p, _, _)| *p == key)
                .unwrap_or_else(|| {
                    panic!("#1521: 種別の決まっている項目に stat を撃っている: {key}")
                });
            Ok(FileItem::new(
                key.clone(),
                PathBuf::from(&key),
                *file_type,
                *size,
                None,
                0,
            ))
        }
    }

    fn dir(name: &str, path: &str) -> SourceItem {
        SourceItem {
            path: PathBuf::from(path),
            rel_dir: String::new(),
            name: name.to_string(),
            size: 0,
            file_type: FileType::Directory,
            subkind: None,
        }
    }

    fn file(name: &str, path: &str, size: u64) -> SourceItem {
        SourceItem {
            path: PathBuf::from(path),
            rel_dir: String::new(),
            name: name.to_string(),
            size,
            file_type: FileType::File,
            subkind: None,
        }
    }

    fn link(name: &str, path: &str, size: u64) -> SourceItem {
        SourceItem {
            path: PathBuf::from(path),
            rel_dir: String::new(),
            name: name.to_string(),
            size,
            file_type: FileType::Symlink,
            subkind: None,
        }
    }

    fn names(out: &Collected) -> Vec<String> {
        out.entries.iter().map(|e| e.rel_name.clone()).collect()
    }

    /// ファイルだけの選択は列挙も stat も一切行わない（#1521 の最頻ケース）。
    #[test]
    fn files_only_selection_performs_no_io() {
        let fs = CountingFs::new(vec![]);
        let top = vec![
            file("a.txt", "x://a.txt", 10),
            file("b.txt", "x://b.txt", 20),
        ];
        let out = collect_entries(fs.as_ref(), &top, &AtomicBool::new(false)).unwrap();
        assert_eq!(names(&out), vec!["a.txt", "b.txt"]);
        assert_eq!(
            fs.list_calls.load(Ordering::SeqCst),
            0,
            "ファイルのみなら往復は 0 回"
        );
        assert_eq!(fs.stat_calls.load(Ordering::SeqCst), 0);
    }

    /// フォルダーは「記述子 → 配下」の順に平坦化され、相対名がバックスラッシュで繋がる。
    #[test]
    fn directory_is_flattened_pre_order_with_relative_names() {
        let fs = CountingFs::new(vec![
            (
                "x://d",
                vec![
                    ("sub", FileType::Directory, 0),
                    ("f.txt", FileType::File, 7),
                ],
            ),
            ("x://d/sub", vec![("deep.bin", FileType::File, 3)]),
        ]);
        let top = vec![dir("d", "x://d")];
        let out = collect_entries(fs.as_ref(), &top, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            names(&out),
            vec!["d", "d\\sub", "d\\sub\\deep.bin", "d\\f.txt"],
            "ディレクトリ記述子は配下より先"
        );
        assert_eq!(
            out.entries[2].size,
            Some(3),
            "サイズは列挙結果をそのまま使う"
        );
        assert!(out.entries[1].is_dir);
        assert_eq!(
            fs.list_calls.load(Ordering::SeqCst),
            2,
            "列挙はフォルダーの数だけ（子ごとの stat は無い）"
        );
        assert_eq!(fs.stat_calls.load(Ordering::SeqCst), 0);
    }

    /// 列挙に混ざった `..` は降り直さない。**種別が `Directory` でも**名前で落とす（`ParentDir`
    /// を付けない FS があっても親へ戻って終わらなくならないように）。
    #[test]
    fn parent_dir_entry_is_skipped() {
        let fs = CountingFs::new(vec![(
            "x://d",
            vec![("..", FileType::Directory, 0), ("f.txt", FileType::File, 1)],
        )]);
        let out =
            collect_entries(fs.as_ref(), &[dir("d", "x://d")], &AtomicBool::new(false)).unwrap();
        assert_eq!(names(&out), vec!["d", "d\\f.txt"]);
    }

    /// **配下のリンクには降りない**（#1535）。SFTP / FTP はリンクを `FileType::Symlink` +
    /// `attributes = 0` で返すので、属性ビットだけを見るガードでは素通りし、`resolve_kind` が
    /// `stat` で辿った先の `Directory` を返して降りてしまう（祖先を指すリンクなら終わらない）。
    ///
    /// `CountingFs` は `stats` に無いパスへの `get_item` で panic するので、「弾く前に stat を
    /// 撃っていないか」もここで固定される（撃っていれば赤くなる）。
    #[test]
    fn symlink_child_is_not_descended() {
        let fs = CountingFs::new(vec![(
            "x://d",
            vec![("link", FileType::Symlink, 0), ("f.txt", FileType::File, 1)],
        )]);
        let out =
            collect_entries(fs.as_ref(), &[dir("d", "x://d")], &AtomicBool::new(false)).unwrap();
        assert_eq!(
            names(&out),
            vec!["d", "d\\f.txt"],
            "リンクは記述子に載せない"
        );
        assert_eq!(
            fs.list_calls.load(Ordering::SeqCst),
            1,
            "リンクの配下は列挙しない"
        );
        assert_eq!(
            fs.stat_calls.load(Ordering::SeqCst),
            0,
            "弾く前に stat しない"
        );
    }

    /// 中身を透過的に読める tag（重複除去）の子は実体として記述子に載り、上位項目を
    /// `retained_tops` に入れない。読めない tag（AF_UNIX）の子は従来どおり落として帰属させる
    /// （#2402）。
    ///
    /// 落ちる条件: 収集の判定を `is_reparse_point()` に戻す。
    #[test]
    fn a_dedup_child_is_collected_but_an_unreadable_tag_is_not() {
        let fs = CountingFs::with_tags(
            vec![(
                "x://d",
                vec![
                    ("dedup.bin", FileType::File, 4),
                    ("sock", FileType::File, 0),
                    ("f.txt", FileType::File, 1),
                ],
            )],
            vec![("dedup.bin", 0x8000_0013), ("sock", 0x8000_0023)],
        );
        let out =
            collect_entries(fs.as_ref(), &[dir("d", "x://d")], &AtomicBool::new(false)).unwrap();
        let mut got = names(&out);
        got.sort();
        assert_eq!(got, vec!["d", "d\\dedup.bin", "d\\f.txt"]);
        assert_eq!(
            out.retained_tops,
            vec![0],
            "AF_UNIX を落としたので上位項目は残る"
        );

        let only_dedup = CountingFs::with_tags(
            vec![("x://d", vec![("dedup.bin", FileType::File, 4)])],
            vec![("dedup.bin", 0x8000_0013)],
        );
        let out = collect_entries(
            only_dedup.as_ref(),
            &[dir("d", "x://d")],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(names(&out), vec!["d", "d\\dedup.bin"]);
        assert!(
            out.retained_tops.is_empty(),
            "重複除去の子は運ぶので出所の削除を止めない"
        );
    }

    /// **シンボリックリンクは stat で辿ってから種別を決める。** SFTP の列挙は `lstat` 相当で
    /// リンク自体を返すため、列挙の種別だけで「ファイル」と決めると、フォルダーへのリンクの配下が
    /// まるごと渡らなくなる（旧実装は全項目に `get_item` を撃っていたので辿った側を見ていた）。
    ///
    /// これが成り立つのは**上位項目（`top`）だけ**である。利用者がリンクそのものを選んで掴んだ
    /// ケースなので 1 段降りる。配下のリンクは `symlink_child_is_not_descended` のとおり落とす。
    #[test]
    fn symlink_to_directory_is_resolved_and_descended() {
        let fs = CountingFs::with_stats(
            vec![("x://link", vec![("f.txt", FileType::File, 5)])],
            vec![("x://link", FileType::Directory, 0)],
        );
        let out = collect_entries(
            fs.as_ref(),
            &[link("link", "x://link", 0)],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(names(&out), vec!["link", "link\\f.txt"]);
        assert!(
            out.entries[0].is_dir,
            "辿った先がフォルダーなら記述子もフォルダー"
        );
        assert_eq!(fs.stat_calls.load(Ordering::SeqCst), 1, "曖昧な 1 件だけ");
    }

    /// ファイルへのリンクは、辿った先のサイズを記述子に載せる（リンク自体の見かけのサイズでは
    /// 進捗も転送量も合わない）。
    #[test]
    fn symlink_to_file_takes_the_resolved_size() {
        let fs = CountingFs::with_stats(vec![], vec![("x://link", FileType::File, 4096)]);
        let out = collect_entries(
            fs.as_ref(),
            &[link("link", "x://link", 0)],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!out.entries[0].is_dir);
        assert_eq!(out.entries[0].size, Some(4096));
    }

    /// 列挙が失敗したら収集全体が失敗する（部分的な記述子を外部へ渡さない）。
    #[test]
    fn listing_failure_fails_the_whole_collection() {
        let fs = CountingFs::new(vec![]);
        let err = collect_entries(
            fs.as_ref(),
            &[dir("d", "x://missing")],
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)));
    }

    /// 立てたキャンセルは列挙へ渡り、収集は `OperationCancelled` で降りる。
    #[test]
    fn cancel_stops_the_collection() {
        let fs = CountingFs::new(vec![("x://d", vec![("f.txt", FileType::File, 1)])]);
        let cancel = AtomicBool::new(true);
        let err = collect_entries(fs.as_ref(), &[dir("d", "x://d")], &cancel).unwrap_err();
        assert!(matches!(err, AppError::OperationCancelled));
        assert_eq!(
            fs.list_calls.load(Ordering::SeqCst),
            0,
            "立っていれば列挙に入る前に降りる"
        );
    }

    /// `ready` は待たずに結果を返す（ファイルのみの選択の経路）。
    #[test]
    fn ready_set_is_not_pending() {
        let set = EntrySet::ready(vec![VirtualEntry {
            path: PathBuf::from("x://a.txt"),
            rel_name: "a.txt".to_string(),
            size: Some(1),
            is_dir: false,
            export: None,
        }]);
        assert!(!set.is_pending());
        assert!(!set.is_empty());
        assert_eq!(set.wait().map(|c| c.entries.len()), Some(1));
    }

    /// `spawn` は**その場で待たない**。遅い FS でも呼び出しは即座に返り、結果は `wait` で受ける。
    /// 同期実装なら `spawn` の時点で 300ms 掛かるので、これで「UI スレッドで列挙していない」が
    /// 固定できる（#1192 / #1198 と同じ型のテスト）。
    #[test]
    fn spawn_returns_before_the_slow_listing_finishes() {
        let fs = CountingFs::slow(
            vec![("x://d", vec![("f.txt", FileType::File, 1)])],
            Duration::from_millis(300),
        );
        let started = std::time::Instant::now();
        let set = EntrySet::spawn(fs.clone(), vec![dir("d", "x://d")], None);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "spawn が列挙の完了を待っている（{elapsed:?}）"
        );
        let entries = set.wait().expect("収集は成功する");
        assert_eq!(names(&entries), vec!["d", "d\\f.txt"]);
    }

    /// 収集中の `cancel` は待ち手を解放し、結果は `None` になる。
    #[test]
    fn cancel_while_pending_releases_waiters() {
        let fs = CountingFs::slow(
            vec![("x://d", vec![("f.txt", FileType::File, 1)])],
            Duration::from_secs(30),
        );
        let set = EntrySet::spawn(fs, vec![dir("d", "x://d")], None);
        set.cancel();
        assert!(set.wait().is_none(), "キャンセルは結果無しで確定する");
    }

    /// 失敗した収集も `wait` を必ず解放する（`Pending` のまま置き去りにしない）。
    #[test]
    fn failed_collection_releases_waiters() {
        let fs = CountingFs::new(vec![]);
        let set = EntrySet::spawn(fs, vec![dir("d", "x://missing")], None);
        assert!(set.wait().is_none());
        assert!(!set.is_pending());
    }

    // ─── 変換して書き出す項目（#1874）────────────────────────────────────────

    use crate::domain::file_system::{ExportPlan, ExportableFileSystem};
    use crate::domain::google_export::{DocumentFormat, GoogleExportFormats, GoogleNativeKind};

    /// 列挙が返す子 1 件: `(名前, 種別, サイズ, 細分種別)`。
    type Child = (&'static str, FileType, u64, Option<ItemSubkind>);

    /// Google Drive 相当の出所。ネイティブ形式には細分種別を載せ、変換の計画を返す。
    struct DriveFs {
        /// `(パス, その直下の子)`。
        tree: Vec<(&'static str, Vec<Child>)>,
        /// 書き出し形式の選択（#1885）。実装では `ExportFormatCell` から読む値に当たる。
        formats: GoogleExportFormats,
    }

    impl FileSystem for DriveFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            let key = path.to_string_lossy().to_string();
            let Some((_, children)) = self.tree.iter().find(|(p, _)| *p == key) else {
                return Err(AppError::PathNotFound(key));
            };
            let items = children
                .iter()
                .map(|(name, file_type, size, subkind)| {
                    FileItem::new(
                        (*name).to_string(),
                        PathBuf::from(format!("{key}/{name}")),
                        *file_type,
                        *size,
                        None,
                        0,
                    )
                    .with_subkind(*subkind)
                })
                .collect();
            sink.push_batch(items);
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            panic!("#1521: 種別の決まっている項目に stat を撃っている: {path:?}")
        }
        fn as_exportable(&self) -> Option<&dyn ExportableFileSystem> {
            Some(self)
        }
    }

    impl ExportableFileSystem for DriveFs {
        fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
            match subkind {
                Some(ItemSubkind::GoogleNative(kind)) => Some(kind.plan(name, self.formats)),
                _ => None,
            }
        }
        fn open_export(
            &self,
            _path: &Path,
            _plan: &ExportPlan,
        ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError> {
            unreachable!("記述子の収集では本体を開かない")
        }
    }

    fn native(name: &'static str, kind: GoogleNativeKind) -> SourceItem {
        SourceItem {
            path: PathBuf::from(format!("gdrive://{name}")),
            rel_dir: String::new(),
            name: name.to_string(),
            // 一覧の `size` は本体バイトの量ではない（#1874）。記述子へ持ち込んではいけない。
            size: 25_403,
            file_type: FileType::File,
            subkind: Some(ItemSubkind::GoogleNative(kind)),
        }
    }

    /// **記述子は書き出し後の名前を名乗り、サイズは「不明」になる**（#1874）。
    ///
    /// 名前が変わらないと、Explorer は拡張子の無いファイルを作って開けなくなる。サイズを
    /// 一覧の値のまま名乗ると、実バイト数と約 119 倍ずれた総量をドロップ先へ渡すことになる。
    #[test]
    fn a_native_item_is_advertised_under_its_exported_name_with_an_unknown_size() {
        let fs = DriveFs {
            tree: Vec::new(),
            formats: GoogleExportFormats::default(),
        };
        let top = vec![native("メモ", GoogleNativeKind::Document)];
        let out = collect_entries(&fs, &top, &AtomicBool::new(false)).unwrap();

        assert_eq!(names(&out), vec!["メモ.docx"]);
        assert_eq!(
            out.entries[0].size, None,
            "一覧の size を記述子へ持ち込まないこと"
        );
        assert_eq!(
            out.entries[0].export.as_ref().map(|p| p.mime_type),
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            "本体を要求されたときに使う形式を、記述子と同じ判断から持ち回ること"
        );
    }

    /// **配下でも所在はそのままに、名前だけが変わる**（#1874）。
    ///
    /// 相対表示名を 1 本の文字列で持って末尾を差し替える形だと、`d\メモ` の `メモ` を探す
    /// ことになり、所在に同じ綴りが現れたときに壊れる。所在と名前を分けて持つ形が
    /// 保たれていることを、ここで押さえる。
    #[test]
    fn a_native_child_keeps_its_location_and_changes_only_its_name() {
        let fs = DriveFs {
            tree: vec![(
                "gdrive://d",
                vec![
                    (
                        "メモ",
                        FileType::File,
                        25_403,
                        Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document)),
                    ),
                    ("写真.jpg", FileType::File, 12, None),
                ],
            )],
            formats: GoogleExportFormats::default(),
        };
        let top = vec![SourceItem {
            path: PathBuf::from("gdrive://d"),
            rel_dir: String::new(),
            name: "d".to_string(),
            size: 0,
            file_type: FileType::Directory,
            subkind: None,
        }];
        let out = collect_entries(&fs, &top, &AtomicBool::new(false)).unwrap();

        assert_eq!(names(&out), vec!["d", "d\\メモ.docx", "d\\写真.jpg"]);
        assert_eq!(
            out.entries[2].size,
            Some(12),
            "そのまま運ぶ項目のサイズは名乗ったままであること"
        );
    }

    /// **フォルダーは変換の対象にならない**（#1874）。
    ///
    /// 細分種別がフォルダーへ載ることは無いが、`export_plan` をディレクトリにも撃つ実装だと、
    /// 将来 FS 側が種別を載せた瞬間にフォルダー名へ拡張子が生える。
    #[test]
    fn a_directory_is_never_converted() {
        let fs = DriveFs {
            tree: vec![("gdrive://d", Vec::new())],
            formats: GoogleExportFormats::default(),
        };
        let top = vec![SourceItem {
            path: PathBuf::from("gdrive://d"),
            rel_dir: String::new(),
            name: "d".to_string(),
            size: 0,
            file_type: FileType::Directory,
            // FS が誤って載せた場合を模す。
            subkind: Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document)),
        }];
        let out = collect_entries(&fs, &top, &AtomicBool::new(false)).unwrap();

        assert_eq!(names(&out), vec!["d"], "フォルダー名に拡張子を足さないこと");
        assert!(out.entries[0].export.is_none());
    }

    /// **設定した形式が外部 D&D の記述子にも効く**（#1885）。
    ///
    /// コピー（`copy_one_item`）と外部 D&D は書き出しを通る 2 つの経路で、判断点が別にある
    /// （#1874 のレビュー P1 で削除の判断点が片方だけ塞がれていたのと同じ形）。片方にしか
    /// 効かない配線だと、「コピーすると PDF なのに外へドラッグすると docx」になる。
    ///
    /// 名乗る名前と要求する形式の**両方**を見る。名前だけを見ると、拡張子は `.pdf` なのに
    /// 本体を要求するときは docx を撃つ実装が素通りする。
    #[test]
    fn the_configured_format_reaches_the_drag_and_drop_descriptor() {
        let fs = DriveFs {
            tree: Vec::new(),
            formats: GoogleExportFormats {
                document: DocumentFormat::Pdf,
                ..GoogleExportFormats::default()
            },
        };
        let top = vec![native("メモ", GoogleNativeKind::Document)];
        let out = collect_entries(&fs, &top, &AtomicBool::new(false)).unwrap();

        assert_eq!(names(&out), vec!["メモ.pdf"]);
        assert_eq!(
            out.entries[0].export.as_ref().map(|p| p.mime_type),
            Some("application/pdf"),
            "記述子の名前と要求する形式は同じ選択から出ること"
        );
    }
}
