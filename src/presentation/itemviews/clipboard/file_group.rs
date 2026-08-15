//! 他アプリの仮想ファイル（`CFSTR_FILEDESCRIPTORW` + `CFSTR_FILECONTENTS`）の受け入れ（#874）。
//!
//! Outlook の添付やメール本体、圧縮ソフトのプレビューなど、実体パスを持たないデータは `CF_HDROP`
//! では渡らず、記述子（何が何バイトあるか）と本体（`lindex` 指定で 1 件ずつ引く）に分かれて
//! クリップボードへ載る。ここでは記述子を読んで**一時ディレクトリへ実体化**し、以降は
//! ローカルファイルの貼り付け（#873）と同じ `evaluate_drop` → `submit_transfer` の経路へ流す。
//! 宛先がクラウドでも既存のクロス FS 転送がそのまま使えるのが、この形に寄せる理由。
//!
//! 実体化は **UI スレッド上で同期的に**行う。`IDataObject` は取得したアパートメントに属し、
//! ワーカースレッドへ渡すにはマーシャリング（`CoMarshalInterThreadInterfaceInStream`）が要る一方、
//! この経路の実データはメール添付が主で小さいため、複雑さに見合わないと判断した。巨大なデータを
//! 載せるアプリからの貼り付けでは、実体化の間 UI が止まる。
//!
//! 逆向き（NextFiler のクラウド／アーカイブを他アプリへ渡す側）は
//! [`super::set_clipboard_virtual`] と [`virtual_data_object`](crate::presentation::itemviews::virtual_data_object)。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::StructuredStorage::{IStorage, StgCreateDocfile};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, IStream, STGM_CREATE, STGM_READWRITE,
    STGM_SHARE_EXCLUSIVE, TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{OleGetClipboard, ReleaseStgMedium};
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FD_ATTRIBUTES, FILEDESCRIPTORW,
};
use windows::core::HSTRING;

/// クリップボードの仮想ファイル群を一時ディレクトリへ実体化した結果（#874）。
pub struct MaterializedGroup {
    /// 実体化先の一時ディレクトリ。転送ジョブの完了後に呼び出し側が削除する。
    pub temp_dir: PathBuf,
    /// 転送のソースになる top-level の絶対パス（`temp_dir` 直下）。空にはならない。
    pub paths: Vec<PathBuf>,
}

/// 記述子 1 件分（実体化に必要な情報だけ）。
struct GroupEntry {
    /// グループ内の相対パス（区切り正規化・安全性検証済み）。
    rel_path: PathBuf,
    is_dir: bool,
}

/// クリップボードに仮想ファイル群（`CFSTR_FILEDESCRIPTORW`）が載っているか。メニューの活性
/// 判定から呼ぶため、クリップボードを開かない `IsClipboardFormatAvailable` で確かめる。
pub fn clipboard_has_file_group() -> bool {
    let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) };
    cf != 0 && unsafe { IsClipboardFormatAvailable(cf) }.is_ok()
}

/// クリップボードの仮想ファイル群を一時ディレクトリへ実体化する（#874）。載っていない・記述子が
/// 読めない・1 件も実体化できなかったときは `None`（作りかけの一時ディレクトリは消す）。
///
/// # Safety 前提
///
/// COM/OLE 初期化済みの UI スレッドから呼ぶこと（`OleGetClipboard` は STA COM を要求する）。
pub fn materialize_clipboard_file_group() -> Option<MaterializedGroup> {
    let data = unsafe { OleGetClipboard() }.ok()?;
    let entries = read_descriptors(&data)?;
    if entries.is_empty() {
        return None;
    }

    let temp_dir = create_temp_dir()?;
    let single = entries.len() == 1;
    // top-level 単位でバケット（一時サブディレクトリ `temp_dir/<n>/`）へ分離する。
    // `FILEGROUPDESCRIPTORW` は同名エントリを複数含み得る（Outlook で同名添付を複数コピー等）。
    // 全部を `temp_dir/<name>` へ書くと後のエントリが先を無言で上書きし、`top_level_names` の
    // 重複排除で「成功扱いのまま 1 件だけ転送」になる。バケットで分ければ欠落なく転送できる
    // （宛先での同名衝突は既存のクロス FS 転送が上書き確認で捌く）。
    let (bucket_of, top_names) = assign_buckets(&entries);

    let mut ok = true;
    for (index, entry) in entries.iter().enumerate() {
        let dest = temp_dir
            .join(bucket_of[index].to_string())
            .join(&entry.rel_path);
        if entry.is_dir {
            ok = fs::create_dir_all(&dest).is_ok();
        } else {
            ok = dest.parent().is_none_or(|p| fs::create_dir_all(p).is_ok())
                && write_contents(&data, index, single, &dest);
        }
        if !ok {
            log::warn!(
                "clipboard file group: failed to materialize {}",
                entry.rel_path.display()
            );
            break;
        }
    }
    if !ok {
        // 一部だけ貼り付いた状態は「成功したように見えて中身が欠けている」ため作らない。
        let _ = fs::remove_dir_all(&temp_dir);
        return None;
    }

    let paths: Vec<PathBuf> = top_names
        .iter()
        .enumerate()
        .map(|(bucket, name)| temp_dir.join(bucket.to_string()).join(name))
        .collect();
    if paths.is_empty() {
        let _ = fs::remove_dir_all(&temp_dir);
        return None;
    }
    Some(MaterializedGroup { temp_dir, paths })
}

/// `CFSTR_FILEDESCRIPTORW`（`FILEGROUPDESCRIPTORW`）を読んで記述子一覧にする。
///
/// 中身は他アプリが作ったブロックなので、宣言された件数を鵜呑みにせず**実サイズと突き合わせる**。
/// 相対名の検証（[`sanitize_rel_path`]）に 1 件でも落ちたら、一部だけ展開して残りを黙って捨てる
/// のではなくグループ全体を諦める（`None`）。
fn read_descriptors(data: &IDataObject) -> Option<Vec<GroupEntry>> {
    let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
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
        let entries = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let size = GlobalSize(medium.u.hGlobal);
            let p = GlobalLock(medium.u.hGlobal) as *const u8;
            if p.is_null() {
                None
            } else {
                let parsed = parse_group_descriptor(p, size);
                let _ = GlobalUnlock(medium.u.hGlobal);
                parsed
            }
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        entries
    }
}

/// `FILEGROUPDESCRIPTORW`（`cItems` + `FILEDESCRIPTORW` 配列, ともに `packed(1)`）を解釈する。
/// `size` はブロックの実バイト数で、宣言件数がこれを超えていたら壊れたデータとして `None`。
///
/// # Safety
///
/// `p` は少なくとも `size` バイト読める有効なポインタであること。
unsafe fn parse_group_descriptor(p: *const u8, size: usize) -> Option<Vec<GroupEntry>> {
    let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
    if size < 4 {
        return None;
    }
    let count = unsafe { std::ptr::read_unaligned(p as *const u32) } as usize;
    if count == 0 || size < 4 + count.checked_mul(fd_size)? {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        // packed 構造体なので未アライン読みで丸ごとコピーしてから参照する。
        let fd: FILEDESCRIPTORW =
            unsafe { std::ptr::read_unaligned(p.add(4 + i * fd_size) as *const FILEDESCRIPTORW) };
        let name_chars = fd.cFileName;
        let end = name_chars.iter().position(|&c| c == 0).unwrap_or(260);
        let name = String::from_utf16_lossy(&name_chars[..end]);
        let rel_path = sanitize_rel_path(&name)?;
        // 属性は `FD_ATTRIBUTES` が立っているときだけ意味を持つ。フラグを見ずに読むと、
        // 属性を埋めない送り手の未初期化値をディレクトリ指定と誤読し、本体のあるファイルを
        // 空フォルダーとして作ってしまう。
        let has_attrs = fd.dwFlags & FD_ATTRIBUTES.0 as u32 != 0;
        out.push(GroupEntry {
            rel_path,
            is_dir: has_attrs && fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
        });
    }
    Some(out)
}

/// グループ内相対名を検証して `PathBuf` にする。想定外なら `None`。
///
/// `cFileName` は送り手のアプリが自由に書ける文字列なので、そのまま一時ディレクトリへ join すると
/// `..\..\` や `C:\` で**ディレクトリ外へ書き出せてしまう**。区切りは `\` / `/` の両方を受け、
/// 各成分が空・`.`・`..`・ドライブ指定（`:` を含む）のいずれかなら弾く。
fn sanitize_rel_path(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let mut components = 0usize;
    for part in name.split(['\\', '/']) {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return None;
        }
        out.push(part);
        components += 1;
    }
    if components == 0 { None } else { Some(out) }
}

/// 各エントリを top-level 単位のバケットへ割り当てる。返り値は `(エントリ→バケット番号,
/// バケット順の top-level 名)`。バケット数は `top_names.len()`。各エントリは必ずどれかのバケットに
/// 属し、その top-level が返却 `paths` に含まれる（＝どの記述子も転送から漏れない）。
///
/// 新しいバケットを開始する条件は次のいずれか。`FILEGROUPDESCRIPTORW` の記述子順（親→子の慣習）に
/// 依存せず、先頭コンポーネントだけで判定する。
///
/// - 単一コンポーネント（`a.txt` / `dir`）: それ自身が top-level。同名が連続しても必ず分ける。
/// - 先頭コンポーネントが直前バケットの top-level 名と異なる（`dir1\a` の次に `dir2\b`）:
///   親ディレクトリ記述子を持たないグループでも各 top-level を取りこぼさない。
/// - 同じ `rel_path` が現在のバケットに既出（`dir\a` の次にまた `dir\a`）: 親記述子の無い同名
///   フォルダー 2 つを別バケットに分け、実体化時の上書きを防ぐ。
///
/// 先頭が子から始まる異常な並びでも、その子の先頭コンポーネントを top-level 名としてバケットを
/// 開始する（黙って捨てない）。
fn assign_buckets(entries: &[GroupEntry]) -> (Vec<usize>, Vec<PathBuf>) {
    use std::collections::HashSet;

    let mut bucket_of = Vec::with_capacity(entries.len());
    let mut top_names: Vec<PathBuf> = Vec::new();
    // 現在のバケットに実体化済みの rel_path（完全同一パスの再出現で新バケットへ割る判定用）。
    let mut seen_in_bucket: HashSet<PathBuf> = HashSet::new();
    for entry in entries {
        // `sanitize_rel_path` を通っているので先頭コンポーネントは必ず存在する。
        let first = PathBuf::from(
            entry
                .rel_path
                .components()
                .next()
                .expect("sanitized rel_path has at least one component")
                .as_os_str(),
        );
        let is_top = entry.rel_path.components().count() == 1;
        let start_new = top_names.is_empty()
            || is_top
            || top_names.last() != Some(&first)
            || seen_in_bucket.contains(&entry.rel_path);
        if start_new {
            top_names.push(first);
            seen_in_bucket.clear();
        }
        seen_in_bucket.insert(entry.rel_path.clone());
        bucket_of.push(top_names.len() - 1);
    }
    (bucket_of, top_names)
}

/// `lindex = index` の `CFSTR_FILECONTENTS` を `dest` へ書き出す。成功で `true`。
///
/// 媒体は送り手が選ぶため 3 種すべて要求する。`IStream`（一般的なファイル）、`HGLOBAL`（小さい
/// データ）、`IStorage`（Outlook のメール本体など複合ドキュメント）。
///
/// `single`（グループが 1 件だけ）のときは `lindex = -1` での再取得も試す。`lindex` は本来
/// グループ内の何番目かを指すが、単一データとして載せる送り手（.NET の `DataObject` や
/// `OleFlushClipboard` 後の静的データ）は添字付き要求を `DV_E_FORMATETC` で断り、
/// 「全体」を指す `-1` でしか渡さない。複数件のときは同じ中身を全エントリへ書いてしまうため
/// フォールバックしない。
fn write_contents(data: &IDataObject, index: usize, single: bool, dest: &Path) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILECONTENTS) } as u16;
    if cf == 0 {
        return false;
    }
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: index as i32,
        tymed: (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0 | TYMED_ISTORAGE.0) as u32,
    };
    unsafe {
        let fetched = data.GetData(&fmt).or_else(|e| {
            if single {
                data.GetData(&FORMATETC { lindex: -1, ..fmt })
            } else {
                Err(e)
            }
        });
        let Ok(mut medium) = fetched else {
            return false;
        };
        let tymed = medium.tymed;
        let ok = if tymed == TYMED_ISTREAM.0 as u32 {
            match medium.u.pstm.as_ref() {
                Some(stream) => write_stream(stream, dest),
                None => false,
            }
        } else if tymed == TYMED_HGLOBAL.0 as u32 {
            let size = GlobalSize(medium.u.hGlobal);
            let p = GlobalLock(medium.u.hGlobal) as *const u8;
            if p.is_null() {
                false
            } else {
                let bytes = std::slice::from_raw_parts(p, size);
                let ok = fs::write(dest, bytes).is_ok();
                let _ = GlobalUnlock(medium.u.hGlobal);
                ok
            }
        } else if tymed == TYMED_ISTORAGE.0 as u32 {
            match medium.u.pstg.as_ref() {
                Some(storage) => write_storage(storage, dest),
                None => false,
            }
        } else {
            false
        };
        ReleaseStgMedium(&mut medium);
        ok
    }
}

/// `IStream` の残り全体を `dest` へ書き出す。成功で `true`。
///
/// `Read` は要求より少なく返してよい（`S_FALSE`）。0 バイト返却を終端とみなす。
fn write_stream(stream: &IStream, dest: &Path) -> bool {
    let Ok(mut file) = fs::File::create(dest) else {
        return false;
    };
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut read: u32 = 0;
        let hr = unsafe {
            stream.Read(
                buf.as_mut_ptr() as *mut std::ffi::c_void,
                buf.len() as u32,
                Some(&mut read),
            )
        };
        if hr.is_err() {
            return false;
        }
        if read == 0 {
            break;
        }
        if file.write_all(&buf[..read as usize]).is_err() {
            return false;
        }
    }
    file.flush().is_ok()
}

/// `IStorage`（複合ドキュメント）を `dest` へ複合ファイルとして書き出す。成功で `true`。
fn write_storage(storage: &IStorage, dest: &Path) -> bool {
    let path = HSTRING::from(dest.as_os_str());
    let mode = STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE;
    let Ok(dest_storage) = (unsafe { StgCreateDocfile(&path, mode, None) }) else {
        return false;
    };
    unsafe {
        if storage.CopyTo(None, None, &dest_storage).is_err() {
            return false;
        }
        dest_storage.Commit(0).is_ok()
    }
}

/// 実体化先の一時ディレクトリを作る。他プロセス・同プロセスの連続貼り付けと衝突しないよう、
/// プロセス ID・時刻・単調増加のカウンターを混ぜた名前にする。
fn create_temp_dir() -> Option<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static SEQ: AtomicU32 = AtomicU32::new(0);

    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("nextfiler-paste-{pid}-{stamp}-{seq}"));
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(rel: &str, is_dir: bool) -> GroupEntry {
        GroupEntry {
            rel_path: sanitize_rel_path(rel).expect("valid rel path"),
            is_dir,
        }
    }

    #[test]
    fn sanitize_accepts_nested_names_and_normalizes_separators() {
        assert_eq!(
            sanitize_rel_path("dir\\sub\\a.txt"),
            Some(PathBuf::from("dir").join("sub").join("a.txt"))
        );
        // 送り手が `/` 区切りで書いてくることもある。
        assert_eq!(
            sanitize_rel_path("dir/a.txt"),
            Some(PathBuf::from("dir").join("a.txt"))
        );
    }

    #[test]
    fn sanitize_rejects_escapes_out_of_the_temp_dir() {
        // 親への遡上・絶対パス・ドライブ指定は一時ディレクトリの外へ書けてしまう。
        assert_eq!(sanitize_rel_path(".."), None);
        assert_eq!(sanitize_rel_path("..\\..\\evil.txt"), None);
        assert_eq!(sanitize_rel_path("C:\\evil.txt"), None);
        assert_eq!(sanitize_rel_path("\\evil.txt"), None);
        assert_eq!(sanitize_rel_path("dir\\.\\a.txt"), None);
        assert_eq!(sanitize_rel_path(""), None);
    }

    /// `FILEGROUPDESCRIPTORW`（`cItems` + 記述子配列）のバイト列を組み立てる。送り手アプリが
    /// 載せてくるブロックの再現。
    fn group_bytes(items: &[(&str, bool)]) -> Vec<u8> {
        let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
        let mut buf = Vec::with_capacity(4 + items.len() * fd_size);
        buf.extend_from_slice(&(items.len() as u32).to_le_bytes());
        for (name, is_dir) in items {
            let mut fd = FILEDESCRIPTORW {
                dwFlags: FD_ATTRIBUTES.0 as u32,
                dwFileAttributes: if *is_dir {
                    FILE_ATTRIBUTE_DIRECTORY.0
                } else {
                    0
                },
                ..Default::default()
            };
            let mut chars = [0u16; 260];
            for (i, c) in name.encode_utf16().take(259).enumerate() {
                chars[i] = c;
            }
            fd.cFileName = chars;
            let bytes =
                unsafe { std::slice::from_raw_parts(&fd as *const _ as *const u8, fd_size) };
            buf.extend_from_slice(bytes);
        }
        buf
    }

    #[test]
    fn parses_names_and_directory_flag_from_group_descriptor() {
        let buf = group_bytes(&[("dir", true), ("dir\\a.txt", false)]);
        let parsed = unsafe { parse_group_descriptor(buf.as_ptr(), buf.len()) }.expect("parsed");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].rel_path, PathBuf::from("dir"));
        assert!(parsed[0].is_dir);
        assert_eq!(parsed[1].rel_path, PathBuf::from("dir").join("a.txt"));
        assert!(!parsed[1].is_dir);
    }

    #[test]
    fn directory_attribute_is_ignored_without_the_attributes_flag() {
        // `FD_ATTRIBUTES` を立てない送り手の `dwFileAttributes` は未初期化値であり得る。
        // それをディレクトリ指定と誤読すると、本体のあるファイルを空フォルダーとして作ってしまう。
        let mut buf = group_bytes(&[("a.txt", true)]);
        let flags_at = 4; // cItems の直後が dwFlags
        buf[flags_at..flags_at + 4].copy_from_slice(&0u32.to_le_bytes());
        let parsed = unsafe { parse_group_descriptor(buf.as_ptr(), buf.len()) }.expect("parsed");
        assert!(!parsed[0].is_dir);
    }

    #[test]
    fn rejects_group_descriptor_shorter_than_declared_count() {
        // 件数だけ大きく宣言されたブロックを信じると、確保外を記述子として読んでしまう。
        let buf = group_bytes(&[("a.txt", false)]);
        let truncated = &buf[..buf.len() - 1];
        assert!(unsafe { parse_group_descriptor(truncated.as_ptr(), truncated.len()) }.is_none());
        // ヘッダーだけ・空グループも受け付けない。
        assert!(unsafe { parse_group_descriptor(buf.as_ptr(), 2) }.is_none());
        let empty = group_bytes(&[]);
        assert!(unsafe { parse_group_descriptor(empty.as_ptr(), empty.len()) }.is_none());
    }

    #[test]
    fn rejects_whole_group_when_any_name_escapes_the_temp_dir() {
        // 1 件でも危険な名前があれば、安全な残りだけ展開して成功に見せず全体を諦める。
        let buf = group_bytes(&[("ok.txt", false), ("..\\evil.txt", false)]);
        assert!(unsafe { parse_group_descriptor(buf.as_ptr(), buf.len()) }.is_none());
    }

    #[test]
    fn buckets_group_a_folder_with_its_descendants() {
        // フォルダーとその子孫は 1 バケットにまとまり、次の top-level から新バケットになる。
        let entries = vec![
            entry("dir", true),
            entry("dir\\a.txt", false),
            entry("dir\\sub\\b.txt", false),
            entry("c.txt", false),
        ];
        let (bucket_of, top_names) = assign_buckets(&entries);
        assert_eq!(bucket_of, vec![0, 0, 0, 1]);
        assert_eq!(
            top_names,
            vec![PathBuf::from("dir"), PathBuf::from("c.txt")]
        );
    }

    #[test]
    fn same_named_top_levels_land_in_separate_buckets() {
        // ここが本 Issue の肝: 同名の top-level を同じパスへ上書きせず、別バケットへ分離する。
        // 同名ファイル 2 つ。
        let (bucket_of, top_names) =
            assign_buckets(&[entry("a.txt", false), entry("a.txt", false)]);
        assert_eq!(bucket_of, vec![0, 1]);
        assert_eq!(top_names.len(), 2);
        assert_eq!(top_names[0], PathBuf::from("a.txt"));
        assert_eq!(top_names[1], PathBuf::from("a.txt"));

        // 同名フォルダー 2 つ（各々に子）。子は直近の top-level バケットへ入る。
        let entries = vec![
            entry("dir", true),
            entry("dir\\a.txt", false),
            entry("dir", true),
            entry("dir\\a.txt", false),
        ];
        let (bucket_of, top_names) = assign_buckets(&entries);
        assert_eq!(bucket_of, vec![0, 0, 1, 1]);
        assert_eq!(top_names.len(), 2);
    }

    #[test]
    fn bucket_starts_even_if_a_child_comes_first() {
        // 異常な並び（先頭が子）でも 1 バケットは開始する（黙って捨てない）。
        let (bucket_of, top_names) = assign_buckets(&[entry("dir\\a.txt", false)]);
        assert_eq!(bucket_of, vec![0]);
        assert_eq!(top_names, vec![PathBuf::from("dir")]);
    }

    #[test]
    fn distinct_top_levels_without_parent_descriptors_are_all_returned() {
        // 親ディレクトリ記述子を持たないグループ（先頭コンポーネントが違う子だけ）でも、
        // 各 top-level を取りこぼさない。記述子順の親→子慣習に依存しないことの回帰テスト。
        let entries = vec![entry("dir1\\a.txt", false), entry("dir2\\b.txt", false)];
        let (bucket_of, top_names) = assign_buckets(&entries);
        assert_eq!(bucket_of, vec![0, 1]);
        assert_eq!(
            top_names,
            vec![PathBuf::from("dir1"), PathBuf::from("dir2")]
        );
    }

    #[test]
    fn same_path_children_without_parent_descriptors_split_into_buckets() {
        // 親記述子の無い同名フォルダー 2 つ（完全同一 rel_path が再出現）も別バケットへ分け、
        // 実体化時に上書きしない。
        let entries = vec![entry("dir\\a.txt", false), entry("dir\\a.txt", false)];
        let (bucket_of, top_names) = assign_buckets(&entries);
        assert_eq!(bucket_of, vec![0, 1]);
        assert_eq!(top_names, vec![PathBuf::from("dir"), PathBuf::from("dir")]);
    }
}
