//! 仮想ごみ箱（#1434）の退避と復元。
//!
//! ごみ箱の無い保存先（[`WritableFileSystem::supports_virtual_trash`] が真の項目）の通常削除を、
//! ローカルの退避フォルダーへの**移動**に置き換える。移動そのものは [`MoveJob`] に任せる——
//! FS 跨ぎは「コピー → 運べた分だけ出所を削除」、ローカルどうしはシェルの移動で、部分失敗・
//! 照合（#2621）・出所が残った項目の扱いは移動と同じ規約に乗る。ここが持つのは
//! **退避単位の器**（名前・マニフェスト・期限切れの掃除）と、移動の実績を削除の実績へ
//! 読み替えることだけ。
//!
//! # 退避単位の形
//!
//! ```text
//! <root>\<YYYYMMDD-HHMMSS-xxxxxxxx>\manifest.toml
//!                                  \0\<名前>     ← 元の親フォルダーごとに 1 つの番号
//!                                  \1\<名前>
//! ```
//!
//! 親ごとに番号を切るのは、検索結果のように**別の親の同じ名前**を 1 回で消せるから。番号は
//! 移動の `rel_dir`（宛先の下に切るサブフォルダー）として渡すので、移動側は 1 行も変えない。
//!
//! # 何もしない側へ倒す規則
//!
//! - **上限を超えたら 1 件も動かさない**（[`AppError::VirtualTrashTooLarge`]）。測れなかった
//!   ときも同じ——測れない木は、運ぶ途中でも同じ所で止まる。
//! - **掃除で消すのは名前が退避単位の形のものだけ**（[`is_expired`]）。退避フォルダーに利用者が
//!   置いた物は読めない名前なので残る。
//! - 掃除の失敗は削除を止めない（ログだけ）。掃除は利用者が頼んだ操作ではない。
//!
//! [`WritableFileSystem::supports_virtual_trash`]: crate::domain::file_system::WritableFileSystem::supports_virtual_trash
//! [`is_expired`]: crate::domain::virtual_trash::is_expired

use super::file_op;
use super::jobs::{CopyJob, FileJob, JobContext, MoveJob};
use crate::domain::error::{AppError, summarize_names};
use crate::domain::file_system::{FileSystem, FileType, TransferSource, VecSink};
use crate::domain::fs_boundary_path::split_child;
use crate::domain::virtual_trash::{
    MANIFEST_FILE, Manifest, ManifestItem, VirtualTrashPolicy, entry_name, is_expired,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// `FILE_ATTRIBUTE_REPARSE_POINT`。リンクの先は運ばない（移動はリンク自体を動かす）ので
/// サイズにも数えない。
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// 退避の実績（[`trash_into_virtual`] が返す）。
#[derive(Debug, Default)]
pub(super) struct VirtualTrashOutcome {
    /// 退避できた項目の `(元パス, 退避先のローカルパス)`。出所が消えたものだけ。
    pub trashed: Vec<(PathBuf, PathBuf)>,
    /// 出所の削除が途中で止まった**フォルダー**があったか。配下の一部は消えている（退避先の
    /// 複製だけが唯一のコピー）ので、複製は消さずに残し、実変更として扱う。
    pub partial: bool,
}

/// `paths`（すべて `fs` の項目で、仮想ごみ箱の対象）を退避単位へ移す。
///
/// 実績は成否に関わらず返す（削除ジョブの規約。途中で失敗しても運べた分は出所から消えている）。
pub(super) fn trash_into_virtual(
    ctx: &JobContext,
    policy: &VirtualTrashPolicy,
    fs: &Arc<dyn FileSystem>,
    paths: &[PathBuf],
    names: &[String],
    hwnd: Option<isize>,
) -> (VirtualTrashOutcome, Result<(), AppError>) {
    let none = VirtualTrashOutcome::default();
    // 1. 上限。**何かを動かす前に**測る。
    match measure_within(fs.as_ref(), paths, policy.max_bytes, ctx) {
        Ok(true) => {}
        Ok(false) => {
            return (
                none,
                Err(AppError::VirtualTrashTooLarge {
                    names: summarize_names(names.iter()),
                    limit: format!("{} MiB", policy.max_bytes / (1024 * 1024)),
                }),
            );
        }
        Err(e) => return (none, Err(e)),
    }

    // 2. 期限切れの掃除。器を作る前に済ませる（今回の退避単位を巻き込まない）。
    purge_expired(policy, std::time::SystemTime::now());

    // 3. 退避単位の器とマニフェスト。
    let (entry, mut manifest) = match prepare_entry(policy, fs.as_ref(), paths, names) {
        Ok(v) => v,
        Err(e) => return (none, Err(e)),
    };
    let items = manifest.items.clone();

    // 4. 移動。出所 FS の項目を、親ごとの番号フォルダーへ。
    let sources: Vec<TransferSource> = paths
        .iter()
        .zip(names)
        .zip(&items)
        .flat_map(|((path, name), item)| {
            TransferSource::all_from(vec![path.clone()], vec![name.clone()], fs)
                .into_iter()
                .map(|s| s.with_rel_segments(vec![item.group.to_string()]))
        })
        .collect();
    let job = MoveJob {
        items: sources,
        dest: entry.clone(),
        dest_fs: policy.local_fs.clone(),
        hwnd,
        // 退避先はローカルの私物フォルダーなので、権限は OS の既定のまま。
        acl: Default::default(),
        // 戻したときに元の日時で戻るよう、作り直したフォルダーの日時も揃える。
        preserve_dir_timestamps: true,
        // 新しい器へ運ぶので衝突は起きない。起きたら確認する側へ倒す。
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: policy.verify,
    };
    let result = job.execute(ctx);
    let info = ctx.transfer_undo.borrow_mut().take();
    // 運ばれなかった項目の一覧は移動の画面の語彙なので、削除の完了通知へは載せない。
    // 失敗は `result` が運ぶ。
    ctx.transfer_report.borrow_mut().take();

    let mut outcome = VirtualTrashOutcome::default();
    let mut partial_marked = false;
    if let Some(info) = info {
        for (src, dest) in &info.items {
            if info.is_source_retained(fs.as_ref(), src) {
                // 出所の削除に失敗した。**ファイル**なら 1 回の削除が成否のどちらかなので出所は
                // 無傷で、退避先の複製は要らない。**フォルダー**は違う——接続型の再帰削除
                // （`delete_recursive`）は子を順に消し、途中で止まるとトップレベルが残る。
                // 残ったフォルダーは配下の無変更を保証しないので、消えた子の唯一のコピーで
                // ある退避先を残す（取り消しの記録には載せない。元の場所にフォルダーが残って
                // いて、戻すと結合になる）。種別が分からなければ残す側へ倒す。
                let is_dir = policy
                    .local_fs
                    .get_item(dest)
                    .map(|i| i.is_dir())
                    .unwrap_or(true);
                if is_dir {
                    log::warn!(
                        "仮想ごみ箱: 出所の削除が途中で止まったフォルダーの退避先を残す: {} -> {}",
                        src.display(),
                        dest.display()
                    );
                    outcome.partial = true;
                    if let Some(i) = paths.iter().position(|p| same_path(p, src)) {
                        manifest.items[i].partial = true;
                        partial_marked = true;
                    }
                } else {
                    discard_local(policy, std::slice::from_ref(dest));
                }
                continue;
            }
            // 実績の出所は**投入した綴り**へ戻して載せる。ローカルのシェル転送は正規化した
            // 綴りで返すので、そのままだと記録（`build_delete_record`）が投入項目と突き合わない。
            match submitted_spelling(paths, src) {
                Some(path) => outcome.trashed.push((path.clone(), dest.clone())),
                None => log::warn!(
                    "仮想ごみ箱: 投入していない出所の実績を無視: {}",
                    src.display()
                ),
            }
        }
    }
    if partial_marked {
        // 出所の削除が途中で止まったフォルダーを manifest に残す（#2714）。復元画面が
        // 「配下の一部は消えている」と示せるように。失敗は削除を止めない。
        if let Err(e) = write_manifest(policy, &entry, &manifest) {
            log::warn!("仮想ごみ箱: manifest の書き直しに失敗: {e}");
        }
    }
    if outcome.trashed.is_empty() && !outcome.partial {
        // 1 件も退避できなかった器（途中まで書いた残骸ごと）は残さない。部分削除の
        // フォルダーの複製を残すときは器ごと残す（マニフェストが元の場所の手がかり）。
        discard_local(policy, std::slice::from_ref(&entry));
    }
    (outcome, result)
}

/// 実績の出所 `src` に当たる投入時の綴り。
fn submitted_spelling<'a>(paths: &'a [PathBuf], src: &Path) -> Option<&'a PathBuf> {
    paths.iter().find(|p| same_path(p, src))
}

/// 綴りの正規化を通して同じパスか（転送の実績どうしの比較と同じ規則）。
fn same_path(a: &Path, b: &Path) -> bool {
    let normalize = crate::domain::virtual_path::normalize_path_buf;
    normalize(a) == normalize(b)
}

/// `paths` の合計サイズが `limit` 以下か。超えた時点で走査をやめて `false`。
fn measure_within(
    fs: &dyn FileSystem,
    paths: &[PathBuf],
    limit: u64,
    ctx: &JobContext,
) -> Result<bool, AppError> {
    let mut total: u64 = 0;
    let mut pending: Vec<PathBuf> = Vec::new();
    for path in paths {
        let item = fs.get_item(path)?;
        if is_descendable(item.file_type, item.attributes) {
            pending.push(path.clone());
        } else {
            total = total.saturating_add(item.size);
        }
        if total > limit {
            return Ok(false);
        }
    }
    while let Some(dir) = pending.pop() {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = VecSink::default();
        fs.list_directory(&dir, &mut sink, Some(ctx.cancellation_token))?;
        for child in sink.items {
            match child.file_type {
                FileType::ParentDir => {}
                t if is_descendable(t, child.attributes) => pending.push(child.path),
                _ => total = total.saturating_add(child.size),
            }
            if total > limit {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// 降りて中身を数えるフォルダーか（リンクは降りない）。
fn is_descendable(file_type: FileType, attributes: u32) -> bool {
    file_type == FileType::Directory && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

/// 退避単位の器を作り、マニフェストを書く。戻り値は器のパスと書いたマニフェスト
/// （`items` は `paths` と同順）。
fn prepare_entry(
    policy: &VirtualTrashPolicy,
    fs: &dyn FileSystem,
    paths: &[PathBuf],
    names: &[String],
) -> Result<(PathBuf, Manifest), AppError> {
    let local = policy.local_fs.as_writable().ok_or(AppError::Unsupported)?;
    if !policy.local_fs.exists(&policy.root) {
        let (parent, name) = split_child(&policy.root);
        local.create_dir(&parent, &name, None)?;
    }
    let nonce: u32 = rand::random();
    let entry = local.create_dir(
        &policy.root,
        &entry_name(std::time::SystemTime::now(), nonce),
        None,
    )?;

    // 親ごとの番号。出現順に振る。
    let mut parents: Vec<PathBuf> = Vec::new();
    let items: Vec<ManifestItem> = paths
        .iter()
        .zip(names)
        .map(|(path, name)| {
            let (parent, _) = split_child(path);
            let group = match parents.iter().position(|p| *p == parent) {
                Some(i) => i,
                None => {
                    parents.push(parent);
                    parents.len() - 1
                }
            };
            ManifestItem {
                group: group as u32,
                original: path.to_string_lossy().into_owned(),
                name: name.clone(),
                // 再起動後に元の FS を引き当てる正規ロケーション（#2714）。
                location: fs.item_location(path).map(|v| v.to_canonical_url()),
                partial: false,
            }
        })
        .collect();
    let manifest = Manifest {
        deleted_at: chrono::Utc::now().to_rfc3339(),
        // 元の場所の表示用（接続先の URL 等）。持たない FS では空——項目ごとの元パスは
        // `items` が持つ。
        source: paths
            .first()
            .and_then(|p| fs.filesystem_location(p))
            .map(|l| l.to_string_lossy().into_owned())
            .unwrap_or_default(),
        items,
    };
    write_manifest(policy, &entry, &manifest)?;
    Ok((entry, manifest))
}

/// `entry` の `manifest.toml` を（上書きで）書く。
fn write_manifest(
    policy: &VirtualTrashPolicy,
    entry: &Path,
    manifest: &Manifest,
) -> Result<(), AppError> {
    let local = policy.local_fs.as_writable().ok_or(AppError::Unsupported)?;
    let text = manifest.to_toml()?;
    let mut w = local.open_write(&entry.join(MANIFEST_FILE), None, None, None)?;
    std::io::Write::write_all(&mut w, text.as_bytes())?;
    Ok(())
}

/// 保持期限を過ぎた退避単位を恒久削除する。失敗はログだけ。
pub(super) fn purge_expired(policy: &VirtualTrashPolicy, now: std::time::SystemTime) {
    if policy.retention_days == 0 || !policy.local_fs.exists(&policy.root) {
        return;
    }
    let mut sink = VecSink::default();
    if let Err(e) = policy
        .local_fs
        .list_directory(&policy.root, &mut sink, None)
    {
        log::warn!("仮想ごみ箱: 一覧に失敗したので掃除しない: {e}");
        return;
    }
    let expired: Vec<PathBuf> = sink
        .items
        .into_iter()
        .filter(|i| i.file_type == FileType::Directory)
        .filter(|i| is_expired(&i.name, now, policy.retention_days))
        .map(|i| i.path)
        .collect();
    discard_local(policy, &expired);
}

/// 退避フォルダーの中の物を恒久削除する。失敗はログだけ。
fn discard_local(policy: &VirtualTrashPolicy, paths: &[PathBuf]) {
    discard(&policy.local_fs, paths);
}

/// [`discard_local`] の本体（方針を持たない復元ジョブからも呼ぶ）。
fn discard(local_fs: &Arc<dyn FileSystem>, paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let Some(local) = local_fs.as_writable() else {
        return;
    };
    if let Err(e) = local.delete_items_permanently(paths, None, None, None, None) {
        log::warn!("仮想ごみ箱: 片付けに失敗: {e}");
    }
}

/// 仮想ごみ箱へ退避した項目を元の場所へ戻すジョブ（削除の Undo。#1434）。
///
/// 同じ削除にシェルのごみ箱へ送った項目が混ざっていれば（1 つのローカル FS の中で固定ディスクと
/// 共有フォルダーを同時に消したとき）、そちらは `shell_paths` で受けて `restore_items` へ回す
/// ——取り消しは 1 回の操作で 1 本のジョブにする（`Z` 1 回で両方が戻る）。
///
/// 戻しは元の親ごとに [`CopyJob`] でコピーし、着いた分の退避先を**自分で恒久削除**する。
/// 移動にしないのは、FS 跨ぎの移動が出所（退避フォルダー）を `delete_items_partial`＝シェルの
/// ごみ箱送りで消すから——戻した物の複製が OS のごみ箱に溜まり、「削除した覚えのない物」に見える。
/// **無人モードは効かせない**（取り消しが 2 度目の破壊にならないように。移動の Undo と同じ）。
/// 衝突でスキップした項目は退避先に残る。戻せた分は `TransferUndoInfo::items` に
/// `(着地したパス, 退避先)` で載る（別名に着地したら元パスとは違う。記録の分割は退避先で
/// 引き当て、やり直しの対象を着地したパスへ付け替える）。
pub struct RestoreVirtualTrashJob {
    /// `(元パス, 退避先のローカルパス)`。
    pub items: Vec<(PathBuf, PathBuf)>,
    /// 元の場所の FS。
    pub fs: Arc<dyn FileSystem>,
    /// 退避先の FS（ローカル）。
    pub local_fs: Arc<dyn FileSystem>,
    /// 同じ削除でシェルのごみ箱へ送った項目のごみ箱内パス。
    pub shell_paths: Vec<PathBuf>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreVirtualTrashJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut changed_any = false;
        let mut first_err: Option<AppError> = None;
        // シェルのごみ箱から戻せたか。`undelete` は項目別の結末を返さないので、この呼び出しの
        // 成否でまとめて決める（戻し転送の失敗と混ぜない——混ぜると、戻ったシェル側の項目が
        // 「残り」として取り消し側に居残る）。
        let mut shell_restored = false;
        if !self.shell_paths.is_empty() {
            match self.fs.as_shell_actionable() {
                Some(s) => {
                    let (outcome, res) = s.restore_items(&self.shell_paths, self.hwnd);
                    changed_any |= outcome.restored_any;
                    match res {
                        Ok(()) => shell_restored = true,
                        Err(e) => {
                            first_err.get_or_insert(e);
                        }
                    }
                }
                None => {
                    first_err.get_or_insert(AppError::Unsupported);
                }
            }
        }

        // 元の親ごとに束ねる（出現順）。
        let mut groups: Vec<(PathBuf, Vec<&(PathBuf, PathBuf)>)> = Vec::new();
        for pair in &self.items {
            let (parent, _) = split_child(&pair.0);
            match groups.iter_mut().find(|(p, _)| *p == parent) {
                Some((_, v)) => v.push(pair),
                None => groups.push((parent, vec![pair])),
            }
        }

        let mut restored: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (parent, pairs) in groups {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                first_err.get_or_insert(AppError::OperationCancelled);
                break;
            }
            let sources: Vec<TransferSource> = pairs
                .iter()
                .flat_map(|(orig, trash)| {
                    // 退避は改名しない（退避先の名前は元の名前のまま）ので宛先名は載せない。
                    // 表示名だけ元パスから取る。
                    let (_, name) = split_child(orig);
                    TransferSource::all_from(vec![trash.clone()], vec![name], &self.local_fs)
                })
                .collect();
            let job = CopyJob {
                items: sources,
                dest: parent,
                dest_fs: self.fs.clone(),
                hwnd: self.hwnd,
                acl: Default::default(),
                preserve_dir_timestamps: true,
                unattended: None,
                timestamp_tolerance: Default::default(),
                verify: false,
            };
            let res = job.execute(ctx);
            ctx.transfer_report.borrow_mut().take();
            let mut landed: Vec<PathBuf> = Vec::new();
            if let Some(info) = ctx.transfer_undo.borrow_mut().take() {
                // 宛先を変えた証拠はコピーの実績から取る。転送の実績では着地が `items`（上書き・
                // 結合の着地は `overwritten` にも載る）、途中失敗で書いた分が `changed_any` に
                // 分かれている（#2633）ので、3 つの和で見る。下の `restored` は「退避側を消して
                // よいか」の判定で、実変更の有無とは別——上書き・結合だけの回を実変更なしと
                // すると、履歴文脈なしの戻し（復元画面, #2714）で `Opaque` が積まれず、直後の
                // `Z` が一つ前の操作へ進む。
                changed_any |= !info.items.is_empty() || info.changed_any;
                // 既存物へ着地した項目（上書き・結合）は「戻した」と言えない——利用者の物と
                // 混ざっている。退避先も消さずに残す。
                //
                // 実績は**実際に着地したパス**で載せる。衝突で［両方残す］を選ぶと `a~1.txt` の
                // ような別名に着地する——元パス（`a.txt`、利用者が残した既存物）を「戻した」と
                // 載せると、やり直し（`Y`）がその既存物を消しにいく。
                for (trash, dest) in &info.items {
                    if info.overwritten.iter().any(|o| o == trash) {
                        continue;
                    }
                    if pairs.iter().any(|(_, t)| same_path(t, trash)) {
                        restored.push((dest.clone(), trash.clone()));
                        landed.push(trash.clone());
                    }
                }
            }
            discard(&self.local_fs, &landed);
            if let Err(e) = res {
                first_err.get_or_insert(e);
                if matches!(first_err, Some(AppError::OperationCancelled)) {
                    break;
                }
            }
        }
        changed_any |= !restored.is_empty();

        remove_emptied_entries(&self.local_fs, &restored);

        // 実績: 退避先から戻した `(元パス, 退避先)` に続けて、シェルのごみ箱から戻せたなら
        // そのごみ箱内パスを `(ごみ箱内パス, ごみ箱内パス)` で載せる（記録の分割が項目の済みを
        // 引く材料。シェル側の項目は元パスを知らないのでごみ箱内パスで引く）。
        if shell_restored {
            restored.extend(self.shell_paths.iter().map(|p| (p.clone(), p.clone())));
        }
        *ctx.transfer_undo.borrow_mut() = Some(super::TransferUndoInfo {
            items: restored,
            clean: true,
            changed_any,
            ..Default::default()
        });
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|(original, _trash)| SubjectItem::named_by_path(original));
        Some(OperationSubjects::new(items, None))
    }
}

/// 戻し終えて空になった退避単位を片付ける。番号フォルダーが全部空なら器ごと消す
/// （残るのはマニフェストだけ）。1 件でも残っていれば触らない。
fn remove_emptied_entries(local_fs: &Arc<dyn FileSystem>, restored: &[(PathBuf, PathBuf)]) {
    let mut entries: Vec<PathBuf> = Vec::new();
    for (_, trash) in restored {
        if let Some(entry) = trash.parent().and_then(Path::parent)
            && !entries.iter().any(|e| e == entry)
        {
            entries.push(entry.to_path_buf());
        }
    }
    remove_empty_entry_dirs(local_fs, &entries);
}

/// `entries`（退避単位のフォルダー）のうち、実体が残っていないものを消す。
fn remove_empty_entry_dirs(local_fs: &Arc<dyn FileSystem>, entries: &[PathBuf]) {
    let Some(local) = local_fs.as_writable() else {
        return;
    };
    for entry in entries {
        if entry_is_empty(local_fs.as_ref(), entry)
            && let Err(e) =
                local.delete_items_permanently(std::slice::from_ref(entry), None, None, None, None)
        {
            log::warn!(
                "仮想ごみ箱: 空の退避単位を消せない: {}: {e}",
                entry.display()
            );
        }
    }
}

/// 仮想ごみ箱の退避を完全に削除するジョブ（#2714 の復元画面。「完全に削除」「すべて空にする」）。
///
/// `targets` は退避単位の中の項目（`<entry>\<group>\<name>`）か退避単位のフォルダー。
/// **何かを消す前に全件を検査し**（[`is_discardable`]）、1 件でも外れれば何も消さずに失敗する
/// ——画面の選択や manifest が壊れていても、退避フォルダーの外と、退避フォルダーに利用者が
/// 置いた物を消さないため。消したあとで空になった退避単位（マニフェストだけが残る器）も片付ける。
pub struct DiscardVirtualTrashJob {
    pub root: PathBuf,
    pub local_fs: Arc<dyn FileSystem>,
    pub targets: Vec<PathBuf>,
    pub hwnd: Option<isize>,
}

impl FileJob for DiscardVirtualTrashJob {
    fn op_type(&self) -> usize {
        file_op::DISCARD_VIRTUAL_TRASH
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        use crate::domain::virtual_trash::parse_entry_time;
        // 1. 全件の検査。
        if let Some(bad) = self.targets.iter().find(|t| !is_discardable(&self.root, t)) {
            return Err(AppError::InvalidPath(
                bad.to_string_lossy().into_owned().into(),
            ));
        }
        let local = self.local_fs.as_writable().ok_or(AppError::Unsupported)?;

        // 2. 恒久削除。
        let result = local.delete_items_permanently(
            &self.targets,
            None,
            self.hwnd,
            None,
            Some(ctx.cancellation_token),
        );
        let changed_any = self.targets.iter().any(|t| !self.local_fs.exists(t));

        // 3. 空になった退避単位。退避単位の直下より深い target の、退避単位だけを見る。
        let mut entries: Vec<PathBuf> = Vec::new();
        for t in &self.targets {
            if let Some(entry) = entry_of(&self.root, t)
                && entry != *t
                && entry
                    .file_name()
                    .is_some_and(|n| parse_entry_time(&n.to_string_lossy()).is_some())
                && !entries.contains(&entry)
            {
                entries.push(entry);
            }
        }
        remove_empty_entry_dirs(&self.local_fs, &entries);

        *ctx.transfer_undo.borrow_mut() = Some(super::TransferUndoInfo {
            changed_any,
            ..Default::default()
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.targets.iter().map(|p| SubjectItem::named_by_path(p));
        Some(OperationSubjects::new(items, None))
    }
}

/// `target` を [`DiscardVirtualTrashJob`] が消してよいか。`root` の真の配下で、`root` から先の
/// 要素がすべて実名（`.` `..` `:` 区切りを含まない。[`is_plain_child_name`]）で、`root` 直下の
/// 要素が退避単位の形の名前のときだけ真。
///
/// `is_under_root` は文字列の前方一致なので、`<root>\<entry>\0\..\..\X` を通してしまう——
/// 恒久削除は `..` を解決して `root` の外を消す。退避単位の形でない直下の物は利用者が置いた物で、
/// 一覧にも片付けにも出さない約束（`virtual_trash_catalog`）。
///
/// [`is_plain_child_name`]: crate::domain::fs_boundary_path::is_plain_child_name
fn is_discardable(root: &Path, target: &Path) -> bool {
    use crate::domain::fs_boundary_path::is_plain_child_name;
    use crate::domain::virtual_trash::{is_under_root, parse_entry_time};
    if !is_under_root(target, root) {
        return false;
    }
    let root_len = root
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .chars()
        .count();
    let rest: String = target
        .to_string_lossy()
        .replace('/', "\\")
        .chars()
        .skip(root_len)
        .collect();
    let segments: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
    segments
        .first()
        .is_some_and(|entry| parse_entry_time(entry).is_some())
        && segments.iter().all(|s| is_plain_child_name(s))
}

/// `target`（`root` の配下）が属する退避単位のフォルダー。`root` 直下の最初の要素。
fn entry_of(root: &Path, target: &Path) -> Option<PathBuf> {
    const BACKSLASH: char = '\\';
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\");
    let root_s = norm(root);
    let target_s = norm(target);
    let root_len = root_s.trim_end_matches(BACKSLASH).chars().count();
    let rest: String = target_s.chars().skip(root_len).collect();
    let first = rest.split(BACKSLASH).find(|c| !c.is_empty())?;
    Some(root.join(first))
}

/// 退避単位にマニフェスト以外の実体が残っていないか（番号フォルダーはすべて空）。
fn entry_is_empty(fs: &dyn FileSystem, entry: &Path) -> bool {
    let mut sink = VecSink::default();
    if fs.list_directory(entry, &mut sink, None).is_err() {
        return false;
    }
    sink.items.iter().all(|i| match i.file_type {
        FileType::ParentDir => true,
        FileType::Directory => {
            let mut inner = VecSink::default();
            fs.list_directory(&i.path, &mut inner, None).is_ok()
                && inner
                    .items
                    .iter()
                    .all(|c| c.file_type == FileType::ParentDir)
        }
        _ => i.name.eq_ignore_ascii_case(MANIFEST_FILE),
    })
}
