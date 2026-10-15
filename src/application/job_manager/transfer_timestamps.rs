//! コピー / 移動で運んだ宛先の項目へ、出所の**更新日時**を書き戻す。
//!
//! フォルダーは設定 `file_operations.preserve_dir_timestamps` を選んだときだけ（#1486）、
//! **ファイルは常に**（#1827）。ファイルの側を設定で切り替えないのは、ネイティブ転送
//! （`IFileOperation`）が設定なしで既に更新日時を保持しているためで、経路によって
//! 「コピーすると日時が変わる / 変わらない」が割れるのを避ける。
//!
//! # 更新日時だけを書き戻す
//!
//! 作成日時・アクセス日時には触らない。**ファイルが現に保持しているのが更新日時だけ**
//! だからで、フォルダーをファイルと同じ扱いに揃えるのがこの機能の意味になる（実測:
//! ローカル → ローカルのコピーではファイルの作成日時も転送時刻になり、ボリューム跨ぎの
//! 移動では OS が作成日時を保持する。フォルダーもそれに追随する）。
//!
//! # 書き戻すのは「もう書き込まれない」ことが確定してから
//!
//! フォルダーの更新日時は**子を書き込んだ時点で進む**ので、作った直後に設定しても意味が
//! ない。実測でも `IFileOperationProgressSink` の `PostCopyItem` は親 → 子 → 孫の順に届く
//! （親の Post は子を書く前に発火する）ので、シェル任せの経路でも「その場で設定する」は
//! 成立しない。**必ず、そのツリーを書き終えてから** [`apply_modified`] を呼ぶこと。
//!
//! ファイルにも同じ制約がある。**宛先の実体が確定するのは `flush()` が返った時点とは
//! 限らない**ため（詳細は [`apply_file_modified`]）。
//!
//! # フォルダーの収集の経路が 3 つあるのは、宛先の実アドレスを知っている場所が違うから
//!
//! - ストリーミング経路（クロス FS）は `copy_one_item` が `create_dir` の戻り値を持って
//!   いる。**追加の列挙ゼロ**で集まり、`gdrive://{id}` のような ID ベース FS でも実 id が
//!   得られる唯一の場所。
//! - ネイティブ経路（シェル任せ＝実質ローカル）は途中経過を覗けないので、転送**前**に
//!   出所ツリーを走査して相対セグメント列を採る（[`collect_source_dir_times`]）。移動では
//!   出所が消えるため事前採取以外に手が無く、コピーも同じ形に揃えてある。
//! - サーバーサイド転送がフォルダーを受け付けない FS（Google Drive）は、共通層が**器を作って
//!   配下をコピー**する（#1844）ので、`create_dir` の戻り値を持っているのは FS 自身になる。
//!   その `(実 id, 出所の日時)` を `NativeCopyOutcome::reproduced_dir_times` で返させ、ジョブ層
//!   が設定を見て [`apply_modified`] に通す（#1854）。相対セグメント列では指せない
//!   （[`dest_addressable_by_path`] が偽）ので、2 つ目の経路とは併用にならない。
//!
//! ファイルには収集が要らない。運ぶ直前の `get_item` が返す `last_modified` がそのまま
//! 使えて、出所側の往復は 1 回も増えない。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, FileType, TimestampSupport, VecSink};
use crate::domain::fs_boundary_path::join_child;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// 出所フォルダー 1 つぶん: 起点からの相対セグメント列と、その更新日時。
///
/// 起点そのものは `rel` が空。セグメント列で持つのは、表示用に連結した文字列を割り戻せない
/// FS があるため（Google Drive はフォルダー名に `/` を置ける。#1645 / #1772 と同じ規約）。
pub(super) struct SourceDirTime {
    pub(super) rel: Vec<String>,
    pub(super) modified: SystemTime,
}

/// 宛先 FS が更新日時の書き換えを受け付けるか（#1486）。
///
/// 判定は [`FileSystem::timestamp_change_support`] の 1 本だけを見る。ここで
/// 「ローカルかどうか」のような FS 種別の検査を足すと、能力の判定が FS 側とここの 2 か所に
/// 割れる（#1583 の `adjust_transfer_acl` と同じ方針）。
pub(super) fn dest_accepts_timestamps(dest_fs: &dyn FileSystem) -> bool {
    dest_fs
        .as_writable()
        .is_some_and(|w| w.timestamp_change_support() != TimestampSupport::None)
}

/// ネイティブ経路が相対セグメント列で子を指せるか（#1486）。
///
/// ID ベース FS（`gdrive://{id}` 等）では合成したパスが無効な id になるため、転送前に採った
/// 相対セグメント列から宛先の子フォルダーを指せない——実 id を返すのは `create_dir` だけで、
/// シェル任せ / サーバーサイドの転送はその戻り値を持たない。判定には `copy_one_item` が
/// 同じ目的で使っている述語をそのまま使う。
///
/// **`false` は「戻せない」ではない。** 器を作ったのが宛先 FS 自身なら実 id を持っているので、
/// そちらから返させる経路がある（`NativeCopyOutcome::reproduced_dir_times`。#1854）。ここが
/// 決めているのは「前走査を走らせるか」だけで、走らせないなら走査の費用も払わない。
pub(super) fn dest_addressable_by_path(dest_fs: &dyn FileSystem) -> bool {
    dest_fs
        .as_writable()
        .is_some_and(|w| !w.requires_create_before_write())
}

/// 出所ツリーのフォルダーを走査し、起点からの相対セグメント列と更新日時を集める（#1486）。
///
/// **親が子より先**に並ぶ（[`apply_modified`] が逆順に適用するための前提）。
///
/// reparse point（ジャンクション / シンボリックリンク）には降りない（#1516 と同じ規則）。
/// 自分の祖先を指すジャンクションでこの走査が終わらなくなるため。シェルはリンク先の実体を
/// 複製するので、その配下に作られた宛先フォルダーの更新日時は転送時刻のままになる——
/// クラウド同様のベストエフォートとして受け入れる。
///
/// 列挙に失敗したフォルダーはそこで打ち切る（そのフォルダー自身の日時は既に採ってある）。
/// 日時を持たない項目（`last_modified` が `None`）は黙って落とす。
///
/// **キャンセルは `list_directory` まで渡す**。これは転送が 1 バイトも動く前に走る前処理で、
/// 深い木では列挙だけで数秒かかる。ここで止まれないと、押した「キャンセル」が進捗ダイアログの
/// 中で無反応になる。フォルダーの境界で見るだけでは足りない——項目数の多い**単一フォルダー**
/// では、その 1 回の列挙が終わるまで戻ってこないため、トークンをバッチ境界まで届ける
/// （[`collect_directory`] は内部で `None` を渡すので使えない）。途中で抜けたぶんが欠けても
/// 構わない——その転送自体も同じトークンで止まる。
///
/// [`collect_directory`]: crate::domain::file_system::collect_directory
pub(super) fn collect_source_dir_times(
    src_fs: &dyn FileSystem,
    top_src: &Path,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Vec<SourceDirTime> {
    let mut out = Vec::new();
    let Ok(top) = src_fs.get_item(top_src) else {
        return out;
    };
    if !top.is_dir() || top.is_reparse_point() {
        return out;
    }
    if let Some(modified) = top.last_modified {
        out.push(SourceDirTime {
            rel: Vec::new(),
            modified,
        });
    }
    // 降りる前にその子を `out` へ積むので、**親は必ず子より前**に並ぶ（`apply` の逆順適用が
    // 「深いほうが先」になる前提）。走査順そのものは LIFO で、この前提には関わらない。
    let mut queue: Vec<(PathBuf, Vec<String>)> = vec![(top_src.to_path_buf(), Vec::new())];
    while let Some((dir, rel)) = queue.pop() {
        if cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed)) {
            return out;
        }
        let mut sink = VecSink::default();
        match src_fs.list_directory(&dir, &mut sink, cancellation_token) {
            Ok(()) => {}
            // 列挙の途中で押された。採れたぶんを持って抜ける。
            Err(AppError::OperationCancelled) => return out,
            // 読めない枝は飛ばす（そのフォルダー自身の日時は既に採ってある）。
            Err(_) => continue,
        }
        for child in sink.items {
            if child.file_type == FileType::ParentDir || !child.is_dir() {
                continue;
            }
            if child.is_reparse_point() {
                continue;
            }
            let mut child_rel = rel.clone();
            child_rel.push(child.name.clone());
            if let Some(modified) = child.last_modified {
                out.push(SourceDirTime {
                    rel: child_rel.clone(),
                    modified,
                });
            }
            queue.push((child.path, child_rel));
        }
    }
    out
}

/// [`collect_source_dir_times`] の結果を、トップレベルの実宛先を起点に実パスへ解く（#1486）。
///
/// 連結は [`join_child`] を 1 セグメントずつ通す——FS 境界パスは https:// URL のクエリを
/// 末尾に持つことがあり、素朴な [`Path::join`] だとクエリの後ろへ子が付く（#1804）。
pub(super) fn resolve_dest_paths(
    top_dest: &Path,
    times: &[SourceDirTime],
) -> Vec<(PathBuf, SystemTime)> {
    times
        .iter()
        .map(|t| {
            let mut path = top_dest.to_path_buf();
            for seg in &t.rel {
                path = join_child(&path, seg);
            }
            (path, t.modified)
        })
        .collect()
}

/// 運び終えた宛先の項目へ更新日時を書き戻す（#1486 / #1827）。
///
/// `pairs` は **親が子より先**に並んでいること（作成順そのまま）。ここは逆順に——つまり
/// 深いほうから——適用する。子の日時を書き換えても親の更新日時は動かないが、順序を
/// 親側に依存させないための保険で、`Vec` の並びだけで表せる（`gdrive://{id}` のような
/// ID ベースのパスは階層の深さを綴りから読めないので、パスを見て並べ替える形は採れない）。
///
/// **ベストエフォート**。1 件の失敗で転送そのものを失敗させない——バイトはもう運び終わって
/// おり、日時が揃わないことを理由に「コピーに失敗しました」を出すのは事実に反する。
/// 失敗は warn ログに残す。
///
/// 戻り値は **1 件でも書き換えたか**（#2633）。途中で失敗した転送が既存のフォルダーへ結合して
/// いたとき、作った物は無くても既存フォルダーの日時はここで変わる——呼び出し側はそれを実変更
/// として数える。
pub(super) fn apply_modified(dest_fs: &dyn FileSystem, pairs: &[(PathBuf, SystemTime)]) -> bool {
    // 能力の判定は [`dest_accepts_timestamps`] の 1 本だけを通す。ここで
    // `timestamp_change_support()` をもう一度書くと、同じ規則が 2 か所に割れる。
    if pairs.is_empty() || !dest_accepts_timestamps(dest_fs) {
        return false;
    }
    let Some(w) = dest_fs.as_writable() else {
        return false;
    };
    let mut changed = false;
    for (path, modified) in pairs.iter().rev() {
        match w.update_timestamps(path, None, Some(*modified), None, None) {
            Ok(()) => changed = true,
            Err(e) => log_failure(path, &e),
        }
    }
    changed
}

/// 運び終えた**ファイル 1 件**へ、出所の更新日時を書き戻す（#1827）。
///
/// **呼ぶ前に書き込みハンドル（`open_write` の戻り値）を落としておくこと。**
/// `flush()` が返った時点で宛先の実体が確定しているとは限らない——`DropboxWriter` は
/// `Drop` でアップロードセッションを確定する（`finish(false)`。#1080）。落とす前に日時を
/// 書けば、まだ在らない実体を相手にするか、その後の確定に上書きされる。フォルダーの
/// 「配下を書き終えてから」（[`apply_modified`]）と同じ規則が、1 つのファイルの中にも効く。
///
/// ローカル FS では逆順でも結果は変わらない（実測: `File` を開いたまま別ハンドルで
/// `SetFileTime` しても、クローズで転送時刻へ戻されはしなかった）。**そこに寄りかからない**
/// ——順序の正しさを「宛先がどの時点で実体を確定するか」に依存させないための規則である。
///
/// 適用の可否・失敗の扱いは [`apply_modified`] と同じ（宛先が受け付けるときだけ・
/// ベストエフォート）。
pub(super) fn apply_file_modified(dest_fs: &dyn FileSystem, dest: &Path, modified: SystemTime) {
    apply_modified(dest_fs, &[(dest.to_path_buf(), modified)]);
}

fn log_failure(path: &Path, e: &AppError) {
    log::warn!(
        "transfer_timestamps: failed to set modified time on {}: {e:?}",
        path.display()
    );
}
