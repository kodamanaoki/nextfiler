//! ファイルの分割と結合（#868）。
//!
//! [`FileSystem::open_read`] と [`WritableFileSystem::open_write`] だけを相手にし、どの FS から
//! 来たストリームかは問わない。圧縮（`CompressibleFileSystem`）のように FS の能力として
//! 足さないのは、分割・結合が**形式を持たない純粋なバイト操作**だからで、この 2 つを備えた
//! FS（ローカル・クラウド・接続型）なら実装を 1 本で共有できる。ジョブ側から見た形は
//! `job_manager` のストリーミングコピー（`cross_fs_copy_items`）と同じ。
//!
//! ## 規約（[`split_size`] が単一ソース）
//!
//! パート名は**元の実名 + `.001`**（`report.pdf` → `report.pdf.001`）。拡張子を落とさない
//! ので、結合は `.NNN` を剥がすだけで元の名前が無損失で戻る。
//!
//! ## 途中で失敗したら何も残さない
//!
//! 分割・結合とも、**エラーやキャンセルで抜けるときは自分が作ったものを消す**。半端に残った
//! `.001` は「揃っていない連番」として結合側の入力になり得るし、途中までの結合結果は中身が
//! 欠けたファイルそのもの。元ファイルには触れないので、消しても失うものは無い。
//!
//! [`FileSystem::open_read`]: crate::domain::file_system::FileSystem::open_read
//! [`WritableFileSystem::open_write`]: crate::domain::file_system::WritableFileSystem::open_write
//! [`split_size`]: crate::domain::split_size

use crate::application::source_spool::{spool_into, spool_source};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, FileSystem, FileType, ProgressInfo, WritableFileSystem, collect_directory,
};
use crate::domain::fs_boundary_path::{is_plain_child_name, join_child};
use crate::domain::split_size::{MAX_PARTS, parse_part_name, part_name};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// 1 回の `read` / `write` で運ぶバイト数。
///
/// ストリーミングコピー（8 KiB）より大きく取るのは、分割・結合が 1 ファイルを端から端まで
/// 流すだけで、チャンクごとに増える判断（競合確認・項目の切り替え）が無いため。64 KiB は
/// ハッシュ計算（`file_hash`）と揃えてあり、キャンセルの応答性と読み書き効率の折り合い。
const CHUNK_SIZE: usize = 64 * 1024;

/// 進捗コールバックの型（`FileSystem` の各操作と同じ形）。
type ProgressFn<'a> = Option<&'a (dyn Fn(ProgressInfo) + Send + Sync)>;

/// 列挙した 1 項目のうち、分割・結合が使うぶんだけ。
pub(crate) struct DirEntry {
    /// 列挙の表示名。同名キーが複数あるとき、完全一致を選ぶのに使う。
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) size: u64,
    pub(crate) is_file: bool,
    /// リンク（シンボリックリンク・ジャンクション・その他の opaque な reparse point）か。
    /// 分割・結合は見ない。チェックサムの検証が、基準のフォルダーの外へ辿らないために使う（#2634）。
    ///
    /// 属性ビットとドメインの種別を両方見る。SFTP / FTP はリンクを `FileType::Symlink` +
    /// `attributes = 0` で返すので、属性だけでは素通りする（重複検索の走査と同じ規則）。
    /// 名前代理（ジャンクション・シンボリックリンク）に限らず、中身を透過的に読めない reparse
    /// （HSM・DFS・AppExecLink 等）も含む——他の走査が「辿らない」とする範囲と同じ。
    /// 中身を透過的に読める tag（重複除去など）は実体なのでリンクとしない（#2402）。
    pub(crate) is_link: bool,
}

/// キャンセル済みなら `true`。トークンが無いときは常に `false`。
fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.is_some_and(|t| t.load(Ordering::Relaxed))
}

/// 作ってしまったファイルを消す（後始末専用の best-effort）。
///
/// 恒久削除を宣言している FS（ローカル等）ではごみ箱を経由しない。**自分が今作った半端な
/// 中間物**を片付けるだけなので、ユーザーのごみ箱に置いても復元する意味が無く、むしろ
/// 「消した覚えのないもの」が溜まる。宣言していない FS では通常削除へ落ちる。
///
/// ここでの失敗は握り潰す。呼び出し側は既に別のエラー（またはキャンセル）を返す途中で、
/// 後始末の失敗でそれを差し替えると原因が消える。
pub(crate) fn cleanup(w_fs: &dyn WritableFileSystem, paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let result = if w_fs.supports_permanent_delete() {
        w_fs.delete_items_permanently(paths, None, None, None, None)
    } else {
        w_fs.delete_items(paths, None, None, None, None).map(|_| ())
    };
    if let Err(e) = result {
        log::warn!("作りかけの出力の後始末に失敗（{} 件）: {e}", paths.len());
    }
}

/// `dir` 直下の項目を「名前キー → [`DirEntry`]」で引ける表にする。
///
/// 合成パスの [`exists`](FileSystem::exists) で済ませないのは、フラット id の FS
/// （`gdrive://{id}` / `box://{id}`）では `{dir}/{name}` が有効な id にならず**常に存在しない**
/// と答えるため（#774 と同型）。1 回の列挙なら階層パスの FS でも往復が増えない。
///
/// キーは FS の名前規則（[`NameEquivalence`]）で畳む。Windows ローカルで `A.TXT.001` と
/// `a.txt.001` を別物と見ると、既存パートの検出をすり抜けて上書きしてしまう。
///
/// フォルダーも載せる。名前の衝突判定はファイルに限らないし、逆に**結合の入力はファイルだけ**
/// に絞る必要がある（`report.pdf.002` という名前のフォルダーをパートと見なすと、サイズ 0 の
/// 項目として黙って飛ばされ、中身の欠けたファイルができる）。
///
/// **同名の項目は畳まずに全部持つ。** Google Drive は同じフォルダーに**完全に同じ名前**の
/// 項目を複数置ける（#466 / #774）。1 件へ潰すと、`report.pdf.001` が 2 つあるときに列挙順で
/// どちらか一方だけが読まれ、別々の分割のパートが混ざった「成功したように見える壊れた出力」が
/// できる（#868 レビュー P1）。曖昧なまま進めないよう、件数は呼び出し側で見る。
///
/// [`NameEquivalence`]: crate::domain::file_system::NameEquivalence
pub(crate) fn index_directory(
    fs: &dyn FileSystem,
    dir: &Path,
) -> Result<HashMap<String, Vec<DirEntry>>, AppError> {
    let equivalence = fs.name_equivalence();
    let mut index: HashMap<String, Vec<DirEntry>> = HashMap::new();
    for item in collect_directory(fs, dir)? {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        let is_link = item.file_type == FileType::Symlink || item.is_opaque_reparse_point();
        index
            .entry(equivalence.name_key(&item.name))
            .or_default()
            .push(DirEntry {
                is_link,
                name: item.name,
                path: item.path,
                size: item.size,
                // 「ファイルである」ではなく「ディレクトリでない」で判定する。書庫
                // （[`FileType::Archive`]）や symlink も中身を読める実体で、`File` だけに
                // 絞ると `report.zip.001` のようなパートを取りこぼす。
                is_file: !item.file_type.is_dir(),
            });
    }
    Ok(index)
}

/// 書き込み先のハンドルを用意する。
///
/// id ベースの FS（Google Drive）は書き込み前に実体を作らないと id が得られないため、
/// [`create_file`](WritableFileSystem::create_file) の戻り値を使う。階層パスの FS は
/// [`join_child`] で組んだパスをそのまま渡す（`dest_dir.join(name)` は Windows で `\` を挿し、
/// URL / サーバー絶対パス / id チェーンに対して規約を破る。#1086 と同型）。
fn prepare_target(
    w_fs: &dyn WritableFileSystem,
    dest_dir: &Path,
    name: &str,
) -> Result<PathBuf, AppError> {
    if w_fs.requires_create_before_write() {
        w_fs.create_file(dest_dir, name, None)
    } else {
        Ok(join_child(dest_dir, name))
    }
}

/// この FS の書き込み能力。持たない FS（アーカイブ内など）はここで弾く。
pub(crate) fn writable(fs: &dyn FileSystem) -> Result<&dyn WritableFileSystem, AppError> {
    fs.as_writable().ok_or(AppError::Unsupported)
}

/// `src` を `part_size` バイトずつに分けて `dest_dir` へ書き出す。
///
/// `base_name` は出力パートの基底名で、`base_name.001`, `base_name.002`, … が作られる。
/// `total_bytes` は進捗の分母（元ファイルのサイズ）で、実際の書き出しは**ストリームの終端まで**
/// 行う。分母が実サイズとずれていても中身が欠けることはない。`size_display` はユーザーが
/// 指定したサイズの綴りで、パート数が多すぎるときのエラー文へそのまま差し込む。
///
/// 出所の読み取りを閉じないと書けない FS（WPD。#2800）では出所を先に一時ファイルへ読み切り、
/// パート数と名前の確認は**読み切った実長**でやり直す（一覧の大きさは古い・0 でありうる）。
/// そのときの進捗の分母は「長さ×2」（読み切り中は `total_bytes`×2、書き込み中は実長×2）。
///
/// 戻り値は作成したパートのパス（連番順）。
///
/// 既存のパートがあれば **1 バイトも書かずに** [`AppError::AlreadyExists`] を返す。上書きすると
/// 「前回の分割の残骸と今回のパートが混ざった連番」ができ、結合すると壊れたファイルになる。
#[allow(clippy::too_many_arguments)]
pub fn split_file(
    fs: &dyn FileSystem,
    src: &Path,
    base_name: &str,
    dest_dir: &Path,
    total_bytes: u64,
    part_size: u64,
    size_display: &str,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<PathBuf>, AppError> {
    let w_fs = writable(fs)?;
    // 出力名は**カレント直下の 1 セグメント**でなければならない。`join_child` は渡された綴りを
    // そのまま連結するだけなので、`..\important` や `C:\Windows\x` を通すとカレント外を指し、
    // 下の「同じフォルダーに同名が無いか」では検出できないまま既存ファイルを切り詰める
    // （#868 レビュー P1）。
    if !is_plain_child_name(base_name) {
        return Err(AppError::InvalidFileName(base_name.to_string()));
    }
    if part_size == 0 {
        return Err(AppError::SplitTooManyParts(size_display.to_string()));
    }

    // 空ファイルでも 1 個は作る（`.001` が 0 バイト）。結合すれば元どおり空で戻る。
    let expected_parts = total_bytes.div_ceil(part_size).max(1);
    if expected_parts > MAX_PARTS {
        return Err(AppError::SplitTooManyParts(size_display.to_string()));
    }

    let equivalence = fs.name_equivalence();
    let existing = index_directory(fs, dest_dir)?;
    let taken = |name: &str| existing.contains_key(&equivalence.name_key(name));

    // 書き始める前に、これから作る名前が空いていることを**まとめて**確かめる。1 個ずつ
    // 確かめながら進めると、途中で衝突に気づいたときには既にパートが出来ている。
    for index in 1..=expected_parts {
        let name = part_name(base_name, index);
        if taken(&name) {
            return Err(AppError::AlreadyExists(name));
        }
    }

    // **出所の読み取りを閉じないと書き込めない FS**（WPD。#2800）は、パートを 1 個も作る前に
    // 出所を一時ファイルへ読み切って読み取りを閉じる。分割は常に同じ FS の中で読み書きするので、
    // 宛先がどこかを問う必要は無い（#2796 の転送は同一インスタンスかも見る）。
    let mut created: Vec<PathBuf> = Vec::new();
    let result = if w_fs.needs_source_closed_before_write() {
        let (mut file, len) = spool_split_source(
            fs,
            src,
            base_name,
            total_bytes,
            expected_parts,
            progress,
            cancel,
        )?;
        // 一覧の大きさは古い・0（`WPD_OBJECT_SIZE` を返さない端末）でありうる。実長で
        // パート数を数え直し、増えたぶんの名前もまとめて確かめる（書き始める前に。上と同じ理由）。
        let expected_parts = len.div_ceil(part_size).max(1);
        if expected_parts > MAX_PARTS {
            return Err(AppError::SplitTooManyParts(size_display.to_string()));
        }
        for index in 1..=expected_parts {
            let name = part_name(base_name, index);
            if taken(&name) {
                return Err(AppError::AlreadyExists(name));
            }
        }
        split_stream(
            &mut file,
            w_fs,
            base_name,
            dest_dir,
            SplitBytes {
                progress_total: len.saturating_mul(2),
                progress_offset: len,
                exact_len: Some(len),
            },
            part_size,
            expected_parts,
            size_display,
            &taken,
            progress,
            cancel,
            &mut created,
        )
    } else {
        // reader はこのブロックで落とす。後始末（`cleanup`）は読み取りを閉じてから走らせる。
        let mut reader = fs.open_read(src)?;
        split_stream(
            &mut *reader,
            w_fs,
            base_name,
            dest_dir,
            SplitBytes {
                progress_total: total_bytes,
                progress_offset: 0,
                exact_len: None,
            },
            part_size,
            expected_parts,
            size_display,
            &taken,
            progress,
            cancel,
            &mut created,
        )
    };

    match result {
        Ok(()) => Ok(created),
        Err(e) => {
            cleanup(w_fs, &created);
            Err(e)
        }
    }
}

/// 分割の出所を一時ファイルへ読み切り、先頭へ巻き戻した `(ファイル, 実長)` を返す（#2800）。
///
/// 進捗は 1 本のバーで単調にする（#2796 の転送と同じ形）: 分母を「長さ×2」とし、読み切りが
/// 前半、パートの書き込みが後半（[`SplitBytes::progress_offset`]）。読み切る前は実長が
/// 分からないので一覧の大きさ（`total_bytes`）の 2 倍で出す。一覧が 0 と答える端末では読み切りの
/// 間バーが動かず、書き込みに入ると半分へ進む。総件数（パート数）も一覧からの見積もりから
/// 実長で数え直した値へ替わる——読む前に実長を知る手段が無いので受け入れる（同じ端末の中の
/// 転送 #2796 と同じ）。
fn spool_split_source(
    fs: &dyn FileSystem,
    src: &Path,
    base_name: &str,
    total_bytes: u64,
    expected_parts: u64,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<(std::fs::File, u64), AppError> {
    let mut reader = fs.open_read(src)?;
    spool_source(&mut *reader, &|| is_cancelled(cancel), &mut |read| {
        if let Some(progress) = progress {
            progress(ProgressInfo {
                total_items: expected_parts as usize,
                processed_items: 0,
                total_bytes: total_bytes.saturating_mul(2),
                processed_bytes: read,
                current_item_name: base_name.to_string(),
                byte_scope: ByteProgressScope::Job,
            });
        }
    })
}

/// [`split_stream`] のバイト勘定。
struct SplitBytes {
    /// 進捗の分母。
    progress_total: u64,
    /// 書き込んだバイト数へ足して進捗に出す量（読み切ったぶん）。
    progress_offset: u64,
    /// 出所の実長が分かっているなら（読み切った）その値。各パートの `open_write` へ**実際に
    /// 書く長さ**を申告するのに使う。WPD は申告より短く書くと確定しない（最後の端数のパート）。
    /// 分からないなら `part_size` を申告する。
    exact_len: Option<u64>,
}

/// [`split_file`] の本体（読み書きのループ）。作成したパートは `created` へ積み、失敗しても
/// 呼び出し側が後始末できるようにする。
#[allow(clippy::too_many_arguments)]
fn split_stream(
    reader: &mut dyn Read,
    w_fs: &dyn WritableFileSystem,
    base_name: &str,
    dest_dir: &Path,
    bytes: SplitBytes,
    part_size: u64,
    expected_parts: u64,
    size_display: &str,
    taken: &dyn Fn(&str) -> bool,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
    created: &mut Vec<PathBuf>,
) -> Result<(), AppError> {
    let report = |done: usize, written: u64, name: &str| {
        if let Some(progress) = progress {
            progress(ProgressInfo {
                total_items: expected_parts as usize,
                processed_items: done,
                total_bytes: bytes.progress_total,
                processed_bytes: bytes.progress_offset + written,
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            });
        }
    };

    let mut buffer = vec![0u8; CHUNK_SIZE];
    // `buffer[carry..filled]` が「読み終えたがまだ書いていない」ぶん。パートの境界は読み出し
    // 単位と揃わないので、あふれたぶんを次のパートの先頭へ持ち越す。
    let mut carry = 0usize;
    let mut filled = 0usize;
    let mut eof = false;
    let mut written_total: u64 = 0;
    let mut index: u64 = 0;

    loop {
        // 次のパートを開くには最低 1 バイト要る。ただし空ファイルだけは例外で、0 バイトの
        // `.001` を 1 個作る（作らないと結合で戻せる対象が無くなる）。
        if carry == filled && !eof {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            filled = reader.read(&mut buffer).map_err(AppError::Io)?;
            carry = 0;
            eof = filled == 0;
        }
        if carry == filled && eof && index > 0 {
            break;
        }

        index += 1;
        // 上限は見積もり（`expected_parts`）だけでなく**実際に作った数**でも見る。分母は一覧が
        // 持つサイズなので、列挙してから分割するまでにファイルが育っていれば見積もりを超えて
        // 作り続けてしまう。ここが無いと、その状況で上限が素通りする。
        if index > MAX_PARTS {
            return Err(AppError::SplitTooManyParts(size_display.to_string()));
        }
        let name = part_name(base_name, index);
        // 実サイズが `total_bytes` を超えると事前検査の範囲外の名前が出る。書く直前に確かめる。
        if taken(&name) {
            return Err(AppError::AlreadyExists(name));
        }
        let target = prepare_target(w_fs, dest_dir, &name)?;
        // 後始末の対象に積むのは**自分が実体を作った名前だけ**: 先に作る FS なら作った時点、
        // それ以外は `open_write` が通った時点。`open_write` が拒まれた名前まで積むと、列挙の後に
        // 別の誰かが置いた同名を `cleanup` が消す（#2800 セルフレビュー）。`open_write` が通った
        // 後に同名が既にあった場合（列挙との間の競争）までは守らない——書き込みそのものが上書きする。
        if w_fs.requires_create_before_write() {
            created.push(target.clone());
        }
        let hint = match bytes.exact_len {
            Some(len) => part_size.min(len.saturating_sub(written_total)),
            None => part_size,
        };
        let mut writer = w_fs.open_write(&target, Some(hint), None, None)?;
        if !w_fs.requires_create_before_write() {
            created.push(target.clone());
        }
        report(created.len() - 1, written_total, &name);
        let mut part_written: u64 = 0;
        while part_written < part_size {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            if carry == filled {
                if eof {
                    break;
                }
                filled = reader.read(&mut buffer).map_err(AppError::Io)?;
                carry = 0;
                if filled == 0 {
                    eof = true;
                    break;
                }
            }
            let room = (part_size - part_written) as usize;
            let take = room.min(filled - carry);
            writer
                .write_all(&buffer[carry..carry + take])
                .map_err(AppError::Io)?;
            carry += take;
            part_written += take as u64;
            written_total += take as u64;
            report(created.len() - 1, written_total, &name);
        }
        // クラウド FS では `flush` の完了がアップロードの完了。ここを待たずに次のパートへ
        // 進むと、進捗の「n 個目まで完了」が実際より先行する。
        writer.flush().map_err(AppError::from_io)?;
        report(created.len(), written_total, &name);

        if eof && carry == filled {
            break;
        }
    }

    Ok(())
}

/// `selected_part` と同じ基底名を持つ連番を 1 本のファイルへ結合して `dest_dir` へ書き出す。
///
/// `selected_part` は選択されたパートの実名（`report.pdf.002` のような途中のパートでもよい。
/// 結合は常に `.001` から行う）。`out_name` は出力ファイル名で、通常は `.NNN` を剥がした元の名前。
///
/// パスは**すべて `dest_dir` の列挙から取る**。選択項目のパスを持ち回らないのは、列挙が返す
/// パスがどの FS でも実体を指す（フラット id のクラウドでは実 id）ため、そちらが常に正しいから。
///
/// `.001` から最大番号まで**揃っていなければ 1 バイトも書かない**（[`AppError::SplitPartsMissing`]）。
/// 欠けたところで打ち切ると、エラーも出さずに中身が途中までのファイルができる。
pub fn join_files(
    fs: &dyn FileSystem,
    selected_part: &str,
    dest_dir: &Path,
    out_name: &str,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<PathBuf, AppError> {
    let w_fs = writable(fs)?;
    let (base, _) = parse_part_name(selected_part)
        .ok_or_else(|| AppError::InvalidFileName(selected_part.to_string()))?;
    // 出力名はカレント直下の 1 セグメントに限る（分割側と同じ理由。#868 レビュー P1）。
    if !is_plain_child_name(out_name) {
        return Err(AppError::InvalidFileName(out_name.to_string()));
    }

    let equivalence = fs.name_equivalence();
    let entries = index_directory(fs, dest_dir)?;
    let base_key = equivalence.name_key(base);

    // 同じ基底名を持つパートの**最大番号**を求める。「見つからなくなるまで」で止めると、
    // 途中が欠けた連番を「そこまでが全部」と誤認して静かに切り詰めたファイルを作る。
    //
    // ここではファイルかどうかを見ない。番号を数える側で弾くと、パートと同じ名前の
    // フォルダーがあったときにその番号ごと存在しないことになり、結局「そこまでが全部」と
    // 誤認して切り詰める。読めない実体は下の突き合わせで欠番として扱う。
    let max_index = entries
        .keys()
        .filter_map(|key| parse_part_name(key))
        .filter(|(b, _)| *b == base_key)
        .map(|(_, i)| i)
        .max()
        .unwrap_or(1);

    // 走査範囲は列挙した名前から決まる。番号の上限は `parse_part_name` が持つので
    // （[`MAX_PARTS`]）、ここで巨大な範囲を回すことはない。事前確保はしない——分量を
    // 外から来た値から決める必要が無い（#868 レビュー P2）。
    let mut parts: Vec<(PathBuf, u64)> = Vec::new();
    for index in 1..=max_index {
        let name = part_name(base, index);
        match entries.get(&equivalence.name_key(&name)) {
            // 同名が複数あるときは**どれを読むか決められない**（Google Drive は同名を共存
            // させられる）。列挙順で片方を選ぶと、別々の分割のパートが混ざった壊れた出力が
            // 「成功」として出来上がる（#868 レビュー P1）。
            Some(found) if found.len() > 1 => {
                return Err(AppError::SplitPartsAmbiguous(name));
            }
            Some(found) if found.first().is_some_and(|e| e.is_file) => {
                let entry = &found[0];
                parts.push((entry.path.clone(), entry.size));
            }
            _ => return Err(AppError::SplitPartsMissing(name)),
        }
    }

    if entries.contains_key(&equivalence.name_key(out_name)) {
        return Err(AppError::AlreadyExists(out_name.to_string()));
    }

    let total_bytes: u64 = parts.iter().map(|(_, size)| *size).sum();
    let target = prepare_target(w_fs, dest_dir, out_name)?;

    // 失敗したときに出力を消すのは**自分が実体を作ったときだけ**（先に作る FS か、`open_write` が
    // 通った後）。読み切る経路は全パートを読み終えるまで出力を開かないので、その間（端末の速さと
    // 大きさしだいで数分）に別の誰かが同名を置き `open_write` が拒まれると、無条件の後始末は
    // それを恒久削除する（#2800 セルフレビュー）。`open_write` が通った後の競争（既存を上書き
    // してしまう）までは守らない。
    let mut touched = w_fs.requires_create_before_write();
    let result = join_stream(
        fs,
        w_fs,
        &parts,
        &target,
        out_name,
        total_bytes,
        progress,
        cancel,
        &mut touched,
    );

    match result {
        Ok(()) => Ok(target),
        Err(e) => {
            if touched {
                cleanup(w_fs, std::slice::from_ref(&target));
            }
            Err(e)
        }
    }
}

/// [`join_files`] の本体（読み書きのループ）。
///
/// **出所の読み取りを閉じないと書き込めない FS**（WPD。#2800）では、出力の書き込みを開く前に
/// 全パートを 1 本の一時ファイルへ順に読み切る（[`join_spooled`]）。それ以外はパートを読みながら
/// 出力へ流す。
#[allow(clippy::too_many_arguments)]
fn join_stream(
    fs: &dyn FileSystem,
    w_fs: &dyn WritableFileSystem,
    parts: &[(PathBuf, u64)],
    target: &Path,
    out_name: &str,
    total_bytes: u64,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
    touched: &mut bool,
) -> Result<(), AppError> {
    let report = |done: usize, processed: u64, total: u64| {
        if let Some(progress) = progress {
            progress(ProgressInfo {
                total_items: parts.len(),
                processed_items: done,
                total_bytes: total,
                processed_bytes: processed,
                current_item_name: out_name.to_string(),
                byte_scope: ByteProgressScope::Job,
            });
        }
    };

    if w_fs.needs_source_closed_before_write() {
        return join_spooled(
            fs,
            w_fs,
            parts,
            target,
            total_bytes,
            &report,
            cancel,
            touched,
        );
    }

    let mut writer = w_fs.open_write(target, Some(total_bytes), None, None)?;
    *touched = true;
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut written: u64 = 0;

    for (done, (path, _)) in parts.iter().enumerate() {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        report(done, written, total_bytes);

        let mut reader = fs.open_read(path)?;
        loop {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let filled = reader.read(&mut buffer).map_err(AppError::Io)?;
            if filled == 0 {
                break;
            }
            writer.write_all(&buffer[..filled]).map_err(AppError::Io)?;
            written += filled as u64;
            report(done, written, total_bytes);
        }
    }

    // クラウド FS ではここでアップロードが完了する。完了の進捗はその後に送る。
    writer.flush().map_err(AppError::from_io)?;
    report(parts.len(), written, total_bytes);
    Ok(())
}

/// 全パートを一時ファイルへ読み切ってから出力を書く結合（#2800）。
///
/// パートは 1 個ずつ開いて読み切り、閉じてから次を開く（端末への要求は 1 本ずつ）。一時ファイルは
/// パートごとに分けず 1 本へ足す——パートは最大 [`MAX_PARTS`] 個ありうる。出力へ申告する大きさは
/// 読み切った実長（一覧の大きさは古い・0 でありうる。WPD は申告と書いた長さが違うと確定しない）。
///
/// 進捗は 1 本のバーで単調にする（#2796 の転送と同じ形）: 分母を「長さ×2」とし、読み切りが前半、
/// 書き込みが後半。済んだパートの数は書き込みの側だけで数え（読み切り中は 0。分割の読み切りと
/// 同じ）、書いたバイトがどのパートの終わりまで届いたかで出す。読み切りでも数えると、書き込みに
/// 入ったところで件数が 0 へ戻る。
#[allow(clippy::too_many_arguments)]
fn join_spooled(
    fs: &dyn FileSystem,
    w_fs: &dyn WritableFileSystem,
    parts: &[(PathBuf, u64)],
    target: &Path,
    total_bytes: u64,
    report: &dyn Fn(usize, u64, u64),
    cancel: Option<&AtomicBool>,
    touched: &mut bool,
) -> Result<(), AppError> {
    let mut spool = tempfile::tempfile().map_err(AppError::Io)?;
    let spool_total = total_bytes.saturating_mul(2);
    // 各パートの終わりが一時ファイルのどこか（累計）。
    let mut part_ends: Vec<u64> = Vec::new();
    let mut read: u64 = 0;
    for (path, _) in parts {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        report(0, read, spool_total);
        let mut reader = fs.open_read(path)?;
        read += spool_into(
            &mut *reader,
            &mut spool,
            &|| is_cancelled(cancel),
            &mut |n| report(0, read + n, spool_total),
        )?;
        part_ends.push(read);
    }
    spool.seek(SeekFrom::Start(0)).map_err(AppError::Io)?;

    let len = read;
    let total = len.saturating_mul(2);
    let finished_parts = |written: u64| part_ends.iter().take_while(|&&end| end <= written).count();
    let mut writer = w_fs.open_write(target, Some(len), None, None)?;
    *touched = true;
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut written: u64 = 0;
    report(0, len, total);
    loop {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let filled = spool.read(&mut buffer).map_err(AppError::Io)?;
        if filled == 0 {
            break;
        }
        writer.write_all(&buffer[..filled]).map_err(AppError::Io)?;
        written += filled as u64;
        report(
            finished_parts(written).min(parts.len().saturating_sub(1)),
            len + written,
            total,
        );
    }
    writer.flush().map_err(AppError::from_io)?;
    report(parts.len(), total, total);
    Ok(())
}

#[cfg(test)]
mod spool_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileItem;
    use crate::tests::mocks::file_system_mock::{CallLog, MockFileSystem, MockReadOnlyFs};
    use std::sync::{Arc, Mutex};

    fn file_item(dir: &str, name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("{dir}/{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    /// 内容を仕込んだ 1 ファイルだけがあるフォルダーの模擬 FS。
    fn mock_with_source(dir: &str, name: &str, data: &[u8]) -> MockFileSystem {
        let fs = MockFileSystem::new(vec![dir]);
        fs.set_read_data(PathBuf::from(format!("{dir}/{name}")), data.to_vec());
        fs.set_directory_listing(
            PathBuf::from(dir),
            vec![file_item(dir, name, data.len() as u64)],
        );
        fs
    }

    #[test]
    fn split_writes_one_part_per_chunk_and_keeps_the_original_name_as_the_base() {
        let data: Vec<u8> = (0u8..=255).cycle().take(2500).collect();
        let fs = mock_with_source("C:/work", "report.pdf", &data);

        let parts = split_file(
            &fs,
            Path::new("C:/work/report.pdf"),
            "report.pdf",
            Path::new("C:/work"),
            data.len() as u64,
            1000,
            "1000",
            None,
            None,
        )
        .expect("分割できる");

        assert_eq!(
            parts,
            vec![
                PathBuf::from("C:/work/report.pdf.001"),
                PathBuf::from("C:/work/report.pdf.002"),
                PathBuf::from("C:/work/report.pdf.003"),
            ],
            "拡張子を落とさず `.NNN` を足した連番になる"
        );
        // 連結すると元のバイト列に戻り、最後のパートだけが端数。
        let written: Vec<u8> = parts
            .iter()
            .flat_map(|p| fs.get_write_data(p).expect("パートが書かれている"))
            .collect();
        assert_eq!(written, data);
        assert_eq!(fs.get_write_data(&parts[2]).unwrap().len(), 500);
    }

    /// ちょうど割り切れるときに、0 バイトの余分なパートを作らない。
    #[test]
    fn split_does_not_append_an_empty_part_when_the_size_divides_evenly() {
        let data = vec![7u8; 2048];
        let fs = mock_with_source("C:/work", "blob.bin", &data);

        let parts = split_file(
            &fs,
            Path::new("C:/work/blob.bin"),
            "blob.bin",
            Path::new("C:/work"),
            data.len() as u64,
            1024,
            "1 KB",
            None,
            None,
        )
        .expect("分割できる");

        assert_eq!(parts.len(), 2);
    }

    /// 空ファイルは 0 バイトのパートを 1 個。作らないと結合で戻せる対象が無くなる。
    #[test]
    fn split_of_an_empty_file_still_produces_one_part() {
        let fs = mock_with_source("C:/work", "empty.bin", &[]);

        let parts = split_file(
            &fs,
            Path::new("C:/work/empty.bin"),
            "empty.bin",
            Path::new("C:/work"),
            0,
            1024,
            "1 KB",
            None,
            None,
        )
        .expect("分割できる");

        assert_eq!(parts, vec![PathBuf::from("C:/work/empty.bin.001")]);
        assert_eq!(fs.get_write_data(&parts[0]).unwrap().len(), 0);
    }

    /// 既存のパートがあるときは **1 バイトも書かない**。上書きすると前回の残骸と混ざった
    /// 連番ができ、結合結果が静かに壊れる。
    #[test]
    fn split_refuses_to_start_when_a_part_name_is_already_taken() {
        let data = vec![1u8; 3000];
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf"), data.clone());
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![
                file_item("C:/work", "report.pdf", data.len() as u64),
                // 大小違いでも同じ名前とみなす FS（Windows ローカル相当）。
                file_item("C:/work", "REPORT.PDF.002", 10),
            ],
        );

        let err = split_file(
            &fs,
            Path::new("C:/work/report.pdf"),
            "report.pdf",
            Path::new("C:/work"),
            data.len() as u64,
            1000,
            "1000",
            None,
            None,
        )
        .expect_err("既存パートがあるので拒否される");

        assert!(matches!(err, AppError::AlreadyExists(ref name) if name == "report.pdf.002"));
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "書き込みを一切始めていない"
        );
    }

    /// 単位の打ち間違い（`10 MB` のつもりの `10`）は、パート数の上限で弾く。
    #[test]
    fn split_rejects_a_size_that_would_produce_too_many_parts() {
        let fs = mock_with_source("C:/work", "big.bin", &[]);

        let err = split_file(
            &fs,
            Path::new("C:/work/big.bin"),
            "big.bin",
            Path::new("C:/work"),
            MAX_PARTS * 10 + 1,
            10,
            "10",
            None,
            None,
        )
        .expect_err("パートが多すぎるので拒否される");

        assert!(matches!(err, AppError::SplitTooManyParts(ref size) if size == "10"));
    }

    /// 上限は**実際に作った数**でも効く。分母は一覧が持つサイズなので、列挙してから分割する
    /// までにファイルが育っていると見積もりが小さいまま作り続けてしまう（見積もりだけを
    /// 見ていると、この状況で上限が素通りする）。
    #[test]
    fn split_stops_at_the_part_limit_even_when_the_listed_size_was_stale() {
        // 一覧では 1 バイトだったが、実際は上限を超える数に割れるだけの中身がある。
        let data = vec![1u8; (MAX_PARTS + 10) as usize];
        let fs = mock_with_source("C:/work", "growing.log", &data);

        let err = split_file(
            &fs,
            Path::new("C:/work/growing.log"),
            "growing.log",
            Path::new("C:/work"),
            1,
            1,
            "1",
            None,
            None,
        )
        .expect_err("実際に作った数が上限を超えたら止まる");

        assert!(matches!(err, AppError::SplitTooManyParts(ref size) if size == "1"));
    }

    /// キャンセルすると、作りかけのパートを残さない（恒久削除で片付ける）。
    #[test]
    fn cancelling_a_split_removes_the_parts_it_had_already_created() {
        let data = vec![3u8; 10_000];
        let fs = mock_with_source("C:/work", "movie.mkv", &data);
        // 1 パート目を書き終えた時点でキャンセルする。
        let cancel = AtomicBool::new(false);
        let flag = &cancel;
        let progress = move |info: ProgressInfo| {
            if info.processed_items >= 1 {
                flag.store(true, Ordering::Relaxed);
            }
        };

        let err = split_file(
            &fs,
            Path::new("C:/work/movie.mkv"),
            "movie.mkv",
            Path::new("C:/work"),
            data.len() as u64,
            1000,
            "1000",
            Some(&progress),
            Some(&cancel),
        )
        .expect_err("キャンセルされる");

        assert!(matches!(err, AppError::OperationCancelled));
        let deleted: Vec<Vec<PathBuf>> = fs
            .get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::DeleteItemsPermanently(paths) => Some(paths),
                _ => None,
            })
            .collect();
        assert_eq!(deleted.len(), 1, "後始末は 1 回だけ");
        assert!(
            deleted[0].contains(&PathBuf::from("C:/work/movie.mkv.001")),
            "作ったパートが片付けられている: {:?}",
            deleted[0]
        );
    }

    /// 進捗は単調に増え、最後はパート数・総バイトとも分母に届く（完了判定が成立する）。
    #[test]
    fn split_progress_is_monotonic_and_reaches_the_totals() {
        let data = vec![9u8; 5000];
        let fs = mock_with_source("C:/work", "data.bin", &data);
        /// 1 回の進捗通知から見たい 4 つの値 ＝ (処理済み件数, 処理済みバイト, 総件数, 総バイト)。
        type ProgressSample = (usize, u64, usize, u64);
        let log: Arc<Mutex<Vec<ProgressSample>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        let progress = move |info: ProgressInfo| {
            sink.lock().unwrap().push((
                info.processed_items,
                info.processed_bytes,
                info.total_items,
                info.total_bytes,
            ));
        };

        let parts = split_file(
            &fs,
            Path::new("C:/work/data.bin"),
            "data.bin",
            Path::new("C:/work"),
            data.len() as u64,
            2000,
            "2000",
            Some(&progress),
            None,
        )
        .expect("分割できる");

        let log = log.lock().unwrap();
        assert!(!log.is_empty());
        let mut previous = (0usize, 0u64);
        for (done, bytes, total_items, total_bytes) in log.iter().copied() {
            assert_eq!(total_items, parts.len());
            assert_eq!(total_bytes, data.len() as u64);
            assert!(
                (done, bytes) >= previous,
                "進捗が戻っている: {previous:?} → {:?}",
                (done, bytes)
            );
            previous = (done, bytes);
        }
        assert_eq!(previous, (parts.len(), data.len() as u64));
    }

    /// 連番の途中が欠けていたら **1 バイトも書かない**。欠けたところで打ち切ると、エラーも
    /// 出さずに中身が途中までのファイルができる。
    #[test]
    fn join_refuses_a_sequence_with_a_hole_in_it() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        for name in ["report.pdf.001", "report.pdf.003"] {
            fs.set_read_data(PathBuf::from(format!("C:/work/{name}")), vec![0u8; 10]);
        }
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![
                file_item("C:/work", "report.pdf.001", 10),
                file_item("C:/work", "report.pdf.003", 10),
            ],
        );

        let err = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("002 が無いので拒否される");

        assert!(matches!(err, AppError::SplitPartsMissing(ref name) if name == "report.pdf.002"));
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "書き込みを一切始めていない"
        );
    }

    /// パートと同じ名前のフォルダーは**欠番として扱う**（読めない実体を 0 バイトのパートと
    /// して素通りさせない）。番号を数える段で除くと、その番号ごと存在しないことになり
    /// 「そこまでが全部」と誤認して切り詰めたファイルができる。
    #[test]
    fn join_does_not_treat_a_directory_as_a_part() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf.001"), vec![1u8; 8]);
        let mut dir_entry = file_item("C:/work", "report.pdf.002", 0);
        dir_entry.file_type = FileType::Directory;
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![file_item("C:/work", "report.pdf.001", 8), dir_entry],
        );

        let err = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("002 はフォルダーなのでパートではない");

        assert!(matches!(err, AppError::SplitPartsMissing(ref name) if name == "report.pdf.002"));
    }

    /// 途中のパート（`.002`）を選んでも結合は常に `.001` から始める。そこから先だけを繋いだ
    /// 半端なファイルは作らない。
    #[test]
    fn join_from_a_middle_part_still_starts_at_the_first_one() {
        let fs = mock_with_source("C:/work", "report.pdf.002", &[0u8; 4]);

        let err = join_files(
            &fs,
            "report.pdf.002",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("先頭が無いので結合しない");

        assert!(matches!(err, AppError::SplitPartsMissing(ref name) if name == "report.pdf.001"));
    }

    /// 出力名が既に使われていたら書かない（結合結果で既存ファイルを潰さない）。
    #[test]
    fn join_refuses_to_overwrite_an_existing_output() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf.001"), vec![1u8; 8]);
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![
                file_item("C:/work", "report.pdf.001", 8),
                file_item("C:/work", "report.pdf", 999),
            ],
        );

        let err = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("既存の出力を潰さない");

        assert!(matches!(err, AppError::AlreadyExists(ref name) if name == "report.pdf"));
    }

    /// 出力名でカレント外を指せてはいけない（#868 レビュー P1）。`join_child` は綴りを
    /// そのまま連結するだけなので、素通しすると同じフォルダーの衝突検査を回避したまま
    /// 別の場所の既存ファイルを切り詰める。
    #[test]
    fn split_and_join_refuse_output_names_that_escape_the_directory() {
        for name in [
            "..\\important",
            "../important",
            "sub/child",
            "C:\\Windows\\x",
        ] {
            let fs = mock_with_source("C:/work", "report.pdf", &[0u8; 8]);
            let err = split_file(
                &fs,
                Path::new("C:/work/report.pdf"),
                name,
                Path::new("C:/work"),
                8,
                4,
                "4",
                None,
                None,
            )
            .expect_err("カレント外を指す基底名は拒否される");
            assert!(
                matches!(err, AppError::InvalidFileName(ref n) if n == name),
                "{name}"
            );
            assert!(
                !fs.get_calls()
                    .iter()
                    .any(|c| matches!(c, CallLog::OpenWrite(..))),
                "{name}: 書き込みを始めていない"
            );

            let fs = mock_with_source("C:/work", "report.pdf.001", &[0u8; 8]);
            let err = join_files(
                &fs,
                "report.pdf.001",
                Path::new("C:/work"),
                name,
                None,
                None,
            )
            .expect_err("カレント外を指す出力名は拒否される");
            assert!(
                matches!(err, AppError::InvalidFileName(ref n) if n == name),
                "{name}"
            );
        }
    }

    /// 同名のパートが複数あるときは、どちらを読むか決められないので書き始めない
    /// （#868 レビュー P1）。Google Drive は同じフォルダーに同名を共存させられる。
    #[test]
    fn join_refuses_a_sequence_with_duplicate_part_names() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/a"), vec![1u8; 8]);
        fs.set_read_data(PathBuf::from("C:/work/b"), vec![2u8; 8]);
        // 同じ名前 `report.pdf.001` を持つ別実体が 2 つ（フラット id の FS 相当）。
        let mut dup_a = file_item("C:/work", "report.pdf.001", 8);
        dup_a.path = PathBuf::from("C:/work/a");
        let mut dup_b = file_item("C:/work", "report.pdf.001", 8);
        dup_b.path = PathBuf::from("C:/work/b");
        fs.set_directory_listing(PathBuf::from("C:/work"), vec![dup_a, dup_b]);

        let err = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("どちらのパートを読むべきか決められない");

        assert!(matches!(err, AppError::SplitPartsAmbiguous(ref name) if name == "report.pdf.001"));
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "書き込みを一切始めていない"
        );
    }

    /// `.000` を選んでも空ファイルを「成功」として作らない（#868 再レビュー P2）。
    ///
    /// 0 番を連番として受けると結合の最大番号が 0 になり、突き合わせの `1..=0` が空回りして
    /// **入力を 1 件も読まないまま出力を作り flush する**。番号の下限が無いとここが通る。
    #[test]
    fn join_from_a_zero_numbered_name_does_not_produce_an_empty_output() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf.000"), vec![1u8; 8]);
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![file_item("C:/work", "report.pdf.000", 8)],
        );

        let err = join_files(
            &fs,
            "report.pdf.000",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("0 番はこの規約の連番ではない");

        assert!(matches!(err, AppError::InvalidFileName(ref n) if n == "report.pdf.000"));
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "空の出力ファイルを作っていない"
        );
    }

    /// 上限を超える番号のファイルが同じ基底名で転がっていても、走査範囲にはしない
    /// （#868 レビュー P2）。ここが素通りすると欠番エラーへ到達する前に確保で落ちる。
    #[test]
    fn join_ignores_part_numbers_beyond_the_limit() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf.001"), vec![1u8; 8]);
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![
                file_item("C:/work", "report.pdf.001", 8),
                file_item("C:/work", "report.pdf.999999999999", 8),
            ],
        );

        let joined = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect("上限超えの番号は連番の一部ではないので、001 だけで結合できる");

        assert_eq!(joined, PathBuf::from("C:/work/report.pdf"));
        assert_eq!(fs.get_write_data(&joined).unwrap().len(), 8);
    }

    /// 書き込み能力を持たない FS（アーカイブ内など）は、読めても分割・結合できない。
    #[test]
    fn split_and_join_need_a_writable_file_system() {
        let fs = MockReadOnlyFs(MockFileSystem::new(vec!["C:/work"]));

        assert!(matches!(
            split_file(
                &fs,
                Path::new("C:/work/a.bin"),
                "a.bin",
                Path::new("C:/work"),
                10,
                5,
                "5",
                None,
                None,
            ),
            Err(AppError::Unsupported)
        ));
        assert!(matches!(
            join_files(&fs, "a.bin.001", Path::new("C:/work"), "a.bin", None, None),
            Err(AppError::Unsupported)
        ));
    }
}
