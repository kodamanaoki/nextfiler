//! 集中複写 / 集中移動でマークしたフォルダーの配下全階層を集める（#1984）。
//!
//! #1479 で入ったのは**配置だけ**——一覧が載せた所在を名前の頭へ畳む形で、畳むのは
//! トップレベル項目の名前だけだった。マークしたフォルダーは `src_a_img` と改名されるが、
//! 配下は元の階層のまま運ばれる。あふw の「集中複写・集中移動」の主な使い方（普通の
//! フォルダー一覧でフォルダーをマークして中身を集める）はそれではできない。
//!
//! # なぜグループ分けの前で展開するのか
//!
//! 「降りる」を [`copy_one_item`](crate::application::job_manager) の中に書くと、
//! **ローカル同士のネイティブ転送を通らない**。同一インスタンスの転送は
//! `copy_items_partial`（`IFileOperation`）へトップレベル項目のまま渡るので、器を作らずに
//! 配下を撒く判断がシェルの内側に届かない。降ろせるのは
//! [`group_transfer_items`](super::jobs::group_transfer_items) より**前**、ジョブの入口だけ。
//!
//! ここで展開すると、以降の項目は**すべてファイル**になり、畳んだ名前は既存の
//! [`TransferSource::dest_name`] にそのまま乗る（トップレベル項目の改名は #1479 が
//! 両経路で通してある）。つまりネイティブ / ストリーミングのどちらも 1 行も変えなくてよい。
//!
//! # 決めたこと
//!
//! - **起点はマークしたフォルダーの親**（＝一覧の起点）。フォルダー自身の名前が畳んだ名前の
//!   頭に残るので、`img/a/x.png` と `doc/a/x.png` を同時にマークしても衝突しない。
//! - **サブフォルダー自身は項目にしない。** 集めるのはファイルなので、空のフォルダーは
//!   宛先に現れない。
//! - **空になった出所フォルダーは消さない。** [`WritableFileSystem`] に「空のときだけ消す」
//!   原語が無く、`delete_items` は空でなくても消す。ローカルのシェル経路にある
//!   `remove_emptied_sources` は `std::fs::remove_dir`（＝空でなければ必ず失敗する）に
//!   乗っているから成立している仕掛けで、FS 非依存の層へはそのまま持って来られない。
//!   残しても失うものは無く、消すと（列挙が返さなかった子・スキップされた子が居たときに）
//!   失う。安全側へ倒す。
//! - **降下した move は非可逆**（`Opaque`）。判断は投入側（`undo_src_dir_for`）が持つ。
//!   Move の Undo は宛先の項目を**単一の `src_parent` へ畳んだ名前のまま**戻すので、
//!   そのままだと n 件が 1 階層へ吐き出される。copy は生成物をごみ箱送りするだけなので
//!   展開後も可逆のまま。
//!
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem

use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, FileType, ProgressInfo, TransferSource, collect_directory,
    descended_flatten_name,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// 列挙中に進捗を出す間隔（見つけたファイル数）。
///
/// 進捗ダイアログは `processed_items > 0` になるまで `reveal` しない（#904 の表示規則）ので、
/// ここで出す通知は**分母を先に届けるだけ**でバーは見えない。件数ごとに間引くのは、
/// 巨大な木で 1 ファイルごとにウィンドウメッセージを撃たないため。
const PROGRESS_EVERY: usize = 64;

/// 降下集約（#1984）の指示が付いた項目を、配下のファイル 1 件 1 項目へ展開する。
///
/// [`TransferSource::flatten_descend`] が `None` の項目はそのまま通す。`Some(sep)` でも
/// **実体がディレクトリでなければそのまま通す**——一覧のスナップショットは古くなりうるので、
/// 降りる前に出所 FS へ引き直す。
///
/// # 進捗と中断
///
/// 列挙は投入時ではなくジョブスレッドで走るので UI は塞がない。クラウドでは列挙自体が遅い
/// （#445）ため、[`PROGRESS_EVERY`] 件ごとに「見つけた件数」を分母として通知し、1 項目ごとに
/// 中断を見る。展開し終えた時点で分母は**真のファイル数**になるので、転送の進捗
/// （`cross_fs_copy_items` の `total_items`）は今より正確になる（#904 / #1234）。
///
/// # 降りないもの
///
/// - `..`（[`FileType::ParentDir`]）… 列挙が返す親エントリ。
/// - reparse point（ジャンクション / シンボリックリンク）… #1516 と同じ規約。自分の祖先を
///   指すジャンクションで際限なく深くなる。**起点そのもの**（マークしたフォルダー）は
///   利用者が明示的に選んだので 1 回だけ降りる——`copy_one_item` の `top_src` と同じ扱い。
///   降りなかったリンクは項目に載らないが、move でも出所は消さないので失われるものは無い。
/// - 列挙に失敗したフォルダー … そのフォルダーの配下だけを諦めて先へ進む。1 つの失敗で
///   選択全体を落とすと、運べるはずだった残りまで運べなくなる。
pub(super) fn expand_descended(
    items: &[TransferSource],
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
) -> Result<Vec<TransferSource>, AppError> {
    // 降下の指示が 1 つも無ければ、従来の転送と 1 バイトも違わない道を通す
    // （`get_item` の往復も 1 回払わない）。
    if items.iter().all(|item| item.flatten_descend.is_none()) {
        return Ok(items.to_vec());
    }

    let mut expanded: Vec<TransferSource> = Vec::with_capacity(items.len());
    let mut found = 0usize;

    for item in items {
        let Some(separator) = item.flatten_descend else {
            expanded.push(item.clone());
            continue;
        };
        // 一覧が「フォルダー」と言っていても、投入までの間に消えている / 別物になっている
        // ことはある。降りる前に出所 FS へ引き直し、引けなければそのまま運んで転送側に
        // 報告させる——ここで選択を落とすと、利用者が選んだものが黙って減る。
        let entry = match item.fs.get_item(&item.path) {
            Ok(entry) => entry,
            Err(e) => {
                log::warn!(
                    "降下集約の対象 {:?} を引けないためそのまま運ぶ: {e}",
                    item.path
                );
                expanded.push(item.clone());
                continue;
            }
        };
        if !entry.is_dir() {
            expanded.push(item.clone());
            continue;
        }

        // 畳んだ名前の頭。一覧が所在を載せていれば #1479 が畳んだ名前（`src_img`）、
        // 載せていなければ**FS が返した実名**——`TransferSource::name` は進捗ダイアログ用の
        // 表示名で、フラット id の FS では実名と一致する保証が無い（#467）。
        let top_name = entry.name.clone();
        let base = item.dest_name.clone().unwrap_or(entry.name);

        // 幅優先（`pop_front`）。列挙が返した順のまま、浅い側から並ぶ。
        let mut queue: VecDeque<(PathBuf, Vec<String>)> = VecDeque::new();
        queue.push_back((item.path.clone(), Vec::new()));

        while let Some((dir, sub_dirs)) = queue.pop_front() {
            if cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let children = match collect_directory(item.fs.as_ref(), &dir) {
                Ok(children) => children,
                Err(e) => {
                    log::warn!("降下集約の列挙に失敗したため配下を諦める {dir:?}: {e}");
                    continue;
                }
            };
            for child in children {
                if cancellation_token.load(Ordering::Relaxed) {
                    return Err(AppError::OperationCancelled);
                }
                if child.file_type == FileType::ParentDir {
                    continue;
                }
                if child.is_reparse_point() {
                    log::warn!(
                        "降下集約は起点より下の reparse point へ降りない（#1516）: {:?}",
                        child.path
                    );
                    continue;
                }
                if child.is_dir() {
                    let mut deeper = sub_dirs.clone();
                    deeper.push(child.name);
                    queue.push_back((child.path, deeper));
                    continue;
                }
                expanded.push(TransferSource {
                    dest_name: descended_flatten_name(&base, &sub_dirs, &child.name, separator),
                    path: child.path,
                    name: child.name,
                    fs: item.fs.clone(),
                    // 集中複写はサブフォルダーを切らない（#1479）ので実際には空だが、
                    // 器の値をそのまま引き継ぐ——ここで `Vec::new()` と書くと、器に
                    // 相対階層が載る日に黙って落ちる。
                    rel_dir: item.rel_dir.clone(),
                    // 展開し終えた項目はファイル。二度目の降下は起きない。
                    flatten_descend: None,
                });
                found += 1;
                if found.is_multiple_of(PROGRESS_EVERY) {
                    progress(collecting(found, &top_name));
                }
            }
        }
    }

    // 分母を確定させた 1 通（進捗ダイアログはここで作られ、転送が始まるまで現れない）。
    progress(collecting(expanded.len(), ""));
    Ok(expanded)
}

/// 列挙中の進捗通知。`processed_items` は 0 のままなので、ダイアログは作られても現れない。
fn collecting(found: usize, current: &str) -> ProgressInfo {
    ProgressInfo {
        total_items: found,
        processed_items: 0,
        total_bytes: 0,
        processed_bytes: 0,
        current_item_name: current.to_string(),
        byte_scope: ByteProgressScope::Item,
    }
}
