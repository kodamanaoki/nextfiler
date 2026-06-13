use crate::domain::error::AppError;
use crate::domain::file_system::TransferDest;
use crate::infrastructure::local_filesystem::progress_sink::{ProgressSink, TransferCapture};
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FileOperation, IFileOperation, IFileOperationProgressSink, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

/// パスを照合用キー（長形・小文字）へ正規化する。
///
/// シェルの `SIGDN_FILESYSPATH` は常に長形パスを返すが、`tempfile` 等は 8.3 短縮名
/// （例 `RUNNER~1`）を含むパスを返すことがある。照合前に `GetLongPathNameW` で長形へ
/// 揃え、Windows の大文字小文字非依存に合わせて小文字化する。存在しない/失敗時は
/// 入力の小文字化にフォールバックする（捕捉済みパスは既に長形のため一致する）。
pub(crate) fn match_key(path: &Path) -> String {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: wide は null 終端済み。1 回目で必要長を得て確保し、2 回目で書き込む。
    let key = unsafe {
        let len = GetLongPathNameW(PCWSTR(wide.as_ptr()), None);
        if len == 0 {
            None
        } else {
            let mut buf = vec![0u16; len as usize];
            let written = GetLongPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf));
            if written == 0 || written as usize >= buf.len() {
                None
            } else {
                Some(String::from_utf16_lossy(&buf[..written as usize]))
            }
        }
    };
    key.unwrap_or_else(|| path.to_string_lossy().to_string())
        .to_lowercase()
}

/// 実行前にスナップショットするトップレベル項目 1 件の情報（#560）。
struct IntendedItem {
    /// 元の src パス（`TransferDest.src` にそのまま使う）。
    src: PathBuf,
    /// 捕捉した src と突き合わせる照合キー（実行前に算出＝move で消える前に長形化）。
    src_key: String,
    /// 捕捉漏れ時のフォールバック宛先（`dest_dir/src名`）。
    intended_dest: PathBuf,
    /// 想定宛先の照合キー（上書き判定用）。事前存在ありなら長形が得られる。
    dest_key: String,
    /// 想定宛先が実行前に既存だったか（上書き判定の前提）。
    pre_existed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransferMode {
    Copy,
    Move,
}

pub fn copy_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    transfer_items(
        srcs,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Copy,
        false,
        None,
    )
    .map(|_| ())
}

pub fn move_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    transfer_items(
        srcs,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Move,
        false,
        None,
    )
    .map(|_| ())
}

/// Undo 基盤（#560）向け: copy しつつトップレベル項目の実宛先と上書き有無を返す。
#[allow(clippy::too_many_arguments)]
pub fn copy_items_tracked(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    conflict: &mut crate::domain::job_ui::ConflictResolver,
) -> Result<Vec<TransferDest>, AppError> {
    transfer_items(
        srcs,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Copy,
        true,
        Some(conflict),
    )
}

/// Undo 基盤（#560）向け: move しつつトップレベル項目の実宛先と上書き有無を返す。
#[allow(clippy::too_many_arguments)]
pub fn move_items_tracked(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    conflict: &mut crate::domain::job_ui::ConflictResolver,
) -> Result<Vec<TransferDest>, AppError> {
    transfer_items(
        srcs,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Move,
        true,
        Some(conflict),
    )
}

/// copy/move の共通実装。`capture` が true のとき、ProgressSink でトップレベル項目の
/// 実宛先を捕捉し、事前存在スナップショットと突き合わせて `Vec<TransferDest>` を返す。
#[allow(clippy::too_many_arguments)]
fn transfer_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    mode: TransferMode,
    capture: bool,
    mut conflict: Option<&mut crate::domain::job_ui::ConflictResolver>,
) -> Result<Vec<TransferDest>, AppError> {
    let srcs: Vec<PathBuf> = srcs
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();
    let dest = crate::domain::virtual_path::normalize_path_buf(dest);

    // capture 時のみ: トップレベル項目の照合キー・想定宛先・事前存在を実行前にスナップショットする。
    // src_key は move で出所が消える前に長形化しておく（捕捉側の src も長形のため一致する）。
    let intended: Vec<IntendedItem> = if capture {
        srcs.iter()
            .map(|src| {
                let intended_dest = match src.file_name() {
                    Some(name) => dest.join(name),
                    None => dest.clone(),
                };
                let pre_existed = intended_dest.exists();
                IntendedItem {
                    src_key: match_key(src),
                    dest_key: match_key(&intended_dest),
                    src: src.clone(),
                    intended_dest,
                    pre_existed,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let transfer_capture = capture.then(|| TransferCapture {
        captured: captured.clone(),
    });

    // #543: capture 時、上書きが起きる既存宛先について事前にアプリ側で上書き確認を出す
    // （ネイティブ経路でも従来の OS 確認に相当するダイアログを ConflictResolver 経由で表示し、
    // 機能後退を防ぐ）。「上書き」を選んだ宛先のみ copy 前にごみ箱へ明示削除してトラッシュを
    // 捕捉し（Win32 の上書きでは PostDeleteItem が発火せず旧ファイルがごみ箱に行かないため、
    // 明示削除で確実に退避する）、「スキップ」は転送対象から除外する。削除後は宛先が消えるので
    // 衝突なくコピーでき、捕捉トラッシュを Undo の復元元に使う。
    let mut copy_srcs: Vec<PathBuf> = Vec::new();
    let mut to_backup: Vec<PathBuf> = Vec::new();
    let mut skipped_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    if capture {
        for item in &intended {
            if item.pre_existed {
                let name = item
                    .intended_dest
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                // 確認先（ConflictResolver）があれば上書き確認を出す。無ければ従来どおり上書き。
                // Overwrite=退避してコピー / Skip=この項目のみ除外 / Cancel=操作全体を中断
                // （クラウド経路と同じく OperationCancelled を返す。事前削除・コピーはまだ未実行
                // なので途中の副作用は無い）。
                use crate::domain::job_ui::ConflictResolution;
                let resolution = match conflict.as_deref_mut() {
                    Some(c) => c.resolve(&name),
                    None => ConflictResolution::Overwrite,
                };
                match resolution {
                    ConflictResolution::Overwrite => {
                        to_backup.push(item.intended_dest.clone());
                        copy_srcs.push(item.src.clone());
                    }
                    ConflictResolution::Skip => {
                        skipped_keys.insert(item.src_key.clone());
                    }
                    ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                }
            } else {
                copy_srcs.push(item.src.clone());
            }
        }
    } else {
        copy_srcs = srcs.clone();
    }
    let overwrite_backups: Vec<crate::domain::file_system::TrashedItem> = if to_backup.is_empty() {
        Vec::new()
    } else {
        // 退避（ごみ箱削除）に失敗しても転送自体は続行する。捕捉できなかった上書きは
        // backups が空のままになり、Undo 基盤側で非可逆（Opaque）にフォールバックする（#543）。
        super::crud::delete_items_tracked(&to_backup, owner, progress_callback, cancellation_token)
            .unwrap_or_default()
    };

    // 転送対象が無い（全項目スキップ等）場合は IFileOperation を実行しない。操作ゼロで
    // PerformOperations を呼ぶと E_UNEXPECTED で失敗するため、ここで空の結果を返す（#543）。
    if copy_srcs.is_empty() {
        let kept: Vec<IntendedItem> = intended
            .into_iter()
            .filter(|i| !skipped_keys.contains(&i.src_key))
            .collect();
        return Ok(build_outcomes(kept, &[], &overwrite_backups));
    }

    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| AppError::Io(e.into()))?
    };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op
            .SetOperationFlags(FOF_ALLOWUNDO)
            .map_err(|e| AppError::Io(e.into()))?;

        let cancel_ptr = cancellation_token.map(|t| t as *const _);
        let cb_ptr = progress_callback.map(|cb| {
            let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
            std::mem::transmute(p)
        });
        let sink: IFileOperationProgressSink =
            ProgressSink::with_capture(cancel_ptr, cb_ptr, transfer_capture).into();
        let cookie = file_op.Advise(&sink).unwrap_or(0);

        // 宛先ディレクトリのバリデーション
        if let Some(name) = dest.file_name() {
            validation::validate_file_name(&name.to_string_lossy())?;
        }

        if !dest.exists()
            && let Err(e) = std::fs::create_dir_all(&dest)
        {
            log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
            return Err(AppError::Io(e));
        }

        let dst_str = dest.to_string_lossy();
        let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();
        let dst_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(dst_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;

        for src in &copy_srcs {
            let src_str = src.to_string_lossy();
            let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
            if let Ok(src_item) = SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(src_wide.as_ptr()), None)
            {
                match mode {
                    TransferMode::Copy => {
                        let _ = file_op.CopyItem(&src_item, &dst_item, None, None);
                    }
                    TransferMode::Move => {
                        let _ = file_op.MoveItem(&src_item, &dst_item, None, None);
                    }
                }
            }
        }

        let op_result = file_op.PerformOperations();
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
        if let Err(e) = op_result {
            let code = e.code().0 as u32;
            if win32_error_codes::is_cancelled(code) {
                return Err(AppError::OperationCancelled);
            }
            return Err(AppError::Io(e.into()));
        }
    }

    if !capture {
        return Ok(Vec::new());
    }

    // 捕捉した実宛先と事前存在スナップショットを突き合わせて TransferDest を組み立てる。
    // スキップを選んだ項目は転送していないため intended から除外する（#543）。
    let captured = captured.borrow();
    let kept: Vec<IntendedItem> = intended
        .into_iter()
        .filter(|i| !skipped_keys.contains(&i.src_key))
        .collect();
    Ok(build_outcomes(kept, &captured, &overwrite_backups))
}

/// `intended`（実行前スナップショット）と `captured`（全 Post イベントの src・実宛先）から
/// トップレベル項目ごとの `TransferDest` を組む。
///
/// 照合は `match_key`（長形・小文字）で行い、短縮名↔長形やケース差を吸収する。配下項目は
/// どの intended の `src_key` とも一致しないため自然に除外される。上書き判定 = 事前存在あり
/// かつ 実宛先が想定宛先と一致（自動リネーム時は別パスのため上書きではない）。捕捉漏れは
/// 安全側で上書き扱いにして可逆判定から外す。
///
/// 上書きが起きた項目は、`FOF_ALLOWUNDO` 付き転送で旧宛先がごみ箱へ送られ
/// `PostDeleteItem`（`capture_delete`）として `captured` に `(旧宛先パス, ごみ箱内パス)` で
/// 混在する。転送ペアの第 1 要素は出所 src、削除ペアの第 1 要素は宛先 dest なので、削除ペアは
/// `dest_key` で識別できる。上書き項目はこの削除ペアからごみ箱パスを引き当て `trash` に詰める
/// （#543 上書きリカバリ）。引けない上書きは `trash = None`（その上書きは Undo 不可）。
/// `captured` のキー化以外は純粋ロジック。
fn build_outcomes(
    intended: Vec<IntendedItem>,
    captured: &[(PathBuf, PathBuf)],
    backups: &[crate::domain::file_system::TrashedItem],
) -> Vec<TransferDest> {
    // 上書きの前にごみ箱へ明示退避した旧宛先のトラッシュパスを dest_key で引く（#543）。
    // 退避は `delete_items_tracked` で行い、`TrashedItem.src` が旧宛先パス、`trash` がごみ箱内パス。
    let find_trash = |dest_key: &str| -> Option<PathBuf> {
        backups
            .iter()
            .find(|t| match_key(&t.src) == dest_key)
            .map(|t| t.trash.clone())
    };
    intended
        .into_iter()
        .map(|item| {
            match captured
                .iter()
                .find(|(csrc, _)| match_key(csrc) == item.src_key)
            {
                Some((_, actual_dest)) => {
                    let overwrote = item.pre_existed && match_key(actual_dest) == item.dest_key;
                    let trash = if overwrote {
                        find_trash(&item.dest_key)
                    } else {
                        None
                    };
                    TransferDest {
                        src: item.src,
                        dest: actual_dest.clone(),
                        overwrote,
                        trash,
                    }
                }
                None => TransferDest {
                    src: item.src,
                    dest: item.intended_dest,
                    overwrote: true,
                    // 捕捉漏れ時は実宛先すら不確定のため退避先も特定できない。
                    trash: None,
                },
            }
        })
        .collect()
}

pub fn duplicate_item(src: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
    validation::validate_file_name(new_name)?;
    let src = crate::domain::virtual_path::normalize_path_buf(src);
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| AppError::Io(e.into()))?
    };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op
            .SetOperationFlags(FOF_ALLOWUNDO)
            .map_err(|e| AppError::Io(e.into()))?;

        let src_str = src.to_string_lossy();
        let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
        let src_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(src_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;

        let new_name_wide: Vec<u16> = new_name.encode_utf16().chain(std::iter::once(0)).collect();

        if let Some(parent_path) = src.parent() {
            let parent_str = parent_path.to_string_lossy();
            let parent_wide: Vec<u16> = parent_str
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let parent_item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(parent_wide.as_ptr()), None)
                    .map_err(|e| AppError::Io(e.into()))?;

            let _ = file_op.CopyItem(
                &src_item,
                &parent_item,
                PCWSTR(new_name_wide.as_ptr()),
                None,
            );
            let op_res = file_op.PerformOperations();
            if let Err(e) = op_res {
                let code = e.code().0 as u32;
                if code == 0x80270000 || code == 0x800704C7 {
                    return Err(AppError::OperationCancelled);
                }
                return Err(AppError::Io(e.into()));
            }
        } else {
            return Err(AppError::InvalidPath("Source has no parent".to_string()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 合成パス（非存在）の照合キーは `match_key` のフォールバック（小文字化）になる。
    // 捕捉側も同じ `match_key` を通すため一致する。
    fn intended(src: &str, dest: &str, pre_existed: bool) -> IntendedItem {
        let src = PathBuf::from(src);
        let intended_dest = PathBuf::from(dest);
        IntendedItem {
            src_key: match_key(&src),
            dest_key: match_key(&intended_dest),
            src,
            intended_dest,
            pre_existed,
        }
    }

    #[test]
    fn build_outcomes_no_conflict_is_not_overwrite() {
        // 事前存在なし＆実宛先が想定どおり → overwrote=false。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", false)];
        let captured = vec![(PathBuf::from("C:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(items, &captured, &[]);
        assert_eq!(out.len(), 1);
        assert!(!out[0].overwrote);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\a.txt"));
    }

    #[test]
    fn build_outcomes_existing_dest_is_overwrite() {
        // 事前存在あり＆実宛先＝想定宛先 → overwrote=true（OS が置換した）。大文字小文字差は無視。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", true)];
        let captured = vec![(PathBuf::from("c:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(items, &captured, &[]);
        assert!(out[0].overwrote);
    }

    #[test]
    fn build_outcomes_overwrite_captures_trash_path() {
        // 上書き前に明示削除した旧宛先のごみ箱パスを backups から dest_key で引き当てる（#543）。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", true)];
        let captured = vec![(PathBuf::from("C:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let backups = vec![crate::domain::file_system::TrashedItem {
            src: PathBuf::from("C:\\d\\a.txt"),
            trash: PathBuf::from("C:\\$Recycle.Bin\\S-1\\$R0.txt"),
        }];
        let out = build_outcomes(items, &captured, &backups);
        assert!(out[0].overwrote);
        assert_eq!(
            out[0].trash,
            Some(PathBuf::from("C:\\$Recycle.Bin\\S-1\\$R0.txt"))
        );
    }

    #[test]
    fn build_outcomes_overwrite_without_delete_pair_has_no_trash() {
        // 上書きだが削除ペア未捕捉（ごみ箱非経由・捕捉漏れ）なら trash=None で可逆化不可（#543）。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", true)];
        let captured = vec![(PathBuf::from("C:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(items, &captured, &[]);
        assert!(out[0].overwrote);
        assert!(out[0].trash.is_none());
    }

    #[test]
    fn build_outcomes_no_overwrite_has_no_trash() {
        // 上書きなしは trash を引かない（#543）。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", false)];
        let captured = vec![(PathBuf::from("C:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(items, &captured, &[]);
        assert!(!out[0].overwrote);
        assert!(out[0].trash.is_none());
    }

    #[test]
    fn build_outcomes_auto_renamed_is_not_overwrite() {
        // 事前存在ありでも、OS が自動リネーム（別パス）したなら既存は失われていない → overwrote=false。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", true)];
        let captured = vec![(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a (2).txt"),
        )];
        let out = build_outcomes(items, &captured, &[]);
        assert!(!out[0].overwrote);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\a (2).txt"));
    }

    #[test]
    fn build_outcomes_missing_capture_is_unclean() {
        // 捕捉漏れ（成功したが Post コールバック未到達）は安全側で overwrote=true。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", false)];
        let out = build_outcomes(items, &[], &[]);
        assert!(out[0].overwrote);
    }

    #[test]
    fn build_outcomes_descendant_events_are_ignored() {
        // 配下項目の Post イベントはトップレベル src と一致しないため除外される。
        let items = vec![intended("C:\\s\\dir", "C:\\d\\dir", false)];
        let captured = vec![
            (PathBuf::from("C:\\s\\dir"), PathBuf::from("C:\\d\\dir")),
            (
                PathBuf::from("C:\\s\\dir\\child.txt"),
                PathBuf::from("C:\\d\\dir\\child.txt"),
            ),
        ];
        let out = build_outcomes(items, &captured, &[]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\dir"));
    }
}
