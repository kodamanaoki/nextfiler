//! クラウド／アーカイブ FS → 外部アプリ（Explorer 等）へのドラッグ（遅延レンダリング, #597）。
//!
//! 既存の NextFiler→外部ドラッグ（#589）は `CF_HDROP`（物理ファイルパスの配列）でデータを渡すため、
//! `gdrive://<id>` 等の仮想パスやアーカイブ内の未展開ファイルは実体が無く渡せない。本モジュールは
//! **遅延レンダリング**で非ローカルソースを外部へ供給する独自 [`IDataObject`] を提供する。
//!
//! - `CFSTR_FILEDESCRIPTORW`（`FILEGROUPDESCRIPTORW`）: ドラッグ中はファイル名・サイズ・属性の
//!   メタ情報のみ提供する。
//! - `CFSTR_FILECONTENTS`（`TYMED_ISTREAM`, `lindex=i`）: ドロップ先が i 番目のファイルを要求した
//!   瞬間に [`FileSystem::open_read`] でその場ダウンロード／展開し、[`ReadStream`]（`IStream`）で
//!   本体を供給する。
//!
//! `IDataObjectAsyncCapability` を実装してドロップ後の本体転送をドロップ先のワーカースレッドで
//! 行わせ、`DoDragDrop` を即座に返して UI スレッドを固めない。`windows` の `#[implement]` は既定で
//! アジャイル（フリースレッドマーシャラ）のため、クロスプロセスの `IStream::Read` は OS の RPC
//! ワーカースレッド上で実行され、UI スレッドを巻き込まない。
//!
//! 同じデータオブジェクトをクリップボードへも載せる（#874,
//! [`make_virtual_clipboard_data_object`]）。D&D との違いは 2 点で、(1) 効果の伝え方が
//! `DoDragDrop` の `dwOKEffects` ではなく `CFSTR_PREFERREDDROPEFFECT`（貼り付け側が読む形式）に
//! なるため自前で供給する、(2) move（カット）は扱わない。遅延レンダリングのまま元を消すと、
//! 貼り付けが起きる前・複数回貼り付け・そもそも貼り付けられずに終わる、のいずれとも整合しない
//! ため、クリップボードはコピー固定にする（`allow_move = false`, `move_sources` 空）。
//!
//! # エントリ列そのものも遅延解決する（#1521）
//!
//! 記述子（`CFSTR_FILEDESCRIPTORW`）に載せるエントリ列は、フォルダーを含む選択では配下の
//! **再帰列挙**になる。これを D&D 開始時／クリップボード投入時に行うと、非ローカル FS では
//! その間 UI スレッドが固まる。そこでエントリ列は [`collect::EntrySet`] が背景スレッドで用意し、
//! `GetData` が要求された時点で待ち合わせる（[`collect`] のモジュールドキュメント参照）。
//! ドラッグ開始とクリップボード投入は待たないので、UI スレッドは止まらない。

pub mod collect;

/// 収集が reparse point を辿らないこと（#1535）。本物のローカル FS と実ジャンクションを使うため、
/// モックで完結する [`collect`] 内のテストとは別ファイルにしている。
#[cfg(test)]
mod collect_reparse_tests;

use crate::domain::FileSystem;
use crate::domain::file_system::ExportPlan;
use collect::EntrySet;
use std::ffi::c_void;
use std::io::Read;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_FAIL, E_NOTIMPL, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, S_FALSE, S_OK,
    STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE,
    STATFLAG, STATSTG, STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR,
    STREAM_SEEK_END, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop, ReleaseStgMedium,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI,
    FD_UNICODE, FILEDESCRIPTORW, IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl,
    SHCreateStdEnumFmtEtc,
};
use windows::core::{BOOL, HRESULT, PCWSTR, Ref, Result as WinResult, implement, w};

/// 「NextFiler 自身が載せた仮想データ」を識別する私的クリップボード形式。内部ペインへ
/// ドロップ（#597）／貼り付け（#874）されたとき、受け側が遅延レンダリングではなく効率的な
/// クロス FS 転送（`handle_internal_drop` / `submit_transfer`）へ合流できるよう、データには
/// 自プロセス ID を載せて同一インスタンス由来かを確認する。
const VIRTUAL_SOURCE_FORMAT: PCWSTR = w!("NextFilerVirtualSource");

/// 渡された `IDataObject` が「このプロセス自身の」仮想ファイルのドラッグ／クリップボード投入か
/// 判定する。マーカー形式のデータ（自プロセス ID）が現在のプロセス ID と一致するときだけ `true`。
/// 別アプリ／別インスタンスの仮想データでは `false`（自分の選択・自分の記録をソースに誤用しない
/// ため）。
pub fn is_own_virtual_source(data: &IDataObject) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(VIRTUAL_SOURCE_FORMAT) } as u16;
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&fmt) else {
            return false;
        };
        let p = GlobalLock(medium.u.hGlobal) as *const u32;
        let same = if p.is_null() {
            false
        } else {
            let pid = *p;
            let _ = GlobalUnlock(medium.u.hGlobal);
            pid == GetCurrentProcessId()
        };
        ReleaseStgMedium(&mut medium);
        same
    }
}

/// ドラッグするエントリ 1 件のメタ情報。`FILEGROUPDESCRIPTORW` の 1 記述子に対応する。
#[derive(Clone, Debug)]
pub struct VirtualEntry {
    /// FS 上のパス（`gdrive://<id>` やアーカイブ内相対パス）。`is_dir` のときは未使用。
    pub path: PathBuf,
    /// ドラッグ内での相対表示名。フォルダー配下は `"dir/sub/file"`（Phase 3）。
    ///
    /// **変換して書き出す項目では出所の名前と違う**（#1874。`メモ` → `メモ.docx`）。
    pub rel_name: String,
    /// バイトサイズ。`None` は**不明**（#1874）。
    ///
    /// **`0` と区別する。** `0` は「空のファイル」という確かな答えで、記述子はそう名乗って
    /// よい。分からないものを `0` と名乗ると、ドロップ先は空ファイルを作る準備をする。
    /// [`make_descriptor`] は `None` のとき `FD_FILESIZE` を立てず、「サイズは書いていない」と
    /// 伝える。
    pub size: Option<u64>,
    /// ディレクトリか。`true` のとき本体（`CFSTR_FILECONTENTS`）は供給しない。
    pub is_dir: bool,
    /// 変換して書き出す項目なら、その計画（#1874）。本体（`CFSTR_FILECONTENTS`）を要求
    /// されたときに [`FileSystem::open_read`] ではなく
    /// [`ExportableFileSystem::open_export`](crate::domain::file_system::ExportableFileSystem::open_export)
    /// を通す。
    ///
    /// **記述子を組んだときと同じ計画を使う**——名前だけ `.docx` にして中身を別の形式で
    /// 返す形が作れないよう、判断を 1 回に閉じる。
    pub export: Option<ExportPlan>,
}

// ===================== IStream（遅延レンダリングの本体供給） =====================

struct ReadStreamState {
    reader: Box<dyn Read + Send>,
    pos: u64,
}

/// `Box<dyn Read>` を前方読み取り専用の `IStream` として公開するラッパー。`Read` は逐次 pull、
/// `Stat` は既知サイズ返却、`Seek` は現在位置取得と前方スキップのみ対応する（巻き戻し不可）。
#[implement(IStream)]
struct ReadStream {
    inner: Mutex<ReadStreamState>,
    size: u64,
}

impl ReadStream {
    fn new(reader: Box<dyn Read + Send>, size: u64) -> Self {
        Self {
            inner: Mutex::new(ReadStreamState { reader, pos: 0 }),
            size,
        }
    }
}

impl ISequentialStream_Impl for ReadStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_FAIL;
        }
        let buf = unsafe { std::slice::from_raw_parts_mut(pv as *mut u8, cb as usize) };
        let mut st = self.inner.lock().unwrap();
        match st.reader.read(buf) {
            Ok(n) => {
                st.pos += n as u64;
                if !pcbread.is_null() {
                    unsafe { *pcbread = n as u32 };
                }
                S_OK
            }
            Err(_) => {
                if !pcbread.is_null() {
                    unsafe { *pcbread = 0 };
                }
                E_FAIL
            }
        }
    }

    fn Write(&self, _pv: *const c_void, _cb: u32, _pcbwritten: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for ReadStream_Impl {
    fn Seek(
        &self,
        dlibmove: i64,
        dworigin: STREAM_SEEK,
        plibnewposition: *mut u64,
    ) -> WinResult<()> {
        let mut st = self.inner.lock().unwrap();
        let target: i64 = if dworigin == STREAM_SEEK_SET {
            dlibmove
        } else if dworigin == STREAM_SEEK_CUR {
            st.pos as i64 + dlibmove
        } else if dworigin == STREAM_SEEK_END {
            self.size as i64 + dlibmove
        } else {
            return Err(STG_E_INVALIDFUNCTION.into());
        };
        if target < st.pos as i64 {
            // 前方読み取り専用ストリームのため巻き戻しは不可。
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        let mut to_skip = target as u64 - st.pos;
        let mut tmp = [0u8; 8192];
        while to_skip > 0 {
            let want = to_skip.min(tmp.len() as u64) as usize;
            match st.reader.read(&mut tmp[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    st.pos += n as u64;
                    to_skip -= n as u64;
                }
                Err(_) => return Err(E_FAIL.into()),
            }
        }
        if !plibnewposition.is_null() {
            unsafe { *plibnewposition = st.pos };
        }
        Ok(())
    }

    fn SetSize(&self, _libnewsize: u64) -> WinResult<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        pstm: Ref<IStream>,
        cb: u64,
        pcbread: *mut u64,
        pcbwritten: *mut u64,
    ) -> WinResult<()> {
        let dest = pstm.ok()?;
        let mut total_read = 0u64;
        let mut total_written = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        let mut remaining = cb;
        let mut st = self.inner.lock().unwrap();
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let n = st.reader.read(&mut buf[..want]).map_err(|_| E_FAIL)?;
            if n == 0 {
                break;
            }
            st.pos += n as u64;
            total_read += n as u64;
            let mut written = 0u32;
            unsafe { dest.Write(buf.as_ptr() as *const c_void, n as u32, Some(&mut written)) }
                .ok()?;
            total_written += written as u64;
            remaining -= n as u64;
        }
        if !pcbread.is_null() {
            unsafe { *pcbread = total_read };
        }
        if !pcbwritten.is_null() {
            unsafe { *pcbwritten = total_written };
        }
        Ok(())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> WinResult<()> {
        Ok(())
    }

    fn Revert(&self) -> WinResult<()> {
        Ok(())
    }

    fn LockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: &LOCKTYPE) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: u32) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _grfstatflag: &STATFLAG) -> WinResult<()> {
        if pstatstg.is_null() {
            return Err(E_FAIL.into());
        }
        let stat = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.size,
            ..Default::default()
        };
        unsafe { *pstatstg = stat };
        Ok(())
    }

    fn Clone(&self) -> WinResult<IStream> {
        Err(E_NOTIMPL.into())
    }
}

// ===================== IDataObject（仮想ファイルの記述子＋本体供給） =====================

/// 非ローカル→外部 move 完了後の元削除要求のペイロード（`AppMessage::VirtualMoveDelete`）。
/// `EndOperation`（非同期転送完了）がワーカースレッドから投函し、UI スレッドのハンドラーが
/// `submit_delete` で FS-aware・Undo 連携の削除を投入する。
pub struct VirtualMoveDeletePayload {
    pub fs: Arc<dyn FileSystem>,
    /// 削除対象の top-level（path, 表示名）。ドラッグ起動時に確定（後続の選択変更に影響されない）。
    pub items: Vec<(PathBuf, String)>,
}

/// 非ローカルソースを外部へ供給する独自 `IDataObject`。`CFSTR_FILEDESCRIPTORW` と
/// `CFSTR_FILECONTENTS` のみを生成し、ドラッグ画像等のヘルパー書き込み（`SetData`）は受理して
/// 破棄する。`performed_effect` はドロップ先が `CFSTR_PERFORMEDDROPEFFECT` で通知した実効果
/// （move 判定用, Phase 4）。
///
/// `IDataObjectAsyncCapability` で非同期転送を有効化（`async_mode` 既定 true）するため、ドロップ
/// 完了（`DoDragDrop` 復帰）後も `GetData`/`open_read` がワーカースレッドで継続し得る。よって外部
/// move の元削除は転送中の読み取りと衝突しないよう `EndOperation` まで遅延し、`main_hwnd` へ
/// `AppMessage::VirtualMoveDelete` を投函して UI スレッドに委ねる。
#[implement(IDataObject, IDataObjectAsyncCapability)]
struct VirtualFileDataObject {
    fs: Arc<dyn FileSystem>,
    /// 記述子に載せるエントリ列。収集が終わっていなければ `GetData` を呼んだスレッドが待つ（#1521）。
    entries: Arc<EntrySet>,
    /// 外部 move 完了時の削除対象 top-level（path, 表示名）。
    move_sources: Vec<(PathBuf, String)>,
    /// 削除要求の投函先メインウィンドウ（`WindowState` を持つ）。`HWND` は Send でないため isize で保持。
    main_hwnd: isize,
    /// 書き込み可能ソースか（move 元削除が可能か）。読み取り専用アーカイブは false。
    allow_move: bool,
    /// `CFSTR_PREFERREDDROPEFFECT` として供給する効果（#874）。クリップボード投入時のみ
    /// `Some(DROPEFFECT_COPY)`。D&D は効果を `DoDragDrop` の `dwOKEffects` で伝えるため `None`。
    preferred_effect: Option<u32>,
    cf_filedescriptor: u16,
    cf_filecontents: u16,
    cf_preferred: u16,
    cf_performed: u16,
    cf_marker: u16,
    /// ドロップ先が `CFSTR_PERFORMEDDROPEFFECT` で通知した実効果。値が `DROPEFFECT_NONE`
    /// （＝最適化 move でターゲットが元を削除済み／効果なし）でも「通知された」ことに意味があるため、
    /// 通知の有無は [`Self::performed_notified`] で別に持つ（値だけでは初期値と区別できない）。
    performed_effect: Arc<AtomicU32>,
    /// `SetData(CFSTR_PERFORMEDDROPEFFECT)` を受け取ったか。`false` のときだけ `DoDragDrop` の返却
    /// 効果／`EndOperation` の `dwEffects` へフォールバックしてよい。
    performed_notified: Arc<AtomicBool>,
    async_mode: AtomicBool,
    in_operation: AtomicBool,
    /// `StartOperation` が呼ばれた（＝ドロップ先が非同期転送を採用した）か。`run_virtual_file_drag`
    /// が `DoDragDrop` 復帰後に参照し、true なら元削除を `EndOperation` に委ねる。
    async_started: Arc<AtomicBool>,
    /// 元削除要求を二重投函しないためのガード。
    delete_posted: AtomicBool,
}

/// 外部 move の完了で**消してよい** top-level だけを返す（#1535）。
///
/// 消してよいのは「運びきった」項目だけである。配下のリンクを省略した上位項目は宛先にリンクが
/// 作られていないため、消すとリンク先の実体が無傷でもリンクそのものが黙って失われる
/// （`copy_one_item` が `skipped_descendant` で防いでいるのと同じ。#1516）。収集が未完了／失敗の
/// ときは 1 件も返さない——記述子が渡っていない＝何も転送されていないため。
///
/// **元削除の経路は非同期（`EndOperation`）と同期フォールバック（`run_virtual_file_drag` の戻り）の
/// 2 つあるので、判定はここ 1 箇所に集約する。** 入口ごとに書くと入口を足すたび取りこぼす
/// （#1274 で 3 度再発したのと同じ形）。
///
/// `move_sources` は収集の入力 `top` と同じ並び（`drag_source_virtual_entries` が同一の `Vec` から
/// 両方を作る）なので、[`Collected::retained_tops`] の添字がそのまま対応する。
fn deletable_move_sources(
    entries: &EntrySet,
    move_sources: &[(PathBuf, String)],
) -> Vec<(PathBuf, String)> {
    let Some(collected) = entries.finished() else {
        return Vec::new();
    };
    move_sources
        .iter()
        .enumerate()
        .filter(|(i, _)| !collected.retained_tops.contains(i))
        .map(|(_, item)| item.clone())
        .collect()
}

/// 同期フォールバック（`DoDragDrop` 復帰時点）で即時削除すべき top-level を決める。
///
/// [`run_virtual_file_drag`] から切り出しているのは、モーダルの `DoDragDrop` に入らずにこの判定
/// だけをテストで固定するため。非同期経路（[`VirtualFileDataObject::post_move_delete_if_needed`]）
/// と同じ [`deletable_move_sources`] を通す。
fn sync_fallback_delete_targets(
    allow_move: bool,
    effective: u32,
    entries: &EntrySet,
    sources: &[(PathBuf, String)],
) -> Vec<(PathBuf, String)> {
    if !allow_move || effective != DROPEFFECT_MOVE.0 {
        return Vec::new();
    }
    deletable_move_sources(entries, sources)
}

impl VirtualFileDataObject {
    fn new(
        fs: Arc<dyn FileSystem>,
        entries: Arc<EntrySet>,
        move_sources: Vec<(PathBuf, String)>,
        main_hwnd: HWND,
        allow_move: bool,
        preferred_effect: Option<DROPEFFECT>,
    ) -> Self {
        let reg = |s: PCWSTR| unsafe { RegisterClipboardFormatW(s) } as u16;
        Self {
            fs,
            entries,
            move_sources,
            main_hwnd: main_hwnd.0 as isize,
            allow_move,
            preferred_effect: preferred_effect.map(|e| e.0),
            cf_filedescriptor: reg(CFSTR_FILEDESCRIPTORW),
            cf_filecontents: reg(CFSTR_FILECONTENTS),
            cf_preferred: reg(w!("Preferred DropEffect")),
            cf_performed: reg(w!("Performed DropEffect")),
            cf_marker: reg(VIRTUAL_SOURCE_FORMAT),
            performed_effect: Arc::new(AtomicU32::new(DROPEFFECT_NONE.0)),
            performed_notified: Arc::new(AtomicBool::new(false)),
            // 非同期転送を広告し、ドロップ先（Explorer 等）にワーカースレッドで本体を引かせて
            // `DoDragDrop` を即時復帰させる（UI スレッドを固めない, #597 主目的）。
            async_mode: AtomicBool::new(true),
            in_operation: AtomicBool::new(false),
            async_started: Arc::new(AtomicBool::new(false)),
            delete_posted: AtomicBool::new(false),
        }
    }

    /// 外部 move 完了時、転送が完了した `EndOperation` の時点で元削除要求を UI スレッドへ投函する。
    /// 二重投函はガードし、書き込み可能ソース・move 効果・削除対象ありのときだけ送る。
    ///
    /// **運びきっていない top-level は消さない**（#1535）。収集が配下のリンクを省略した上位項目は
    /// 宛先にリンクが作られていないため、消すとリンク先の実体が無傷でもリンクそのものが黙って
    /// 失われる（`copy_one_item` が `skipped_descendant` で防いでいるのと同じ。#1516）。収集が
    /// 完了していない／失敗した場合も同様に消さない——「運びきった」と確認できていないため。
    fn post_move_delete_if_needed(&self, effective: u32) {
        if !self.allow_move
            || effective & DROPEFFECT_MOVE.0 == 0
            || self.move_sources.is_empty()
            || self.main_hwnd == 0
        {
            return;
        }
        let items = deletable_move_sources(&self.entries, &self.move_sources);
        if items.is_empty() {
            return;
        }
        if self
            .delete_posted
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let payload = VirtualMoveDeletePayload {
            fs: self.fs.clone(),
            items,
        };
        crate::presentation::windows::main_window::app_message::post_app_message(
            HWND(self.main_hwnd as *mut _),
            crate::presentation::windows::main_window::app_message::AppMessage::VirtualMoveDelete(
                payload,
            ),
        );
    }
}

/// データオブジェクトが誰にも要らなくなったら、進行中の収集を打ち切る（#1521）。
///
/// ドラッグならドロップされずに終わったとき、クリップボードなら別のデータで置き換えられた
/// ときにここへ来る。非同期転送の最中は OS 側が参照を持っているため、途中で切れる心配はない。
impl Drop for VirtualFileDataObject {
    fn drop(&mut self) {
        self.entries.cancel();
    }
}

/// `FILEGROUPDESCRIPTORW`（`cItems` + `FILEDESCRIPTORW` 配列, ともに `packed(1)`）をバイト列へ
/// 直列化する。`open_read` に依存しない純粋関数。
fn serialize_group_descriptor(entries: &[VirtualEntry]) -> Vec<u8> {
    let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
    let mut buf = Vec::with_capacity(4 + entries.len() * fd_size);
    buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        let fd = make_descriptor(e);
        let bytes = unsafe { std::slice::from_raw_parts(&fd as *const _ as *const u8, fd_size) };
        buf.extend_from_slice(bytes);
    }
    buf
}

/// 1 エントリの `FILEDESCRIPTORW` を組み立てる。
/// **サイズを知らないなら `FD_FILESIZE` を立てない**（#1874）。`FILEDESCRIPTORW` の各
/// フィールドはフラグで有効／無効が決まる仕様なので、「書いていない」と言う手段がある。
/// 変換して書き出す項目（Google ネイティブ形式）の実バイト数は `export` の応答まで分からず、
/// 一覧の値は本体バイトの量ではない——立てたまま嘘の値を入れると、ドロップ先はその総量で
/// 進捗と空き容量を判断する。
fn make_descriptor(entry: &VirtualEntry) -> FILEDESCRIPTORW {
    let mut fd = FILEDESCRIPTORW::default();
    let mut flags = FD_UNICODE.0 as u32 | FD_ATTRIBUTES.0 as u32;
    if !entry.is_dir {
        flags |= FD_PROGRESSUI.0 as u32;
        if entry.size.is_some() {
            flags |= FD_FILESIZE.0 as u32;
        }
    }
    fd.dwFlags = flags;
    fd.dwFileAttributes = if entry.is_dir {
        FILE_ATTRIBUTE_DIRECTORY.0
    } else {
        FILE_ATTRIBUTE_NORMAL.0
    };
    if let Some(size) = entry.size.filter(|_| !entry.is_dir) {
        fd.nFileSizeHigh = (size >> 32) as u32;
        fd.nFileSizeLow = (size & 0xFFFF_FFFF) as u32;
    }
    // cFileName は 260 要素。末尾 NUL を残すため最大 259 要素まで。packed 構造体のフィールドへ
    // 直接参照を取ると未アライン参照になるため、ローカル配列を組んでから丸ごと代入する。
    let mut name = [0u16; 260];
    for (i, c) in entry.rel_name.encode_utf16().take(259).enumerate() {
        name[i] = c;
    }
    fd.cFileName = name;
    fd
}

/// ドロップ／貼り付けの実効果を決める。`performed` は `CFSTR_PERFORMEDDROPEFFECT` でドロップ先が
/// `SetData` 通知した実結果（権威ある経路）で、**通知されていれば値が `DROPEFFECT_NONE` でも**
/// それを採る。`reported`（`DoDragDrop` の返却効果／`EndOperation` の `dwEffects`）へ落とすのは
/// 通知が一切無かったとき（`None`）だけ。
///
/// 通知された `NONE` は「最適化 move でターゲットが元を削除済み」または「効果なし」を意味するため、
/// ここで `reported` の `MOVE` へフォールバックすると元をもう一度消してデータ損失になる。ローカル
/// パスのドラッグ（[`super::drag_source::should_delete_source`]）と同じ扱い。
fn effective_effect(performed: Option<u32>, reported: u32) -> u32 {
    performed.unwrap_or(reported)
}

/// `TYMED_HGLOBAL` の `FORMATETC`（`DVASPECT_CONTENT` / 全体）を作る。
fn hglobal_format(cf: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// `HGLOBAL` を保持する `STGMEDIUM`（受領側が `ReleaseStgMedium` で解放）を作る。
fn hglobal_medium(h: HGLOBAL) -> STGMEDIUM {
    STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: h },
        pUnkForRelease: ManuallyDrop::new(None),
    }
}

/// `IStream` を保持する `STGMEDIUM`（受領側が `Release` で解放）を作る。
fn istream_medium(stream: IStream) -> STGMEDIUM {
    STGMEDIUM {
        tymed: TYMED_ISTREAM.0 as u32,
        u: STGMEDIUM_0 {
            pstm: ManuallyDrop::new(Some(stream)),
        },
        pUnkForRelease: ManuallyDrop::new(None),
    }
}

/// バイト列を移動可能・ゼロ初期化（`GHND`）の `HGLOBAL` へコピーする。
unsafe fn alloc_hglobal(bytes: &[u8]) -> WinResult<HGLOBAL> {
    let h = unsafe { GlobalAlloc(GHND, bytes.len())? };
    let p = unsafe { GlobalLock(h) } as *mut u8;
    if p.is_null() {
        return Err(E_FAIL.into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
    }
    Ok(h)
}

impl IDataObject_Impl for VirtualFileDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
        let f = unsafe { &*pformatetcin };
        if f.cfFormat == self.cf_filedescriptor && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            // 収集が終わっていなければここで待つ（#1521）。呼び出し元はドロップ先／貼り付け先の
            // スレッドで、NextFiler の UI スレッドではない。
            let collected = self
                .entries
                .wait()
                .ok_or(windows::core::Error::from(E_FAIL))?;
            let bytes = serialize_group_descriptor(&collected.entries);
            let h = unsafe { alloc_hglobal(&bytes)? };
            Ok(hglobal_medium(h))
        } else if f.cfFormat == self.cf_filecontents && f.tymed & TYMED_ISTREAM.0 as u32 != 0 {
            let idx = if f.lindex < 0 {
                0usize
            } else {
                f.lindex as usize
            };
            // 本体要求は記述子の後に来るので通常は待たない（記述子の索引が前提なので、
            // 同じエントリ列を見る必要がある）。
            let collected = self
                .entries
                .wait()
                .ok_or(windows::core::Error::from(E_FAIL))?;
            let entry = collected
                .entries
                .get(idx)
                .ok_or_else(|| windows::core::Error::from(DV_E_FORMATETC))?;
            if entry.is_dir {
                return Err(DV_E_FORMATETC.into());
            }
            // 変換して書き出す項目は `export` を通す（#1874）。**記述子を組んだときの計画を
            // そのまま使う**ので、名乗った名前と中身の形式が食い違わない。応答が名乗った
            // 実バイト数はここで初めて分かるため、`IStream::Stat` にはそれを載せる
            // （記述子の時点では分からなかった値が、本体を渡す段では確定している）。
            let (reader, size) = match &entry.export {
                Some(plan) => self
                    .fs
                    .as_exportable()
                    .ok_or_else(|| windows::core::Error::from(E_FAIL))?
                    .open_export(&entry.path, plan)
                    .map(|(reader, size)| (reader, size.unwrap_or(0)))
                    .map_err(|_| windows::core::Error::from(E_FAIL))?,
                None => (
                    self.fs
                        .open_read(&entry.path)
                        .map_err(|_| windows::core::Error::from(E_FAIL))?,
                    entry.size.unwrap_or(0),
                ),
            };
            let stream: IStream = ReadStream::new(reader, size).into();
            Ok(istream_medium(stream))
        } else if f.cfFormat == self.cf_marker && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            // 自インスタンス識別用に自プロセス ID を載せる（内部ドロップ／内部貼り付け判定用）。
            let pid = unsafe { GetCurrentProcessId() };
            let h = unsafe { alloc_hglobal(&pid.to_ne_bytes())? };
            Ok(hglobal_medium(h))
        } else if let Some(effect) = self.preferred_effect
            && f.cfFormat == self.cf_preferred
            && f.tymed & TYMED_HGLOBAL.0 as u32 != 0
        {
            // クリップボード（#874）の貼り付け側は `dwOKEffects` を見られないため、この形式で
            // コピー／移動を知る。仮想データはコピー固定（`make_virtual_clipboard_data_object`）。
            let h = unsafe { alloc_hglobal(&effect.to_ne_bytes())? };
            Ok(hglobal_medium(h))
        } else {
            Err(DV_E_FORMATETC.into())
        }
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        let f = unsafe { &*pformatetc };
        let descr = f.cfFormat == self.cf_filedescriptor && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        let cont = f.cfFormat == self.cf_filecontents && f.tymed & TYMED_ISTREAM.0 as u32 != 0;
        let marker = f.cfFormat == self.cf_marker && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        let preferred = self.preferred_effect.is_some()
            && f.cfFormat == self.cf_preferred
            && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        if descr || cont || marker || preferred {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        _pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> WinResult<()> {
        let f = unsafe { &*pformatetc };
        // ドロップ先が通知する実効果（move 判定用, Phase 4）だけ拾い、他のヘルパー書き込みは破棄する。
        if f.cfFormat == self.cf_performed {
            let medium = unsafe { &*pmedium };
            if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                let p = unsafe { GlobalLock(medium.u.hGlobal) } as *const u32;
                if !p.is_null() {
                    self.performed_effect.store(unsafe { *p }, Ordering::SeqCst);
                    // 値を先に置いてから通知済みを立てる（読み手が true を見たら値は確定している）。
                    self.performed_notified.store(true, Ordering::SeqCst);
                    unsafe {
                        let _ = GlobalUnlock(medium.u.hGlobal);
                    }
                }
            }
        }
        if frelease.as_bool() {
            unsafe { ReleaseStgMedium(pmedium as *mut STGMEDIUM) };
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> WinResult<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // マーカーも列挙に載せる。クリップボード経由（#874）では受け側が `GetData` を試す前に
        // `IsClipboardFormatAvailable` で自前データかを判定でき、そちらは列挙結果に基づくため。
        let mut fmts = vec![
            hglobal_format(self.cf_filedescriptor),
            FORMATETC {
                cfFormat: self.cf_filecontents,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_ISTREAM.0 as u32,
            },
            hglobal_format(self.cf_marker),
        ];
        if self.preferred_effect.is_some() {
            fmts.push(hglobal_format(self.cf_preferred));
        }
        unsafe { SHCreateStdEnumFmtEtc(&fmts) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<IAdviseSink>,
    ) -> WinResult<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> WinResult<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDataObjectAsyncCapability_Impl for VirtualFileDataObject_Impl {
    fn SetAsyncMode(&self, fdoopasync: BOOL) -> WinResult<()> {
        self.async_mode
            .store(fdoopasync.as_bool(), Ordering::SeqCst);
        Ok(())
    }

    fn GetAsyncMode(&self) -> WinResult<BOOL> {
        Ok(self.async_mode.load(Ordering::SeqCst).into())
    }

    fn StartOperation(
        &self,
        _pbcreserved: Ref<windows::Win32::System::Com::IBindCtx>,
    ) -> WinResult<()> {
        self.in_operation.store(true, Ordering::SeqCst);
        // 非同期転送が採用された印。run_virtual_file_drag が DoDragDrop 復帰後に参照し、
        // 元削除を EndOperation 側へ委ねる（即時削除しない）。
        self.async_started.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn InOperation(&self) -> WinResult<BOOL> {
        Ok(self.in_operation.load(Ordering::SeqCst).into())
    }

    fn EndOperation(
        &self,
        hresult: HRESULT,
        _pbcreserved: Ref<windows::Win32::System::Com::IBindCtx>,
        dweffects: u32,
    ) -> WinResult<()> {
        self.in_operation.store(false, Ordering::SeqCst);
        // 転送完了後（本体読み取りが終わってから）に外部 move の元削除を投函する。実効果は
        // performed（権威ある通知）を最優先し、通知が無いときだけ EndOperation の dwEffects を使う。
        if hresult.is_ok() {
            let performed = self.performed_notified.load(Ordering::SeqCst);
            let performed = performed.then(|| self.performed_effect.load(Ordering::SeqCst));
            self.post_move_delete_if_needed(effective_effect(performed, dweffects));
        }
        Ok(())
    }
}

/// 仮想ドラッグの `dwOKEffects`（[`run_virtual_file_drag`] の doc を参照）。move は書き込み可能な
/// ソースだけ、link は常に。規則はローカルのドラッグと 1 本（[`file_drag_ok_effects`]、#2447）。
///
/// [`file_drag_ok_effects`]: super::drag_source::file_drag_ok_effects
fn ok_effects(allow_move: bool) -> DROPEFFECT {
    super::drag_source::file_drag_ok_effects(allow_move)
}

/// 非ローカルソース（クラウド／アーカイブ）の選択エントリで `DoDragDrop` を起動する（モーダル）。
///
/// `dwOKEffects` に move を含めるのは書き込み可能なソース（クラウド）だけ。これは内部ドロップ
/// （`handle_internal_drop`）のクロス FS move を成立させ（OLE はターゲット効果を `dwOKEffects` で
/// マスクするため COPY だけだと move が NONE になる）、かつ外部 move 後の元削除を可能にするため。
/// 読み取り専用ソース（アーカイブ）は COPY に留める。
///
/// **link は常に含める**（#1770）。ツリーのタグノードへのドロップは `DROPEFFECT_LINK` で
/// 答える（コピーでも移動でもないタグの付与）ので、ここに無いと OLE が NONE へマスクして
/// **クラウド / アーカイブの項目だけタグノードで禁止カーソルになる**（実機で踏んだ。ローカルの
/// `CF_HDROP` ドラッグは `drag_source.rs` が元から link を含めている）。link は元削除の判定
/// （`sync_fallback_delete_targets` / `post_move_delete_if_needed`）で move に数えないので、
/// 外部のドロップ先が link を選んでも出所は消えない。
///
/// `main_hwnd` は `WindowState` を持つメインウィンドウ（非同期転送完了時の元削除要求の投函先）。
/// `move_sources` は外部 move 完了時に削除する top-level（path, 表示名）。
///
/// `entries` は**収集中でもよい**（#1521）。`DoDragDrop` は待たずに始まり、記述子が要求された
/// 時点でドロップ先のスレッドが待ち合わせる。空判定（早期 return）は上位項目の件数で行うので、
/// ここも収集の完了を待たない。ドロップまで至らなかった場合は復帰時に収集を打ち切る。
///
/// 戻り値は [`VirtualDragOutcome`]。`delete_targets` は「**同期フォールバック**で呼び出し側が即時に
/// 削除すべき top-level」で、空なら削除しない。`transferred` はドラッグが何かを運んだか（判定は
/// [`virtual_drag_transferred`]。呼び出し側がマークの控えを残すか取り消すかに使う, #2463）。
/// 非同期転送が採用された（`StartOperation` が呼ばれた）場合は元削除を `EndOperation` に委ねるため
/// 常に空。ドロップ先が非同期を採らず同期ドロップになった場合のみ、`DoDragDrop` 復帰時点で転送は
/// 完了済みなので、書き込み可能ソース・MOVE のときに対象を返す。内部ドロップは
/// `ExternalDropTarget` が受理したら `COPY`（タグ付与は `LINK`）、しなければ `NONE` を返し、
/// どちらでも performed を設定しない（`handle_internal_drop` が move 時に元削除済み）ため空。
///
/// **bool ではなく対象そのものを返す**のは、配下のリンクを省略した top-level を削除対象から外す
/// 必要があるため（#1535）。bool だと呼び出し側が「全 top-level」を復元してしまい、非同期経路だけ
/// 直しても同期フォールバックに同じ穴が残る。判定は [`deletable_move_sources`] に集約している。
/// エントリが空なら `DoDragDrop` へ入らず `transferred` は偽。
pub fn run_virtual_file_drag(
    main_hwnd: HWND,
    fs: Arc<dyn FileSystem>,
    entries: Arc<EntrySet>,
    move_sources: Vec<(PathBuf, String)>,
    right: bool,
) -> VirtualDragOutcome {
    if entries.is_empty() {
        return VirtualDragOutcome {
            delete_targets: Vec::new(),
            transferred: false,
        };
    }
    let allow_move = fs.as_writable().is_some();
    // 効果は `dwOKEffects` で伝わるため `CFSTR_PREFERREDDROPEFFECT` は供給しない（None）。
    let pending = entries.clone();
    let sources = move_sources.clone();
    let obj = VirtualFileDataObject::new(fs, entries, move_sources, main_hwnd, allow_move, None);
    let performed = obj.performed_effect.clone();
    let performed_notified = obj.performed_notified.clone();
    let async_started = obj.async_started.clone();
    let data: IDataObject = obj.into();
    let source = crate::presentation::itemviews::drag_source::make_drop_source(right);

    let mut effect = DROPEFFECT_NONE;
    let _ = unsafe { DoDragDrop(&data, &source, ok_effects(allow_move), &mut effect) };

    let started_async = async_started.load(Ordering::SeqCst);
    let performed = performed_notified
        .load(Ordering::SeqCst)
        .then(|| performed.load(Ordering::SeqCst));
    let transferred = virtual_drag_transferred(started_async, effect.0, performed);

    // 非同期転送が採用されたら元削除は EndOperation が遅延実行する（転送中の読み取りと衝突させない）。
    if started_async {
        return VirtualDragOutcome {
            delete_targets: Vec::new(),
            transferred,
        };
    }

    // 非同期転送に入っていないなら、この時点で記述子はもう要求されない（同期ドロップなら
    // `DoDragDrop` の復帰時点で読み終わっている）。走ったままの収集があれば打ち切る（#1521）。
    // ドロップされずに終わったドラッグ——内部ペインへのドロップを含む——がここに来る。
    pending.cancel();

    // 同期フォールバック: DoDragDrop 復帰時点で転送は完了済み。performed（権威ある通知）を最優先し、
    // 通知が無いときだけ DoDragDrop の返却効果にフォールバックして move 判定する。
    let effective = effective_effect(performed, effect.0);
    VirtualDragOutcome {
        delete_targets: sync_fallback_delete_targets(allow_move, effective, &pending, &sources),
        transferred,
    }
}

/// [`run_virtual_file_drag`] の結果。
pub struct VirtualDragOutcome {
    /// 同期フォールバックで呼び出し側が即時に削除すべき top-level（空なら削除しない）。
    pub delete_targets: Vec<(PathBuf, String)>,
    /// ドラッグが何かを運んだか（[`virtual_drag_transferred`]）。
    pub transferred: bool,
}

/// 仮想ドラッグが何かを運んだか（#2463）。非同期転送が採用された（`StartOperation` が呼ばれた）なら
/// 運んでいる。同期経路は [`drag_transferred`](super::drag_source::drag_transferred) と同じ規則。
fn virtual_drag_transferred(async_started: bool, returned: u32, performed: Option<u32>) -> bool {
    async_started
        || super::drag_source::drag_transferred(DROPEFFECT(returned), performed.map(DROPEFFECT))
}

/// 非ローカルソース（クラウド／アーカイブ）の選択エントリを、クリップボードへ載せられる
/// `IDataObject` にする（#874）。中身は D&D（[`run_virtual_file_drag`]）と同じ遅延レンダリングで、
/// 貼り付け側が `CFSTR_FILECONTENTS` を要求した瞬間に [`FileSystem::open_read`] が走る。
///
/// 効果は `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_COPY` 固定。move（カット）を扱わないのは、
/// 遅延レンダリングでは「いつ・何回貼り付けられるか」が確定せず、元削除の契機を定義できない
/// ため（Issue #874 の方針）。`allow_move = false` なので `EndOperation` からの元削除要求も出ない。
pub fn make_virtual_clipboard_data_object(
    fs: Arc<dyn FileSystem>,
    entries: Arc<EntrySet>,
) -> IDataObject {
    VirtualFileDataObject::new(
        fs,
        entries,
        // 元削除はしない（コピー固定）ため、削除対象も投函先ウィンドウも持たない。
        Vec::new(),
        HWND::default(),
        false,
        Some(DROPEFFECT_COPY),
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::main_window::app_message::{
        AppMessage, WM_APP_DISPATCH, from_lparam,
    };
    use crate::tests::mocks::MockFileSystem;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{DATADIR_SET, IBindCtx};
    use windows::Win32::System::Ole::DROPEFFECT_LINK;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW,
        RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
    };
    use windows::core::Interface;

    fn file_entry(name: &str, size: u64) -> VirtualEntry {
        VirtualEntry {
            path: PathBuf::from(name),
            rel_name: name.to_string(),
            size: Some(size),
            is_dir: false,
            export: None,
        }
    }

    #[test]
    fn group_descriptor_layout_matches_count_and_size() {
        let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
        let entries = vec![file_entry("a.txt", 10), file_entry("b.bin", 0x1_0000_0002)];
        let buf = serialize_group_descriptor(&entries);

        // 先頭 4 バイトは cItems、続いて FILEDESCRIPTORW が連続する。
        assert_eq!(buf.len(), 4 + 2 * fd_size);
        assert_eq!(u32::from_le_bytes(buf[..4].try_into().unwrap()), 2);
    }

    #[test]
    fn descriptor_encodes_size_and_name() {
        let entry = file_entry("hello.txt", 0x1_0000_0005);
        let fd = make_descriptor(&entry);
        let high = fd.nFileSizeHigh;
        let low = fd.nFileSizeLow;
        assert_eq!(high, 1);
        assert_eq!(low, 5);
        let name: String = {
            // packed フィールドへの参照を避けるため配列を丸ごとコピーしてから走査する。
            let chars = fd.cFileName;
            let end = chars.iter().position(|&c| c == 0).unwrap_or(260);
            String::from_utf16_lossy(&chars[..end])
        };
        assert_eq!(name, "hello.txt");
    }

    /// テスト用のデータオブジェクトを作る（中身は引かないので FS は空モックでよい）。
    fn clipboard_object() -> IDataObject {
        make_virtual_clipboard_data_object(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(vec![file_entry("a.txt", 3)]),
        )
    }

    /// `TYMED_HGLOBAL` の形式を `data` から引いて `DWORD` として読む。
    fn read_dword_format(data: &IDataObject, cf: u16) -> Option<u32> {
        let fmt = hglobal_format(cf);
        unsafe {
            let mut medium = data.GetData(&fmt).ok()?;
            let p = GlobalLock(medium.u.hGlobal) as *const u32;
            let value = if p.is_null() {
                None
            } else {
                let v = *p;
                let _ = GlobalUnlock(medium.u.hGlobal);
                Some(v)
            };
            ReleaseStgMedium(&mut medium);
            value
        }
    }

    #[test]
    fn clipboard_object_advertises_copy_as_preferred_effect() {
        // クリップボードの貼り付け側は `dwOKEffects` を見られないため、この形式が唯一の手がかり。
        // 仮想データはコピー固定（カットは扱わない）。
        let data = clipboard_object();
        let cf = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) } as u16;
        assert_eq!(unsafe { data.QueryGetData(&hglobal_format(cf)) }, S_OK);
        assert_eq!(read_dword_format(&data, cf), Some(DROPEFFECT_COPY.0));
    }

    #[test]
    fn drag_object_does_not_advertise_preferred_effect() {
        // D&D は効果を `DoDragDrop` の `dwOKEffects` で伝えるため、この形式は供給しない
        // （供給するとドロップ先が修飾キーより優先して読み、Ctrl / Shift が効かなくなり得る）。
        let data: IDataObject = VirtualFileDataObject::new(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(vec![file_entry("a.txt", 3)]),
            Vec::new(),
            HWND::default(),
            false,
            None,
        )
        .into();
        let cf = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) } as u16;
        assert_eq!(unsafe { data.QueryGetData(&hglobal_format(cf)) }, S_FALSE);
        assert_eq!(read_dword_format(&data, cf), None);
    }

    #[test]
    fn clipboard_object_is_recognized_as_own_virtual_source() {
        // 自インスタンス由来と分かるからこそ、貼り付け側は遅延レンダリングを経由せず
        // 記録済みソースからのクロス FS 転送へ合流できる（#874）。
        assert!(is_own_virtual_source(&clipboard_object()));
    }

    #[test]
    fn directory_descriptor_has_directory_attribute() {
        let entry = VirtualEntry {
            path: PathBuf::from("dir"),
            rel_name: "dir".to_string(),
            size: Some(0),
            is_dir: true,
            export: None,
        };
        let fd = make_descriptor(&entry);
        let attrs = fd.dwFileAttributes;
        assert_eq!(attrs, FILE_ATTRIBUTE_DIRECTORY.0);
    }

    // ===================== エントリ列の遅延解決（#1521） =====================

    fn dir_source(path: &str, rel_name: &str) -> collect::SourceItem {
        collect::SourceItem {
            path: PathBuf::from(path),
            rel_dir: String::new(),
            name: rel_name.to_string(),
            size: 0,
            file_type: crate::domain::FileType::Directory,
            subkind: None,
        }
    }

    /// 直下に `f.txt` を 1 件だけ持つフォルダー `gdrive://d` の FS。
    fn fs_with_one_child() -> Arc<MockFileSystem> {
        let fs = MockFileSystem::new(vec!["gdrive://d"]);
        fs.set_directory_listing(
            PathBuf::from("gdrive://d"),
            vec![crate::domain::FileItem::new(
                "f.txt".to_string(),
                PathBuf::from("gdrive://d/f.txt"),
                crate::domain::FileType::File,
                7,
                None,
                0,
            )],
        );
        Arc::new(fs)
    }

    /// `CFSTR_FILEDESCRIPTORW` を引いて記述子の件数（先頭 4 バイトの `cItems`）を返す。
    fn descriptor_count(data: &IDataObject) -> WinResult<u32> {
        let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
        let mut medium = unsafe { data.GetData(&hglobal_format(cf)) }?;
        unsafe {
            let p = GlobalLock(medium.u.hGlobal) as *const u32;
            let count = if p.is_null() { 0 } else { *p };
            let _ = GlobalUnlock(medium.u.hGlobal);
            ReleaseStgMedium(&mut medium);
            Ok(count)
        }
    }

    /// 収集を待たずに作ったデータオブジェクトからでも、記述子には**平坦化済みの全件**
    /// （フォルダー記述子＋配下）が出てくる。
    ///
    /// 「まだ終わっていない収集を待つ」こと自体は
    /// [`collect`] 側（`spawn_returns_before_the_slow_listing_finishes` /
    /// `cancel_while_pending_releases_waiters`）が遅い FS で固定している。ここで見るのは
    /// データオブジェクトが収集結果を正しく引き当てることまで。
    #[test]
    fn descriptor_is_served_from_a_background_collection() {
        let fs = fs_with_one_child();
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://d", "d")], None);
        let data = VirtualFileDataObject::new(
            fs,
            set,
            Vec::new(),
            HWND::default(),
            false,
            Some(DROPEFFECT_COPY),
        );
        let data: IDataObject = data.into();
        assert_eq!(descriptor_count(&data).expect("descriptor"), 2);
    }

    /// 収集が失敗したら記述子は供給しない（`DV_E_FORMATETC`＝形式が無い、ではなく転送エラー）。
    /// 同期実装ではドラッグ開始そのものを取りやめていた分岐に対応する。
    #[test]
    fn descriptor_fails_when_the_collection_failed() {
        // 実在しないフォルダー＝列挙が `PathNotFound` で落ちる。
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://missing", "d")], None);
        let data: IDataObject =
            VirtualFileDataObject::new(fs, set, Vec::new(), HWND::default(), false, None).into();
        assert_eq!(
            descriptor_count(&data)
                .expect_err("collection failed")
                .code(),
            E_FAIL
        );
    }

    /// データオブジェクトを手放したら収集は打ち切られる（ドロップされずに終わったドラッグ、
    /// 別のデータで置き換えられたクリップボード）。
    #[test]
    fn dropping_the_data_object_cancels_the_collection() {
        let fs = fs_with_one_child();
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://d", "d")], None);
        let obj =
            VirtualFileDataObject::new(fs, set.clone(), Vec::new(), HWND::default(), false, None);
        assert!(!set.is_cancelled());
        drop(obj);
        assert!(
            set.is_cancelled(),
            "手放したら走り続けない（打ち切りを要求する）"
        );
    }

    // ===================== 記述子（FILEGROUPDESCRIPTORW） =====================

    /// `FILEDESCRIPTORW::cFileName`（NUL 終端まで）を文字列にする。
    fn descriptor_name(fd: &FILEDESCRIPTORW) -> String {
        let chars = fd.cFileName;
        let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
        String::from_utf16_lossy(&chars[..end])
    }

    #[test]
    fn descriptor_keeps_relative_path_and_unicode() {
        // Phase 3 のフォルダー配下は `"dir/sub/file"` の相対名で渡る（区切りは維持する）。
        let entry = VirtualEntry {
            path: PathBuf::from("gdrive://abc"),
            rel_name: "フォルダー/サブ/ファイル 🐈.txt".to_string(),
            size: Some(1),
            is_dir: false,
            export: None,
        };
        assert_eq!(
            descriptor_name(&make_descriptor(&entry)),
            "フォルダー/サブ/ファイル 🐈.txt"
        );
    }

    #[test]
    fn descriptor_name_is_truncated_leaving_a_terminator() {
        // `cFileName` は 260 要素。259 要素まで詰めて末尾 NUL を必ず残す（残さないと受け側が
        // 隣のフィールドまで読む）。
        let long = "a".repeat(400);
        let entry = VirtualEntry {
            path: PathBuf::from("x"),
            rel_name: long,
            size: Some(0),
            is_dir: false,
            export: None,
        };
        let fd = make_descriptor(&entry);
        assert_eq!(descriptor_name(&fd).chars().count(), 259);
        let chars = fd.cFileName;
        assert_eq!(chars[259], 0);
    }

    #[test]
    fn file_descriptor_flags_include_size_and_progress() {
        // サイズを広告しないとドロップ先が進捗を出せない。ディレクトリはサイズを持たない。
        let file = make_descriptor(&file_entry("a.txt", 7));
        let flags = file.dwFlags;
        assert_ne!(flags & FD_FILESIZE.0 as u32, 0);
        assert_ne!(flags & FD_PROGRESSUI.0 as u32, 0);
        assert_ne!(flags & FD_UNICODE.0 as u32, 0);

        let dir = make_descriptor(&VirtualEntry {
            path: PathBuf::from("d"),
            rel_name: "d".into(),
            size: Some(0),
            is_dir: true,
            export: None,
        });
        let dir_flags = dir.dwFlags;
        assert_eq!(dir_flags & FD_FILESIZE.0 as u32, 0);
    }

    /// **サイズを知らないファイルは `FD_FILESIZE` を立てない**（#1874）。
    ///
    /// 変換して書き出す項目（Google ネイティブ形式）の実バイト数は `export` の応答まで
    /// 分からない。`0` を名乗ると「空のファイル」という確かな答えになってしまい、ドロップ先は
    /// その総量で進捗と空き容量を判断する。フラグを下ろすのが「書いていない」の言い方。
    ///
    /// **`0` バイトのファイルとは区別する。** 下の腕でフラグが立つことまで見ないと、
    /// 「常に立てない」実装が緑になる。
    #[test]
    fn descriptor_omits_the_size_when_it_is_unknown() {
        let unknown = make_descriptor(&VirtualEntry {
            path: PathBuf::from("gdrive://DOC"),
            rel_name: "メモ.docx".into(),
            size: None,
            is_dir: false,
            export: None,
        });
        // packed 構造体のフィールドへ参照を取ると未アライン参照になるので、先に写す。
        let unknown_flags = unknown.dwFlags;
        let (low, high) = (unknown.nFileSizeLow, unknown.nFileSizeHigh);
        assert_eq!(
            unknown_flags & FD_FILESIZE.0 as u32,
            0,
            "分からない総量を名乗らないこと"
        );
        assert_eq!((low, high), (0, 0));
        assert_ne!(
            unknown_flags & FD_PROGRESSUI.0 as u32,
            0,
            "総量が不明でも進捗 UI は要求する"
        );

        let empty_flags = make_descriptor(&file_entry("empty.txt", 0)).dwFlags;
        assert_ne!(
            empty_flags & FD_FILESIZE.0 as u32,
            0,
            "0 バイトは「確かな答え」なので名乗ること"
        );
    }

    #[test]
    fn group_descriptor_of_no_entries_has_zero_count() {
        let buf = serialize_group_descriptor(&[]);
        assert_eq!(buf.len(), 4);
        assert_eq!(u32::from_le_bytes(buf[..4].try_into().unwrap()), 0);
    }

    #[test]
    fn empty_entries_do_not_start_a_drag() {
        // エントリなしでは `DoDragDrop`（モーダル）へ入らずに抜ける。元削除も当然しない。
        assert!(
            run_virtual_file_drag(
                HWND::default(),
                Arc::new(MockFileSystem::new(vec![])),
                EntrySet::ready(Vec::new()),
                vec![(PathBuf::from("gdrive://a"), "a.txt".to_string())],
                false
            )
            .delete_targets
            .is_empty()
        );
    }

    /// 非同期転送の採用は転送あり（#2463）。**落ちる条件**: `async_started` を見ない（非同期で運んだ
    /// のに返却 NONE のまま控えを取り消す）、同期の受理を数えない。
    #[test]
    fn async_operation_counts_as_a_transfer() {
        assert!(virtual_drag_transferred(true, 0, None));
        assert!(!virtual_drag_transferred(false, 0, None));
        assert!(virtual_drag_transferred(false, DROPEFFECT_COPY.0, None));
    }

    // ===================== 実効果の判定 =====================

    #[test]
    fn performed_effect_wins_over_reported() {
        // ドロップ先が `SetData` で通知した実結果が権威。
        assert_eq!(
            effective_effect(Some(DROPEFFECT_COPY.0), DROPEFFECT_MOVE.0),
            DROPEFFECT_COPY.0
        );
        assert_eq!(
            effective_effect(Some(DROPEFFECT_MOVE.0), DROPEFFECT_COPY.0),
            DROPEFFECT_MOVE.0
        );
    }

    #[test]
    fn notified_none_does_not_fall_back_to_reported() {
        // 通知された `NONE`（最適化 move でターゲットが元を削除済み／効果なし）を「通知なし」と
        // 取り違えて `reported` の MOVE へ落とすと、元をもう一度消してデータ損失になる。
        assert_eq!(
            effective_effect(Some(DROPEFFECT_NONE.0), DROPEFFECT_MOVE.0),
            DROPEFFECT_NONE.0
        );
    }

    #[test]
    fn reported_effect_is_used_without_performed() {
        // 通知が一切無い（`None`）ときだけ返却効果へフォールバックする。
        assert_eq!(effective_effect(None, DROPEFFECT_MOVE.0), DROPEFFECT_MOVE.0);
        assert_eq!(effective_effect(None, DROPEFFECT_NONE.0), DROPEFFECT_NONE.0);
    }

    // ===================== ReadStream（遅延レンダリングの本体供給） =====================

    fn read_stream(data: &[u8]) -> IStream {
        ReadStream::new(
            Box::new(std::io::Cursor::new(data.to_vec())),
            data.len() as u64,
        )
        .into()
    }

    /// `IStream::Read` を 1 回呼び、読めたバイトを返す。
    fn read_once(stream: &IStream, want: usize) -> (HRESULT, Vec<u8>) {
        let mut buf = vec![0u8; want];
        let mut got = 0u32;
        let hr = unsafe {
            stream.Read(
                buf.as_mut_ptr().cast::<c_void>(),
                want as u32,
                Some(&mut got),
            )
        };
        buf.truncate(got as usize);
        (hr, buf)
    }

    #[test]
    fn read_stream_delivers_all_bytes_in_chunks() {
        let stream = read_stream(b"abcdefghij");
        let (hr, first) = read_once(&stream, 4);
        assert_eq!(hr, S_OK);
        assert_eq!(first, b"abcd");
        let (hr, rest) = read_once(&stream, 64);
        assert_eq!(hr, S_OK);
        assert_eq!(rest, b"efghij");
    }

    #[test]
    fn read_stream_reports_eof_as_zero_bytes() {
        // EOF はエラーではなく「0 バイト読めた」。E_FAIL を返すとドロップ先が転送失敗と見なす。
        let stream = read_stream(b"ab");
        let _ = read_once(&stream, 2);
        let (hr, got) = read_once(&stream, 2);
        assert_eq!(hr, S_OK);
        assert!(got.is_empty());
    }

    #[test]
    fn read_stream_rejects_null_buffer() {
        let stream = read_stream(b"ab");
        let mut got = 0u32;
        let hr = unsafe { stream.Read(std::ptr::null_mut(), 2, Some(&mut got)) };
        assert_eq!(hr, E_FAIL);
    }

    #[test]
    fn read_stream_is_read_only() {
        let stream = read_stream(b"ab");
        let hr = unsafe { stream.Write(b"x".as_ptr().cast::<c_void>(), 1, None) };
        assert_eq!(hr, STG_E_ACCESSDENIED);
        assert!(unsafe { stream.SetSize(4) }.is_err());
    }

    #[test]
    fn read_stream_seek_skips_forward() {
        let stream = read_stream(b"abcdefghij");
        let mut pos = 0u64;
        unsafe { stream.Seek(3, STREAM_SEEK_CUR, Some(&mut pos)) }.expect("seek");
        assert_eq!(pos, 3);
        let (_, got) = read_once(&stream, 2);
        assert_eq!(got, b"de");
    }

    #[test]
    fn read_stream_seek_to_end_consumes_everything() {
        let stream = read_stream(b"abcdefghij");
        let mut pos = 0u64;
        unsafe { stream.Seek(0, STREAM_SEEK_END, Some(&mut pos)) }.expect("seek");
        assert_eq!(pos, 10);
        let (_, got) = read_once(&stream, 4);
        assert!(got.is_empty());
    }

    #[test]
    fn read_stream_rejects_rewind() {
        // 前方読み取り専用（元は `open_read` の逐次ストリーム）。巻き戻しを黙って無視すると
        // ドロップ先が同じ範囲を二重に書く。
        let stream = read_stream(b"abcdefghij");
        let _ = read_once(&stream, 5);
        let err = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.expect_err("rewind");
        assert_eq!(err.code(), STG_E_INVALIDFUNCTION);
        let err = unsafe { stream.Seek(-1, STREAM_SEEK_CUR, None) }.expect_err("rewind");
        assert_eq!(err.code(), STG_E_INVALIDFUNCTION);
    }

    #[test]
    fn read_stream_rejects_unknown_seek_origin() {
        let stream = read_stream(b"ab");
        let err = unsafe { stream.Seek(0, STREAM_SEEK(99), None) }.expect_err("origin");
        assert_eq!(err.code(), STG_E_INVALIDFUNCTION);
    }

    #[test]
    fn read_stream_stat_reports_declared_size() {
        // ドロップ先はここで見たサイズで進捗と割り当てを決める。
        let stream = read_stream(b"abcde");
        let mut stat = STATSTG::default();
        unsafe { stream.Stat(&mut stat, STATFLAG(0)) }.expect("stat");
        assert_eq!(stat.cbSize, 5);
        assert_eq!(stat.r#type, STGTY_STREAM.0 as u32);
    }

    #[test]
    fn read_stream_clone_and_locking_are_unsupported() {
        let stream = read_stream(b"ab");
        assert_eq!(
            unsafe { stream.Clone() }.expect_err("clone").code(),
            E_NOTIMPL
        );
        assert_eq!(
            unsafe { stream.LockRegion(0, 1, LOCKTYPE(1)) }
                .expect_err("lock")
                .code(),
            STG_E_INVALIDFUNCTION
        );
        assert_eq!(
            unsafe { stream.UnlockRegion(0, 1, 1) }
                .expect_err("unlock")
                .code(),
            STG_E_INVALIDFUNCTION
        );
        // Commit / Revert は読み取り専用でも成功扱い（ドロップ先が締めのつもりで呼ぶ）。
        unsafe { stream.Commit(STGC(0)) }.expect("commit");
        unsafe { stream.Revert() }.expect("revert");
    }

    #[test]
    fn read_stream_copy_to_transfers_bytes() {
        let stream = read_stream(b"abcdefghij");
        let dest = unsafe { CreateStreamOnHGlobal(HGLOBAL(std::ptr::null_mut()), true) }
            .expect("dest stream");
        let mut read = 0u64;
        let mut written = 0u64;
        unsafe { stream.CopyTo(&dest, 6, Some(&mut read), Some(&mut written)) }.expect("copy");
        assert_eq!(read, 6);
        assert_eq!(written, 6);

        unsafe { dest.Seek(0, STREAM_SEEK_SET, None) }.expect("rewind dest");
        let (_, got) = read_once(&dest, 16);
        assert_eq!(got, b"abcdef");
        // コピー分だけ進み、残りは元のストリームから続けて読める。
        let (_, rest) = read_once(&stream, 16);
        assert_eq!(rest, b"ghij");
    }

    // ===================== IDataObject（形式の供給） =====================

    /// 指定ファイルの中身を返す `MockFileSystem`。
    fn fs_with(files: &[(&str, &[u8])]) -> Arc<MockFileSystem> {
        let fs = MockFileSystem::new(files.iter().map(|(name, _)| *name).collect());
        for (name, data) in files {
            fs.set_read_data(PathBuf::from(name), data.to_vec());
        }
        Arc::new(fs)
    }

    fn drag_object(fs: Arc<dyn FileSystem>, entries: Vec<VirtualEntry>) -> IDataObject {
        VirtualFileDataObject::new(
            fs,
            EntrySet::ready(entries),
            Vec::new(),
            HWND::default(),
            false,
            None,
        )
        .into()
    }

    fn contents_format(index: i32) -> FORMATETC {
        FORMATETC {
            cfFormat: unsafe { RegisterClipboardFormatW(CFSTR_FILECONTENTS) } as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: index,
            tymed: TYMED_ISTREAM.0 as u32,
        }
    }

    /// `CFSTR_FILECONTENTS` を引いて `IStream` を取り出す。
    fn file_contents(data: &IDataObject, index: i32) -> WinResult<IStream> {
        unsafe {
            let mut medium = data.GetData(&contents_format(index))?;
            assert_eq!(medium.tymed, TYMED_ISTREAM.0 as u32);
            let stream = (*medium.u.pstm).clone();
            ReleaseStgMedium(&mut medium);
            stream.ok_or_else(|| windows::core::Error::from(E_FAIL))
        }
    }

    #[test]
    fn file_contents_streams_bytes_from_the_file_system() {
        // 遅延レンダリングの本体: ドロップ先が要求した瞬間に `open_read` が走る。
        let fs = fs_with(&[("gdrive://a", b"hello virtual world")]);
        let data = drag_object(fs.clone(), vec![file_entry("gdrive://a", 19)]);
        assert!(fs.get_calls().is_empty(), "要求前に読んではいけない");

        let stream = file_contents(&data, 0).expect("stream");
        let (_, got) = read_once(&stream, 64);
        assert_eq!(got, b"hello virtual world");
    }

    #[test]
    fn file_contents_selects_entry_by_lindex() {
        let fs = fs_with(&[("gdrive://a", b"first"), ("gdrive://b", b"second")]);
        let data = drag_object(
            fs,
            vec![file_entry("gdrive://a", 5), file_entry("gdrive://b", 6)],
        );
        let (_, first) = read_once(&file_contents(&data, 0).expect("0"), 16);
        let (_, second) = read_once(&file_contents(&data, 1).expect("1"), 16);
        assert_eq!(first, b"first");
        assert_eq!(second, b"second");
    }

    #[test]
    fn negative_lindex_falls_back_to_the_first_entry() {
        // 単一ファイルのとき `lindex = -1` で引くドロップ先がある。
        let fs = fs_with(&[("gdrive://a", b"only")]);
        let data = drag_object(fs, vec![file_entry("gdrive://a", 4)]);
        let (_, got) = read_once(&file_contents(&data, -1).expect("stream"), 16);
        assert_eq!(got, b"only");
    }

    #[test]
    fn file_contents_out_of_range_is_rejected() {
        let fs = fs_with(&[("gdrive://a", b"x")]);
        let data = drag_object(fs, vec![file_entry("gdrive://a", 1)]);
        assert_eq!(
            file_contents(&data, 5).expect_err("range").code(),
            DV_E_FORMATETC
        );
    }

    #[test]
    fn directory_entry_supplies_no_contents() {
        // ディレクトリは記述子だけ渡し、本体はドロップ先が配下エントリで作る。
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![VirtualEntry {
                path: PathBuf::from("gdrive://d"),
                rel_name: "d".into(),
                size: Some(0),
                is_dir: true,
                export: None,
            }],
        );
        assert_eq!(
            file_contents(&data, 0).expect_err("dir").code(),
            DV_E_FORMATETC
        );
    }

    #[test]
    fn open_read_failure_becomes_e_fail() {
        // ダウンロード失敗は `DV_E_FORMATETC`（形式が無い）ではなく転送エラーとして返す。
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec!["gdrive://a"])),
            vec![file_entry("gdrive://a", 1)],
        );
        assert_eq!(file_contents(&data, 0).expect_err("io").code(), E_FAIL);
    }

    #[test]
    fn file_descriptor_is_served_as_hglobal() {
        let fs = fs_with(&[("gdrive://a", b"x")]);
        let data = drag_object(
            fs,
            vec![file_entry("gdrive://a", 1), file_entry("gdrive://b", 2)],
        );
        let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
        unsafe {
            let mut medium = data.GetData(&hglobal_format(cf)).expect("descriptor");
            assert_eq!(medium.tymed, TYMED_HGLOBAL.0 as u32);
            let p = GlobalLock(medium.u.hGlobal) as *const u8;
            assert!(!p.is_null());
            let count = std::ptr::read_unaligned(p as *const u32);
            let _ = GlobalUnlock(medium.u.hGlobal);
            ReleaseStgMedium(&mut medium);
            assert_eq!(count, 2);
        }
    }

    #[test]
    fn unknown_format_is_rejected() {
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![file_entry("a", 1)],
        );
        let cf = unsafe { RegisterClipboardFormatW(w!("NextFilerNoSuchFormat")) } as u16;
        let fmt = hglobal_format(cf);
        assert_eq!(unsafe { data.QueryGetData(&fmt) }, S_FALSE);
        // `STGMEDIUM` は Debug を持たないため、成功側を捨ててからエラーを取り出す。
        let err = unsafe { data.GetData(&fmt) }
            .map(|_| ())
            .expect_err("unknown");
        assert_eq!(err.code(), DV_E_FORMATETC);
    }

    #[test]
    fn tymed_must_match_the_format() {
        // 記述子は HGLOBAL、本体は ISTREAM。`tymed` が噛み合わなければ供給しない。
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![file_entry("a", 1)],
        );
        let descriptor_cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
        let wrong = FORMATETC {
            tymed: TYMED_ISTREAM.0 as u32,
            ..hglobal_format(descriptor_cf)
        };
        assert_eq!(unsafe { data.QueryGetData(&wrong) }, S_FALSE);

        let contents_as_hglobal = FORMATETC {
            tymed: TYMED_HGLOBAL.0 as u32,
            ..contents_format(0)
        };
        assert_eq!(unsafe { data.QueryGetData(&contents_as_hglobal) }, S_FALSE);
    }

    /// `EnumFormatEtc(DATADIR_GET)` の列挙結果を集める。
    fn enumerated_formats(data: &IDataObject) -> Vec<FORMATETC> {
        let e = unsafe { data.EnumFormatEtc(DATADIR_GET.0 as u32) }.expect("enum");
        let mut out = Vec::new();
        loop {
            let mut one = [FORMATETC::default()];
            let mut fetched = 0u32;
            let hr = unsafe { e.Next(&mut one, Some(&mut fetched)) };
            if hr.is_err() || fetched == 0 {
                break;
            }
            out.push(one[0]);
        }
        out
    }

    #[test]
    fn enum_format_etc_lists_get_formats_only() {
        let drag = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![file_entry("a", 1)],
        );
        // D&D は記述子・本体・自インスタンスのマーカーの 3 形式。
        assert_eq!(enumerated_formats(&drag).len(), 3);
        // クリップボード（#874）は `CFSTR_PREFERREDDROPEFFECT` が加わって 4 形式。
        assert_eq!(enumerated_formats(&clipboard_object()).len(), 4);
        // 書き込み方向は扱わない。
        assert_eq!(
            unsafe { drag.EnumFormatEtc(DATADIR_SET.0 as u32) }
                .expect_err("set")
                .code(),
            E_NOTIMPL
        );
    }

    // ===================== SetData / 非同期転送 =====================

    fn move_object(main_hwnd: HWND, allow_move: bool) -> VirtualFileDataObject {
        VirtualFileDataObject::new(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(vec![file_entry("gdrive://a", 1)]),
            vec![(PathBuf::from("gdrive://a"), "a.txt".to_string())],
            main_hwnd,
            allow_move,
            None,
        )
    }

    /// `SetData` で `DWORD` 1 個の `TYMED_HGLOBAL` を渡す（ドロップ先の通知を模す）。
    fn set_dword_format(data: &IDataObject, cf: u16, value: u32) {
        unsafe {
            let h = alloc_hglobal(&value.to_ne_bytes()).expect("alloc");
            let medium = hglobal_medium(h);
            // `frelease = true` なのでデータオブジェクト側が解放する（OLE の通常の呼び方）。
            data.SetData(&hglobal_format(cf), &medium, true)
                .expect("SetData");
        }
    }

    /// `CFSTR_PERFORMEDDROPEFFECT` のクリップボード形式 ID。
    fn performed_cf() -> u16 {
        unsafe { RegisterClipboardFormatW(w!("Performed DropEffect")) as u16 }
    }

    #[test]
    fn set_data_records_performed_drop_effect() {
        let obj = move_object(HWND::default(), true);
        let performed = obj.performed_effect.clone();
        let notified = obj.performed_notified.clone();
        let data: IDataObject = obj.into();
        set_dword_format(&data, performed_cf(), DROPEFFECT_MOVE.0);
        assert_eq!(performed.load(Ordering::SeqCst), DROPEFFECT_MOVE.0);
        assert!(notified.load(Ordering::SeqCst));
    }

    #[test]
    fn set_data_none_is_recorded_as_a_notification() {
        // 値が `NONE` でも「通知された」ことは記録する。値だけでは初期値と区別できない。
        let obj = move_object(HWND::default(), true);
        let performed = obj.performed_effect.clone();
        let notified = obj.performed_notified.clone();
        let data: IDataObject = obj.into();
        set_dword_format(&data, performed_cf(), DROPEFFECT_NONE.0);
        assert_eq!(performed.load(Ordering::SeqCst), DROPEFFECT_NONE.0);
        assert!(notified.load(Ordering::SeqCst));
    }

    #[test]
    fn set_data_discards_other_formats() {
        // ドラッグ画像等のヘルパー書き込みは受理して捨てる（拒否するとヘルパーが失敗扱いにする）。
        let obj = move_object(HWND::default(), true);
        let performed = obj.performed_effect.clone();
        let notified = obj.performed_notified.clone();
        let data: IDataObject = obj.into();
        let cf = unsafe { RegisterClipboardFormatW(w!("DragImageBits")) } as u16;
        set_dword_format(&data, cf, DROPEFFECT_MOVE.0);
        assert_eq!(performed.load(Ordering::SeqCst), DROPEFFECT_NONE.0);
        assert!(!notified.load(Ordering::SeqCst));
    }

    #[test]
    fn async_mode_is_advertised_and_togglable() {
        // 既定 true（ドロップ先のワーカースレッドで本体を引かせ、UI スレッドを固めない, #597）。
        let obj: IDataObjectAsyncCapability = move_object(HWND::default(), true).into();
        assert!(unsafe { obj.GetAsyncMode() }.expect("get").as_bool());
        unsafe { obj.SetAsyncMode(false) }.expect("set");
        assert!(!unsafe { obj.GetAsyncMode() }.expect("get").as_bool());
    }

    #[test]
    fn start_and_end_operation_track_in_operation() {
        let obj = move_object(HWND::default(), true);
        let started = obj.async_started.clone();
        let async_obj: IDataObjectAsyncCapability = obj.into();
        assert!(!unsafe { async_obj.InOperation() }.expect("in").as_bool());

        unsafe { async_obj.StartOperation(None::<&IBindCtx>) }.expect("start");
        assert!(unsafe { async_obj.InOperation() }.expect("in").as_bool());
        // `run_virtual_file_drag` はこの印を見て「元削除は EndOperation に委ねる」と判断する。
        assert!(started.load(Ordering::SeqCst));

        unsafe { async_obj.EndOperation(S_OK, None::<&IBindCtx>, DROPEFFECT_COPY.0) }.expect("end");
        assert!(!unsafe { async_obj.InOperation() }.expect("in").as_bool());
    }

    // ===================== 外部 move 完了後の元削除要求 =====================

    /// 既定処理へ委譲するだけのウィンドウプロシージャ。`WM_APP_DISPATCH` はディスパッチせず
    /// `PeekMessageW` で直接回収するため、ここへは来ない。
    unsafe extern "system" fn message_only_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// 投函先のメッセージ専用ウィンドウ。`Drop` で破棄する。
    struct MessageWindow(HWND);

    impl MessageWindow {
        fn new() -> Self {
            use std::sync::atomic::AtomicU32;
            // テストは並列に走るためクラス名を一意にする（同名の再登録は失敗する）。
            static SEQ: AtomicU32 = AtomicU32::new(0);
            let name: Vec<u16> = format!(
                "NextFilerVirtualMoveDeleteTest{}\0",
                SEQ.fetch_add(1, Ordering::SeqCst)
            )
            .encode_utf16()
            .collect();
            unsafe {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(message_only_proc),
                    lpszClassName: PCWSTR(name.as_ptr()),
                    ..Default::default()
                };
                assert_ne!(RegisterClassW(&class), 0, "RegisterClassW");
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(name.as_ptr()),
                    PCWSTR::null(),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
                .expect("CreateWindowExW");
                Self(hwnd)
            }
        }

        /// 溜まった `WM_APP_DISPATCH` を回収し、`VirtualMoveDelete` の削除対象一覧を返す。
        /// 所有権は `from_lparam` で回収する（投函されたままだと `Box` が漏れる）。
        fn drain_move_deletes(&self) -> Vec<Vec<(PathBuf, String)>> {
            let mut out = Vec::new();
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, Some(self.0), 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_APP_DISPATCH
                        && let AppMessage::VirtualMoveDelete(payload) = from_lparam(msg.lParam)
                    {
                        out.push(payload.items.clone());
                    }
                }
            }
            out
        }

        /// 溜まった `WM_APP_DISPATCH` を回収し、`VirtualEntriesFailed`（#1521）の件数を返す。
        fn drain_entries_failed(&self) -> usize {
            let mut count = 0;
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, Some(self.0), 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_APP_DISPATCH
                        && matches!(from_lparam(msg.lParam), AppMessage::VirtualEntriesFailed)
                    {
                        count += 1;
                    }
                }
            }
            count
        }
    }

    /// 収集が失敗したら UI スレッドへ警告を投函する（#1521）。非同期化で失敗の観測点がここしか
    /// 無くなるため、投函が落ちると利用者には何も伝わらないまま貼り付けだけが失敗する。
    #[test]
    fn failed_collection_posts_a_warning_to_the_ui_thread() {
        let window = MessageWindow::new();
        // 実在しないフォルダー＝列挙が失敗する。
        let set = EntrySet::spawn(
            Arc::new(MockFileSystem::new(vec![])),
            vec![dir_source("gdrive://missing", "d")],
            Some(window.0.0 as isize),
        );
        assert!(set.wait().is_none(), "収集は失敗する");
        assert_eq!(window.drain_entries_failed(), 1);
    }

    impl Drop for MessageWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn move_delete_is_posted_once_for_writable_move() {
        let window = MessageWindow::new();
        let obj = move_object(window.0, true);
        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);
        // 二重投函ガード: 同じドラッグで 2 回呼ばれても削除要求は 1 通だけ（二重削除＝データ損失）。
        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);

        let posted = window.drain_move_deletes();
        assert_eq!(posted.len(), 1);
        assert_eq!(
            posted[0],
            vec![(PathBuf::from("gdrive://a"), "a.txt".to_string())]
        );
    }

    #[test]
    fn move_delete_is_not_posted_for_copy() {
        let window = MessageWindow::new();
        let obj = move_object(window.0, true);
        obj.post_move_delete_if_needed(DROPEFFECT_COPY.0);
        obj.post_move_delete_if_needed(DROPEFFECT_NONE.0);
        assert!(window.drain_move_deletes().is_empty());
    }

    #[test]
    fn move_delete_is_not_posted_from_read_only_source() {
        // 読み取り専用（アーカイブ）は元を消せない。
        let window = MessageWindow::new();
        let obj = move_object(window.0, false);
        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);
        assert!(window.drain_move_deletes().is_empty());
    }

    /// 直下にリンク 1 件を持つフォルダー `gdrive://<name>` の列挙を仕込む（SFTP 相当）。
    fn add_dir_with_link(fs: &MockFileSystem, name: &str) {
        let dir = format!("gdrive://{name}");
        fs.set_directory_listing(
            PathBuf::from(&dir),
            vec![crate::domain::FileItem::new(
                "link".to_string(),
                PathBuf::from(format!("{dir}/link")),
                crate::domain::FileType::Symlink,
                0,
                None,
                0,
            )],
        );
    }

    /// **配下のリンクを省略した top-level は外部 MOVE で消さない**（#1535）。宛先にリンクは作られて
    /// いないので、消すとリンクそのものが黙って失われる（`copy_one_item` の `skipped_descendant`
    /// と同じ規則）。同じ選択に含まれるリンク無しの項目は従来どおり消してよい。
    #[test]
    fn move_delete_excludes_tops_whose_links_were_skipped() {
        let window = MessageWindow::new();
        let fs = MockFileSystem::new(vec!["gdrive://withlink", "gdrive://clean"]);
        add_dir_with_link(&fs, "withlink");
        fs.set_directory_listing(
            PathBuf::from("gdrive://clean"),
            vec![crate::domain::FileItem::new(
                "f.txt".to_string(),
                PathBuf::from("gdrive://clean/f.txt"),
                crate::domain::FileType::File,
                1,
                None,
                0,
            )],
        );
        let fs = Arc::new(fs);
        let set = EntrySet::spawn(
            fs.clone(),
            vec![
                dir_source("gdrive://withlink", "withlink"),
                dir_source("gdrive://clean", "clean"),
            ],
            None,
        );
        assert!(set.wait().is_some(), "収集は成功する");
        let obj = VirtualFileDataObject::new(
            fs,
            set,
            vec![
                (PathBuf::from("gdrive://withlink"), "withlink".to_string()),
                (PathBuf::from("gdrive://clean"), "clean".to_string()),
            ],
            window.0,
            true,
            None,
        );

        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);

        let posted = window.drain_move_deletes();
        assert_eq!(posted.len(), 1);
        assert_eq!(
            posted[0],
            vec![(PathBuf::from("gdrive://clean"), "clean".to_string())],
            "リンクを省略した withlink は削除対象から外れる"
        );
    }

    /// 全ての top-level がリンクを省略していたら削除要求そのものを出さない（空の要求を投げない）。
    #[test]
    fn move_delete_is_not_posted_when_every_top_skipped_links() {
        let window = MessageWindow::new();
        let fs = MockFileSystem::new(vec!["gdrive://withlink"]);
        add_dir_with_link(&fs, "withlink");
        let fs = Arc::new(fs);
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://withlink", "d")], None);
        assert!(set.wait().is_some());
        let obj = VirtualFileDataObject::new(
            fs,
            set,
            vec![(PathBuf::from("gdrive://withlink"), "d".to_string())],
            window.0,
            true,
            None,
        );

        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);

        assert!(window.drain_move_deletes().is_empty());
    }

    /// **同期フォールバック経路も同じ絞り込みを通る**（#1535）。`run_virtual_file_drag` は
    /// `DoDragDrop`（モーダル）に入るためテストから丸ごとは走らせられないので、両経路が共有する
    /// [`deletable_move_sources`] を直接固定する。ここが bool を返していた頃は、呼び出し側
    /// （`item_list_view/dnd.rs`）が手元の全 top-level を復元して削除へ渡していた。
    #[test]
    fn deletable_move_sources_is_shared_by_both_delete_paths() {
        let fs = MockFileSystem::new(vec!["gdrive://withlink", "gdrive://clean"]);
        add_dir_with_link(&fs, "withlink");
        fs.set_directory_listing(PathBuf::from("gdrive://clean"), Vec::new());
        let set = EntrySet::spawn(
            Arc::new(fs),
            vec![
                dir_source("gdrive://withlink", "withlink"),
                dir_source("gdrive://clean", "clean"),
            ],
            None,
        );
        assert!(set.wait().is_some());
        let sources = vec![
            (PathBuf::from("gdrive://withlink"), "withlink".to_string()),
            (PathBuf::from("gdrive://clean"), "clean".to_string()),
        ];

        assert_eq!(
            deletable_move_sources(&set, &sources),
            vec![(PathBuf::from("gdrive://clean"), "clean".to_string())],
            "リンクを省略した top は消してよい対象に含めない"
        );
    }

    /// **変換して書き出した top は外部 MOVE で消さない**（#1874 / PR#1884 レビュー P1）。
    ///
    /// application の `copy_one_item` は同じ不変条件を `ItemOutcomeKind::Converted` で守るが、
    /// **外部 D&D はそこを通らない**——削除の判断点が別（`deletable_move_sources`）なので、
    /// 対で塞がないと**外へドラッグしたときだけ**出所の Google ドキュメントが消える。
    /// Drive の削除はごみ箱を経由しないので復元できない。
    ///
    /// ファイルだけの選択（`EntrySet::ready`）とフォルダー混じりの選択（`EntrySet::spawn`）で
    /// **両方**見るのは、`ready` が `retained_tops` を空で作っていた形だと前者だけ穴が残るため。
    #[test]
    fn converted_tops_are_not_deleted_by_an_external_move() {
        use crate::domain::file_system::ExportPlan;

        let plan = ExportPlan {
            file_name: "メモ.docx".to_string(),
            mime_type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        };
        let sources = vec![
            (PathBuf::from("gdrive://DOC"), "メモ".to_string()),
            (PathBuf::from("gdrive://BIN"), "写真.jpg".to_string()),
        ];

        // ファイルのみの選択（往復ゼロの経路）。
        let ready = EntrySet::ready(vec![
            VirtualEntry {
                path: PathBuf::from("gdrive://DOC"),
                rel_name: "メモ.docx".into(),
                size: None,
                is_dir: false,
                export: Some(plan),
            },
            VirtualEntry {
                path: PathBuf::from("gdrive://BIN"),
                rel_name: "写真.jpg".into(),
                size: Some(10),
                is_dir: false,
                export: None,
            },
        ]);
        assert_eq!(
            deletable_move_sources(&ready, &sources),
            vec![(PathBuf::from("gdrive://BIN"), "写真.jpg".to_string())],
            "変換した top は消してよい対象に含めない（そのまま運んだ top は従来どおり含める）"
        );

        // 同期フォールバックの判定も同じ 1 本を通る。
        assert_eq!(
            sync_fallback_delete_targets(true, DROPEFFECT_MOVE.0, &ready, &sources),
            vec![(PathBuf::from("gdrive://BIN"), "写真.jpg".to_string())],
        );
    }

    /// **配下に変換対象を含むフォルダーも消さない**（#1874 / PR#1884 レビュー P1）。
    ///
    /// 上のテストは上位項目そのものが変換対象の形。フォルダーを外へドラッグすると、
    /// 変換は**配下**で起きるので、収集の再帰が top へ帰属させないと同じ穴が残る。
    #[test]
    fn a_top_folder_holding_a_converted_child_is_not_deleted_either() {
        use crate::domain::file_system::ItemSubkind;
        use crate::domain::google_export::GoogleNativeKind;

        let fs = MockFileSystem::new(vec!["gdrive://withdoc", "gdrive://clean"]).exportable();
        fs.set_directory_listing(
            PathBuf::from("gdrive://withdoc"),
            vec![
                crate::domain::FileItem::new(
                    "メモ".to_string(),
                    PathBuf::from("gdrive://DOC"),
                    crate::domain::FileType::File,
                    25_403,
                    None,
                    0,
                )
                .with_subkind(Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document))),
            ],
        );
        fs.set_directory_listing(PathBuf::from("gdrive://clean"), Vec::new());
        let set = EntrySet::spawn(
            Arc::new(fs),
            vec![
                dir_source("gdrive://withdoc", "withdoc"),
                dir_source("gdrive://clean", "clean"),
            ],
            None,
        );
        assert!(set.wait().is_some());
        let sources = vec![
            (PathBuf::from("gdrive://withdoc"), "withdoc".to_string()),
            (PathBuf::from("gdrive://clean"), "clean".to_string()),
        ];

        assert_eq!(
            deletable_move_sources(&set, &sources),
            vec![(PathBuf::from("gdrive://clean"), "clean".to_string())],
            "変換対象を配下に抱えた top は消してよい対象に含めない"
        );
    }

    /// **同期フォールバックの判定そのもの**を固定する（#1535）。`run_virtual_file_drag` は
    /// `DoDragDrop`（モーダル）に入るのでテストから走らせられないため、`DoDragDrop` 復帰後の
    /// 判定だけを切り出した `sync_fallback_delete_targets` を直接呼ぶ。
    #[test]
    fn sync_fallback_filters_tops_whose_links_were_skipped() {
        let fs = MockFileSystem::new(vec!["gdrive://withlink", "gdrive://clean"]);
        add_dir_with_link(&fs, "withlink");
        fs.set_directory_listing(PathBuf::from("gdrive://clean"), Vec::new());
        let set = EntrySet::spawn(
            Arc::new(fs),
            vec![
                dir_source("gdrive://withlink", "withlink"),
                dir_source("gdrive://clean", "clean"),
            ],
            None,
        );
        assert!(set.wait().is_some());
        let sources = vec![
            (PathBuf::from("gdrive://withlink"), "withlink".to_string()),
            (PathBuf::from("gdrive://clean"), "clean".to_string()),
        ];

        assert_eq!(
            sync_fallback_delete_targets(true, DROPEFFECT_MOVE.0, &set, &sources),
            vec![(PathBuf::from("gdrive://clean"), "clean".to_string())],
            "MOVE でもリンクを省略した top は削除しない"
        );
        assert!(
            sync_fallback_delete_targets(true, DROPEFFECT_COPY.0, &set, &sources).is_empty(),
            "COPY は元を消さない"
        );
        assert!(
            sync_fallback_delete_targets(false, DROPEFFECT_MOVE.0, &set, &sources).is_empty(),
            "読み取り専用ソースは元を消せない"
        );
    }

    /// 収集を**進ませない** FS。`list_directory` は送り手（テスト）が解放するまで返らないので、
    /// [`EntrySet`] は確実に `Pending` のままになる（#1690）。
    ///
    /// 「`spawn` の直後に `cancel` すれば `Ready` にならない」は**競争**であって保証ではない。
    /// 対象 1 件のモックでは収集が一瞬で終わり、`cancel` を書き込む前にワーカーが `finish` を
    /// 終えていれば `Ready` になる（`finish` は `Pending` のときだけ書き換えるので後着は効かない）。
    /// 実際、`spawn` の直後に 50ms 待つ変異を入れると必ず赤くなる。
    ///
    /// 待ちを `Receiver` にしているのは後始末のため。assert が panic して送り手が落ちても `recv`
    /// は `Err` で返るので、関門を開ける後始末を書き忘れても待ちワーカーが残らない。
    struct BlockingFs {
        /// 解放の合図を受ける端。`Receiver` は `Sync` でないので `Mutex` に入れる。
        gate: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl FileSystem for BlockingFs {
        fn list_directory(
            &self,
            _path: &std::path::Path,
            _sink: &mut dyn crate::domain::ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), crate::domain::error::AppError> {
            // キャンセルは見ない。見てしまうと「打ち切りが間に合うか」の競争に戻る。
            let _ = self.gate.lock().expect("関門").recv();
            Ok(())
        }

        fn exists(&self, _path: &std::path::Path) -> bool {
            true
        }

        fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
            Ok(Vec::new())
        }

        fn get_item(
            &self,
            path: &std::path::Path,
        ) -> Result<crate::domain::FileItem, crate::domain::error::AppError> {
            panic!(
                "#1521: 種別の決まっている項目に stat を撃っている: {}",
                path.display()
            );
        }
    }

    /// 収集が終わっていなければ 1 件も返さない（同期フォールバックが「運びきった」と誤認しない）。
    ///
    /// 未完了は**関門つき FS で確定させる**（[`BlockingFs`] 参照）。`spawn` → `cancel` の先着に
    /// 頼ると、収集が先に終わって `Ready` になった実行が赤くなる（#1690）。
    #[test]
    fn deletable_move_sources_is_empty_while_pending() {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let fs = Arc::new(BlockingFs {
            gate: Mutex::new(gate),
        });
        let set = EntrySet::spawn(fs, vec![dir_source("gdrive://d", "d")], None);
        let sources = vec![(PathBuf::from("gdrive://d"), "d".to_string())];

        assert!(
            set.is_pending(),
            "前提: 関門を開けていないので収集は終わらない"
        );
        assert!(deletable_move_sources(&set, &sources).is_empty());

        // 関門を開けてワーカーを畳んでから抜ける。
        drop(release);
        let _ = set.wait();
    }

    /// 収集が失敗していたら削除要求を出さない。記述子が渡っていない＝何も転送されていないのに
    /// 出所を消すと、まるごと失われる。
    #[test]
    fn move_delete_is_not_posted_when_collection_failed() {
        let window = MessageWindow::new();
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://missing", "d")], None);
        assert!(set.wait().is_none(), "収集は失敗する");
        let obj = VirtualFileDataObject::new(
            fs,
            set,
            vec![(PathBuf::from("gdrive://missing"), "d".to_string())],
            window.0,
            true,
            None,
        );

        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);

        assert!(window.drain_move_deletes().is_empty());
    }

    #[test]
    fn move_delete_is_not_posted_without_sources() {
        let window = MessageWindow::new();
        let obj = VirtualFileDataObject::new(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(vec![file_entry("gdrive://a", 1)]),
            Vec::new(),
            window.0,
            true,
            None,
        );
        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);
        assert!(window.drain_move_deletes().is_empty());
    }

    /// `EndOperation(dwEffects)` を通し、ドロップ先の `SetData(CFSTR_PERFORMEDDROPEFFECT)` の有無を
    /// `performed` で切り替える。戻り値は投函された元削除要求の件数。
    fn end_operation_delete_count(performed: Option<u32>, reported: u32) -> usize {
        let window = MessageWindow::new();
        let data: IDataObject = move_object(window.0, true).into();
        if let Some(effect) = performed {
            set_dword_format(&data, performed_cf(), effect);
        }
        let async_obj = data
            .cast::<IDataObjectAsyncCapability>()
            .expect("async capability");
        unsafe { async_obj.EndOperation(S_OK, None::<&IBindCtx>, reported) }.expect("end");
        window.drain_move_deletes().len()
    }

    /// 仮想ドラッグの `dwOKEffects` は **link を常に含む**（#1770）。ツリーのタグノードへの
    /// ドロップは `DROPEFFECT_LINK` で答えるので、ここに無いと OLE が NONE へマスクし、
    /// クラウド / アーカイブの項目だけタグノードで禁止カーソルになる（実機で踏んだ）。
    /// move は書き込み可能なソースだけ（従来どおり）。
    #[test]
    fn virtual_drag_always_allows_link_and_moves_only_writable_sources() {
        for (allow_move, why) in [(true, "クラウド"), (false, "アーカイブ")] {
            let ok = ok_effects(allow_move);
            assert_ne!(ok & DROPEFFECT_LINK, DROPEFFECT_NONE, "link を許す: {why}");
            assert_ne!(ok & DROPEFFECT_COPY, DROPEFFECT_NONE, "copy を許す: {why}");
            assert_eq!(
                (ok & DROPEFFECT_MOVE) != DROPEFFECT_NONE,
                allow_move,
                "move は書き込み可能なときだけ: {why}"
            );
        }
        // link は元削除の判定で move に数えない（外部が link を選んでも出所は消えない）。
        assert!(
            sync_fallback_delete_targets(
                true,
                DROPEFFECT_LINK.0,
                &EntrySet::ready(Vec::new()),
                &[]
            )
            .is_empty()
        );
    }

    #[test]
    fn end_operation_falls_back_to_reported_without_notification() {
        // ドロップ先が `CFSTR_PERFORMEDDROPEFFECT` を返さない場合だけ `dwEffects` を使う。
        assert_eq!(end_operation_delete_count(None, DROPEFFECT_MOVE.0), 1);
        assert_eq!(end_operation_delete_count(None, DROPEFFECT_COPY.0), 0);
    }

    #[test]
    fn end_operation_prefers_performed_effect_over_reported() {
        // performed = COPY を通知されたら、`dwEffects` が MOVE でも消さない。
        assert_eq!(
            end_operation_delete_count(Some(DROPEFFECT_COPY.0), DROPEFFECT_MOVE.0),
            0
        );
        // 逆に performed = MOVE なら `dwEffects` が COPY でも消す。
        assert_eq!(
            end_operation_delete_count(Some(DROPEFFECT_MOVE.0), DROPEFFECT_COPY.0),
            1
        );
    }

    #[test]
    fn notified_none_does_not_delete_even_when_reported_move() {
        // 最適化 move（ターゲットが元を削除済み）／効果なしの通知。`dwEffects` の MOVE へ落ちて
        // 元削除を投函すると二重削除＝データ損失になる。`performed_notified` を持たず値だけを
        // 見ていると、初期値の `NONE` と区別できずここが素通りする。
        assert_eq!(
            end_operation_delete_count(Some(DROPEFFECT_NONE.0), DROPEFFECT_MOVE.0),
            0
        );
    }

    #[test]
    fn failed_end_operation_does_not_delete_the_source() {
        // 転送が失敗したのに元を消したらデータ損失。
        let window = MessageWindow::new();
        let async_obj: IDataObjectAsyncCapability = move_object(window.0, true).into();
        unsafe { async_obj.EndOperation(E_FAIL, None::<&IBindCtx>, DROPEFFECT_MOVE.0) }
            .expect("end");
        assert!(window.drain_move_deletes().is_empty());
    }
}
