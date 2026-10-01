use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use crate::infrastructure::local_filesystem::total_bytes::{ScanStatus, TotalBytesScan};
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::local_filesystem::win32_error_codes::PostItemVerdict;
use std::cell::RefCell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{
            IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
            SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
        },
    },
    core::{HRESULT, PCWSTR, Ref, Result, implement},
};

struct SinkState {
    total_items: usize,
    processed_items: usize,
    current_item_name: String,
}

/// ネイティブ copy/move で実宛先を捕捉する設定（#560 / #1904）。
///
/// `captured` は成功した PostCopy/PostMove ごとに `(src, 実宛先)` を貯める共有バッファ。
/// トップレベルの絞り込みと src 照合（短縮名↔長形のロングパス正規化を含む）は transfer 側が行う。
///
/// `verdicts` は**届かなかった項目**を貯める共有バッファ（#1904）。`(src, 顛末, hr)` を
/// 到着順にそのまま積む——**畳むのは transfer 側**。同じ項目に複数のイベントが来る
/// （`COPYENGINE_S_PENDING` の後に本当の結末が来る。実測）ので、ここで上書きすると
/// 「最後のイベントで判定する」という規約を sink 側とバッファ側に割ってしまう。
pub struct TransferCapture {
    pub captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>>,
    /// 届かなかった項目の顛末（#1904）。到着順・重複あり。
    pub verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>>,
}

impl TransferCapture {
    /// Post イベント 1 件を振り分ける。**COM に触れないので単体で測れる**——
    /// `capture_event` はパスの取り出しだけを担い、規約はこちらに置く。
    ///
    /// **すべてのイベントを顛末バッファへ入れる**（運べた項目も）。畳み込みは
    /// 「項目ごとの最後のイベントが本当の結末」という規約に乗っており、1 種類でも
    /// 入れ損ねるとその規約が壊れる。実際、成功だけを `captured` へ回して顛末を記録
    /// しなかったとき、OS の上書き確認を経て**「コピーして置き換える」で運べた項目が
    /// 理由「不明」で一覧に並んだ**——`COPYENGINE_S_PENDING`（確認 UI の表示中）が残った
    /// まま、後から来た成功がそれを上書きしなかったため（PR#1915 の実機検証で発覚）。
    ///
    /// 運べた項目を一覧から外すのは、畳んだ**後**（`unfinished_from_verdicts`）。
    pub fn record(&self, src: PathBuf, dest: PathBuf, hr: u32) {
        let verdict = win32_error_codes::classify_post_item(hr, !dest.as_os_str().is_empty());
        if verdict == PostItemVerdict::Transferred {
            self.captured.borrow_mut().push((src.clone(), dest));
        }
        self.verdicts.borrow_mut().push((src, verdict, hr));
    }
}

/// `PostNewItem` の実宛先（#2344）。COM に触れない純粋関数。
///
/// 新しい項目（`psinewitem`）のパスが取れればそれ。取れないのに成功（`S_OK`）なら、シェルが
/// **実際に付けた名前**（`psznewname`。衝突なら `名前 (2)`。実測）から組む——要求した名前の
/// 実在から推定すると、確認の表示中に他のプロセスが作った同名を自分の生成物として履歴に載せ、
/// Undo がそれを消す（PR#2371 レビュー P2）。どちらも無ければ空（＝生成物を特定できない）。
fn new_item_dest(
    folder: &std::path::Path,
    item_path: OsString,
    new_name: Option<&str>,
    hr: u32,
) -> PathBuf {
    if !item_path.is_empty() {
        return PathBuf::from(item_path);
    }
    match new_name {
        Some(n) if hr == 0 && !n.is_empty() => folder.join(n),
        _ => PathBuf::new(),
    }
}

#[implement(IFileOperationProgressSink)]
pub struct ProgressSink {
    cancellation_token: Option<*const AtomicBool>,
    progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
    state: RefCell<SinkState>,
    capture: Option<TransferCapture>,
    /// 転送対象の実バイト総量の算出（#904 / #1234）。転送を伴わない操作（削除）は `None`。
    total_bytes_scan: Option<Arc<TotalBytesScan>>,
}

impl ProgressSink {
    pub fn new(
        cancellation_token: Option<*const AtomicBool>,
        progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> Self {
        Self::with_capture(cancellation_token, progress_callback, None, None)
    }

    pub fn with_capture(
        cancellation_token: Option<*const AtomicBool>,
        progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
        capture: Option<TransferCapture>,
        total_bytes_scan: Option<Arc<TotalBytesScan>>,
    ) -> Self {
        Self {
            cancellation_token,
            progress_callback,
            state: RefCell::new(SinkState {
                total_items: 0,
                processed_items: 0,
                current_item_name: String::new(),
            }),
            capture,
            total_bytes_scan,
        }
    }

    /// PostCopyItem/PostMoveItem 共通: `(src, 実宛先)` と**届かなかった項目の顛末**を捕捉する。
    /// トップレベル絞り込みは transfer 側が src 照合で行う（ここでは全件貯める）。
    ///
    /// **判定は [`classify_post_item`] の 1 本に預ける**（#1904）。ここで `hr.is_err()` を
    /// 書き直すと、成功コードのスキップ（`COPYENGINE_S_USER_IGNORED`）を「運べた」側へ
    /// 落とす現行の穴が sink 側だけに戻る。
    fn capture_event(
        &self,
        src_item: windows::core::Result<&IShellItem>,
        new_item: windows::core::Result<&IShellItem>,
        hr: HRESULT,
    ) {
        let Some(cap) = &self.capture else { return };
        let src_path = Self::get_item_path(src_item);
        // src が取れないイベントはどちらのバッファにも入れられない（照合キーが無い）。
        if src_path.is_empty() {
            return;
        }
        // 振り分けの規約は [`TransferCapture::record`] に置いてある（COM 抜きで測れるように）。
        cap.record(
            PathBuf::from(src_path),
            PathBuf::from(Self::get_item_path(new_item)),
            hr.0 as u32,
        );
    }

    /// PostDeleteItem 用: 成功削除の `(元パス, ごみ箱内パス)` を捕捉する（#563）。
    /// 元パスは `SIGDN_FILESYSPATH`、ごみ箱内アイテムは `restore_items` が再パースして
    /// undelete verb を実行できる `SIGDN_DESKTOPABSOLUTEPARSING`（ごみ箱内の正規パース名）で取得する。
    /// トップレベル絞り込みは crud 側が元パスの照合で行う（ここでは全件貯める）。
    ///
    /// **ごみ箱内パスが取れなくても、消えたこと自体は捕捉する**（#1764）。恒久削除では
    /// `psinewlycreated` が来ないので 2 要素目は空パスになる——「復元の材料」は無いが
    /// 「実体が消えた」という印は要る（戻せない削除ほど履歴から落としてはいけない）。
    /// 材料として使えないものを落とすのは受け取り側（`build_trashed_items`）の仕事。
    ///
    /// **失敗も記録する（#1348）**。`FOF_NOERRORUI` は 1 件でも運べれば
    /// `PerformOperations` を成功で返すため、ここで失敗を捨てると呼び出し側は
    /// 「ロック中のファイルが黙って削除されなかった」ことに気付けない。キャンセルは
    /// 別の経路（`check_cancel` / 呼び出し側の判定）で扱うのでここでは除く。
    fn capture_delete(
        &self,
        src_item: windows::core::Result<&IShellItem>,
        trash_item: windows::core::Result<&IShellItem>,
        hr: HRESULT,
    ) {
        let Some(cap) = &self.capture else { return };
        if hr.is_err() {
            if !win32_error_codes::is_cancelled(hr.0 as u32) {
                let src_path = Self::get_item_path(src_item);
                if !src_path.is_empty() {
                    cap.verdicts.borrow_mut().push((
                        PathBuf::from(src_path),
                        PostItemVerdict::Failed,
                        hr.0 as u32,
                    ));
                }
            }
            return;
        }
        let src_path = Self::get_item_path(src_item);
        if src_path.is_empty() {
            return;
        }
        let trash_path = Self::get_display_name_of(trash_item, SIGDN_DESKTOPABSOLUTEPARSING);
        let src = PathBuf::from(src_path);
        if !delete_post_is_done(hr.0 as u32, !trash_path.is_empty(), || {
            crate::infrastructure::local_filesystem::query::try_exists(&src)
        }) {
            return;
        }
        cap.captured
            .borrow_mut()
            .push((src, PathBuf::from(trash_path)));
    }

    fn check_cancel(&self) -> Result<()> {
        if let Some(token_ptr) = self.cancellation_token {
            let token = unsafe { &*token_ptr };
            if token.load(Ordering::Relaxed) {
                return Err(windows::core::Error::from(HRESULT(
                    win32_error_codes::HRESULT_USER_CANCELLED as i32,
                )));
            }
        }
        Ok(())
    }

    /// 進捗を 1 件分マージして通知する。
    ///
    /// `work_total` / `work_done` は `UpdateProgress` の作業単位（`None` は「今回は
    /// 更新しない」＝Pre\*Item のようにファイル名だけが分かる通知）。`item_name` も同様。
    fn notify_progress(
        &self,
        work_total: Option<usize>,
        work_done: Option<usize>,
        item_name: Option<String>,
    ) {
        let (total, processed, name) = {
            let mut state = self.state.borrow_mut();
            if let Some(t) = work_total.filter(|t| *t > 0) {
                state.total_items = t;
            }
            if let Some(d) = work_done {
                state.processed_items = d;
            }
            if let Some(n) = item_name.filter(|n| !n.is_empty()) {
                state.current_item_name = n;
            }
            (
                state.total_items,
                state.processed_items,
                state.current_item_name.clone(),
            )
        };

        if let Some(cb_ptr) = self.progress_callback {
            let cb = unsafe { &*cb_ptr };
            let (total_bytes, processed_bytes, byte_scope) = self.bytes_for(total, processed);
            cb(ProgressInfo {
                total_items: total,
                processed_items: processed,
                total_bytes,
                processed_bytes,
                current_item_name: name,
                byte_scope,
            });
        }
    }

    /// 作業単位の進み具合を実バイト量へ写す（#904）。
    ///
    /// `IFileOperation` はバイト数を教えてくれないが、`UpdateProgress` の作業単位は
    /// **バイトに比例する**（実測: 1 単位 = 32 KiB ＋ ファイルあたり 2 単位の固定費）。
    /// そこで単位そのものではなく **比率**を実バイト総量へ掛け戻す。比率を使うので
    /// 32 KiB という粒度に依存せず、固定費のぶんだけ途中経過が僅かに先行するだけで済む。
    ///
    /// フォルダーを含む転送は総量の確定に再帰走査が要り、それを待つと転送開始が遅れる
    /// （#1198）。走査中は [`ByteProgressScope::Calculating`] を返して「まだ分母が無い」
    /// ことを示し、確定した時点から `Job` へ切り替わる（#1234）。走査を諦めた場合と、
    /// そもそも総量を持たない操作（削除）は従来どおり `Item` の 0＝バイト進捗なし。
    fn bytes_for(&self, work_total: usize, work_done: usize) -> (u64, u64, ByteProgressScope) {
        let Some(scan) = &self.total_bytes_scan else {
            return (0, 0, ByteProgressScope::Item);
        };
        match scan.status() {
            ScanStatus::Ready(total_bytes) if work_total > 0 => {
                let done = (total_bytes as u128 * work_done.min(work_total) as u128
                    / work_total as u128) as u64;
                (total_bytes, done, ByteProgressScope::Job)
            }
            // 総量は分かっているが作業単位がまだ来ていない（Pre*Item だけの段階）。
            ScanStatus::Ready(_) => (0, 0, ByteProgressScope::Item),
            ScanStatus::Scanning => (0, 0, ByteProgressScope::Calculating),
            ScanStatus::Unavailable => (0, 0, ByteProgressScope::Item),
        }
    }

    // ファイルシステムパス（`SIGDN_FILESYSPATH`）を取得するヘルパー
    fn get_item_path(item: windows::core::Result<&IShellItem>) -> OsString {
        Self::get_display_name_of(item, SIGDN_FILESYSPATH)
    }

    /// 進捗表示用のファイル名。表示だけなので lossy でよい（パスの捕捉には使わない）。
    fn get_item_display(item: windows::core::Result<&IShellItem>) -> String {
        Self::get_item_path(item).to_string_lossy().into_owned()
    }

    /// 指定した `SIGDN` 形式でアイテムの表示名を取得する。ごみ箱内アイテムは
    /// `SIGDN_FILESYSPATH` が空を返すことがあるため、復元用には parsing 名を使う（#563）。
    ///
    /// 戻り値が `OsString` なのは、この値が Undo 用の捕捉パス（`TrashedItem` / `TransferDest`）
    /// になるため（#1563）。`PWSTR::to_string()` は**厳密な** UTF-16 デコードで、Windows では
    /// 有効な未対サロゲートを含む名前だと `Err` になり、`unwrap_or_default()` で空文字へ落ちる
    /// ＝その項目の Undo が黙って消える。
    fn get_display_name_of(
        item: windows::core::Result<&IShellItem>,
        kind: windows::Win32::UI::Shell::SIGDN,
    ) -> OsString {
        if let Ok(item) = item
            && let Ok(name_pwstr) = unsafe { item.GetDisplayName(kind) }
        {
            if name_pwstr.is_null() {
                return OsString::new();
            }
            // SAFETY: `name_pwstr` は GetDisplayName が CoTaskMemAlloc で確保した null 終端
            //         ワイド文字列（非 null は直前に確認済み）。`as_wide` の借用は
            //         `from_wide` のコピーが終わった時点で切れるので、その後に解放する。
            let name = unsafe { OsString::from_wide(name_pwstr.as_wide()) };
            unsafe { CoTaskMemFree(Some(name_pwstr.as_ptr() as *const _)) };
            return name;
        }
        OsString::new()
    }
}

impl IFileOperationProgressSink_Impl for ProgressSink_Impl {
    fn StartOperations(&self) -> Result<()> {
        self.check_cancel()
    }

    fn FinishOperations(&self, _hrresult: HRESULT) -> Result<()> {
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(
            None,
            None,
            Some(ProgressSink::get_item_display(psiitem.ok())),
        );
        Ok(())
    }

    fn PostRenameItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrrename: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        // リネーム（単独・一括とも `crud::rename_batch`。#2346）は項目ごとの結末をここで捕捉する。
        // ［スキップ］は成功コードで届くが新しい項目が無いので、改名済みには数えない。
        self.capture_event(psiitem.ok(), psinewlycreated.ok(), hrrename);
        self.check_cancel()
    }

    fn PreMoveItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(
            None,
            None,
            Some(ProgressSink::get_item_display(psiitem.ok())),
        );
        Ok(())
    }

    fn PostMoveItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrmove: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.capture_event(psiitem.ok(), psinewlycreated.ok(), hrmove);
        self.check_cancel()
    }

    fn PreCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(
            None,
            None,
            Some(ProgressSink::get_item_display(psiitem.ok())),
        );
        Ok(())
    }

    fn PostCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrcopy: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.capture_event(psiitem.ok(), psinewlycreated.ok(), hrcopy);
        self.check_cancel()
    }

    fn PreDeleteItem(&self, _dwflags: u32, psiitem: Ref<'_, IShellItem>) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(
            None,
            None,
            Some(ProgressSink::get_item_display(psiitem.ok())),
        );
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        hrdelete: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        // ごみ箱送りで作られた新パス（`psinewlycreated`）を捕捉する（Delete の Undo, #563）。
        self.capture_delete(psiitem.ok(), psinewlycreated.ok(), hrdelete);
        self.check_cancel()
    }

    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()
    }

    fn PostNewItem(
        &self,
        _dwflags: u32,
        psidestinationfolder: Ref<'_, IShellItem>,
        psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        hrnew: HRESULT,
        psinewitem: Ref<'_, IShellItem>,
    ) -> Result<()> {
        // 新規作成（#2344）: 1 操作 1 件なので照合キーは作成先のフォルダーで足りる。
        // 新しい名前（`psznewname`）は衝突で `名前 (2)` に変わる（実測）ので鍵にしない。
        if let Some(cap) = &self.capture {
            let folder = PathBuf::from(ProgressSink::get_item_path(psidestinationfolder.ok()));
            if !folder.as_os_str().is_empty() {
                // SAFETY: シェルが渡した null 終端文字列（null なら None）。
                let new_name = (!psznewname.is_null())
                    .then(|| unsafe { psznewname.to_string() }.ok())
                    .flatten();
                let dest = new_item_dest(
                    &folder,
                    ProgressSink::get_item_path(psinewitem.ok()),
                    new_name.as_deref(),
                    hrnew.0 as u32,
                );
                cap.record(folder, dest, hrnew.0 as u32);
            }
        }
        self.check_cancel()
    }

    fn UpdateProgress(&self, iworktotal: u32, iworksofar: u32) -> Result<()> {
        self.check_cancel()?;
        // IFileOperation は PerformOperations() 開始直後に UpdateProgress(0,0) を発火する。
        // この通知は「スキャン完了前」を表す初期化コールであり、実際の進捗情報を持たない。
        // ここで PostMessage すると 100ms スロットルが更新され、直後の UpdateProgress(N,0) が
        // スロットルで破棄されてしまうため、(0,0) の場合はスキップする。
        if iworktotal == 0 && iworksofar == 0 {
            return Ok(());
        }
        self.notify_progress(Some(iworktotal as usize), Some(iworksofar as usize), None);
        Ok(())
    }

    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

/// 削除の Post イベントを「消えた」と数えてよいか（PR#2349 レビュー P2）。
///
/// **成功 HRESULT は「消えた」を意味しない。** シェルは利用者が［スキップ］を選んだ項目を
/// `COPYENGINE_S_USER_IGNORED`、確認 UI の表示中を `COPYENGINE_S_PENDING` という**成功コード**で
/// 通知する。削除の確認 UI は `FOF_NOERRORUI` で出ないので以前は届かなかったが、昇格の再試行
/// （#1450。エラー UI を許す 2 パス目）で［スキップ］を選ぶと届く。成功だけで数えると、残って
/// いる項目が削除実績（Undo 履歴・タグの付け替え）に載り、消していない項目のタグが失われる。
///
/// 成功コードを列挙して当てにいかない（`classify_post_item` と同じ理由——表に無い綴りが来た日に
/// 黙って誤分類する）。代わりに**結果そのもの**を見る: ごみ箱内の項目が返ったか、そうでなければ
/// 元の場所から実体が無くなっているか。
///
/// **「無い」と数えるのは照会で確かめた不在だけ**（PR#2349 再レビュー P2）。照会が失敗した
/// （アクセス拒否・NAS の瞬断など）ときは「在る」側へ倒す——ここで数えた項目はタグの付け替え・
/// 履歴という後戻りできない判断へ渡るので、`query::try_exists` の契約どおり判定不能を在る側に
/// 置く。`query::exists`（判定不能を「無い」へ畳む互換形）は使わない。
pub(crate) fn delete_post_is_done(
    hr: u32,
    has_trash: bool,
    still_exists: impl FnOnce() -> std::result::Result<bool, crate::domain::error::AppError>,
) -> bool {
    if hr & 0x8000_0000 != 0 {
        return false;
    }
    has_trash || !still_exists().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2344（PR#2371 レビュー P2）: 新しい項目のパスが取れなければ、シェルが実際に付けた名前
    /// （衝突なら `名前 (2)`）から組む。要求した名前（`folder`）へは決して戻らない。
    #[test]
    fn new_item_dest_prefers_the_item_then_the_actual_name() {
        let folder = std::path::Path::new(r"C:\p");
        assert_eq!(
            new_item_dest(folder, OsString::from(r"C:\p\folder (2)"), Some("x"), 0),
            PathBuf::from(r"C:\p\folder (2)")
        );
        assert_eq!(
            new_item_dest(folder, OsString::new(), Some("folder (2)"), 0),
            PathBuf::from(r"C:\p\folder (2)")
        );
        // 成功でない（「昇格が必要」など）イベントの名前は生成物を表さない。
        assert_eq!(
            new_item_dest(folder, OsString::new(), Some("folder"), 0x8027_0002),
            PathBuf::new()
        );
        assert_eq!(
            new_item_dest(folder, OsString::new(), None, 0),
            PathBuf::new()
        );
    }

    /// ［スキップ］（`COPYENGINE_S_USER_IGNORED`）と表示中（`COPYENGINE_S_PENDING`）は、実体が
    /// 残っている限り「消えた」と数えない。ごみ箱内の項目が返った／実体が無くなった成功は数える
    /// （恒久削除はごみ箱内の項目が無いので実体の有無で決まる）。**存在の照会が失敗したときも
    /// 数えない**。PR#2349 レビュー P2 と再レビュー P2。
    #[test]
    fn delete_post_is_done_only_when_the_item_is_actually_gone() {
        use crate::domain::error::AppError;
        const USER_IGNORED: u32 = 0x0027_0005;
        const PENDING: u32 = 0x0027_000B;
        let present = || Ok(true);
        let gone = || Ok(false);
        let unknown = || Err(AppError::Io(std::io::Error::from_raw_os_error(5)));
        assert!(
            !delete_post_is_done(USER_IGNORED, false, present),
            "スキップ"
        );
        assert!(!delete_post_is_done(PENDING, false, present), "表示中");
        assert!(!delete_post_is_done(0x8027_0021, false, present), "失敗");
        assert!(delete_post_is_done(0, true, present), "ごみ箱送り");
        assert!(delete_post_is_done(0, false, gone), "恒久削除");
        assert!(
            !delete_post_is_done(0, false, present),
            "S_OK でも残っていれば数えない"
        );
        assert!(
            !delete_post_is_done(USER_IGNORED, false, unknown),
            "照会できないスキップを消えたと数えない"
        );
        assert!(
            !delete_post_is_done(0, false, unknown),
            "照会できない恒久削除も確かめた不在ではない"
        );
    }
    use crate::infrastructure::local_filesystem::total_bytes::{scanning_handle, settled_handle};

    fn capture() -> TransferCapture {
        TransferCapture {
            captured: Rc::new(RefCell::new(Vec::new())),
            verdicts: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// **運べた項目も顛末バッファへ入る**（#1904 / PR#1915 の実機検証で見つかった穴の回帰）。
    ///
    /// 畳み込みは「項目ごとの最後のイベントが本当の結末」で判定する。成功を `captured` へ
    /// 回すだけで顛末を記録しないと、確認 UI 表示中の `COPYENGINE_S_PENDING` が最後のまま
    /// 残り、**上書きできた項目が理由「不明」で一覧に並ぶ**。
    #[test]
    fn a_transferred_event_is_recorded_in_both_buffers() {
        let cap = capture();
        cap.record(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a.txt"),
            0,
        );
        assert_eq!(
            cap.captured.borrow().len(),
            1,
            "実宛先の捕捉（Undo の材料）が落ちている"
        );
        let verdicts = cap.verdicts.borrow();
        assert_eq!(
            verdicts.len(),
            1,
            "運べた項目の顛末が記録されていない（`Pending` を上書きできなくなる）"
        );
        assert_eq!(verdicts[0].1, PostItemVerdict::Transferred);
    }

    /// 上書き確認を経た項目の並び。**保留 → 成功**の順で 2 件記録され、後から畳めば
    /// 結末は成功になる。ここが 1 件（保留だけ）だと一覧に「不明」が出る。
    #[test]
    fn a_pending_event_is_followed_by_its_real_outcome() {
        let cap = capture();
        let src = PathBuf::from("C:\\s\\dup.txt");
        // 確認 UI の表示中（COPYENGINE_S_PENDING）。実宛先はまだ無い。
        cap.record(src.clone(), PathBuf::new(), 0x0027_000B);
        // 「コピーして置き換える」を選んだ後の成功。
        cap.record(src.clone(), PathBuf::from("C:\\d\\dup.txt"), 0);

        let verdicts = cap.verdicts.borrow();
        assert_eq!(
            verdicts.len(),
            2,
            "保留と結末の両方が残ること: {verdicts:?}"
        );
        assert_eq!(verdicts[0].1, PostItemVerdict::Pending);
        assert_eq!(
            verdicts[1].1,
            PostItemVerdict::Transferred,
            "結末が顛末バッファへ入っていない（保留が最後のまま残る）"
        );
    }

    /// 届かなかった項目は `captured` に入らない。**両方へ入れる変異**を検出する
    /// ——入ると、運べていない項目が Undo の材料（実宛先）として履歴へ載る。
    #[test]
    fn a_skipped_event_never_reaches_the_destination_buffer() {
        let cap = capture();
        cap.record(
            PathBuf::from("C:\\s\\kept.txt"),
            PathBuf::new(),
            0x0027_0005, // COPYENGINE_S_USER_IGNORED
        );
        assert!(
            cap.captured.borrow().is_empty(),
            "運べていない項目が実宛先の捕捉に混ざっている"
        );
        assert_eq!(cap.verdicts.borrow()[0].1, PostItemVerdict::Skipped);
    }

    fn sink(scan: Option<Arc<TotalBytesScan>>) -> ProgressSink {
        ProgressSink::with_capture(None, None, None, scan)
    }

    #[test]
    fn ready_total_is_scaled_by_the_work_ratio() {
        // 作業単位の比率（1/4）を実バイト総量へ掛け戻す（#904）。
        let sink = sink(Some(settled_handle(Some(1000))));
        assert_eq!(
            sink.bytes_for(4, 1),
            (1000, 250, ByteProgressScope::Job),
            "確定済みの総量から Job スコープのバイト進捗を出すべき"
        );
    }

    #[test]
    fn scanning_is_reported_as_calculating_not_as_no_progress() {
        // ここが `Item` に落ちると、値の出ない転送と見分けが付かず UI は黙るしかない。
        // 走査中であることを通知するのが #1234 の要点。
        let sink = sink(Some(scanning_handle()));
        assert_eq!(sink.bytes_for(4, 1), (0, 0, ByteProgressScope::Calculating));
    }

    #[test]
    fn giving_up_on_the_scan_falls_back_to_no_byte_progress() {
        // 時間予算切れ・中止・合計 0 バイト。#904 以前と同じ「速度も残り時間も出ない」。
        let sink = sink(Some(settled_handle(None)));
        assert_eq!(sink.bytes_for(4, 1), (0, 0, ByteProgressScope::Item));
    }

    #[test]
    fn a_known_total_without_work_units_yet_is_not_job_scoped() {
        // Pre*Item だけが届いた段階（作業単位ゼロ）。比率が無いので割合を作れない。
        let sink = sink(Some(settled_handle(Some(1000))));
        assert_eq!(sink.bytes_for(0, 0), (0, 0, ByteProgressScope::Item));
    }

    #[test]
    fn operations_without_a_scan_report_no_byte_progress() {
        // 削除（`crud`）はバイトを運ばないので走査を持たない。
        let sink = sink(None);
        assert_eq!(sink.bytes_for(4, 1), (0, 0, ByteProgressScope::Item));
    }

    #[test]
    fn processed_never_exceeds_the_total() {
        // `UpdateProgress` は完了時に work_done > work_total を送ってくることがある。
        let sink = sink(Some(settled_handle(Some(1000))));
        assert_eq!(sink.bytes_for(4, 9), (1000, 1000, ByteProgressScope::Job));
    }
}
