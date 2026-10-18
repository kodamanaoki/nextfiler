//! 選択ローカルファイルの Windows クリップボード連携（#872）。
//!
//! [`shell_binding::shell_data_object_of`](super::shell_binding::shell_data_object_of)（絶対 PIDL 経路。
//! D&D #589 と違い親フォルダーが揃っていなくてもよい）でシェル製 `IDataObject` を作り、
//! `OleSetClipboard` でクリップボードへ載せる。カットは
//! `CFSTR_PREFERREDDROPEFFECT` に `DROPEFFECT_MOVE` を積み、貼り付け側（Explorer 等）へ移動を
//! 指示する（Explorer 準拠）。ローカル FS 限定（呼び出し側が
//! [`drag_source_local_paths`](crate::presentation::windows::window_state::file_operation_controller::FileOperationController::drag_source_local_paths)
//! で保証）。
//!
//! カット表示（薄表示）の寿命は [`ClipboardState`] が持つ。切り取った項目の絶対パス集合を
//! 保持し、各リストモデルへ差した [`CutDecorator`] がその集合に含まれる行を薄表示にする。
//! クリップボード内容が別アプリ／自前のコピー等で変わったら `WM_CLIPBOARDUPDATE` を機に
//! [`ClipboardState::is_superseded`] で確認し、差し替わっていれば解除する。
//!
//! 終了時は [`flush_if_owned`] で、**自分が載せたデータがまだクリップボード上にあるときだけ**
//! `OleFlushClipboard` する（アプリ終了後も貼り付けられるようにするため）。
//!
//! 受け取り側（貼り付け, #873）は [`get_clipboard_transfer`]。`OleGetClipboard` で得た
//! データオブジェクトから [`shell_binding::hdrop_paths`](super::shell_binding::hdrop_paths) で
//! `CF_HDROP` を取り出し、`CFSTR_PREFERREDDROPEFFECT` で copy / move を決める（外部ドロップ
//! #588 と同じパス群・同じ判定材料になるので、以降は `evaluate_drop` → `submit_transfer` の
//! 既存経路へそのまま流せる）。move を実行したら [`set_performed_drop_effect`] で
//! `CFSTR_PERFORMEDDROPEFFECT` を書き戻し、切り取り元アプリへ完了を伝える。
//!
//! パス文字列のテキストコピー（#863）は [`set_clipboard_text`] が担い、載せる文字列の組み立ては
//! [`path_text`] にある。
//!
//! 仮想ファイル（クラウド／アーカイブ, #874）は実体パスが無く `CF_HDROP` に載らないため、
//! 送り出しは [`set_clipboard_virtual`]（遅延レンダリングの独自 `IDataObject`。D&D #597 と同じ
//! 実装）、受け入れは [`file_group`]（`CFSTR_FILEDESCRIPTORW` を一時ディレクトリへ実体化）が担う。
//! 自前で載せた仮想データを自インスタンスで貼り付けるときだけは、遅延レンダリングを経由せず
//! [`ClipboardState::own_virtual_source`] の記録から直接クロス FS 転送へ合流する。

pub mod file_group;
pub mod history;
pub mod path_text;

use std::collections::HashSet;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_DIB, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_MOVE, OleFlushClipboard,
    OleGetClipboard, OleSetClipboard, ReleaseStgMedium,
};
use windows::core::{PCWSTR, w};

use crate::application::item_model::{ItemRoles, RowDecorator};
use crate::domain::{FileItem, FileSystem};

use super::virtual_data_object::{
    collect::EntrySet, is_own_virtual_source, make_virtual_clipboard_data_object,
};

/// 選択ローカルパス群をシェル製 `IDataObject` にしてクリップボードへ載せる。`cut` のとき
/// `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` を付与する。成功で `true`、失敗で `false`。
///
/// # Safety 前提
///
/// COM/OLE 初期化済みの UI スレッドから呼ぶこと（本アプリのメインウィンドウは `OleInitialize`
/// 済み）。`shell_data_object_of` / `OleSetClipboard` は STA COM を要求する。
pub fn set_clipboard_paths(paths: &[PathBuf], cut: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    // 親フォルダーが揃っていなくてもよい絶対 PIDL 経路を使う。`pinned://` 一覧のピンは別々の親に
    // あり得るため、単一親前提の `shell_ui_object_of`（ドラッグ元と共通）では作れない選択がある。
    let Some(data) = (unsafe { super::shell_binding::shell_data_object_of(paths) }) else {
        return false;
    };
    if cut && !set_preferred_drop_effect(&data, DROPEFFECT_MOVE) {
        // カット指示を積めなければ、移動のつもりが単なるコピーとして貼られる誤動作を避けるため
        // クリップボード投入自体を中止する。
        return false;
    }
    // OleSetClipboard はデータオブジェクトへの参照を内部保持するため、投入後にこの `data` を
    // 手放してもクリップボード内容は生き続ける（カット表示の追跡はシーケンス番号で行う）。
    unsafe { OleSetClipboard(&data) }.is_ok()
}

/// 非ローカル（クラウド／アーカイブ）の選択エントリを遅延レンダリングの `IDataObject`
/// （#597 と同じ実装）でクリップボードへ載せる（#874）。成功で `true`。
///
/// 実体は載せず、貼り付け側が `CFSTR_FILECONTENTS` を要求した時点で `open_read` が走る。
/// つまり**このデータはアプリが生きている間だけ有効**で、終了時の扱いは [`flush_if_owned`] が
/// 決める（仮想データは flush しない）。
///
/// `entries` は収集中でもよい（#1521）。フォルダーを含む選択の再帰列挙は背景スレッドで進み、
/// 貼り付け側が記述子を要求した時点で**そのスレッドが**待ち合わせる。つまりコピー操作自体は
/// 即座に完了し、UI スレッドは列挙を待たない。
///
/// カット（move）は扱わない。[`make_virtual_clipboard_data_object`] のとおり効果はコピー固定で、
/// 呼び出し側（`handle_clipboard_transfer`）が非ローカルのカットを先に弾く。
///
/// # Safety 前提
///
/// COM/OLE 初期化済みの UI スレッドから呼ぶこと（`OleSetClipboard` は STA COM を要求する）。
pub fn set_clipboard_virtual(fs: Arc<dyn FileSystem>, entries: Arc<EntrySet>) -> bool {
    if entries.is_empty() {
        return false;
    }
    let data = make_virtual_clipboard_data_object(fs, entries);
    unsafe { OleSetClipboard(&data) }.is_ok()
}

/// `data` に `CFSTR_PREFERREDDROPEFFECT`（=`effect`）を `SetData` する。成功で `true`。
fn set_preferred_drop_effect(data: &IDataObject, effect: DROPEFFECT) -> bool {
    set_effect_format(data, w!("Preferred DropEffect"), effect)
}

/// `data` に `CFSTR_PERFORMEDDROPEFFECT`（=`effect`）を `SetData` する（#873）。成功で `true`。
///
/// 貼り付け先（＝こちら）が **実際に何をしたか** を切り取り元アプリへ伝えるための形式。
/// `DROPEFFECT_MOVE` は「移動は元の削除まで含めて貼り付け側で完了した」の意味で、元アプリは
/// 自分では削除せず、切り取り表示（Explorer の薄表示）だけを解除する。NextFiler の move ジョブは
/// 外部ドロップ（#588）と同じく copy + delete を自前で行うため、これが正しい申告になる。
pub fn set_performed_drop_effect(data: &IDataObject, effect: DROPEFFECT) -> bool {
    set_effect_format(data, w!("Performed DropEffect"), effect)
}

/// `DROPEFFECT` 1 個を値に持つクリップボード形式（`name` で登録）を `data` へ `SetData` する。
///
/// 4 バイトの `HGLOBAL`（`DWORD` = `DROPEFFECT`）を作り、`fRelease = TRUE` で所有権をデータ
/// オブジェクトへ渡す。`SetData` が失敗したときは所有権が移らないため `HGLOBAL` を解放する。
fn set_effect_format(data: &IDataObject, name: PCWSTR, effect: DROPEFFECT) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(name) } as u16;
    if cf == 0 {
        return false;
    }
    let Some(hglobal) = alloc_dword(effect.0) else {
        return false;
    };
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: hglobal },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // fRelease = TRUE: 成功時はデータオブジェクトが hGlobal の解放責任を持つ。
    let ok = unsafe { data.SetData(&fmt, &medium, true) }.is_ok();
    if !ok {
        // 所有権が移っていないので自分で解放する（リーク防止）。
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
    }
    ok
}

/// テキストを `CF_UNICODETEXT` としてクリップボードへ載せる（#863）。成功で `true`。
///
/// #872 の [`set_clipboard_paths`] が OLE 経路（`OleSetClipboard` + シェル製 `IDataObject`）なのに対し、
/// こちらは古典 API（`OpenClipboard` → `EmptyClipboard` → `SetClipboardData`）を使う。テキストは
/// 遅延レンダリングが要らず実体（`HGLOBAL`）をそのまま置けるので、OLE を挟む理由が無く、
/// アプリ終了時のフラッシュ（[`flush_if_owned`]）も不要になる。
///
/// [`ClipboardState`] の所有記録（`own_seq`）は**更新しない**。これによりクリップボードの
/// シーケンス番号が進んだままになり、`WM_CLIPBOARDUPDATE` で [`ClipboardState::is_superseded`] が
/// `true` を返してカット薄表示が解除される（クリップボードの中身を実際に置き換えたのだから正しい）。
///
/// # Safety 前提
///
/// UI スレッドから呼ぶこと。`owner` はクリップボードの所有者になるウィンドウ。
pub fn set_clipboard_text(owner: HWND, text: &str) -> bool {
    // 確保は **クリップボードを開く前** に済ませる。`EmptyClipboard` の後で確保に失敗すると、
    // ユーザーの以前のクリップボード内容を消しただけで何も載らない状態になるため。
    let Some(hglobal) = alloc_utf16(text) else {
        return false;
    };

    // 他アプリがクリップボードを開いている間は失敗するため、短時間だけ再試行する。
    if !open_clipboard_with_retry(owner) {
        log::warn!("OpenClipboard failed; clipboard is busy");
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
        return false;
    }

    let ok = unsafe { EmptyClipboard() }.is_ok()
        // 成功時はクリップボードが HGLOBAL の所有者になるので解放しない。
        && match unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hglobal.0))) } {
            Ok(_) => true,
            Err(e) => {
                log::warn!("SetClipboardData(CF_UNICODETEXT) failed: {:?}", e);
                false
            }
        };
    if !ok {
        // 所有権が移っていないので自分で解放する（リーク防止）。
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
    }

    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

/// クリップボードの `CF_UNICODETEXT` を読む（#1365）。テキストが無い・開けないなら `None`。
///
/// # Safety 前提
///
/// UI スレッドから呼ぶこと。`owner` はクリップボードを開くウィンドウ。
pub fn get_clipboard_text(owner: HWND) -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
        return None;
    }
    if !open_clipboard_with_retry(owner) {
        log::warn!("OpenClipboard failed; clipboard is busy");
        return None;
    }
    let text = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) }
        .ok()
        .and_then(|handle| {
            let hglobal = HGLOBAL(handle.0);
            let ptr = unsafe { GlobalLock(hglobal) } as *const u16;
            if ptr.is_null() {
                return None;
            }
            // 末尾の NUL までを読む。確保サイズ（バイト）を上限にして、NUL の無いデータでも
            // 確保の外を読まない。
            let max = unsafe { GlobalSize(hglobal) } / 2;
            let units = unsafe { std::slice::from_raw_parts(ptr, max) };
            let len = units.iter().position(|&u| u == 0).unwrap_or(max);
            let text = String::from_utf16_lossy(&units[..len]);
            unsafe {
                let _ = GlobalUnlock(hglobal);
            }
            Some(text)
        });
    unsafe {
        let _ = CloseClipboard();
    }
    text
}

/// 画像の登録形式 `"PNG"` のクリップボード形式番号（#1367）。ブラウザーや Office が `CF_DIB` と
/// 並べて載せる。アルファを含めて元のまま持てるので、`CF_DIB` より優先して読む。
fn png_clipboard_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// クリップボードに、ファイルとして貼り付けられるテキストか画像が載っているか（#1367）。
/// [`clipboard_has_files`] と同じく、クリップボードを開かない `IsClipboardFormatAvailable` で
/// 確かめる（メニューの活性判定から毎回呼ぶため）。
pub fn clipboard_has_pastable_content() -> bool {
    [
        CF_UNICODETEXT.0 as u32,
        CF_DIB.0 as u32,
        png_clipboard_format(),
    ]
    .into_iter()
    .any(|cf| cf != 0 && unsafe { IsClipboardFormatAvailable(cf) }.is_ok())
}

/// クリップボードから読んだ画像（#1367）。中身の解釈（PNG の検証・`CF_DIB` の変換）は
/// [`crate::application::smart_paste`] が行う。
pub enum ClipboardImage {
    /// 登録形式 `"PNG"` のバイト列（未検証）。
    Png(Vec<u8>),
    /// `CF_DIB` のバイト列（`BITMAPINFOHEADER` で始まるパック DIB、未検証）。
    Dib(Vec<u8>),
}

/// クリップボードの画像を読む（#1367）。`"PNG"` があればそれを、無ければ `CF_DIB` を返す。
/// どちらも無い・開けないなら `None`。`CF_DIB` は `CF_BITMAP` / `CF_DIBV5` しか無いときも
/// OS が合成して返す。
///
/// # Safety 前提
///
/// UI スレッドから呼ぶこと。`owner` はクリップボードを開くウィンドウ。
pub fn get_clipboard_image(owner: HWND) -> Option<ClipboardImage> {
    let png = png_clipboard_format();
    let has_png = png != 0 && unsafe { IsClipboardFormatAvailable(png) }.is_ok();
    let has_dib = unsafe { IsClipboardFormatAvailable(CF_DIB.0 as u32) }.is_ok();
    if !has_png && !has_dib {
        return None;
    }
    if !open_clipboard_with_retry(owner) {
        log::warn!("OpenClipboard failed; clipboard is busy");
        return None;
    }
    let image = has_png
        .then(|| read_open_clipboard_bytes(png))
        .flatten()
        .map(ClipboardImage::Png)
        .or_else(|| {
            has_dib
                .then(|| read_open_clipboard_bytes(CF_DIB.0 as u32))
                .flatten()
                .map(ClipboardImage::Dib)
        });
    unsafe {
        let _ = CloseClipboard();
    }
    image
}

/// 開いているクリップボードから `cf` の `HGLOBAL` を丸ごと複製する。確保サイズ（`GlobalSize`）を
/// 上限に読むので、送り手が中身の長さを偽っても確保の外は読まない。
fn read_open_clipboard_bytes(cf: u32) -> Option<Vec<u8>> {
    let handle = unsafe { GetClipboardData(cf) }.ok()?;
    let hglobal = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(hglobal) };
    let ptr = unsafe { GlobalLock(hglobal) } as *const u8;
    if ptr.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
    unsafe {
        let _ = GlobalUnlock(hglobal);
    }
    (!bytes.is_empty()).then_some(bytes)
}

/// プレビュー中の画像を `CF_DIB` でクリップボードへ載せる（#1488）。
///
/// `pixels` はトップダウン 32bpp PBGRA（プレビューが持っている形そのまま）、`width` /
/// `height` はその実寸。載せるバイト列の組み立ては [`dib_bytes_from_pbgra`] が純関数で行い、
/// ここは確保と `SetClipboardData` だけを担う。
///
/// # Safety 前提
///
/// UI スレッドから呼ぶこと。`owner` はクリップボードの所有者になるウィンドウ。
pub fn set_clipboard_image(owner: HWND, pixels: &[u32], width: i32, height: i32) -> bool {
    let Some(bytes) = dib_bytes_from_pbgra(pixels, width, height) else {
        return false;
    };
    // 確保はクリップボードを開く前に済ませる（`set_clipboard_text` と同じ理由）。
    let Some(hglobal) = alloc_bytes(&bytes) else {
        return false;
    };

    if !open_clipboard_with_retry(owner) {
        log::warn!("OpenClipboard failed; clipboard is busy");
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
        return false;
    }

    let ok = unsafe { EmptyClipboard() }.is_ok()
        // 成功時はクリップボードが HGLOBAL の所有者になるので解放しない。
        && match unsafe { SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hglobal.0))) } {
            Ok(_) => true,
            Err(e) => {
                log::warn!("SetClipboardData(CF_DIB) failed: {:?}", e);
                false
            }
        };
    if !ok {
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
    }

    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

/// トップダウン 32bpp PBGRA を `CF_DIB` のバイト列（`BITMAPINFOHEADER` ＋ 画素）へ組み立てる。
///
/// ## 24bpp・不透明・白合成にする理由
///
/// プレビューが持っているのは**乗算済みアルファ**（PBGRA）である。これをそのまま 32bpp の
/// `CF_DIB` に載せると、受け側の大半（ペイント・Word・Excel）は `CF_DIB` にアルファが無い
/// 前提で BGR の 3 バイトだけを読むため、**半透明の部分が黒へ沈む**（乗算済みなので、
/// 透明なほど値が 0 に近い）。かといってアルファを持てる `CF_DIBV5` だけを載せると、
/// V5 を読まない受け側では何も貼れない。
///
/// そこで**白い紙の上に置いた見た目**へ合成してから 24bpp で載せる。貼り付け先の地は
/// 白であることが多く、透過を失う代わりにどの受け側でも同じ絵になる。
///
/// ## ボトムアップと 4 バイト境界
///
/// `CF_DIB` は `biHeight` が正（＝ボトムアップ、先頭行が画像の最下行）で読まれるのが普通で、
/// 各行は 4 バイト境界へ詰める。24bpp では幅が 4 の倍数でないかぎり詰め物が入り、これを
/// 忘れると**斜めに歪んだ絵**が貼られる。
fn dib_bytes_from_pbgra(pixels: &[u32], width: i32, height: i32) -> Option<Vec<u8>> {
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    if w == 0 || h == 0 || pixels.len() < w.checked_mul(h)? {
        return None;
    }
    // 24bpp の行の長さ（4 バイト境界へ切り上げ）。
    let stride = w.checked_mul(3)?.checked_add(3)? & !3usize;
    let header = std::mem::size_of::<BITMAPINFOHEADER>();
    let image_size = stride.checked_mul(h)?;
    let mut out = vec![0u8; header.checked_add(image_size)?];

    let bih = BITMAPINFOHEADER {
        biSize: header as u32,
        biWidth: width,
        biHeight: height, // 正 = ボトムアップ
        biPlanes: 1,
        biBitCount: 24,
        biCompression: BI_RGB.0,
        biSizeImage: u32::try_from(image_size).ok()?,
        ..Default::default()
    };
    // SAFETY: `BITMAPINFOHEADER` は POD（`repr(C)` の整数だけ）で、書き込み先は同じ大きさを
    // 確保済みのバッファ先頭。
    out[..header].copy_from_slice(unsafe {
        std::slice::from_raw_parts(&bih as *const _ as *const u8, header)
    });

    for y in 0..h {
        // 出力の先頭行は画像の最下行（ボトムアップ）。
        let src_row = h - 1 - y;
        let mut p = header + y * stride;
        for x in 0..w {
            let [b, g, r, a] = pixels[src_row * w + x].to_le_bytes();
            // 乗算済みの値に「白の残り」を足すと、白地へ重ねた見た目になる
            // （`c + 255 * (1 - a)`。a = 255 なら c のまま、a = 0 なら白）。
            let rest = 255 - a as u32;
            out[p] = (b as u32 + rest).min(255) as u8;
            out[p + 1] = (g as u32 + rest).min(255) as u8;
            out[p + 2] = (r as u32 + rest).min(255) as u8;
            p += 3;
        }
    }
    Some(out)
}

/// `bytes` をそのまま収めた移動可能 `HGLOBAL` を確保する。失敗時 `None`。
fn alloc_bytes(bytes: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GHND, bytes.len()).ok()?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// `text` を UTF-16 + 終端 NUL にした移動可能 `HGLOBAL` を確保する。失敗時 `None`。
fn alloc_utf16(text: &str) -> Option<HGLOBAL> {
    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0);
    unsafe {
        let h = GlobalAlloc(GHND, std::mem::size_of_val(&utf16[..])).ok()?;
        let p = GlobalLock(h) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), p, utf16.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// `OpenClipboard` を短時間だけ再試行する。他プロセスが開いている間は失敗するため。
///
/// 合計待ち時間は 100ms 未満に抑える（UI スレッドを止めるため）。それでも取れなければ諦める。
fn open_clipboard_with_retry(owner: HWND) -> bool {
    const ATTEMPTS: u32 = 5;
    const WAIT_MS: u32 = 20;
    for attempt in 0..ATTEMPTS {
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return true;
        }
        if attempt + 1 < ATTEMPTS {
            unsafe { windows::Win32::System::Threading::Sleep(WAIT_MS) };
        }
    }
    false
}

/// `DWORD` 1 個ぶんの移動可能・ゼロ初期化 `HGLOBAL` を確保し、`value` を書き込む。失敗時 `None`。
fn alloc_dword(value: u32) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GHND, 4).ok()?;
        let p = GlobalLock(h) as *mut u32;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        *p = value;
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// クリップボードから取り出した貼り付け 1 回分（#873）。
pub struct ClipboardPaste {
    /// `CF_HDROP` のローカル絶対パス群（空にはならない）。
    pub paths: Vec<PathBuf>,
    /// 切り取り由来（`CFSTR_PREFERREDDROPEFFECT` に `DROPEFFECT_MOVE`）か。
    pub is_move: bool,
    /// 取り出し元のデータオブジェクト。move 実行後の [`set_performed_drop_effect`] 書き戻しに使う。
    pub data: IDataObject,
}

/// クリップボードに貼り付け可能なファイルが載っているか（#873, #874）。メニューの活性判定から
/// 呼ぶため、クリップボードを開かない `IsClipboardFormatAvailable` で確かめる。
///
/// 実体パスの `CF_HDROP` に加え、仮想ファイル（`CFSTR_FILEDESCRIPTORW`。他アプリの添付も、
/// 自前で載せたクラウド／アーカイブも同じ形式）も貼り付けられる（#874）。
pub fn clipboard_has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_ok()
        || file_group::clipboard_has_file_group()
}

/// クリップボードから貼り付け 1 回分を取り出す（#873）。ファイルが載っていなければ `None`。
///
/// # Safety 前提
///
/// COM/OLE 初期化済みの UI スレッドから呼ぶこと（`OleGetClipboard` は STA COM を要求する）。
pub fn get_clipboard_transfer() -> Option<ClipboardPaste> {
    let data = unsafe { OleGetClipboard() }.ok()?;
    let paths = unsafe { super::shell_binding::hdrop_paths(&data) };
    if paths.is_empty() {
        return None;
    }
    // 形式が無い（＝Explorer の「コピー」など）ときはコピー扱い。Explorer も既定はコピー。
    let is_move = read_drop_effect(&data, w!("Preferred DropEffect")).is_some_and(effect_is_move);
    Some(ClipboardPaste {
        paths,
        is_move,
        data,
    })
}

/// `name` で登録されるクリップボード形式（`DWORD` = `DROPEFFECT`）を `data` から読む。
/// 形式が無い・取得できない・中身が `DWORD` 未満なら `None`。
///
/// 中身は他アプリが作ったブロックなので、`DWORD` として読む前に **媒体種別とサイズを必ず確認**
/// する。`GetData` は要求した `tymed` 以外を返し得るし、4 バイト未満のブロックを無検査で
/// `*const u32` として読むと領域外参照になる。
fn read_drop_effect(data: &IDataObject, name: PCWSTR) -> Option<u32> {
    let cf = unsafe { RegisterClipboardFormatW(name) } as u16;
    if cf == 0 {
        return None;
    }
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let mut medium = data.GetData(&fmt).ok()?;
        let value = if medium.tymed == TYMED_HGLOBAL.0 as u32
            && GlobalSize(medium.u.hGlobal) >= size_of::<u32>()
        {
            let p = GlobalLock(medium.u.hGlobal) as *const u32;
            if p.is_null() {
                None
            } else {
                let v = *p;
                let _ = GlobalUnlock(medium.u.hGlobal);
                Some(v)
            }
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        value
    }
}

/// `DROPEFFECT` のビット列が移動を指しているか（#873）。
///
/// 元アプリは複数ビット（例 `COPY | MOVE`）を立てられる。Explorer は移動ビットが立っていれば
/// 移動として扱うため、それに合わせる。
fn effect_is_move(bits: u32) -> bool {
    bits & DROPEFFECT_MOVE.0 != 0
}

/// アプリ全体で 1 つのクリップボード関連状態（#872）。
///
/// - `paths`: 切り取り中（薄表示中）のローカル絶対パス集合。モデルへ差す [`CutDecorator`] と
///   `Arc` 共有し、renderer が薄表示に使う。空＝薄表示なし。
/// - `own_seq`: **自前の最後の `OleSetClipboard` 直後**のクリップボードシーケンス番号（コピー／
///   カット共通）。現在値と比べることで「自分が載せたものがまだクリップボード上か」を判定する。
///   薄表示の解除（`WM_CLIPBOARDUPDATE`）と、終了時フラッシュの可否判定の両方に使う。
///
/// シーケンス番号方式を採るのは、`OleIsCurrentClipboard` が windows-rs では `Result<()>` を返し
/// S_OK（current）と S_FALSE（not current）を潰してしまい両者を区別できないため。番号が一致する
/// ことと自分のデータが載ったままであることは等価（クリップボードが変わるたび番号は進む）。
#[derive(Default)]
pub struct ClipboardState {
    /// 切り取り中のローカル絶対パス集合。空＝カット薄表示なし。
    paths: Arc<Mutex<HashSet<PathBuf>>>,
    /// 自前の最後の `OleSetClipboard` 直後のシーケンス番号。まだ載せていなければ `None`。
    own_seq: Option<u32>,
    /// 直近の投入が仮想データ（#874）だったときの元ソース。ローカル投入では `None`。
    /// 有効なのは `own_seq` が現在値と一致する間だけで、参照は
    /// [`own_virtual_source`](Self::own_virtual_source) を通す。
    virtual_source: Option<VirtualClipboardSource>,
    /// 自前で載せた中身の履歴（#1433）。記録は投入の合流点
    /// （`FileOperationController::place_on_clipboard`）だけが行う。
    history: history::ClipboardHistory,
}

/// 自前でクリップボードへ載せた仮想データ（#874）の元ソース。
///
/// 自インスタンス内での貼り付けを、遅延レンダリング（`IStream` 経由の実体化）ではなく既存の
/// クロス FS 転送ジョブへ合流させるために持つ。D&D 側で内部ドロップを `handle_internal_drop` へ
/// 合流させるのと同じ意図だが、あちらがソースを「アクティブペインの選択」で復元できるのに対し、
/// クリップボードはコピーから貼り付けまでの間に選択もペインも変わるため、投入時点の値を記録する。
#[derive(Clone)]
pub struct VirtualClipboardSource {
    /// コピー元の FS。
    pub fs: Arc<dyn FileSystem>,
    /// top-level の（パス, 表示名）。フラット ID の FS（Google Drive）では名前をパスから
    /// 復元できないため、選択時点の表示名を併せて持つ（#467 と同じ理由）。
    pub items: Vec<(PathBuf, String)>,
    /// コピー時に確定した転送追従（#1319）の出所キー表（`(出所 FS, 項目パス) → 同一性キー`,
    /// #2069 / #2073）。
    ///
    /// `items` のパスは境界形（接続型は `/remote/a.txt`、ツリーの GD/Box ノードは末尾 ID）なので
    /// そこからは復元できない。貼り付けは選択やペインが変わった後にも起きるため、**コピーした
    /// 時点で**キーまで確定して写す（`FrozenDragSource::transfer_tag_keys` と同型）。
    pub tag_keys: crate::application::tag_follow::TagSourceKeys,
}

impl ClipboardState {
    pub fn new() -> Self {
        Self::default()
    }

    /// モデル構築（`build_list_model`）時に [`CutDecorator`] へ差す共有ハンドルを返す。
    pub fn decorator(&self) -> CutDecorator {
        CutDecorator {
            paths: self.paths.clone(),
        }
    }

    /// クリップボード履歴（#1433）。
    pub fn history(&self) -> &history::ClipboardHistory {
        &self.history
    }

    /// クリップボード履歴（#1433）への書き込み。
    pub fn history_mut(&mut self) -> &mut history::ClipboardHistory {
        &mut self.history
    }

    /// カット薄表示中の項目があるか。
    pub fn is_cut_active(&self) -> bool {
        !self.paths.lock().unwrap().is_empty()
    }

    /// 自前のコピー投入を記録する（薄表示はしない）。`OleSetClipboard` 成功の**直後**に呼ぶこと。
    pub fn mark_copy(&mut self) {
        self.own_seq = Some(unsafe { GetClipboardSequenceNumber() });
        self.virtual_source = None;
    }

    /// 切り取り集合を `paths` に設定し、投入を記録する。`OleSetClipboard` 成功の**直後**に呼ぶこと
    /// （記録する番号が自分の投入後の値になる）。
    pub fn mark_cut(&mut self, paths: &[PathBuf]) {
        {
            let mut set = self.paths.lock().unwrap();
            set.clear();
            set.extend(paths.iter().cloned());
        }
        self.own_seq = Some(unsafe { GetClipboardSequenceNumber() });
        self.virtual_source = None;
    }

    /// 仮想データ（クラウド／アーカイブ, #874）のコピー投入を記録する。`OleSetClipboard` 成功の
    /// **直後**に呼ぶこと。カットは無いので薄表示は扱わない。
    pub fn mark_virtual_copy(
        &mut self,
        fs: Arc<dyn FileSystem>,
        items: Vec<(PathBuf, String)>,
        tag_keys: crate::application::tag_follow::TagSourceKeys,
    ) {
        self.own_seq = Some(unsafe { GetClipboardSequenceNumber() });
        self.virtual_source = Some(VirtualClipboardSource {
            fs,
            items,
            tag_keys,
        });
    }

    /// 自分が載せた仮想データがまだクリップボード上にあるときだけ、その元ソースを返す（#874）。
    ///
    /// 別アプリのコピーで差し替わっていれば `None`。呼び出し側（貼り付け）はさらに
    /// [`clipboard_is_own_virtual`] でクリップボード実体側のマーカーも確かめる。
    pub fn own_virtual_source(&self) -> Option<&VirtualClipboardSource> {
        if !self.owns_clipboard() {
            return None;
        }
        self.virtual_source.as_ref()
    }

    /// カット薄表示だけを解除する（集合を空にする）。表示状態が変わったら `true`。
    /// `own_seq`（クリップボード所有の記録）は薄表示とは独立なので触らない。
    pub fn clear_cut(&mut self) -> bool {
        let mut set = self.paths.lock().unwrap();
        let was_nonempty = !set.is_empty();
        set.clear();
        was_nonempty
    }

    /// 自前の投入以降にクリップボードが差し替わったか。まだ何も載せていなければ `false`。
    ///
    /// `WM_CLIPBOARDUPDATE` は自前の `OleSetClipboard` でも飛ぶが、そのときは記録済み番号と現在値が
    /// 一致するため `false`（薄表示を解除しない）。別アプリのコピーで番号が進むと `true`。
    pub fn is_superseded(&self) -> bool {
        match self.own_seq {
            Some(seq) => (unsafe { GetClipboardSequenceNumber() }) != seq,
            None => false,
        }
    }

    /// 自分が載せたデータがまだクリップボード上にあるか（終了時フラッシュの可否判定, #872）。
    pub fn owns_clipboard(&self) -> bool {
        match self.own_seq {
            Some(seq) => (unsafe { GetClipboardSequenceNumber() }) == seq,
            None => false,
        }
    }
}

/// 終了時に、**自分が載せたデータがまだクリップボード上にある場合だけ** OLE クリップボードを
/// フラッシュする（#872）。
///
/// `OleSetClipboard` はデータオブジェクトへの参照しか残さないため、flush せずにプロセスが終わると
/// コピー／カットした内容を他アプリで貼り付けられなくなる。一方 `OleFlushClipboard` は「非所有なら
/// 何もしない」API ではなく、現在のクリップボード上のデータオブジェクトをレンダリングしてポインタを
/// 解放する。無条件に呼ぶと、ユーザーが他アプリでコピーしてから NextFiler を閉じた場合に、その
/// **別アプリの遅延データまで** こちらが flush してしまう。そのため所有判定を必ず挟む。
///
/// 載せたのが仮想データ（クラウド／アーカイブ, #874）のときは **flush しない**。flush は載っている
/// 記述子すべての本体を実体化する動作なので、選択次第では終了時にクラウドからの全ダウンロード
/// （＝アプリが終わらない・通信量が発生する）を招く。この場合はアプリの終了とともにクリップボード
/// 上のデータが無効になり、以後の貼り付けは失敗する（遅延レンダリングの性質どおりの挙動）。
pub fn flush_if_owned(state: &ClipboardState) {
    if !state.owns_clipboard() {
        return;
    }
    if state.own_virtual_source().is_some() {
        log::debug!("skipping OleFlushClipboard: clipboard holds virtual (lazy) data");
        return;
    }
    if let Err(e) = unsafe { OleFlushClipboard() } {
        log::warn!("OleFlushClipboard failed on shutdown: {:?}", e);
    }
}

/// クリップボード上のデータが「このプロセス自身が載せた仮想データ」か（#874）。
///
/// [`ClipboardState::own_virtual_source`] がアプリ側の記録なのに対し、こちらはクリップボード実体を
/// 見る。両方を満たすときだけ内部貼り付けの効率経路（記録済みソースからのクロス FS 転送）へ入る。
///
/// # Safety 前提
///
/// COM/OLE 初期化済みの UI スレッドから呼ぶこと（`OleGetClipboard` は STA COM を要求する）。
pub fn clipboard_is_own_virtual() -> bool {
    match unsafe { OleGetClipboard() } {
        Ok(data) => is_own_virtual_source(&data),
        Err(_) => false,
    }
}

/// 切り取り中パス集合を参照して該当行を薄表示にする [`RowDecorator`]（#872）。
///
/// [`ClipboardState`] と `Arc` 共有した集合を読むだけの軽量な装飾で、`data()`（可視行ごと・
/// 再描画ごと）から呼ばれても問題ない。集合が空なら常に無装飾＝現行描画と一致する。
#[derive(Clone)]
pub struct CutDecorator {
    paths: Arc<Mutex<HashSet<PathBuf>>>,
}

impl CutDecorator {
    /// この行のパスが切り取り中か。
    fn is_cut(&self, path: &Path) -> bool {
        let set = self.paths.lock().unwrap();
        !set.is_empty() && set.contains(path)
    }
}

impl RowDecorator for CutDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        if self.is_cut(&item.path) {
            roles.dimmed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;

    fn file(path: &str) -> FileItem {
        FileItem::new(
            path.rsplit(['\\', '/']).next().unwrap_or(path).to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn dimmed(dec: &CutDecorator, path: &str) -> bool {
        let mut roles = ItemRoles::default();
        dec.decorate(&file(path), &mut roles);
        roles.dimmed
    }

    #[test]
    fn default_state_is_inactive_and_never_dims() {
        let state = ClipboardState::new();
        assert!(!state.is_cut_active());
        // 集合が空なら、どのパスも薄表示にしない（＝現行描画と一致）。
        assert!(!dimmed(&state.decorator(), "C:\\a.txt"));
    }

    #[test]
    fn mark_cut_dims_only_cut_paths() {
        let mut state = ClipboardState::new();
        state.mark_cut(&[
            PathBuf::from("C:\\dir\\a.txt"),
            PathBuf::from("C:\\dir\\b.txt"),
        ]);
        assert!(state.is_cut_active());
        let dec = state.decorator();
        // 切り取り集合に含まれるパスだけ薄表示。
        assert!(dimmed(&dec, "C:\\dir\\a.txt"));
        assert!(dimmed(&dec, "C:\\dir\\b.txt"));
        // 含まれないパスは無装飾。
        assert!(!dimmed(&dec, "C:\\dir\\c.txt"));
    }

    #[test]
    fn clear_removes_dim_and_deactivates() {
        let mut state = ClipboardState::new();
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        // 既存モデルへ差した装飾ハンドルは、clear 後に同じ集合を見て薄表示をやめる（Arc 共有）。
        let dec = state.decorator();
        assert!(dimmed(&dec, "C:\\dir\\a.txt"));

        let changed = state.clear_cut();
        assert!(changed, "カット中からの clear は表示状態を変える");
        assert!(!state.is_cut_active());
        assert!(!dimmed(&dec, "C:\\dir\\a.txt"));

        // 既に無装飾なら clear は何も変えない。
        assert!(!state.clear_cut());
    }

    #[test]
    fn re_marking_replaces_previous_cut_set() {
        let mut state = ClipboardState::new();
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        state.mark_cut(&[PathBuf::from("C:\\dir\\b.txt")]);
        let dec = state.decorator();
        // 旧集合は置き換わる。
        assert!(!dimmed(&dec, "C:\\dir\\a.txt"));
        assert!(dimmed(&dec, "C:\\dir\\b.txt"));
    }

    #[test]
    fn nothing_placed_means_not_owner_and_not_superseded() {
        // 一度もクリップボードへ載せていなければ、終了時フラッシュも薄表示解除も走らせない。
        // （無条件フラッシュは他アプリの遅延データを巻き込むため、既定は「所有していない」）
        let state = ClipboardState::new();
        assert!(!state.owns_clipboard());
        assert!(!state.is_superseded());
    }

    #[test]
    fn mark_copy_records_ownership_without_dimming() {
        // コピーは薄表示しないが、終了時フラッシュのために所有は記録する。
        let mut state = ClipboardState::new();
        state.mark_copy();
        assert!(!state.is_cut_active());
        assert!(!dimmed(&state.decorator(), "C:\\dir\\a.txt"));
        // 記録直後はクリップボードが動いていないので所有したまま。
        assert!(state.owns_clipboard());
        assert!(!state.is_superseded());
    }

    #[test]
    fn preferred_effect_move_bit_decides_paste_mode() {
        use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE};

        // 切り取り（Explorer / #872 いずれも MOVE 単独）。
        assert!(effect_is_move(DROPEFFECT_MOVE.0));
        // 元アプリは候補を複数立てられる。MOVE が含まれていれば移動として扱う（Explorer 準拠）。
        assert!(effect_is_move(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0));
        // コピー・リンク・効果なしは移動ではない＝コピー貼り付け。
        assert!(!effect_is_move(DROPEFFECT_COPY.0));
        assert!(!effect_is_move(DROPEFFECT_LINK.0));
        assert!(!effect_is_move(DROPEFFECT_NONE.0));
    }

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]))
    }

    #[test]
    fn virtual_copy_records_source_without_dimming() {
        // 仮想データ（#874）はコピーのみ。薄表示は付けず、貼り付け用にソースだけ覚える。
        let mut state = ClipboardState::new();
        state.mark_virtual_copy(
            mock_fs(),
            vec![(PathBuf::from("gdrive://1"), "a.txt".to_string())],
            Default::default(),
        );
        assert!(!state.is_cut_active());
        assert!(!dimmed(&state.decorator(), "gdrive://1"));
        let source = state.own_virtual_source().expect("記録されている");
        assert_eq!(source.items.len(), 1);
        assert_eq!(source.items[0].1, "a.txt");
    }

    /// コピー時に確定したタグの出所キー表を覚える（#1319 / #2069）。
    ///
    /// 接続型 FS の `items` は境界形（`/remote/a.txt`）なので、これが無いと貼り付け側が
    /// 出所の付与（`sftp://host/remote/a.txt`）を引けない。貼り付けは選択やペインが変わった
    /// 後にも起きるため、**その時点で一覧やツリーを見に行く形では間に合わない**——コピー時点で
    /// 確定させた表をそのまま写す。
    #[test]
    fn virtual_copy_remembers_the_tag_keys_confirmed_at_copy_time() {
        use std::collections::HashMap;

        let fs = mock_fs();
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            fs.clone(),
            HashMap::from([(
                PathBuf::from("/remote/a.txt"),
                "sftp://host/remote/a.txt".to_string(),
            )]),
        );
        let mut state = ClipboardState::new();
        state.mark_virtual_copy(
            fs,
            vec![(PathBuf::from("/remote/a.txt"), "a.txt".to_string())],
            tag_keys.clone(),
        );
        let source = state.own_virtual_source().expect("記録されている");
        assert_eq!(source.tag_keys, tag_keys);
    }

    #[test]
    fn local_copy_or_cut_replaces_the_virtual_source() {
        // ローカルを載せ直した後も仮想ソースが残っていると、貼り付けが古いクラウド項目を
        // 転送してしまう（クリップボードの中身と食い違う）。
        let mut state = ClipboardState::new();
        state.mark_virtual_copy(
            mock_fs(),
            vec![(PathBuf::from("gdrive://1"), "a.txt".to_string())],
            Default::default(),
        );
        state.mark_copy();
        assert!(state.own_virtual_source().is_none());

        state.mark_virtual_copy(
            mock_fs(),
            vec![(PathBuf::from("gdrive://1"), "a.txt".to_string())],
            Default::default(),
        );
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        assert!(state.own_virtual_source().is_none());
    }

    #[test]
    fn clear_cut_keeps_ownership_record() {
        // 薄表示の解除と「自分が載せたか」は別軸。カット解除後も所有記録は残す
        // （解除は WM_CLIPBOARDUPDATE でも走るが、そこで所有まで失わせると
        //   自前カット直後の通知で終了時フラッシュが効かなくなる）。
        let mut state = ClipboardState::new();
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        assert!(state.owns_clipboard());
        state.clear_cut();
        assert!(!state.is_cut_active());
        assert!(state.owns_clipboard());
    }

    // ---- CF_DIB の組み立て（#1488）----

    /// PBGRA を 1 画素ぶん組む（`u32` は little-endian で B, G, R, A の順）。
    fn px(b: u8, g: u8, r: u8, a: u8) -> u32 {
        u32::from_le_bytes([b, g, r, a])
    }

    /// ヘッダーを飛ばして `y` 行目（出力の並びのまま）の生バイトを取り出す。
    fn dib_row(bytes: &[u8], stride: usize, y: usize) -> &[u8] {
        let header = std::mem::size_of::<BITMAPINFOHEADER>();
        &bytes[header + y * stride..header + (y + 1) * stride]
    }

    /// **出力はボトムアップ。** `CF_DIB` は `biHeight` が正なら先頭行が画像の最下行として
    /// 読まれるので、トップダウンのまま載せると**上下逆さまに貼られる**。
    #[test]
    fn dib_rows_are_bottom_up() {
        // 幅 4（＝詰め物が入らない）・高さ 2。上の行を赤、下の行を青にする。
        let red = px(0, 0, 255, 255);
        let blue = px(255, 0, 0, 255);
        let pixels = vec![red, red, red, red, blue, blue, blue, blue];
        let out = dib_bytes_from_pbgra(&pixels, 4, 2).expect("組み立てられる");
        // 先頭行には画像の最下行（青）が来る。
        assert_eq!(&dib_row(&out, 12, 0)[..3], &[255, 0, 0]);
        assert_eq!(&dib_row(&out, 12, 1)[..3], &[0, 0, 255]);
    }

    /// **乗算済みアルファは白へ合成する。** そのまま載せると、受け側が BGR しか読まないため
    /// 半透明の部分が黒へ沈む（乗算済みなので透明なほど値が 0 に近い）。
    #[test]
    fn premultiplied_pixels_are_composited_over_white() {
        // 完全に透明（乗算済みなので全チャンネル 0）→ 白になる。
        let clear = px(0, 0, 0, 0);
        // 半透明の赤（乗算済み: R = 255 * 0.5 ≒ 128）→ 白と混ざったピンクになる。
        let half_red = px(0, 0, 128, 128);
        // 不透明な黒 → 黒のまま（合成で持ち上がってはいけない）。
        let black = px(0, 0, 0, 255);
        let out = dib_bytes_from_pbgra(&[clear, half_red, black, black], 4, 1).unwrap();
        let row = dib_row(&out, 12, 0);
        assert_eq!(&row[0..3], &[255, 255, 255], "透明は白");
        assert_eq!(&row[3..6], &[127, 127, 255], "半透明の赤は白寄りの赤");
        assert_eq!(&row[6..9], &[0, 0, 0], "不透明な黒は黒のまま");
    }

    /// **行は 4 バイト境界へ詰める。** 24bpp では幅が 4 の倍数でないと詰め物が入り、
    /// 忘れると 1 行ずつずれて**斜めに歪んだ絵**が貼られる。
    #[test]
    fn rows_are_padded_to_four_bytes() {
        // 幅 3 → 3 * 3 = 9 バイトを 12 へ切り上げる。
        let white = px(255, 255, 255, 255);
        let out = dib_bytes_from_pbgra(&[white; 6], 3, 2).unwrap();
        let header = std::mem::size_of::<BITMAPINFOHEADER>();
        assert_eq!(out.len(), header + 12 * 2, "行あたり 12 バイト × 2 行");
        // 詰め物の 3 バイトは触らない（ゼロのまま）。
        assert_eq!(&dib_row(&out, 12, 0)[9..12], &[0, 0, 0]);
    }

    /// ヘッダーが宣言する画素の量と、実際に載せたバイト数が一致する。
    #[test]
    fn the_header_declares_the_actual_payload_size() {
        let white = px(255, 255, 255, 255);
        let out = dib_bytes_from_pbgra(&[white; 6], 3, 2).unwrap();
        let header = std::mem::size_of::<BITMAPINFOHEADER>();
        // SAFETY: 直前に同じ型を書き込んだバッファの先頭を読み戻すだけ。
        let bih: BITMAPINFOHEADER =
            unsafe { std::ptr::read_unaligned(out.as_ptr() as *const BITMAPINFOHEADER) };
        assert_eq!(bih.biSize, header as u32);
        assert_eq!(bih.biWidth, 3);
        assert_eq!(bih.biHeight, 2, "正 = ボトムアップ");
        assert_eq!(bih.biBitCount, 24);
        assert_eq!(bih.biPlanes, 1);
        assert_eq!(bih.biSizeImage as usize, out.len() - header);
    }

    /// 寸法と画素数が食い違う入力では何も返さない（境界外を読まない）。
    #[test]
    fn a_short_or_degenerate_source_yields_nothing() {
        let white = px(255, 255, 255, 255);
        assert!(
            dib_bytes_from_pbgra(&[white; 3], 4, 2).is_none(),
            "画素不足"
        );
        assert!(dib_bytes_from_pbgra(&[white], 0, 1).is_none());
        assert!(dib_bytes_from_pbgra(&[white], 1, 0).is_none());
        assert!(dib_bytes_from_pbgra(&[white], -1, 1).is_none());
    }
}
