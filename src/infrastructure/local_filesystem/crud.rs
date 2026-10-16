use crate::domain::error::AppError;
use crate::domain::file_system::{DeleteOutcome, RenameBatchOutcome, RenameIntent};
use crate::infrastructure::filetime_utils::system_time_to_filetime;
use crate::infrastructure::local_filesystem::display_names;
use crate::infrastructure::local_filesystem::ntfs_attributes;
use crate::infrastructure::local_filesystem::progress_sink::ProgressSink;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::local_filesystem::win32_error_codes::PostItemVerdict;
use crate::infrastructure::local_filesystem::write_denied;
use crate::infrastructure::process_launch::to_wide;
use crate::infrastructure::restart_manager;
use crate::infrastructure::win32_path;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_RENAMEONCOLLISION,
    FOF_SILENT, FileOperation, IFileOperation, IFileOperationProgressSink, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

/// 「その項目」を指す変換へ渡す前に、パスを **cwd 基準で解決した絶対パス**へ揃える（#1727）。
///
/// 一覧はプレフィックス（ドライブレター / UNC）を持たない相対パスを**そのまま**
/// `FileItem.path` に載せる（`query::list_directory` 参照。`.` / `..` はプロセスのカレント
/// ディレクトリ基準という意味を持つので正規化しない）。その相対パスをここで
/// `normalize_path_buf` へ通すと、**先頭の `..` は空のバッファに対する `pop()` で黙って消え**、
/// `..\name` が cwd 直下の `name` に化ける——親の項目を変えるつもりで別の項目を触る
/// （PR#1738 のレビュー指摘 P2）。
///
/// かといって正規化を省くと `exact_wide` へ `.` / `..` を含むパスがそのまま渡る（verbatim では
/// OS が解決しない）。**先に cwd へアンカーしてから正規化する**と両立し、相対パスでも異常名の
/// 救済（verbatim 化）が効くようになる。アンカーできないとき（cwd が取れない）だけ、意味を
/// 変えないよう入力をそのまま返す。
///
/// プレフィックスを持つパスは cwd と無関係なので正規化だけ行う。ドライブ相対（`X:name`）も
/// ここで `X:\name` へ揃う（#958。`Path::join` はプレフィックス付きの相手で置き換わるので、
/// アンカー側へ回しても結果は同じ）。
pub(super) fn resolved_target(path: &Path) -> PathBuf {
    use std::path::Component;
    if matches!(path.components().next(), Some(Component::Prefix(_))) {
        return crate::domain::virtual_path::normalize_path_buf(path);
    }
    match std::env::current_dir() {
        Ok(cwd) => crate::domain::virtual_path::normalize_path_buf(&cwd.join(path)),
        Err(_) => path.to_path_buf(),
    }
}

/// [`resolved_target`] を通したうえで、`std::fs` へ渡す形（`existing_item_path`）にする。
///
/// 2 段あるのを 1 つの入口に畳んでおく——[`resolved_target`] だけ通して `std::fs` へ渡すと
/// 正規化はされても**変換の選び分けが抜け**、異常名は通常名前空間のまま隣を指す（実際に
/// この抜けで `open_write` が隣を truncate した）。
pub(super) fn resolved_item_path(path: &Path) -> PathBuf {
    win32_path::existing_item_path(&resolved_target(path))
}

/// 指定パスの属性を書き換える。
///
/// 相手は**アプリが一覧から手にしている実在の項目**なので `existing_item_wide` を通す
/// （#1727）。既定の変換だと `C:\dir\dot.` は通常名前空間で `C:\dir\dot` に解決され、
/// 隣に普通の `dot` が在れば `SetFileAttributesW` は**成功して隣の属性を書き換える**——
/// `Ok(())` が返り、狙った側は変わらない（実測）。削除・リネーム（#1706）と同じ形の事故だが、
/// 消えないぶん**変わったことに気付けない**。
///
/// `exact_wide` は `.` / `..` を解決しないので、選び分けの前に [`resolved_target`] を通す
/// （[`update_timestamps`] / [`read_timestamps`] と同じ順序）。
///
/// 圧縮 `C` / 暗号化 `E` は `SetFileAttributesW` では変わらない（成功を返して無視される）ので、
/// 現在の属性を読んで [`ntfs_attributes::apply`] へ委譲し、FSCTL / EFS で変える（#1464）。
/// `NOT_CONTENT_INDEXED` は通常の属性として反映される。非対応環境は `AppError::Unsupported`。
///
/// kernel32 のファイル API なので `\\?\` が付く（`MAX_PATH` 超で失敗しないため。#1327）。
/// 同じファイル内でも `SHCreateItemFromParsingName` へ渡す側は変換しない——シェルは
/// `\\?\` を受け付けない（`infrastructure::win32_path` を参照）。
pub fn set_attributes(path: &Path, attributes: u32) -> Result<(), AppError> {
    set_attributes_masked(path, attributes, u32::MAX)
}

/// [`set_attributes`] の mask 版。`mask` のビットだけ `attributes` の値にし、それ以外は
/// **呼んだ時点の実際の属性**を保つ（`(cur & !mask) | (attributes & mask)`）。
/// 一覧や Undo 記録の値が古くても、操作が触らなかった C / E を巻き込まないため（#1464）。
pub fn set_attributes_masked(path: &Path, attributes: u32, mask: u32) -> Result<(), AppError> {
    let path = resolved_target(path);
    let path_wide = win32_path::existing_item_wide(&path);

    let current = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
    if current == INVALID_FILE_ATTRIBUTES {
        return Err(AppError::Io(std::io::Error::last_os_error()));
    }
    let new = (current & !mask) | (attributes & mask);
    ntfs_attributes::apply(&path_wide, current, new)
}

/// `path` の `Zone.Identifier`（Mark of the Web）ストリームを削除する（#1373）。
///
/// [`set_attributes`] と同じく [`resolved_target`] を通してから
/// [`crate::infrastructure::zone_identifier::remove`] へ委譲する——ストリームのパス組み立て自体は
/// あちらの `stream_wide` 1 か所に集約してある。
pub fn remove_zone_identifier(path: &Path) -> Result<bool, AppError> {
    let path = resolved_target(path);
    crate::infrastructure::zone_identifier::remove(&path)
}

/// ディレクトリを作成し、**実際に作成したパス**を返す。
///
/// 戻り値は入力ではなく正規化後のパス。呼び出し側で正規化をやり直すと、この関数の
/// 正規化を変えたときに作成先と戻り値が黙って食い違うため、単一のソースにする（#958）。
///
/// # なぜここだけシェルを使わないか（#1705）
///
/// 他の書き込み系（リネーム・削除・コピー / 移動）は `IFileOperation` を通すが、**作成だけは
/// `std::fs`**。`IFileOperation::NewItem` は `MAX_PATH`(260) 超の親に対して失敗するためで、これは
/// 長パス非対応のプロセス——つまり OS レジストリ
/// `HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled` が既定の 0 の機械——で
/// 起きる。実測（#1705 のプローブ, 2026-08-16。宣言を外して `RtlAreLongPathsEnabled()` が
/// `false` であることを確かめた対照つき）:
///
/// | 呼び出し | 長パス非対応プロセス | 対照（短いパス） |
/// | --- | --- | --- |
/// | `RenameItem` / `CopyItem` / `DeleteItem` | 260 超でも実際に動く | — |
/// | `NewItem` | **作られない** | 作られる |
///
/// **失敗の出かたがフラグで変わる**のがこの欠陥の質の悪いところで、どちらの出かたも直せない:
///
/// - `FOF_NOERRORUI` を立てた場合: `PerformOperations()` は **`Ok`** を返す。失敗は
///   `GetAnyOperationsAborted()` にしか出ないので、**`Ok` で「作っていないパス」を返す**。
/// - この関数が使っていた実際のフラグ（`FOF_ALLOWUNDO | FOF_NOCONFIRMATION`）の場合: シェルの
///   「対象のパスが長すぎます」モーダルが出て**呼び出しスレッドがそこで止まる**。ワーカー
///   スレッドから出るこのダイアログは利用者にはどうしようもなく、閉じ方次第で `Ok` にもエラーにも
///   なる（`WM_CLOSE` では `0x80270000`）。
///
/// 前者は成功として履歴（`OperationRecord::Create`）に載り、FS 跨ぎコピー（`job_manager` の
/// 宛先掘り）では**親だけ下の `create_dir_all` が作って葉が欠ける**という食い違いになる。
///
/// 置き換えで失うのは**シェル自身の Undo スタック**（`FOF_ALLOWUNDO`）だけ。アプリの取り消しは
/// `OperationRecord::Create` の自前履歴なので影響しない。中間ディレクトリはもともと下の
/// `create_dir_all` ＝ `std::fs` が作っており、葉だけシェルという食い違いもここで消える。
/// 空ファイルを作る [`create_file`] も同じく `std::fs` なので、作成系は 1 つの系統に揃う。
/// 通常の作成では COM を要求しない（旧実装は `CoCreateInstance` を通るため、COM を初期化して
/// いないスレッドから呼ぶと `CO_E_NOTINITIALIZED` になっていた）。下の #2344 の作り直しだけは
/// COM を使い、初期化されていなければ作り直さずに元のアクセス拒否を返す。
///
/// # 既存名との衝突は「エラー」になる（旧実装からの変更。#1705）
///
/// `NewItem` は同名があると**黙って `dup (2)` を作って `Ok` を返していた**（実測）。この関数は
/// 入力パス（`dup`）を返す契約（#958）なので、**戻り値と実際に作られたものが食い違っていた**——
/// `OperationRecord::Create.created` が既存の `dup` を指し、その Undo は**利用者の既存フォルダーを
/// ごみ箱へ送る**。名前は利用者が入力ダイアログで明示するものなので、勝手な採番より
/// [`AppError::AlreadyExists`]（`Recoverable` ＝ エラートースト）で知らせるほうが正しい。
/// 一意名の自動採番が要るのは基底名しか渡らない `CreateFileJob` のほうで、そちらはジョブが行う。
///
/// # アクセス拒否のときだけシェルで作り直す（#2344）
///
/// 管理者の権限が要る場所（`C:\Program Files` 等）では `std::fs` はアクセス拒否で止まり、昇格
/// できない。そこで**アクセス拒否のときに限り**、条件（[`should_elevate_create`]）が揃えば
/// `NewItem` で作り直してシェルに昇格させる（[`elevate_create_or`]）。上の長パスの欠陥を避ける
/// ため、`MAX_PATH` 以上のパスはこの経路へ回さない。中間ディレクトリ（`create_dir_all`）は
/// 昇格させない——葉だけをシェルで作り直す（上の「葉だけシェル」の食い違いは、長パスでは
/// この経路へ来ないので再び起きない）。
///
/// # リネーム・削除・転送まで非シェル経路へ落とす話ではない
///
/// それらは実測で 260 超でも通り、落とすと Undo（#563）・上書き確認（#576）・シェル通知を失う。
/// 詳細は `docs/dev/specs/filesystem/path_handling.md` §4.8。
pub fn create_dir(path: &Path, owner: Option<isize>) -> Result<PathBuf, AppError> {
    let path_str = path.to_string_lossy();
    validation::validate_dir_path(&path_str)?;

    let path = crate::domain::virtual_path::normalize_path_buf(path);

    let parent = path
        .parent()
        .ok_or_else(|| AppError::InvalidPath("Invalid path: no parent".to_string().into()))?;
    // 末尾が名前であることの検査（`C:\foo\..` 等を弾く）。衝突エラーの表示にも使うので、
    // 2 度導出せず**ここで 1 回だけ**取って持っておく。
    let name = path
        .file_name()
        .ok_or_else(|| AppError::InvalidPath("Invalid path: no file name".to_string().into()))?
        .to_string_lossy()
        .into_owned();

    // 中間ディレクトリを std::fs::create_dir_all で作成する
    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(AppError::Io)?;
    }

    let created = std::fs::create_dir(&path).map_err(|e| match e.kind() {
        // 「既に在る」は続行不能ではないので、生の OS メッセージではなく専用の型へ写す
        // （`Recoverable` ＝ エラートースト。旧実装との差は上のドキュメントを参照）。
        std::io::ErrorKind::AlreadyExists => AppError::AlreadyExists(name.clone()),
        _ => AppError::Io(e),
    });
    match created {
        Ok(()) => Ok(path),
        Err(e) => elevate_create_or(e, parent, &name, NewItemKind::Dir, owner),
    }
}

/// 空ファイルを作り、作ったパスを返す。
///
/// **既存を開かない**（`create_new`）。`File::create` は既存を切り詰めて開くので、一意名を
/// 決めてから作るまでの間に他のプロセスが同名を作ると中身を消し、管理者の権限が要る場所では
/// 衝突がアクセス拒否に化けて昇格（#2344）へ回ってしまう（実測: 既存名は `create_new` なら
/// `ERROR_FILE_EXISTS`、`File::create` なら `ERROR_ACCESS_DENIED`）。
///
/// アクセス拒否のときの昇格は [`create_dir`] と同じ（[`elevate_create_or`]）。
pub fn create_file(
    parent_path: &Path,
    base_name: &str,
    owner: Option<isize>,
) -> Result<PathBuf, AppError> {
    validation::validate_new_file_name(base_name)?;
    // 他の crud 操作と同じく入口で正規化する。ドライブ相対（`X:`）のまま join すると
    // 戻り値が `X:name`（区切り無し）になり、新規項目に対する後続操作が壊れる（#958）。
    let parent_path = crate::domain::virtual_path::normalize_path_buf(parent_path);
    let target_path = parent_path.join(base_name);
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target_path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => AppError::AlreadyExists(base_name.to_string()),
            _ => AppError::Io(e),
        });
    match created {
        Ok(_) => Ok(target_path),
        Err(e) => elevate_create_or(e, &parent_path, base_name, NewItemKind::File, owner),
    }
}

/// [`create_with_shell`] で作るものの種類。値は `NewItem` へ渡すファイル属性。
#[derive(Clone, Copy)]
enum NewItemKind {
    Dir,
    File,
}

impl NewItemKind {
    fn attributes(self) -> u32 {
        match self {
            Self::Dir => windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY.0,
            Self::File => windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0,
        }
    }
}

/// `std::fs` での作成が `err` で失敗したとき、条件が揃えばシェルの `NewItem` で作り直す（#2344）。
/// 揃わなければ `err` をそのまま返す。
///
/// シェルは保護された場所で「対象のフォルダーへのアクセスは拒否されました［続行］」を出し、
/// 続行すれば UAC 1 回で作る（実測。`elevation_probe::probe_new_item_elevated`）。確認と UAC は
/// 作成 1 回につき 1 回。
///
/// - 作れた → **シェルが実際に付けた名前**で返す。保護された場所でも既存名は `std::fs` が
///   `AlreadyExists` で返すのでここへは来ないが、確認を出している間に他のプロセスが同名を
///   作ると、シェルは黙って `名前 (2)` を作る（実測）。
/// - 確認の［キャンセル］［スキップ］・UAC の拒否 → [`AppError::OperationCancelled`]。
/// - それ以外の失敗 → 元の `err`（書き込み箇所でアクセス拒否の文言へ写る。#2343）。
fn elevate_create_or(
    err: AppError,
    parent: &Path,
    name: &str,
    kind: NewItemKind,
    owner: Option<isize>,
) -> Result<PathBuf, AppError> {
    let target = parent.join(name);
    if !should_elevate_create(
        &err,
        &target,
        owner,
        crate::infrastructure::network_path::is_network_path,
    ) {
        return Err(err);
    }
    let Some(owner) = owner else {
        return Err(err);
    };
    match create_with_shell(parent, name, kind, owner) {
        NewItemOutcome::Created(actual) => Ok(parent.join(actual)),
        NewItemOutcome::Cancelled => Err(AppError::OperationCancelled),
        NewItemOutcome::Failed | NewItemOutcome::Unconfirmed => Err(err),
    }
}

/// 作成をシェルの `NewItem` でやり直すか（#2344）。すべて揃ったときだけ真。
///
/// - **owner がある**＝利用者が起こした作成。転送の途中で宛先フォルダーを作る経路（owner なし）は
///   昇格させない——続くファイルの書き込みは直接 API で昇格できないので、承認しても途中で止まる
///   （#2347 と同じ理屈）。
/// - **アクセス拒否**。それ以外の失敗は昇格しても直らない。
/// - **パスが `MAX_PATH` 未満**。長パス非対応の機械では `NewItem` が壊れる（`create_dir` の doc）。
/// - **シェルで指せない名前を含まない**（#1706）。
/// - **ネットワークの場所でない**。昇格しても直らない（#2343 の写しと同じ線引き）。
///
/// ネットワーク判定を引数にするのは `write_denied::classify` と同じ理由（CI にネットワークドライブが無い）。
fn should_elevate_create(
    err: &AppError,
    target: &Path,
    owner: Option<isize>,
    is_network: impl Fn(&Path) -> bool,
) -> bool {
    use std::os::windows::ffi::OsStrExt;
    const MAX_PATH: usize = 260;
    owner.is_some()
        && write_denied::is_access_denied(err)
        && target.as_os_str().encode_wide().count() < MAX_PATH
        && !win32_path::has_shell_unaddressable_component(target)
        && !is_network(target)
}

/// [`create_with_shell`] の顛末。
#[derive(Debug, PartialEq, Eq)]
enum NewItemOutcome {
    /// 作れた。値はシェルが実際に付けた名前。
    Created(std::ffi::OsString),
    /// シェルは成功を返したが、生成物を特定できなかった。履歴に載せられないので、呼び出し側は
    /// 元のエラーを返す（作れていても取り消しの対象にはならない）。
    Unconfirmed,
    Cancelled,
    Failed,
}

/// `NewItem` 1 件の顛末を畳む（#2344）。COM に触れない純粋関数。
///
/// `PostNewItem` は 1 件に複数届く——保護された場所では「昇格が必要」（`0x80270002`）が先に
/// 来て、続行して作れれば最後に `S_OK` と新しい項目が来る（実測）。だから**最後のイベント**で
/// 決める（転送の顛末と同じ規約。`classify_post_item`）。UAC を拒むと最後のイベントは
/// 「昇格が必要」のまま残り、`PerformOperations` のほうがキャンセル（`0x80270000`）を返す
/// （実測）ので、そちらを先に見る。
fn new_item_outcome(
    perform_cancelled: bool,
    verdicts: &[(PathBuf, PostItemVerdict, u32)],
    captured: &[(PathBuf, PathBuf)],
) -> NewItemOutcome {
    if perform_cancelled {
        return NewItemOutcome::Cancelled;
    }
    match verdicts.last() {
        Some((_, PostItemVerdict::Transferred, _)) => captured
            .last()
            .and_then(|(_, new)| new.file_name())
            .map(|n| NewItemOutcome::Created(n.to_os_string()))
            .unwrap_or(NewItemOutcome::Failed),
        // `S_OK` なのに新しい項目も実際の名前も来なかった（sink の `new_item_dest` が空）。
        // 作れたかもしれないが**生成物を特定できない**のでキャンセルには畳まない。要求した名前の
        // 実在から推定もしない——確認の表示中に他のプロセスが作った同名を自分の生成物として
        // 履歴に載せ、Undo がそれを消す（PR#2371 レビュー P2）。
        Some((_, PostItemVerdict::Skipped, 0)) => NewItemOutcome::Unconfirmed,
        // ［スキップ］は `COPYENGINE_S_USER_IGNORED`（成功コード）で、何も作られない（実測）。
        Some((_, PostItemVerdict::Skipped, _)) => NewItemOutcome::Cancelled,
        Some((_, PostItemVerdict::Failed, hr)) if win32_error_codes::is_cancelled(*hr) => {
            NewItemOutcome::Cancelled
        }
        _ => NewItemOutcome::Failed,
    }
}

/// `parent` の下に `name` を `IFileOperation::NewItem` で作る（#2344）。
///
/// `FOF_NOERRORUI` を付けない——付けるとシェルは昇格を提案しない（#1450）。owner を付けるので
/// 確認は主窓に付く。COM の準備に失敗したときは `Failed`（呼び出し側が元のエラーを返す）。
fn create_with_shell(parent: &Path, name: &str, kind: NewItemKind, owner: isize) -> NewItemOutcome {
    use crate::infrastructure::local_filesystem::progress_sink::TransferCapture;

    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let parent_wide = to_wide(parent.as_os_str());
    let name_wide = to_wide(std::ffi::OsStr::new(name));
    // SAFETY: COM はジョブのワーカースレッドで初期化済み。渡す文字列は null 終端で、
    // 呼び出しの間生きている。sink は `Unadvise` まで `file_op` が保持する。
    unsafe {
        let Ok(file_op) = CoCreateInstance::<_, IFileOperation>(&FileOperation, None, CLSCTX_ALL)
        else {
            return NewItemOutcome::Failed;
        };
        let _ = file_op.SetOwnerWindow(HWND(owner as *mut _));
        if file_op
            .SetOperationFlags(FOF_ALLOWUNDO | FOF_SILENT)
            .is_err()
        {
            return NewItemOutcome::Failed;
        }
        let Ok(parent_item) = SHCreateItemFromParsingName::<
            PCWSTR,
            Option<&windows::Win32::System::Com::IBindCtx>,
            IShellItem,
        >(PCWSTR(parent_wide.as_ptr()), None) else {
            return NewItemOutcome::Failed;
        };
        let sink: IFileOperationProgressSink = ProgressSink::with_capture(
            None,
            None,
            Some(TransferCapture {
                captured: captured.clone(),
                verdicts: verdicts.clone(),
            }),
            None,
        )
        .into();
        let cookie = file_op.Advise(&sink).unwrap_or(0);
        let queued = file_op.NewItem(
            &parent_item,
            kind.attributes(),
            PCWSTR(name_wide.as_ptr()),
            PCWSTR::null(),
            None,
        );
        let perform = match queued {
            Ok(()) => file_op.PerformOperations(),
            Err(e) => Err(e),
        };
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
        let perform_cancelled = perform
            .as_ref()
            .err()
            .is_some_and(|e| win32_error_codes::is_cancelled(e.code().0 as u32));
        new_item_outcome(perform_cancelled, &verdicts.borrow(), &captured.borrow())
    }
}

/// 項目を同じ親フォルダーの中で改名する。
///
/// # 異常名の対象はシェルを通さない（#1706）
///
/// 末尾ピリオド / スペースの名前と裸の予約デバイス名は、`SHCreateItemFromParsingName` /
/// `ILCreateFromPathW` / `SHCreateItemFromRelativeName` の**どれでも `IShellItem` を作れない**
/// （実測）。親フォルダーのシェル列挙だけは異常名の子も返すが、そこから作った `IShellItem` を
/// `IFileOperation::RenameItem` へ渡しても末尾ピリオド / スペースでは `aborted=true` で何も
/// 起きない。よってシェル経路では原理的に救済できず、[`rename_without_shell`] へ落とす。
///
/// **前向きの改名では新しい名前の検証を緩めない。** ここが通すのは「実在する異常名を**直す**」
/// 方向だけで、`foo.txt` を `foo.` へ改名する（＝異常名を**作る**）のは `validate_new_file_name`
/// が弾く（[`RenameIntent::NewName`]）。Undo が「直した改名」を戻すとき（＝改名前に実在した異常名へ
/// 戻すとき）だけは [`rename_batch`] を [`RenameIntent::RestoreName`] で呼び、構文のみの検証で
/// 異常名を通す（#2366）。
///
/// # 1 件の [`rename_batch`] として走らせる（#2346）
///
/// 経路の分け方・フラグ・改名できたかの判定は一括リネームと同じにしてある。以前は
/// `PerformOperations` の戻り値だけを見ていたため、管理者の権限が要る場所の確認で「スキップ」を
/// 押すと**何も改名されないのに `Ok` が返り**、成功として履歴に載った（実測。`elevation_probe`）。
/// 顛末で判定すると、これはキャンセルとして返る。
pub fn rename(target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
    let outcome = rename_batch(
        &[(target.to_path_buf(), new_name.to_string())],
        RenameIntent::NewName,
        owner,
        None,
        None,
    );
    match outcome.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// 複数項目を **1 本の `IFileOperation`** で改名する（一括リネーム。#2346）。
///
/// # なぜ 1 回のシェル操作にまとめるか
///
/// [`rename`] を項目ごとに呼ぶと `PerformOperations` も項目数だけ走る。管理者の権限が要る場所
/// （`FOF_NOERRORUI` を付けない改名。#1450）では、そのたびにシェルの「このファイルの名前を
/// 変更するには管理者の権限が必要です」の確認が親なし（owner=0）で N 枚出て、続行するたびに
/// UAC が出る。実測（`elevation_probe`）: `RenameItem` を 3 件積んで 1 回 `PerformOperations` する
/// と、確認は owner 付きで 1 枚（「同じ処理を現在の項目すべてに適用」つき）、UAC は 1 回で、
/// 3 件とも改名された。
///
/// # 仕様変更: 失敗があっても止まらない
///
/// シェルは利用者の選択（スキップ / 続行）で**残りを続ける**。既定実装
/// （[`WritableFileSystem::rename_batch`]）の「最初の失敗で停止」はここでは成り立たない。
/// 返す `error` は最初の失敗（またはキャンセル）で、`renamed` は**実際に改名できた項目だけ**。
///
/// # 経路の分け方
///
/// **項目ごとの失敗は記録して残りを続け、`items` の順で最初の失敗を返す**（シェルが残りを
/// 続けるのと同じ規則に、シェルへ届く前の失敗も揃える）。
///
/// - 新しい名前が不正な項目は失敗とする（[`RenameIntent::NewName`] は `validate_new_file_name`）。
///   一括リネームのプランでは除外済みだが、ここで全体を止めると同じバッチの正常な項目まで
///   改名されない（self-review low）。[`RenameIntent::RestoreName`]（Undo の戻し先）は、改名前に
///   実在した名前（`dot.` など）なので構文だけを検証し、異常名を通す（#2366）。
/// - 対象のパスか、戻し先の新しい名前がシェルで指せない場合（[`rename`] の「異常名」の節）は
///   [`rename_without_shell`] で 1 件ずつ先に処理する。戻し先が `dot.` のときシェルへ積むと、
///   末尾ピリオドを落として別の項目（`dot`）へ化けうる。この経路は `MOVEFILE_REPLACE_EXISTING`
///   を付けないので、戻し先が既にあれば `AlreadyExists` になり上書きしない。
/// - 残りを 1 本の `IFileOperation` へ積む（フラグは [`rename`] と同じ。`FOF_NOERRORUI` は付けず
///   昇格の確認を出させる）。積めなかった項目は失敗とする。積めた項目が 0 件なら
///   `PerformOperations` は呼ばない（空で呼ぶと `E_UNEXPECTED`。#1450）。
///
/// # 改名できたかは sink の顛末で決める
///
/// シェルのエラー UI で「スキップ」された項目は**成功コードで返る**が新しい項目が無い。
/// 戻り値だけで成功扱いにすると Undo に載らない改名が載る（単独の [`rename`] にある穴）。
/// [`rename_batch_indices`] が項目ごとの**最後のイベント**で判定する。
///
/// [`WritableFileSystem::rename_batch`]: crate::domain::file_system::WritableFileSystem::rename_batch
pub fn rename_batch(
    items: &[(PathBuf, String)],
    intent: RenameIntent,
    owner: Option<isize>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
) -> RenameBatchOutcome {
    use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
    use crate::infrastructure::local_filesystem::progress_sink::TransferCapture;
    use crate::infrastructure::local_filesystem::transfer::match_key;
    use std::sync::atomic::Ordering;

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let notify = |done: usize, name: &str| {
        if let Some(p) = progress {
            p(ProgressInfo {
                total_items: items.len(),
                processed_items: done,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Item,
            });
        }
    };

    let mut renamed: Vec<usize> = Vec::new();
    // 改名できた項目の実際の宛先（#2353）。シェルは `FOF_RENAMEONCOLLISION` で計画と違う
    // 名前を付けうるので、シェル分は sink の捕捉から埋める。
    let mut actual_paths: std::collections::HashMap<usize, PathBuf> =
        std::collections::HashMap::new();
    // シェルへ届く前に失敗した項目: (items 内の添字, 理由)。残りは続ける。
    let mut failures: Vec<(usize, AppError)> = Vec::new();
    // シェルへ積む項目: (items 内の添字, 正規化した対象)。
    let mut shell_items: Vec<(usize, PathBuf)> = Vec::new();
    for (index, (target, new_name)) in items.iter().enumerate() {
        let validated = match intent {
            RenameIntent::NewName => validation::validate_new_file_name(new_name),
            RenameIntent::RestoreName => validation::validate_existing_path_component(new_name),
        };
        if let Err(e) = validated {
            failures.push((index, e));
            continue;
        }
        let target = crate::domain::virtual_path::normalize_path_buf(target);
        // NewName は検証済みで新しい名前が常にシェルで指せるので、後ろの項は RestoreName でしか
        // 効かない。意図を問わず書いてあるのは、検証の規則が変わってもシェルへ積む前の判定が
        // 名前そのものを見続けるため。
        if !win32_path::has_shell_unaddressable_component(&target)
            && win32_path::is_shell_addressable(std::ffi::OsStr::new(new_name))
        {
            shell_items.push((index, target));
            continue;
        }
        if is_cancelled() {
            return RenameBatchOutcome {
                renamed,
                actual_paths,
                error: Some(AppError::OperationCancelled),
            };
        }
        match rename_without_shell(&target, new_name) {
            Ok(()) => {
                renamed.push(index);
                // 自前経路は衝突を別名にしない（既存があれば失敗する）ので計画どおり。
                actual_paths.insert(
                    index,
                    sibling(&items[index].0, std::ffi::OsStr::new(new_name)),
                );
                notify(renamed.len(), new_name);
            }
            Err(e) => failures.push((index, e)),
        }
    }
    // 最初の失敗は items の順で選ぶ（`failures` はシェル分より前に積まれるので並べ直す）。
    let first_failure = |mut failures: Vec<(usize, AppError)>| {
        failures.sort_by_key(|(i, _)| *i);
        failures.into_iter().next().map(|(_, e)| e)
    };
    if shell_items.is_empty() {
        return RenameBatchOutcome {
            renamed,
            actual_paths,
            error: first_failure(failures),
        };
    }

    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation =
        match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
            Ok(op) => op,
            Err(e) => {
                return RenameBatchOutcome {
                    renamed,
                    actual_paths,
                    error: Some(AppError::Io(e.into())),
                };
            }
        };

    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let cookie = unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        if let Err(e) =
            file_op.SetOperationFlags(FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION | FOF_SILENT)
        {
            return RenameBatchOutcome {
                renamed,
                actual_paths,
                error: Some(AppError::Io(e.into())),
            };
        }
        let cancel_ptr = cancel.map(|t| t as *const _);
        let cb_ptr = progress.map(|cb| {
            let p: *const (dyn Fn(ProgressInfo) + Send + Sync) = cb;
            std::mem::transmute(p)
        });
        let capture = Some(TransferCapture {
            captured: captured.clone(),
            verdicts: verdicts.clone(),
        });
        let sink: IFileOperationProgressSink =
            ProgressSink::with_capture(cancel_ptr, cb_ptr, capture, None).into();
        file_op.Advise(&sink).unwrap_or(0)
    };
    let unadvise = || unsafe {
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
    };

    // 積めなかった項目は失敗として記録し、残りは積む（理由は `failures` から利用者へ届く）。
    //
    // **照合キーは積む時点（改名の前）に作る。** `match_key` は実在しないパスで入力の文字列を
    // そのまま使うので、改名が済んで元のパスが消えてから作ると、8.3 短縮名を含む入力
    // （`C:\PROGRA~1\…`）のキーがシェルの返す長形と一致せず、改名できた項目が「改名されて
    // いない」になる（self-review high。転送が `src_key` を実行前に作るのと同じ理由）。
    let mut queued: Vec<(usize, Vec<u16>)> = Vec::new();
    for (index, target) in &shell_items {
        let path_wide = to_wide(target.as_os_str());
        let new_name_wide: Vec<u16> = items[*index]
            .1
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let queue_result = unsafe {
            SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(path_wide.as_ptr()), None)
            .and_then(|item| file_op.RenameItem(&item, PCWSTR(new_name_wide.as_ptr()), None))
        };
        match queue_result {
            Ok(()) => queued.push((*index, match_key(target))),
            Err(e) => failures.push((*index, AppError::Io(e.into()))),
        }
    }

    // 0 件なら `PerformOperations` は呼ばない（空で呼ぶと `E_UNEXPECTED`。#1450）。
    let perform = if queued.is_empty() {
        Ok(())
    } else {
        unsafe { file_op.PerformOperations() }
    };
    unadvise();

    let queued_keys: Vec<Vec<u16>> = queued.iter().map(|(_, k)| k.clone()).collect();
    let (done, first_failed, any_not_transferred) =
        rename_batch_indices(&queued_keys, &verdicts.borrow(), match_key);
    renamed.extend(done.iter().map(|&q| queued[q].0));
    renamed.sort_unstable();
    if let Some((q, hr)) = first_failed {
        failures.push((
            queued[q].0,
            if win32_error_codes::is_cancelled(hr) {
                AppError::OperationCancelled
            } else {
                AppError::Io(
                    windows::core::Error::from_hresult(windows::core::HRESULT(hr as i32)).into(),
                )
            },
        ));
    }

    let error = if is_cancelled()
        || perform
            .as_ref()
            .err()
            .is_some_and(|e| win32_error_codes::is_cancelled(e.code().0 as u32))
    {
        Some(AppError::OperationCancelled)
    } else if let Some(e) = first_failure(failures) {
        Some(e)
    } else if let Err(e) = perform {
        Some(AppError::Io(e.into()))
    } else if any_not_transferred {
        // 失敗の理由は出ていないが改名されていない（利用者がシェルの確認でスキップした等）。
        Some(AppError::OperationCancelled)
    } else {
        None
    };
    // 改名できた（`Transferred`）項目だけ実際の名前を引く。捕捉が無ければ計画どおりとみなす。
    for (q, name) in rename_batch_actual_names(&queued_keys, &captured.borrow(), match_key) {
        if done.contains(&q) {
            let index = queued[q].0;
            actual_paths.insert(index, sibling(&items[index].0, &name));
        }
    }
    RenameBatchOutcome {
        renamed,
        actual_paths,
        error,
    }
}

/// `target` と同じ親の下の `name`。親の無いパス（ルート）は `name` だけにする。
///
/// 親は**呼び出し側が渡したパス**から取る——シェルが返すのは長形パスで、8.3 短縮名で渡された
/// 入力の親と文字列が一致しない。宛先を呼び出し側の形で答えないと、呼び出し側の突き合わせ
/// （Undo 記録・タグ追従）が外れる。
fn sibling(target: &Path, name: &std::ffi::OsStr) -> PathBuf {
    match target.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// sink が捕捉した `(src, 新しい項目)` から、改名された項目の**実際の名前**を引く（#2353）。
/// COM に触れない純粋関数。
///
/// 戻り値は `(queued 内の添字, 実際のファイル名)`。捕捉に現れない項目・新しい項目のパスが
/// 空の捕捉（名前を持たない）は返さない——呼び出し側は計画どおりとみなす。同じ項目の捕捉が
/// 複数あれば最後のものを使う（顛末の畳み方と揃える）。
fn rename_batch_actual_names(
    queued_keys: &[Vec<u16>],
    captured: &[(PathBuf, PathBuf)],
    key: impl Fn(&Path) -> Vec<u16>,
) -> Vec<(usize, std::ffi::OsString)> {
    let mut by_key: std::collections::HashMap<Vec<u16>, std::ffi::OsString> =
        std::collections::HashMap::new();
    for (src, dest) in captured {
        if let Some(name) = dest.file_name() {
            by_key.insert(key(src), name.to_os_string());
        }
    }
    queued_keys
        .iter()
        .enumerate()
        .filter_map(|(q, k)| by_key.get(k).map(|name| (q, name.clone())))
        .collect()
}

/// sink が捕捉した顛末から、一括リネームの結果を導く（#2346）。COM に触れない純粋関数。
///
/// - `queued_keys`: シェルへ積んだ対象の照合キー（積んだ順）。**改名の前に**作ったもの
///   （[`rename_batch`] の積み込みの注記を参照）。ここで作り直さない。
/// - `verdicts`: 到着順の `(src, 顛末, hr)`。**同じ項目に複数のイベントが来る**
///   （`COPYENGINE_S_PENDING` の後に本当の結末が続く）ので、転送と同じ
///   [`fold_verdicts`](super::transfer::fold_verdicts) で**項目ごとの最後のイベント**へ畳んでから判定する
///   （規約を 2 か所に写さない）。
/// - `key`: 顛末側のパスの照合キー（実運用では `match_key`。長形・小文字）。
///
/// 戻り値は `(改名できた項目の queued 内の添字（昇順）, 最初に失敗した項目の (添字, hr)
/// （queued 順で最初）, 改名されなかった項目が 1 つでもあるか)`。`Transferred` だけを改名済みとする
/// ——`Skipped`（成功コードだが新しい項目が無い）・`Pending` のまま・イベント無しは改名されていない。
fn rename_batch_indices(
    queued_keys: &[Vec<u16>],
    verdicts: &[(PathBuf, PostItemVerdict, u32)],
    key: impl Fn(&Path) -> Vec<u16>,
) -> (Vec<usize>, Option<(usize, u32)>, bool) {
    let last: std::collections::HashMap<Vec<u16>, (PostItemVerdict, u32)> =
        super::transfer::fold_verdicts(verdicts)
            .into_iter()
            .map(|(src, verdict, hr)| (key(&src), (verdict, hr)))
            .collect();
    let mut renamed = Vec::new();
    let mut first_failed = None;
    let mut any_not_transferred = false;
    for (i, queued_key) in queued_keys.iter().enumerate() {
        match last.get(queued_key) {
            Some((PostItemVerdict::Transferred, _)) => renamed.push(i),
            Some((PostItemVerdict::Failed, hr)) => {
                any_not_transferred = true;
                first_failed.get_or_insert((i, *hr));
            }
            _ => any_not_transferred = true,
        }
    }
    (renamed, first_failed, any_not_transferred)
}

/// `code`（Win32/HRESULT のエラーコード）が**共有違反**（他プロセスが排他的に開いている）を
/// 意味し、かつ Restart Manager が `path` の保持者を実際に名指しできたら
/// [`AppError::FileInUse`] を返す（#1348）。
///
/// 自前 Win32 経路（`open_write` / `rename_without_shell` / `delete_without_shell`）の共通
/// ヘルパーとしてここに置く——3 箇所が個別に判定を書くと、コードの取り出し方や保持者の
/// 畳み方が揃わなくなる。名指しできない場合（コードが対応外・照会失敗・保持者ゼロ）は
/// [`None`] を返し、呼び出し側は従来どおり [`AppError::Io`] を使う。
///
/// `restart_manager::is_in_use_code`（アクセス拒否も含む広義の判定）ではなく
/// [`restart_manager::is_sharing_code`] を使うのは、`FileInUse` が「このアプリが原因」と
/// 断定する文言だから——アクセス拒否は ACL 起因のこともあり、保持者が見つかっても原因と
/// 決めつけられない。アクセス拒否は従来どおり呼び出し側の `AppError::Io` に残す
/// （#1348 self-review M2）。
pub(crate) fn in_use_error(code: Option<u32>, path: &Path) -> Option<AppError> {
    let code = code?;
    if !restart_manager::is_sharing_code(code) {
        return None;
    }
    let holders = restart_manager::locking_processes(path);
    if holders.is_empty() {
        return None;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Some(AppError::FileInUse {
        name,
        apps: crate::domain::file_system::format_lock_holders(&holders),
    })
}

/// シェルで指せない名前の項目を `MoveFileExW` で改名する（#1706）。
///
/// **昇格しない改名の実体でもある**（`LocalFileSystem::rename_without_elevation`。#2347）。
/// シェルを通らないので、管理者の権限が要る場所でも確認と UAC を出さず、アクセス拒否で返る。
///
/// # 上書きしない
///
/// `MOVEFILE_REPLACE_EXISTING` は**付けない**。付けると同名の既存項目をごみ箱にも残さず消す
/// ——シェル経路（[`rename`]）は `FOF_RENAMEONCOLLISION` で自動採番するので、そもそも既存を
/// 潰さない。衝突は [`AppError::AlreadyExists`]（`Recoverable` ＝ エラートースト）で返し、
/// 別名を打ち直せば進めるようにする。
///
/// # `SHChangeNotify` は投げない
///
/// 異常名の経路では、投げる相手のパス文字列をシェルが解析できない（この関数へ来ている時点で
/// 解析できないと分かっている）。昇格しない改名の経路でも投げない——アプリ自身の一覧は
/// `ReadDirectoryChangesW` 由来の監視（#536）で追随するので、通知が無くても表示は更新される。
pub(crate) fn rename_without_shell(target: &Path, new_name: &str) -> Result<(), AppError> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};

    // 昇格しない改名の経路（#2347）は、宛先ダイアログに打たれた未正規化の `dest_dir`
    // （`C:\dst\..\dst` / ドライブ相対の `C:`）から組んだパスで来る。verbatim 形では `.` / `..`
    // が解決されないので、先に正規化する（異常名の経路は正規化済みで、ここは冪等）。
    let target = &crate::domain::virtual_path::normalize_path_buf(target);
    let parent = target
        .parent()
        .ok_or_else(|| AppError::InvalidPath("Invalid path: no parent".to_string().into()))?;
    let dest = parent.join(new_name);

    // 変換は**両側**に要る。宛先が通常の名前でも、親が異常名なら通常形式では届かない。
    // exact 形は異常名を含むときだけ（`existing_item_wide`）——通常のパスまで exact にすると
    // `C:\foo.\bar` のような通常名前空間なら解決できる打鍵を取り逃がす（#1198）。
    let from = win32_path::existing_item_wide(target);
    let to = win32_path::existing_item_wide(&dest);

    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|e| {
        // Win32 コードの取り出しは [`win32_error_codes::win32_code`] の 1 本に集約されている。
        // ここで `code().0 as u32 & 0xFFFF` と自前に剥くと、FACILITY_WIN32 でない HRESULT の
        // 下位 16 ビットがたまたま 183 / 80 になったときに「既に存在します」と誤って名乗る。
        let code = win32_error_codes::win32_code(&e);
        match code {
            Some(code) if code == ERROR_ALREADY_EXISTS.0 || code == ERROR_FILE_EXISTS.0 => {
                AppError::AlreadyExists(new_name.to_string())
            }
            // 使用中で名指しできれば専用の型（#1348）。残るアクセス拒否は、直接の書き込みなので
            // 昇格できない。専用の文言へ（#2343）。名指すのは改名しようとした項目——宛先の名前は
            // リンクの置き換えの退避（`{名前}.replaced`。#2347）のように利用者の知らない一時名がある。
            _ => in_use_error(code, target)
                .unwrap_or_else(|| write_denied::admin_required_or(AppError::Io(e.into()), target)),
        }
    })?;
    Ok(())
}

/// ごみ箱送りしつつ、トップレベル項目ごとの `(元パス, ごみ箱内パス)`（[`TrashedItem`]）を
/// 捕捉して返す（Delete の Undo 基盤 #563）。ごみ箱内パスは復元（undelete verb）の鍵になる。
///
/// ProgressSink でごみ箱内の新パスを捕捉し、トップレベル項目の元パスと突き合わせて
/// `Vec<TrashedItem>` を返す（配下項目の Post イベントは元パス照合で除外される）。
///
/// [`TrashedItem`]: crate::domain::file_system::TrashedItem
pub fn delete_items(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<crate::domain::file_system::TrashedItem>, AppError> {
    let (outcome, result) =
        delete_items_partial(paths, owner, progress_callback, cancellation_token);
    result.map(|()| outcome.trashed)
}

/// 失敗しても消せた分の実績を返す（#1764）。ジョブ層はこちらを呼ぶ——[`delete_items`] は
/// `Err` で実績を捨てるため、取りこぼしや途中キャンセルのときに**実際に消えた項目**が
/// 履歴へ載らない。実体はこの 1 本で、[`delete_items`] のほうが薄い包み
/// （[`copy_items_partial`] と同じ形）。
///
/// [`copy_items_partial`]: crate::infrastructure::local_filesystem::transfer::copy_items_partial
pub fn delete_items_partial(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (DeleteOutcome, Result<(), AppError>) {
    let (report, result) = run_delete(
        paths,
        DeleteMode::Trash,
        owner,
        progress_callback,
        cancellation_token,
        ElevationRetry::Offer,
    );
    let (deleted, trashed) = report.resolve();
    let outcome = DeleteOutcome::from_progress(
        paths,
        deleted,
        report.destroyed_without_identity,
        trashed,
        &result,
    );
    (outcome, result)
}

/// ごみ箱を経由せず恒久削除する（#862）。`FOF_ALLOWUNDO` を外す点だけが
/// [`delete_items`] との違い。復元手段が残らないため捕捉結果は返さない。
pub fn delete_items_permanently(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    delete_items_permanently_partial(paths, owner, progress_callback, cancellation_token).1
}

/// 恒久削除の「失敗しても実績を返す」版（#1764）。復元の材料は無いので
/// [`DeleteOutcome::trashed`] は常に空で、返る意味があるのは
/// [`DeleteOutcome::deleted_any`] だけ——**戻せない形で実体が失われたこと自体**を履歴へ
/// 載せるために要る（#1758 / #541 の柱）。
pub fn delete_items_permanently_partial(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (DeleteOutcome, Result<(), AppError>) {
    let (report, result) = run_delete(
        paths,
        DeleteMode::Permanent,
        owner,
        progress_callback,
        cancellation_token,
        ElevationRetry::Offer,
    );
    // 恒久削除に復元の材料は無い（ごみ箱内パスが生まれない）ので、返るのは同一性と印だけ。
    let (deleted, _) = report.resolve();
    let outcome =
        DeleteOutcome::without_material(paths, deleted, report.destroyed_without_identity, &result);
    (outcome, result)
}

/// 昇格を要さずに恒久削除する（#2368）。2 パス目（#1450。`FOF_NOERRORUI` を外した昇格の再試行）
/// を行わないので、管理者だけが書ける場所の項目は昇格確認（UAC）を出さずアクセス拒否で失敗する。
///
/// 1 パス目（シェル経由）は [`delete_items_permanently`] と同じなので、reparse point は
/// リンク自体だけを消すこと・保持者の名指し（#1348）・`ItemsNotDeletedAccessDenied` の分類は
/// 変わらない。用途はリンク置き換えの退避の削除と巻き戻しのリンク撤去
/// （`job_manager::jobs::replace_existing_with_link`）。
pub fn delete_items_permanently_without_elevation(paths: &[PathBuf]) -> Result<(), AppError> {
    run_delete(
        paths,
        DeleteMode::Permanent,
        None,
        None,
        None,
        ElevationRetry::Never,
    )
    .1
}

/// 削除の可逆性。`IFileOperation` の `FOF_ALLOWUNDO` の有無に対応する。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeleteMode {
    /// ごみ箱送り（可逆）。ProgressSink がごみ箱内パスを捕捉する。
    Trash,
    /// 恒久削除（非可逆）。ごみ箱内パスは生まれないため捕捉結果は空になる。
    Permanent,
}

/// アクセス拒否で残った項目に対し、昇格確認（UAC）を伴う 2 パス目（#1450）を許すか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ElevationRetry {
    /// 2 パス目を行う（通常の削除）。
    Offer,
    /// 2 パス目を行わない（#2368）。対象の算出（アクセス拒否の分類の材料）は行うが、
    /// 昇格の再試行だけをしない。
    Never,
}

/// 削除前にスナップショットしたトップレベル項目の `(元パス, 照合キー)`。
type DeleteSrcKeys = Vec<(PathBuf, Vec<u16>)>;

/// ProgressSink が捕捉した `(元パス, ごみ箱内パス)`。ごみ箱内パスを持たない削除
/// （恒久削除・捕捉に失敗したごみ箱送り）は 2 要素目が空パスになる。
type CapturedTrash = Vec<(PathBuf, PathBuf)>;

/// [`run_delete`] が持ち帰る「実際に何をしたか」（#1764）。
///
/// `Result` と分けてあるのは、**エラーで終わっても一部は消えている**から。`?` で先に抜けると
/// 消えた項目が履歴へ載らず、直後の `Z` が一つ前の無関係な操作を取り消す（#1720 と同じ形）。
struct DeleteReport {
    /// 削除前にスナップショットしたトップレベル項目。
    src_keys: DeleteSrcKeys,
    /// ProgressSink が捕捉した削除成功イベント。
    captured: CapturedTrash,
    /// シェルを通さない経路（[`delete_without_shell`]）で消せたトップレベル項目。
    /// `IFileOperation` を通らないので ProgressSink のイベントが出ない＝捕捉には現れない。
    deleted_without_shell: Vec<PathBuf>,
    /// **同一性を名指しできない実変更**があったか。`Advise` が通らず 1 件も捕捉できなかった
    /// 場合に、要求と残存の差から立てる（どれが消えたかは言えないが、消えたことは言える）。
    destroyed_without_identity: bool,
}

impl DeleteReport {
    fn new(src_keys: DeleteSrcKeys) -> Self {
        Self {
            src_keys,
            captured: Vec::new(),
            deleted_without_shell: Vec::new(),
            destroyed_without_identity: false,
        }
    }

    /// 捕捉と非シェル経路を「消えたトップレベル項目」と「復元の材料」へ分ける。
    fn resolve(&self) -> (Vec<PathBuf>, Vec<crate::domain::file_system::TrashedItem>) {
        resolve_captured(&self.src_keys, &self.captured, &self.deleted_without_shell)
    }
}

/// 捕捉を「消えたトップレベル項目」と「復元の材料」へ分ける（#1764）。
///
/// **落ちる基準が 2 つある。** 捕捉には配下項目のイベントも混ざるのでトップレベルの照合キー
/// （`match_key`＝長形・小文字）で絞り、そのうえで**ごみ箱内パスを持つものだけ**が材料になる
/// ——恒久削除では `psinewlycreated` が来ないので 2 要素目が空になる。**基準を別々の関数に
/// 書くと、片方だけ直したときにもう片方が取り残される**（#1727 の「入口でなく対を数える」）
/// ので 1 度の走査で両方を出す。
///
/// **ここが落とすのは「材料が無いもの」であって「消えなかったもの」ではない。** 材料が無くても
/// 消えた事実は残るので、同一性のほうには載せる。
///
/// 索引を 1 回組んでから引く（#2042）——[`resolve_captured_keyed`] を見よ。
fn resolve_captured(
    src_keys: &[(PathBuf, Vec<u16>)],
    captured: &[(PathBuf, PathBuf)],
    deleted_without_shell: &[PathBuf],
) -> (Vec<PathBuf>, Vec<crate::domain::file_system::TrashedItem>) {
    use crate::infrastructure::local_filesystem::transfer::match_key;

    resolve_captured_keyed(src_keys, captured, deleted_without_shell, match_key)
}

/// [`resolve_captured`] の本体。`key` を引数に取るのは、索引化が効いていることを
/// キー化の呼び出し回数で数えるテストのため（#2042）。
fn resolve_captured_keyed(
    src_keys: &[(PathBuf, Vec<u16>)],
    captured: &[(PathBuf, PathBuf)],
    deleted_without_shell: &[PathBuf],
    key: impl Fn(&Path) -> Vec<u16>,
) -> (Vec<PathBuf>, Vec<crate::domain::file_system::TrashedItem>) {
    use crate::domain::file_system::TrashedItem;
    use crate::infrastructure::local_filesystem::transfer::index_by_key;

    let index = index_by_key(captured.iter().map(|(s, d)| (s.as_path(), d)), key);

    let mut deleted = deleted_without_shell.to_vec();
    let mut trashed = Vec::new();
    for (src, key) in src_keys {
        let Some(trash) = index.get(key) else {
            continue;
        };
        deleted.push(src.clone());
        if !trash.as_os_str().is_empty() {
            trashed.push(TrashedItem {
                src: src.clone(),
                trash: (*trash).clone(),
            });
        }
    }
    (deleted, trashed)
}

/// 削除の実体。削除前のトップレベル項目の照合キー（スナップショット）と、
/// ProgressSink が捕捉した `(元パス, ごみ箱内パス)` を返す。
///
/// # シェルで指せない名前は別経路（#1706）
///
/// 異常名（末尾ピリオド / スペース・裸の予約デバイス名）は `IShellItem` を作れないため
/// `IFileOperation` では消せない。**ごみ箱はシェルの機能なので、この種の項目は原理的に
/// ごみ箱へ送れない**——[`DeleteMode::Trash`] で来たら黙って恒久削除へ化けさせず
/// [`AppError::UntrashableName`] で返す（呼び出し側が「完全に削除しますか」を尋ねる）。
fn run_delete(
    paths: &[PathBuf],
    mode: DeleteMode,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    elevation: ElevationRetry,
) -> (DeleteReport, Result<(), AppError>) {
    use crate::infrastructure::local_filesystem::transfer::match_key;

    let normalized: Vec<PathBuf> = paths
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();

    // トップレベル項目の照合キーを削除前にスナップショットする
    // （削除で出所が消える前に長形化しておくと、捕捉側の元パスと一致する）。
    //
    // **返す `src` は呼び出し側が渡したパスそのもの**（照合キーだけ正規化形から作る）。
    //
    // 呼び出し側はこの `src` を投入したパスと `PathBuf` の等値で突き合わせて記録を絞る
    // （`build_delete_record` / タグ追従）。`Path` の等値は components 比較なので区切りの
    // 種類・末尾のセパレーター・`.` は元から差にならないが、**`..` の畳み込みは差になる**
    // ——正規化形を返すと、そこで突き合わせが外れて「消えたのに材料を名指しできない」＝
    // 可逆な削除が Undo 不可へ落ちる（#1764）。正規化が恒等である前提に暗黙に寄りかからない。
    let src_keys: Vec<(PathBuf, Vec<u16>)> = paths
        .iter()
        .zip(&normalized)
        .map(|(original, norm)| (original.clone(), match_key(norm)))
        .collect();
    let mut report = DeleteReport::new(src_keys);
    let paths = normalized;

    // 捕捉バッファは**呼び出し側**が持つ。中で `?` が走っても、抜けた後にここで拾えば
    // そこまでの実績が残る（実績を捨てないための要）。
    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let result = run_delete_into(
        &mut report,
        &captured,
        &paths,
        mode,
        owner,
        progress_callback,
        cancellation_token,
        elevation,
    );
    report.captured = captured.borrow().clone();
    (report, result)
}

/// [`run_delete`] の実体。実績は `report` へ書き、結果だけを返す。
///
/// 「実績を書く」と「途中で抜ける」を同じ関数に同居させると `?` が実績を捨てるので、
/// **書き込み先を引数に持たせて `?` を許す**形にしている（`TransferUndoAccumulator` と同じ手）。
#[allow(clippy::too_many_arguments)]
fn run_delete_into(
    report: &mut DeleteReport,
    captured: &Rc<RefCell<Vec<(PathBuf, PathBuf)>>>,
    paths: &[PathBuf],
    mode: DeleteMode,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    elevation: ElevationRetry,
) -> Result<(), AppError> {
    use crate::infrastructure::local_filesystem::progress_sink::TransferCapture;

    let (shell_paths, unaddressable): (Vec<PathBuf>, Vec<PathBuf>) = paths
        .iter()
        .cloned()
        .partition(|p| !win32_path::has_shell_unaddressable_component(p));

    if mode == DeleteMode::Trash && !unaddressable.is_empty() {
        return Err(AppError::UntrashableName(display_names(&unaddressable)));
    }

    // シェルへ渡せたのに実行で失敗した（`PerformOperations` の戻り）。
    let mut shell_failure: Option<AppError> = None;
    // シェルへ渡すところまで行けなかった対象。
    let mut unresolved: Vec<PathBuf> = Vec::new();
    // シェルへ 1 件でも積めたか。積めていなければ**この削除は何も起こしていない**。
    let mut queued = 0usize;

    // 削除失敗時のロック保持者照会に使う顛末バッファ（#1348）。
    let delete_verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>> =
        Rc::new(RefCell::new(Vec::new()));
    // queue（`DeleteItem`）に成功したトップレベルパス（#1348）。実行時の失敗（`verdicts` の
    // `Failed`）と突き合わせて、取りこぼしの一因が「使用中」かどうかを判定する材料にする。
    let mut queued_paths: Vec<PathBuf> = Vec::new();
    // 2 パス目（昇格の再試行）へ回した対象＝1 パス目でアクセス拒否だった項目（#1450）。
    let mut elevation_targets: Vec<PathBuf> = Vec::new();

    // シェルへ渡すものが 1 件も無いなら `IFileOperation` は組み立てない。空のまま
    // `PerformOperations()` を呼ぶと `E_UNEXPECTED`(0x8000FFFF) になる（実測）。
    if !shell_paths.is_empty() {
        let delete_capture = Some(TransferCapture {
            captured: captured.clone(),
            // 削除の取りこぼし判定自体は「まだ在るか」（`run_delete` の末尾）で行うが、
            // 実行時に失敗した項目のコードは Restart Manager への照会に使う（#1348）。
            verdicts: delete_verdicts.clone(),
        });

        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation = unsafe {
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
                .map_err(|e| AppError::Io(e.into()))?
        };

        let cookie = unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            file_op
                .SetOperationFlags(delete_flags(mode, true))
                .map_err(|e| AppError::Io(e.into()))?;

            let cancel_ptr = cancellation_token.map(|t| t as *const _);
            let cb_ptr = progress_callback.map(|cb| {
                let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
                std::mem::transmute(p)
            });
            // 削除はバイト量を転送しないので総バイト数は持たせない（速度・残り時間は出ない）。
            let sink: IFileOperationProgressSink =
                ProgressSink::with_capture(cancel_ptr, cb_ptr, delete_capture, None).into();
            file_op.Advise(&sink).unwrap_or(0)
        };

        // **飛ばした対象は数えて持ち帰る。** 1 件でも queue できていれば
        // `PerformOperations()` は成功するので、ここで落ちた項目を捨てると「消したのに
        // 残っている」が無言になる（PR#1721 のレビュー指摘 P2）。`DeleteItem` の失敗も同じ。
        for path in &shell_paths {
            let path_wide = to_wide(path.as_os_str());
            let failure = unsafe {
                match SHCreateItemFromParsingName::<
                    PCWSTR,
                    Option<&windows::Win32::System::Com::IBindCtx>,
                    IShellItem,
                >(PCWSTR(path_wide.as_ptr()), None)
                {
                    // 名前の形で落とせるものは上で分けてあるので、ここへ来るのは削除までの間に
                    // 実体が消えた等の実行時の理由。
                    Err(e) => Some(("解決できない", e.code())),
                    Ok(shell_item) => match file_op.DeleteItem(&shell_item, None) {
                        Ok(()) => {
                            queued += 1;
                            queued_paths.push(path.clone());
                            None
                        }
                        Err(e) => Some(("queue できない", e.code())),
                    },
                }
            };
            if let Some((reason, code)) = failure {
                log::warn!("削除対象を{reason}ため飛ばす: {path:?} ({code:?})");
                unresolved.push(path.clone());
            }
        }

        // 1 件も queue できなかったら `PerformOperations()` は呼ばない（空で呼ぶと
        // `E_UNEXPECTED`(0x8000FFFF) になり、理由の分からないエラーだけが利用者に出る）。
        // その場合の失敗は `unresolved` が全件を持っているので、ここでは何も足さない。
        if queued > 0 {
            shell_failure = unsafe {
                let op_res = file_op.PerformOperations();
                if cookie != 0 {
                    let _ = file_op.Unadvise(cookie);
                }
                match op_res {
                    Ok(()) => None,
                    Err(e) => {
                        let code = e.code().0 as u32;
                        if win32_error_codes::is_cancelled(code) {
                            return Err(AppError::OperationCancelled);
                        }
                        Some(AppError::Io(e.into()))
                    }
                }
            };

            // 2 パス目（#1450）。1 パス目は `FOF_NOERRORUI` のため、管理者だけが書ける場所の
            // 項目はシェルが昇格を提案せず `COPYENGINE_E_ACCESS_DENIED_SRC` で黙って残る。
            // その項目だけを `FOF_NOERRORUI` 無しで組み直し、シェルの昇格確認（UAC）に任せる。
            // 使用中（共有違反）は対象にしない——#1348 の自動スキップと保持者の名指しを保つため。
            let cancelled =
                cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed));
            if shell_failure.is_none() && !cancelled {
                elevation_targets = elevation_retry_targets(
                    &queued_paths,
                    &delete_verdicts.borrow(),
                    crate::infrastructure::local_filesystem::query::exists,
                    crate::infrastructure::local_filesystem::transfer::match_key,
                );
                let retry = elevation_retry_to_run(elevation, &elevation_targets);
                if !retry.is_empty() {
                    shell_failure = run_elevated_delete_retry(
                        retry,
                        mode,
                        owner_hwnd,
                        progress_callback,
                        cancellation_token,
                        TransferCapture {
                            captured: captured.clone(),
                            verdicts: delete_verdicts.clone(),
                        },
                    );
                }
            }
        } else {
            unsafe {
                if cookie != 0 {
                    let _ = file_op.Unadvise(cookie);
                }
            }
        }
    }

    // シェル側が失敗しても、非シェル経路の対象は独立に消せる。順序を「シェル → 非シェル」に
    // 固定してあるのは、先に恒久削除してからシェル側で失敗すると**戻せない側だけが先に消えた**
    // 状態になるから。
    //
    // この経路は `IFileOperation` を通らないので ProgressSink のイベントが出ない。消せた項目を
    // 直接受け取る（捕捉件数で測ると「何も起きなかった」に化ける）。
    let (unshell_deleted, unshell_result) =
        delete_without_shell(&unaddressable, cancellation_token);
    report.deleted_without_shell = unshell_deleted;
    unshell_result?;

    if let Some(err) = shell_failure {
        return Err(err);
    }
    // 消せた分は消したうえで、**取りこぼしを名指しで返す**。ここを `Ok` にすると、呼び出し側は
    // 全件消えたものとして扱い（履歴にも載る）、利用者には「消したのに残っている」だけが残る
    // （PR#1721 のレビュー指摘 P2）。`TrashedItem` の捕捉（＝この削除の Undo）は失われるが、
    // 消えた分はごみ箱にあるので復元手段は残る——黙って成功を名乗るより、伝えるほうを採る。
    //
    // **何を取りこぼしと呼ぶかは「積めたものが 1 つでもあるか」で変わる。**
    //
    // - 1 件も積めていない: この削除は**何も起こしていない**ので、実体が消えていたとしても
    //   要求が 1 つも通らなかったことを伝える（旧実装は空の `PerformOperations()` が返す
    //   `E_UNEXPECTED` でエラーにしていた。結果は同じでも理由が利用者に伝わらなかった）。
    // - 一部は積めた: 積めなかった理由の大半は**削除するまでの間に実体が消えた**ことで、
    //   そのときは利用者が望んだ状態が既に成立している。[`still_present`] で実際に残った
    //   ものだけへ絞る（一覧と実体がずれただけの日常的な競合で毎回モーダルを出さない）。
    let delete_failures: Vec<(PathBuf, u32)> = delete_verdicts
        .borrow()
        .iter()
        .filter(|(_, verdict, _)| *verdict == PostItemVerdict::Failed)
        .map(|(path, _, code)| (path.clone(), *code))
        .collect();

    let survived = if queued == 0 {
        unresolved
    } else if !delete_failures.is_empty() {
        // queue はできたが実行時に失敗した項目がある（#1348）。`unresolved`（queue できな
        // かった対象）だけでなく、queue できたトップレベルパスも合わせて「まだ在るか」で
        // 確かめる——実行時失敗は queue できたパスそのものについて起きるため。
        let mut candidates = unresolved;
        candidates.extend(queued_paths.iter().cloned());
        still_present(candidates)
    } else {
        still_present(unresolved)
    };
    if !survived.is_empty() {
        // 取りこぼしがあっても**残り全部は消えている**とは限らない。要求と残存の差で印を
        // 立てる（`Advise` が通らず 1 件も捕捉できていない場合に備えた、捕捉に依らない証拠）
        // ほか、`captured` に 1 件でも積めていれば実績があるとみなす——`survived` には
        // 「積めたうえで実行時に失敗したトップレベルパス」も含まれるため（#1348）、フォルダー
        // 配下だけが消えてフォルダー自身がロックで残るケースでは `survived.len()` が
        // `paths.len()` と一致し、差だけでは配下の実績を見落とす。どれが消えたかは
        // `captured` からは言えない——ここでは「何か実績があった」の印だけを立てる。
        if survived.len() < paths.len() || !captured.borrow().is_empty() {
            report.destroyed_without_identity = true;
        }

        // Restart Manager へ照会できた分は保持者を名指しする（#1348）。取れなければ従来の
        // 一般的な文言（`ItemsNotDeleted`）へ落ちる。
        let holders = restart_manager::holders_for_failures(&delete_failures);
        let apps = (!holders.is_empty()).then(|| {
            holders
                .iter()
                .map(|(path, holders)| {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    format!(
                        "{name}: {}",
                        crate::domain::file_system::format_lock_holders(holders)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        });
        // 2 パス目の対象になった（＝アクセス拒否だった）項目が残っていれば、権限の問題だと言える。
        let any_access_denied = survived.iter().any(|s| elevation_targets.contains(s));
        return Err(residue_error(
            display_names(&survived),
            apps,
            any_access_denied,
        ));
    }

    Ok(())
}

/// 削除の `IFileOperation` フラグ。`no_error_ui` が 1 パス目（`FOF_NOERRORUI` あり）と
/// 2 パス目（無し）の唯一の違い（#1450）。
fn delete_flags(mode: DeleteMode, no_error_ui: bool) -> FILEOPERATION_FLAGS {
    let mut flags = FOF_NOCONFIRMATION | FOF_SILENT;
    if no_error_ui {
        flags |= FOF_NOERRORUI;
    }
    match mode {
        DeleteMode::Trash => flags | FOF_ALLOWUNDO,
        DeleteMode::Permanent => flags,
    }
}

/// 昇格の再試行（2 パス目）のフラグ。1 パス目から `FOF_NOERRORUI` だけを除く（#1450）。
/// エラー UI が出れば、シェルは「管理者の権限が必要です」の確認と UAC を自分で扱う。
fn elevated_retry_flags(mode: DeleteMode) -> FILEOPERATION_FLAGS {
    delete_flags(mode, false)
}

/// 1 パス目で **アクセス拒否（`COPYENGINE_E_ACCESS_DENIED_SRC`）で残った**トップレベル項目（#1450）。
///
/// 自身または配下の Failed 顛末にそのコードがあり、かつ `present` が真（実際に残っている）もの。
/// 共有違反など他の理由は含めない（#1348 の保持者名指しの経路に残す）。順序は `queued_paths` 順。
///
/// **照合は `key`（実運用では `match_key`）で行う。** `queued_paths` は入力の形のまま
/// （大文字小文字・8.3 短縮名が実体と違いうる）で、顛末側はシェルが `SIGDN_FILESYSPATH` で返す
/// 長形なので、生の `starts_with` では外れて 2 パス目が黙って走らない（self-review M1）。
/// 配下かどうかはキーの前方一致を**成分の境界**（`\`）で取る——`a` が `ab` の配下にならないように。
fn elevation_retry_targets(
    queued_paths: &[PathBuf],
    verdicts: &[(PathBuf, PostItemVerdict, u32)],
    present: impl Fn(&Path) -> bool,
    key: impl Fn(&Path) -> Vec<u16>,
) -> Vec<PathBuf> {
    let denied: Vec<Vec<u16>> = verdicts
        .iter()
        .filter(|(_, verdict, code)| {
            *verdict == PostItemVerdict::Failed
                && *code == win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC
        })
        .map(|(path, _, _)| key(path))
        .collect();
    let under = |item: &[u16], top: &[u16]| {
        item.starts_with(top) && (item.len() == top.len() || item[top.len()] == u16::from(b'\\'))
    };
    queued_paths
        .iter()
        .filter(|top| {
            let top_key = key(top);
            denied.iter().any(|d| under(d, &top_key)) && present(top)
        })
        .cloned()
        .collect()
}

/// 2 パス目（昇格の再試行）で実際に削除し直す対象（#2368）。`Never` なら空。
///
/// `targets`（[`elevation_retry_targets`] の結果）そのものは `Never` でも捨てない——取りこぼしの
/// 報告で「アクセス拒否だった」と言う材料（[`residue_error`] の `any_access_denied`）になるため。
/// ここで分けるのは再試行の実行だけ。
fn elevation_retry_to_run(elevation: ElevationRetry, targets: &[PathBuf]) -> &[PathBuf] {
    match elevation {
        ElevationRetry::Offer => targets,
        ElevationRetry::Never => &[],
    }
}

/// 取りこぼしの報告を選ぶ（#1348 / #1450）。保持者が名指せれば `ItemsNotDeletedInUse`、
/// 名指せずアクセス拒否があれば `ItemsNotDeletedAccessDenied`、どちらでもなければ `ItemsNotDeleted`。
fn residue_error(names: String, apps: Option<String>, any_access_denied: bool) -> AppError {
    match apps {
        Some(apps) if !apps.is_empty() => AppError::ItemsNotDeletedInUse { names, apps },
        _ if any_access_denied => AppError::ItemsNotDeletedAccessDenied(names),
        _ => AppError::ItemsNotDeleted(names),
    }
}

/// 2 パス目: `targets` だけを `FOF_NOERRORUI` 無しで削除し直す（#1450）。
///
/// 利用者がキャンセル / スキップしても `OperationCancelled` にはしない（1 パス目で消せた分が
/// あるため）。残った項目は呼び出し側の取りこぼし報告へ流れる。
/// キャンセル以外の `PerformOperations` の失敗だけを返す。
fn run_elevated_delete_retry(
    targets: &[PathBuf],
    mode: DeleteMode,
    owner_hwnd: HWND,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    capture: crate::infrastructure::local_filesystem::progress_sink::TransferCapture,
) -> Option<AppError> {
    let file_op: IFileOperation =
        match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
            Ok(op) => op,
            Err(e) => return Some(AppError::Io(e.into())),
        };
    let cookie = unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        if let Err(e) = file_op.SetOperationFlags(elevated_retry_flags(mode)) {
            return Some(AppError::Io(e.into()));
        }
        let cancel_ptr = cancellation_token.map(|t| t as *const _);
        let cb_ptr = progress_callback.map(|cb| {
            let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
            std::mem::transmute(p)
        });
        let sink: IFileOperationProgressSink =
            ProgressSink::with_capture(cancel_ptr, cb_ptr, Some(capture), None).into();
        file_op.Advise(&sink).unwrap_or(0)
    };

    let mut queued = 0usize;
    for path in targets {
        let path_wide = to_wide(path.as_os_str());
        let queued_ok = unsafe {
            SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(path_wide.as_ptr()), None)
            .ok()
            .is_some_and(|item| file_op.DeleteItem(&item, None).is_ok())
        };
        if queued_ok {
            queued += 1;
        } else {
            log::warn!("昇格の再試行対象を queue できない: {path:?}");
        }
    }

    let failure = if queued > 0 {
        unsafe {
            match file_op.PerformOperations() {
                Ok(()) => None,
                Err(e) if win32_error_codes::is_cancelled(e.code().0 as u32) => None,
                Err(e) => Some(AppError::Io(e.into())),
            }
        }
    } else {
        None
    };
    // シェルの確認での「キャンセル」は上で畳むが、**アプリの「中止」は中止として返す**
    // （self-review low-2）。畳むと中止したのに「管理者の権限が必要です」と説明される。
    let failure =
        if cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed)) {
            Some(AppError::OperationCancelled)
        } else {
            failure
        };
    unsafe {
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
    }
    failure
}

/// 積めなかった対象のうち、**まだ在るもの**だけを残す。
///
/// # 「積めなかった」と「消えていない」は別物
///
/// 積めない理由の大半は**削除するまでの間に実体が消えた**ことで、そのときは利用者が望んだ状態
/// （消えている）が既に成立している。「削除されませんでした」と伝えるのは事実に反するうえ、
/// 一覧と実体がずれただけの日常的な競合で毎回モーダルが出ることになる。ロックや権限で拒まれて
/// **本当に残った**対象だけを報告する。
///
/// 判定を [`crate::infrastructure::local_filesystem::query::exists`] に寄せるのは、これが FS 自身の
/// 「在る」の定義だから（異常名も同じ答えになる）。
fn still_present(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|p| crate::infrastructure::local_filesystem::query::exists(p))
        .collect()
}

/// シェルで指せない名前の項目を恒久削除する（#1706）。
///
/// # リパースポイントは中身を辿らない
///
/// ジャンクション / シンボリックリンクのディレクトリに `remove_dir_all` を掛けると、実装に
/// よっては**リンク先の実体**を消しにいく。属性を見てリンク自体だけを外す（#1402 と同じ理由で、
/// 判定には `symlink_metadata` ＝ リンクを辿らない照会を使う）。
///
/// 進捗は通知しない。この経路へ来るのは異常名の項目だけで件数が少なく、進捗ダイアログは
/// 最初の通知で初めて生成される（`docs/dev/specs/ui/dialogs/progress.md`）ため、通知しなければ
/// ダイアログも出ない。キャンセルだけは項目の境界で見る。
/// 戻り値は `(消せたトップレベル項目, 結果)`（#1764）。`?` で抜けると**そこまでに消した分**が
/// 伝わらず、戻せない削除が履歴から落ちる。件数でなくパスを返すのは、消費者（履歴の絞り込み・
/// タグ追従）が**どれが消えたか**を要るため。
fn delete_without_shell(
    paths: &[PathBuf],
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (Vec<PathBuf>, Result<(), AppError>) {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let mut deleted: Vec<PathBuf> = Vec::new();
    for path in paths {
        if cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed)) {
            return (deleted, Err(AppError::OperationCancelled));
        }
        // `std::fs` は自前で `\\?\` を付けるが、その変換は通常名前空間の解決を前提にしていて
        // 末尾ピリオド / スペースの名前には届かない。先に名前そのものを指す形へ変換して渡す。
        let exact = win32_path::exact_path(path);
        let meta = match std::fs::symlink_metadata(&exact) {
            Ok(meta) => meta,
            Err(e) => return (deleted, Err(AppError::Io(e))),
        };
        let is_reparse = meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;

        let removed = if meta.is_dir() {
            if is_reparse {
                std::fs::remove_dir(&exact)
            } else {
                std::fs::remove_dir_all(&exact)
            }
        } else {
            std::fs::remove_file(&exact)
        };
        if let Err(e) = removed {
            // 使用中で名指しできれば専用の型（#1348）。残るアクセス拒否は、直接の削除なので
            // 昇格できない。専用の文言へ（#2343）。
            let code = e.raw_os_error().map(|c| c as u32);
            let err = in_use_error(code, path)
                .unwrap_or_else(|| write_denied::admin_required_or(AppError::Io(e), path));
            return (deleted, Err(err));
        }
        deleted.push(path.clone());
    }
    (deleted, Ok(()))
}

/// 指定パスの作成/更新/アクセス日時を書き換える。
///
/// リパースポイント（ジャンクション/シンボリックリンク）が対象のときは
/// **リンク自体**の日時を変更し、リンク先の実体には触れない（#1402）。
/// `FILE_FLAG_OPEN_REPARSE_POINT` を外すとリンク先の実体が書き換わる
/// ＝リンク先のデータを意図せず改変する事故になるため、このフラグは必須。
/// リパースポイントでないパスに対しては無視されるフラグなので、通常の
/// ファイル/ディレクトリの挙動は変わらない。
pub fn update_timestamps(
    path: &Path,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    accessed: Option<SystemTime>,
    _owner: Option<isize>,
) -> Result<(), AppError> {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
    };

    let path = resolved_target(path);
    // `CreateFileW` は kernel32 のファイル API。`\\?\` を付けないと `MAX_PATH` 超で開けない（#1327）。
    // 相手は一覧から手にしている実在の項目なので `existing_item_wide`（#1727）——既定の変換だと
    // 異常名の `dot.` が隣の `dot` に解決され、**隣の日時を書き換えて `Ok` を返す**。
    let path_wide = win32_path::existing_item_wide(&path);

    let created_ft = created.and_then(|t| system_time_to_filetime(t).ok());
    let modified_ft = modified.and_then(|t| system_time_to_filetime(t).ok());
    let accessed_ft = accessed.and_then(|t| system_time_to_filetime(t).ok());

    unsafe {
        let handle = CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            // BACKUP_SEMANTICS はディレクトリを開くため、OPEN_REPARSE_POINT は
            // リンク先ではなくリンク自体を開くため（#1402）。
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .map_err(|e| AppError::Io(e.into()))?;

        if handle == INVALID_HANDLE_VALUE {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }

        let result = SetFileTime(
            handle,
            created_ft.as_ref().map(|f| f as *const _),
            accessed_ft.as_ref().map(|f| f as *const _),
            modified_ft.as_ref().map(|f| f as *const _),
        );
        let _ = windows::Win32::Foundation::CloseHandle(handle);

        result.map_err(|e| AppError::Io(e.into()))?;
    }

    Ok(())
}

/// 指定パスの作成/更新/アクセス日時を読み取る（#939）。
///
/// `FileItem` は `last_modified` しか保持しないため、作成/アクセス日時を含む全種を得る唯一の
/// 経路。ダイアログの初期値表示と Undo の旧値捕捉に使う。個々の日時が取得できない場合
/// （プラットフォーム非対応等）は該当種別のみ `None`。
///
/// リパースポイントに対しては **リンク自体**の日時を返す（`symlink_metadata`, #1402）。
/// 書き込み側 [`update_timestamps`] がリンク自体を対象にするため、読み書きの対象を
/// 揃える必要がある（辿ってしまうと Undo がリンク先の旧値をリンク自体へ書く）。
/// 一覧の `last_modified` も `FindFirstFileW` 由来＝リンク自体の日時なので、表示とも一致する。
///
/// `std::fs` は通常名前空間を通るので、**書き側と同じ入口**（`existing_item_path`）を通す
/// （#1727）。ここだけ既定のままにすると、異常名の項目のダイアログに**隣の日時**が初期値として
/// 出るうえ、Undo の旧値も隣のものになる——書き側を直した後は、その旧値が**狙った項目へ**
/// 書き戻される（直す前は読み書きとも隣だったので往復だけは辻褄が合っていた）。
pub fn read_timestamps(
    path: &Path,
) -> Result<crate::domain::file_system::FileTimestamps, AppError> {
    let meta = std::fs::symlink_metadata(resolved_item_path(path)).map_err(AppError::Io)?;
    Ok(crate::domain::file_system::FileTimestamps {
        created: meta.created().ok(),
        modified: meta.modified().ok(),
        accessed: meta.accessed().ok(),
    })
}

/// 空のディレクトリを 1 つ消す（#2029）。`std::fs::remove_dir` は空でないと必ず失敗するので、
/// その原語にそのまま乗る——`remove_dir_all` は使わない（子を消してしまう）。
///
/// reparse point（ジャンクション / シンボリックリンク）はリンク先が空でなくても消えるため対象外
/// とする（判定は `symlink_metadata` ＝ リンクを辿らない照会を使う。`delete_without_shell` と
/// 同じ理由）。
///
/// 相手は**列挙で手にしている実在の項目**なので [`resolved_item_path`] を通す（#1727）。通常
/// 名前空間のまま渡すと `C:\dir\dot.` が `C:\dir\dot` に解決され、末尾ピリオドの器の後始末で
/// **利用者が選んでいない隣**を消しうる（空なら消えて `Ok` が返る）。判定と削除の**両方**へ同じ
/// 変換済みパスを渡す——片方だけだと、判定した相手と消す相手が別物になる（PR#2064 レビュー P1）。
pub fn remove_empty_dir(path: &Path) -> Result<(), AppError> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let path = resolved_item_path(path);
    let meta = std::fs::symlink_metadata(&path).map_err(AppError::Io)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(AppError::InvalidPath(
            "Reparse point: not removed here because the link target may not be empty"
                .to_string()
                .into(),
        ));
    }
    std::fs::remove_dir(&path).map_err(AppError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied() -> AppError {
        AppError::Io(std::io::Error::from_raw_os_error(5))
    }

    fn local(_: &Path) -> bool {
        false
    }

    /// #2344: 昇格の作り直しは条件が**すべて**揃ったときだけ。どれか 1 つを外すと偽になる。
    #[test]
    fn should_elevate_create_requires_every_condition() {
        let short = Path::new(r"C:\Program Files\new");
        assert!(should_elevate_create(&denied(), short, Some(1), local));
        // HRESULT 化したアクセス拒否（`windows::core::Error` 由来）も拾う。
        let hr = AppError::Io(std::io::Error::from_raw_os_error(0x8007_0005_u32 as i32));
        assert!(should_elevate_create(&hr, short, Some(1), local));

        // owner なし（転送の途中の作成）。
        assert!(!should_elevate_create(&denied(), short, None, local));
        // アクセス拒否以外。
        let other = AppError::Io(std::io::Error::from_raw_os_error(32));
        assert!(!should_elevate_create(&other, short, Some(1), local));
        assert!(!should_elevate_create(
            &AppError::AlreadyExists("new".into()),
            short,
            Some(1),
            local
        ));
        // ネットワークの場所。
        assert!(!should_elevate_create(&denied(), short, Some(1), |_| true));
        // シェルで指せない名前（#1706）。
        assert!(!should_elevate_create(
            &denied(),
            Path::new(r"C:\Program Files\new."),
            Some(1),
            local
        ));
        // MAX_PATH ちょうど（259 は通り 260 は通らない）。
        let at = |len: usize| PathBuf::from(format!(r"C:\{}", "a".repeat(len - 3)));
        assert!(should_elevate_create(&denied(), &at(259), Some(1), local));
        assert!(!should_elevate_create(&denied(), &at(260), Some(1), local));
    }

    const REQUIRES_ELEVATION: u32 = 0x8027_0002;

    fn verdict(hr: u32, has_dest: bool) -> (PathBuf, PostItemVerdict, u32) {
        (
            PathBuf::from(r"C:\p"),
            win32_error_codes::classify_post_item(hr, has_dest),
            hr,
        )
    }

    /// #2344: 実測した並び——「昇格が必要」が 2 回届き、続行して作れたら最後に S_OK と新しい項目。
    /// 衝突で別名になっていれば、その名前を返す。
    #[test]
    fn new_item_outcome_takes_the_last_event() {
        let v = [
            verdict(REQUIRES_ELEVATION, false),
            verdict(REQUIRES_ELEVATION, false),
            verdict(0, true),
        ];
        let c = [(PathBuf::from(r"C:\p"), PathBuf::from(r"C:\p\folder (2)"))];
        assert_eq!(
            new_item_outcome(false, &v, &c),
            NewItemOutcome::Created("folder (2)".into())
        );
    }

    /// #2344: 確認の［キャンセル］・［スキップ］・UAC の拒否はキャンセル。いずれも実測の並び。
    #[test]
    fn new_item_outcome_folds_declines_to_cancelled() {
        // ［キャンセル］: 最後のイベントが 0x80270000。
        let cancel = [
            verdict(REQUIRES_ELEVATION, false),
            verdict(0x8027_0000, false),
        ];
        assert_eq!(
            new_item_outcome(false, &cancel, &[]),
            NewItemOutcome::Cancelled
        );
        // ［スキップ］: `PerformOperations` は Ok、最後は COPYENGINE_S_USER_IGNORED。
        let skip = [
            verdict(REQUIRES_ELEVATION, false),
            verdict(0x0027_0005, false),
        ];
        assert_eq!(
            new_item_outcome(false, &skip, &[]),
            NewItemOutcome::Cancelled
        );
        // UAC の拒否: 最後は「昇格が必要」のまま、`PerformOperations` がキャンセルを返す。
        let denied = [
            verdict(REQUIRES_ELEVATION, false),
            verdict(REQUIRES_ELEVATION, false),
        ];
        assert_eq!(
            new_item_outcome(true, &denied, &[]),
            NewItemOutcome::Cancelled
        );
    }

    /// #2344: キャンセルでない失敗・イベント無しは `Failed`（呼び出し側は元のアクセス拒否を返す）。
    #[test]
    fn new_item_outcome_other_failures_are_failed() {
        let v = [verdict(REQUIRES_ELEVATION, false)];
        assert_eq!(new_item_outcome(false, &v, &[]), NewItemOutcome::Failed);
        assert_eq!(new_item_outcome(false, &[], &[]), NewItemOutcome::Failed);
    }

    /// #2344: `S_OK` なのに生成物を特定できなかったときは、キャンセルにも作成にも畳まない
    /// （［スキップ］の `COPYENGINE_S_USER_IGNORED` とは分ける。呼び出し側は元のエラーを返す）。
    #[test]
    fn new_item_outcome_s_ok_without_item_is_unconfirmed() {
        let v = [verdict(REQUIRES_ELEVATION, false), verdict(0, false)];
        assert_eq!(
            new_item_outcome(false, &v, &[]),
            NewItemOutcome::Unconfirmed
        );
    }

    /// #2344（PR#2371 レビュー P2）: シェルの作り直しは**シェルが実際に付けた名前**を返す。
    /// 書ける場所で既存名へ `NewItem` すると、シェルは確認を出さずに `dup (2)` を作る（実測 N6）。
    /// 要求した `dup`（既存の他人の項目）を返すと、Undo がそれを消す。
    #[test]
    fn create_with_shell_returns_the_name_the_shell_gave() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("dup")).unwrap();
        let outcome = create_with_shell(tmp.path(), "dup", NewItemKind::Dir, 0);
        assert_eq!(outcome, NewItemOutcome::Created("dup (2)".into()));
        assert!(tmp.path().join("dup (2)").is_dir());
    }

    /// #2344: 既存のファイルを開かない。`File::create` だと中身を切り詰め、保護された場所では
    /// 衝突がアクセス拒否に化けて昇格へ回る。
    #[test]
    fn create_file_does_not_truncate_an_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"keep").unwrap();
        let r = create_file(tmp.path(), "a.txt", None);
        assert!(
            matches!(&r, Err(AppError::AlreadyExists(n)) if n == "a.txt"),
            "{r:?}"
        );
        assert_eq!(std::fs::read(tmp.path().join("a.txt")).unwrap(), b"keep");
    }

    /// テスト用の照合キー: 小文字化だけ（`match_key` はファイルシステムへ触れる）。
    fn lower_key(p: &Path) -> Vec<u16> {
        p.to_string_lossy().to_lowercase().encode_utf16().collect()
    }

    /// 積んだ側のキー（実運用では改名の前に `match_key` で作る）。
    fn keys(paths: &[PathBuf]) -> Vec<Vec<u16>> {
        paths.iter().map(|p| lower_key(p)).collect()
    }

    /// 実 FS（昇格不要の一時フォルダー）で、3 件が 1 回の操作で改名され、異常名（末尾ピリオド）
    /// が混ざっていても直ること。
    #[test]
    fn rename_batch_renames_all_in_one_operation() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = fixture::create_file(tmp.path(), "a.txt");
        let b = fixture::create_file(tmp.path(), "b.txt");
        // 異常名（シェルでは指せない）。隣に通常名の `dot` を置いて取り違えを検出する。
        let dot = fixture::create_file(tmp.path(), "dot.");
        fixture::create_file(tmp.path(), "dot");

        let items = vec![
            (a.clone(), "a2.txt".to_string()),
            (b.clone(), "b2.txt".to_string()),
            (dot.clone(), "dot_fixed.txt".to_string()),
        ];
        let out = rename_batch(&items, RenameIntent::NewName, None, None, None);

        assert!(out.error.is_none(), "error: {:?}", out.error);
        assert_eq!(out.renamed, vec![0, 1, 2]);
        assert!(!fixture::exists(&a) && !fixture::exists(&b));
        assert!(fixture::exists(&tmp.path().join("a2.txt")));
        assert!(fixture::exists(&tmp.path().join("b2.txt")));
        assert!(fixture::exists(&tmp.path().join("dot_fixed.txt")));
        assert!(
            fixture::exists(&tmp.path().join("dot")),
            "隣の `dot` を巻き込んでいないこと"
        );
    }

    /// 前向きの改名（`NewName`）では、新しい名前が異常名の項目だけが失敗し、同じバッチの残りは
    /// 改名される（self-review low）。異常名を**作らせない**検証が保たれていること。
    #[test]
    fn rename_batch_fails_only_the_item_with_an_invalid_name() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = fixture::create_file(tmp.path(), "a.txt");
        let b = fixture::create_file(tmp.path(), "b.txt");
        let c = fixture::create_file(tmp.path(), "c.txt");
        let items = vec![
            (a.clone(), "a2.txt".to_string()),
            (b.clone(), "b.".to_string()),
            (c.clone(), "c2.txt".to_string()),
        ];
        let out = rename_batch(&items, RenameIntent::NewName, None, None, None);
        assert_eq!(out.renamed, vec![0, 2]);
        assert!(
            matches!(out.error, Some(AppError::InvalidFileName(_))),
            "不正な名前の失敗が返る: {:?}",
            out.error
        );
        assert!(fixture::exists(&b), "不正な名前の項目は触らない");
        assert!(fixture::exists(&tmp.path().join("a2.txt")));
        assert!(fixture::exists(&tmp.path().join("c2.txt")));
    }

    /// #2366: Undo の戻し（`RestoreName`）は、改名前に実在した異常名へ戻せる。戻しの対象
    /// （`x_restore` 側の普通名）はシェルで指せるが、戻し先が指せないのでシェルを通さない——
    /// 通すと末尾ピリオドが落ちて隣の `dot` に化ける。隣の普通名（中身つき）が無傷であること、
    /// 戻した名前が実表記で在り普通名が消えていることを対で見る。
    #[test]
    fn rename_batch_restore_returns_to_an_abnormal_name() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        for (name, neighbour) in [("dot.", "dot"), ("space ", "space"), ("CON", "CON2")] {
            let tmp = tempfile::TempDir::new().expect("temp dir");
            let original = fixture::create_file(tmp.path(), name);
            let neighbour_path = tmp.path().join(neighbour);
            if neighbour != "CON2" {
                std::fs::write(&neighbour_path, b"neighbour").unwrap();
            }
            let fixed_name = format!("{name}_x");
            let fixed = tmp.path().join(&fixed_name);

            // 異常名を普通名へ直す（前向き）。
            let out = rename_batch(
                &[(original.clone(), fixed_name.clone())],
                RenameIntent::NewName,
                None,
                None,
                None,
            );
            assert!(out.error.is_none(), "{name:?}: {:?}", out.error);
            assert!(fixture::exists(&fixed), "{name:?}: 直った名前が在る");
            assert!(!fixture::exists(&original), "{name:?}: 元の異常名は消える");

            // Undo: 異常名へ戻す。
            let out = rename_batch(
                &[(fixed.clone(), name.to_string())],
                RenameIntent::RestoreName,
                None,
                None,
                None,
            );
            assert!(out.error.is_none(), "{name:?}: {:?}", out.error);
            assert_eq!(out.renamed, vec![0]);
            assert!(
                fixture::real_names(tmp.path()).iter().any(|n| n == name),
                "{name:?}: 実表記で戻っている: {:?}",
                fixture::real_names(tmp.path())
            );
            assert!(!fixture::exists(&fixed), "{name:?}: 普通名は消える");
            if neighbour != "CON2" {
                assert_eq!(
                    std::fs::read(&neighbour_path).unwrap(),
                    b"neighbour",
                    "{name:?}: 隣の普通名を巻き込まない"
                );
            }
        }
    }

    /// #2366: 一括リネームの Undo の実際の形——普通名へ戻す項目（シェル経路）と異常名へ戻す項目
    /// （自前経路）が同じ逆プランに混ざる。自前経路が先に走るので、`renamed` は items の順へ
    /// 並べ直され、実宛先は両方の経路の分が揃う。
    #[test]
    fn rename_batch_restore_mixes_shell_and_direct_items() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let plain = fixture::create_file(tmp.path(), "x.txt");
        let fixed = fixture::create_file(tmp.path(), "dot._x");

        let out = rename_batch(
            &[
                (plain.clone(), "a.txt".to_string()),
                (fixed.clone(), "dot.".to_string()),
            ],
            RenameIntent::RestoreName,
            None,
            None,
            None,
        );
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.renamed, vec![0, 1]);
        assert_eq!(out.actual_paths.get(&0), Some(&tmp.path().join("a.txt")));
        assert_eq!(out.actual_paths.get(&1), Some(&tmp.path().join("dot.")));
        let names = fixture::real_names(tmp.path());
        assert!(
            names.iter().any(|n| n == "a.txt") && names.iter().any(|n| n == "dot."),
            "両方が実表記で在る: {names:?}"
        );
        assert!(!fixture::exists(&plain) && !fixture::exists(&fixed));
    }

    /// #2366: 戻し先が既にあれば上書きせず `AlreadyExists`。既存の中身も戻しの対象も残る。
    #[test]
    fn rename_batch_restore_does_not_overwrite() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let existing = fixture::create_file(tmp.path(), "dot.");
        std::fs::write(win32_path::exact_path(&existing), b"existing").unwrap();
        let fixed = fixture::create_file(tmp.path(), "dot._x");

        let out = rename_batch(
            &[(fixed.clone(), "dot.".to_string())],
            RenameIntent::RestoreName,
            None,
            None,
            None,
        );
        assert!(
            matches!(out.error, Some(AppError::AlreadyExists(_))),
            "{:?}",
            out.error
        );
        assert!(out.renamed.is_empty());
        assert_eq!(
            std::fs::read(win32_path::exact_path(&existing)).unwrap(),
            b"existing",
            "既存の `dot.` は上書きされない"
        );
        assert!(fixture::exists(&fixed), "戻しの対象は残る");
    }

    /// #2366: `RestoreName` でも構文の検証は残る（実在し得ない名前は弾く）。
    #[test]
    fn rename_batch_restore_still_rejects_invalid_syntax() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = fixture::create_file(tmp.path(), "a.txt");
        let out = rename_batch(
            &[(a.clone(), "a?b".to_string())],
            RenameIntent::RestoreName,
            None,
            None,
            None,
        );
        assert!(
            matches!(out.error, Some(AppError::InvalidFileName(_))),
            "{:?}",
            out.error
        );
        assert!(fixture::exists(&a));
    }

    /// 8.3 短縮名を含むパスで渡しても、改名できた項目を「改名されていない」にしない（self-review
    /// high）。照合キーを改名の**後**に作ると、元のパスは消えているので短縮形のまま小文字化され、
    /// シェルが返す長形と一致しない。短縮名を作らないボリュームでは測れないので素通りする。
    #[test]
    fn rename_batch_counts_items_given_by_short_names_as_renamed() {
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let dir = tmp.path().join("nf2346 long folder name");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let wide = to_wide(file.as_os_str());
        let mut buf = vec![0u16; 1024];
        // SAFETY: `wide` は null 終端、`buf` は呼び出しの間だけ貸す。
        let n = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
        assert!(n > 0 && n < buf.len(), "GetShortPathNameW");
        let short = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        if !short.to_string_lossy().contains('~') {
            eprintln!("短縮名が作られないボリューム: {short:?}");
            return;
        }
        let out = rename_batch(
            &[(short.clone(), "a2.txt".to_string())],
            RenameIntent::NewName,
            None,
            None,
            None,
        );
        assert!(out.error.is_none(), "error: {:?}", out.error);
        assert_eq!(out.renamed, vec![0]);
        assert!(dir.join("a2.txt").exists());
        // 実際の宛先は呼び出し側の形（短縮名の親）で答える（#2353）。シェルの長形で答えると、
        // 呼び出し側の突き合わせ（Undo 記録・タグ追従）が外れる。
        assert_eq!(
            out.actual_paths.get(&0),
            Some(&short.parent().unwrap().join("a2.txt"))
        );
    }

    /// 既存の名前へ改名すると、シェルは `FOF_RENAMEONCOLLISION` で別名を付ける。その名前を
    /// 実際の宛先として返す（#2353）。計画上の `b.txt` を返すと、Undo が**衝突した他人の
    /// ファイル**を改名する（実測: `a.txt`=OTHER・`b (2).txt`=MINE が残った）。
    #[test]
    fn rename_batch_reports_the_collision_renamed_destination() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        std::fs::write(&a, b"MINE").unwrap();
        std::fs::write(&b, b"OTHER").unwrap();

        let out = rename_batch(
            &[(a.clone(), "b.txt".to_string())],
            RenameIntent::NewName,
            None,
            None,
            None,
        );

        assert!(out.error.is_none(), "error: {:?}", out.error);
        assert_eq!(out.renamed, vec![0]);
        let actual = out.actual_paths.get(&0).expect("実際の宛先が要る");
        assert_ne!(actual, &b, "計画上の名前は他人のファイル");
        assert_eq!(actual.parent(), Some(tmp.path()));
        assert_eq!(std::fs::read(actual).unwrap(), b"MINE");
        assert_eq!(std::fs::read(&b).unwrap(), b"OTHER");
    }

    /// 捕捉から実際の名前を引く: 大文字小文字の違いを越えて照合し、同じ項目の捕捉は最後を採り、
    /// 捕捉の無い項目・宛先の名前が無い捕捉は返さない（呼び出し側は計画どおりとみなす）。
    #[test]
    fn rename_batch_actual_names_takes_the_last_capture_per_item() {
        let queued = keys(&[
            PathBuf::from(r"C:\d\a.txt"),
            PathBuf::from(r"C:\d\b.txt"),
            PathBuf::from(r"C:\d\c.txt"),
        ]);
        let captured = vec![
            (PathBuf::from(r"C:\D\A.TXT"), PathBuf::from(r"C:\d\x.txt")),
            (
                PathBuf::from(r"C:\d\a.txt"),
                PathBuf::from(r"C:\d\x (2).txt"),
            ),
            (PathBuf::from(r"C:\d\b.txt"), PathBuf::new()),
        ];
        let got = rename_batch_actual_names(&queued, &captured, lower_key);
        assert_eq!(got, vec![(0, std::ffi::OsString::from("x (2).txt"))]);
    }

    #[test]
    fn rename_batch_indices_folds_to_the_last_event_per_item() {
        let queued = vec![PathBuf::from("C:\\d\\a"), PathBuf::from("C:\\d\\b")];
        // a: PENDING の後に Transferred。b: PENDING のまま結末なし。
        let verdicts = vec![
            (
                PathBuf::from("C:\\d\\a"),
                PostItemVerdict::Pending,
                0x0027_000B,
            ),
            (
                PathBuf::from("C:\\d\\b"),
                PostItemVerdict::Pending,
                0x0027_000B,
            ),
            (PathBuf::from("C:\\d\\a"), PostItemVerdict::Transferred, 0),
        ];
        let (renamed, failed, any_not) = rename_batch_indices(&keys(&queued), &verdicts, lower_key);
        assert_eq!(renamed, vec![0]);
        assert_eq!(failed, None);
        assert!(any_not, "b は結末が来ていないので改名済みにしない");
    }

    #[test]
    fn rename_batch_indices_does_not_count_skipped_as_renamed() {
        let queued = vec![
            PathBuf::from("C:\\d\\a"),
            PathBuf::from("C:\\d\\b"),
            PathBuf::from("C:\\d\\c"),
        ];
        let verdicts = vec![
            (PathBuf::from("C:\\d\\a"), PostItemVerdict::Transferred, 0),
            (
                PathBuf::from("C:\\d\\b"),
                PostItemVerdict::Skipped,
                0x0027_0005,
            ),
            (PathBuf::from("C:\\d\\c"), PostItemVerdict::Transferred, 0),
        ];
        let (renamed, failed, any_not) = rename_batch_indices(&keys(&queued), &verdicts, lower_key);
        assert_eq!(renamed, vec![0, 2]);
        assert_eq!(failed, None);
        assert!(any_not);
    }

    #[test]
    fn rename_batch_indices_reports_the_first_failure_in_queue_order() {
        let queued = vec![
            PathBuf::from("C:\\d\\a"),
            PathBuf::from("C:\\d\\b"),
            PathBuf::from("C:\\d\\c"),
        ];
        // 到着順は c → b だが、plan 順で最初は b。
        let verdicts = vec![
            (
                PathBuf::from("C:\\d\\c"),
                PostItemVerdict::Failed,
                0x8027_0001,
            ),
            (
                PathBuf::from("C:\\d\\b"),
                PostItemVerdict::Failed,
                0x8027_0002,
            ),
            (PathBuf::from("C:\\d\\a"), PostItemVerdict::Transferred, 0),
        ];
        let (renamed, failed, any_not) = rename_batch_indices(&keys(&queued), &verdicts, lower_key);
        assert_eq!(renamed, vec![0]);
        assert_eq!(failed, Some((1, 0x8027_0002)));
        assert!(any_not);
    }

    #[test]
    fn rename_batch_indices_matches_paths_regardless_of_case() {
        let queued = vec![PathBuf::from("C:\\Dir\\File.TXT")];
        let verdicts = vec![(
            PathBuf::from("c:\\dir\\file.txt"),
            PostItemVerdict::Transferred,
            0,
        )];
        let (renamed, failed, any_not) = rename_batch_indices(&keys(&queued), &verdicts, lower_key);
        assert_eq!(renamed, vec![0]);
        assert_eq!(failed, None);
        assert!(!any_not);
    }

    /// 昇格しない削除（#2368）は 2 パス目を何も走らせず、通常の削除は対象をそのまま走らせる。
    /// `Never` で対象を返すと、リンク置き換えの巻き戻しで昇格確認が再び出る。
    #[test]
    fn elevation_retry_runs_only_when_offered() {
        let targets = vec![PathBuf::from("C:\\d\\a"), PathBuf::from("C:\\d\\b")];
        assert_eq!(
            elevation_retry_to_run(ElevationRetry::Offer, &targets),
            targets.as_slice()
        );
        assert!(elevation_retry_to_run(ElevationRetry::Never, &targets).is_empty());
    }

    #[test]
    fn elevation_retry_targets_only_access_denied_items() {
        use crate::infrastructure::local_filesystem::win32_error_codes::COPYENGINE_E_SHARING_VIOLATION_SRC;
        let a = PathBuf::from("C:\\d\\a");
        let b = PathBuf::from("C:\\d\\b");
        let c = PathBuf::from("C:\\d\\c");
        let gone = PathBuf::from("C:\\d\\gone");
        let ok = PathBuf::from("C:\\d\\ok");
        let denied = win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC;
        let verdicts = vec![
            (
                a.clone(),
                PostItemVerdict::Failed,
                COPYENGINE_E_SHARING_VIOLATION_SRC,
            ),
            (b.join("child.txt"), PostItemVerdict::Failed, denied),
            (c.clone(), PostItemVerdict::Transferred, 0),
            (gone.clone(), PostItemVerdict::Failed, denied),
            (ok.clone(), PostItemVerdict::Transferred, 0),
        ];
        let queued = vec![a, b.clone(), c, gone.clone(), ok];
        let targets = elevation_retry_targets(
            &queued,
            &verdicts,
            |p| p != gone,
            crate::infrastructure::local_filesystem::transfer::match_key,
        );
        assert_eq!(
            targets,
            vec![b],
            "共有違反・消えた項目・成功は含めず、配下だけの拒否は含める"
        );
    }

    /// 入力の形（大文字小文字）が顛末側の長形と違っても外さず、成分の境界を越えて拾わない
    /// （self-review M1）。生の `starts_with` だと前者で 2 パス目が黙って走らない。
    #[test]
    fn elevation_retry_targets_match_by_key_on_component_boundary() {
        use crate::infrastructure::local_filesystem::transfer::match_key;
        let denied = win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC;
        let upper = PathBuf::from("C:\\NF1450\\Locked");
        let a = PathBuf::from("C:\\nf1450\\a");
        let verdicts = vec![
            (
                PathBuf::from("c:\\nf1450\\locked\\child.txt"),
                PostItemVerdict::Failed,
                denied,
            ),
            (
                PathBuf::from("c:\\nf1450\\ab\\x.txt"),
                PostItemVerdict::Failed,
                denied,
            ),
        ];
        let queued = vec![upper.clone(), a];
        let targets = elevation_retry_targets(&queued, &verdicts, |_| true, match_key);
        assert_eq!(
            targets,
            vec![upper],
            "大文字小文字違いは拾い、`a` は `ab` の配下にしない"
        );
    }

    #[test]
    fn elevated_retry_flags_drop_noerrorui_and_keep_mode() {
        for mode in [DeleteMode::Trash, DeleteMode::Permanent] {
            let f = elevated_retry_flags(mode).0;
            assert_eq!(f & FOF_NOERRORUI.0, 0);
            assert_ne!(f & FOF_NOCONFIRMATION.0, 0);
            assert_ne!(f & FOF_SILENT.0, 0);
            assert_eq!(f & FOF_ALLOWUNDO.0 != 0, mode == DeleteMode::Trash);
            let first = delete_flags(mode, true).0;
            assert_ne!(first & FOF_NOERRORUI.0, 0);
            assert_eq!(
                first & !FOF_NOERRORUI.0,
                f,
                "1 パス目との差は NOERRORUI だけ"
            );
        }
    }

    #[test]
    fn access_denied_residue_reports_items_not_deleted_access_denied() {
        let n = || "a".to_string();
        assert!(matches!(
            residue_error(n(), None, true),
            AppError::ItemsNotDeletedAccessDenied(_)
        ));
        assert!(matches!(
            residue_error(n(), Some("a: app".into()), true),
            AppError::ItemsNotDeletedInUse { .. }
        ));
        assert!(matches!(
            residue_error(n(), None, false),
            AppError::ItemsNotDeleted(_)
        ));
    }

    // 合成パス（非存在）の照合キーは match_key のフォールバック（小文字化）になる。
    // 捕捉側も同じ match_key を通すため一致する（transfer::build_outcomes のテストと同方針）。
    #[test]
    fn resolve_captured_pairs_top_level_with_trash() {
        let src_keys = vec![(
            PathBuf::from("C:\\a.txt"),
            crate::infrastructure::local_filesystem::transfer::match_key(&PathBuf::from(
                "C:\\a.txt",
            )),
        )];
        let captured = vec![(
            PathBuf::from("C:\\a.txt"),
            PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
        )];
        let (deleted, trashed) = resolve_captured(&src_keys, &captured, &[]);
        assert_eq!(deleted, vec![PathBuf::from("C:\\a.txt")]);
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].src, PathBuf::from("C:\\a.txt"));
        assert_eq!(
            trashed[0].trash,
            PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")
        );
    }

    /// 取りこぼしの報告対象は「積めなかったもの」ではなく **「まだ在るもの」**
    /// （PR#1721 のレビュー指摘 P2 と、既存契約
    /// `tests::test_delete_items_continues_after_nonexistent_path` の両立）。
    ///
    /// シェルの削除は 1 回の `IFileOperation` に複数項目を積むので、**1 件でも積めていれば
    /// `PerformOperations()` は成功する**。積めなかった項目を捨てると「消したのに残っている」が
    /// 無言になる——が、積めない理由の大半は**削除するまでの間に実体が消えた**ことで、そのときは
    /// 利用者が望んだ状態が既に成立している。両者を分ける唯一の観測点が「まだ在るか」。
    #[test]
    fn still_present_reports_only_what_survived() {
        use crate::tests::abnormal_names as fixture;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("temp dir");
        let alive = tmp.path().join("alive.txt");
        std::fs::write(&alive, b"x").expect("write");
        let ghost = tmp.path().join("ghost.txt"); // 作らない
        // 異常名でも「在る」と答えること（`Path::exists()` は `dot.` を `dot` として照会する）。
        let odd = fixture::create_file(tmp.path(), "dot.");

        assert_eq!(
            still_present(vec![alive.clone(), ghost.clone(), odd.clone()]),
            vec![alive, odd],
            "消えた対象は報告しない（一覧と実体がずれただけの競合で毎回モーダルを出さない）"
        );
        assert!(still_present(vec![ghost]).is_empty());
    }

    #[test]
    fn resolve_captured_drops_uncaptured() {
        // イベントが 1 件も来ていないなら、消えたとも材料があるとも言えない。
        let key = crate::infrastructure::local_filesystem::transfer::match_key(&PathBuf::from(
            "C:\\a.txt",
        ));
        let src_keys = vec![(PathBuf::from("C:\\a.txt"), key)];
        let (deleted, trashed) = resolve_captured(&src_keys, &[], &[]);
        assert!(deleted.is_empty());
        assert!(trashed.is_empty());
    }

    /// シェルを通らない経路（異常名）で消したものは、捕捉が出ないので別に運ばれる（#1764）。
    #[test]
    fn resolve_captured_includes_items_deleted_without_the_shell() {
        let odd = PathBuf::from("C:\\dot.");
        let (deleted, trashed) = resolve_captured(&[], &[], std::slice::from_ref(&odd));
        assert_eq!(deleted, vec![odd], "同一性は名指しできる");
        assert!(trashed.is_empty(), "ごみ箱へは送れない経路なので材料は無い");
    }

    /// **返す `src` は呼び出し側が渡したパスそのもの**（#1764）。
    ///
    /// 呼び出し側（`build_delete_record` / タグ追従）は投入したパスとの `PathBuf` 等値で
    /// 突き合わせて記録を絞る。`Path` の等値は components 比較なので区切りや末尾の
    /// セパレーターは差にならないが、**`..` の畳み込みは差になる**——正規化形を返すと
    /// そこで突き合わせが外れ、「消えたのに材料を名指しできない」＝可逆な削除が Undo 不可へ
    /// 落ちる。照合キー側だけ正規化形から作ればよい。
    #[test]
    fn resolve_captured_answers_in_the_callers_own_paths() {
        use crate::infrastructure::local_filesystem::transfer::match_key;

        // 呼び出し側は `..` を含む形で渡し、捕捉側（シェル）は畳んだ形で返す。
        let requested = PathBuf::from("C:\\dir\\..\\a.txt");
        let normalized = crate::domain::virtual_path::normalize_path_buf(&requested);
        assert_ne!(requested, normalized, "前提: 正規化で表記が変わる");

        let src_keys = vec![(requested.clone(), match_key(&normalized))];
        let captured = vec![(normalized, PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"))];
        let (deleted, trashed) = resolve_captured(&src_keys, &captured, &[]);
        assert_eq!(
            deleted,
            vec![requested.clone()],
            "同一性も投入したパスのまま"
        );
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].src, requested, "投入したパスのまま返す");
    }

    /// ごみ箱内パスを持たない捕捉（恒久削除・捕捉に失敗したごみ箱送り）は材料にしない。
    ///
    /// **落とすのは「材料が無いもの」であって「消えなかったもの」ではない**（#1764）。
    /// 恒久削除では `psinewlycreated` が来ないので 2 要素目が空になるが、実体は消えている
    /// ——だから同一性のほうには載る。ここを兼ねると、恒久削除の実績が丸ごと消える。
    #[test]
    fn resolve_captured_keeps_identity_for_captures_without_a_trash_path() {
        let key = crate::infrastructure::local_filesystem::transfer::match_key(&PathBuf::from(
            "C:\\a.txt",
        ));
        let src_keys = vec![(PathBuf::from("C:\\a.txt"), key)];
        let captured = vec![(PathBuf::from("C:\\a.txt"), PathBuf::new())];
        let (deleted, trashed) = resolve_captured(&src_keys, &captured, &[]);
        assert_eq!(
            deleted,
            vec![PathBuf::from("C:\\a.txt")],
            "材料が無くても消えたことは言える"
        );
        assert!(trashed.is_empty(), "復元の鍵にはならない");
    }

    #[test]
    fn resolve_captured_ignores_descendants() {
        // 配下項目の Post イベントはトップレベル src と一致しないため除外される。
        let key =
            crate::infrastructure::local_filesystem::transfer::match_key(&PathBuf::from("C:\\dir"));
        let src_keys = vec![(PathBuf::from("C:\\dir"), key)];
        let captured = vec![
            (
                PathBuf::from("C:\\dir"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1"),
            ),
            (
                PathBuf::from("C:\\dir\\child.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1\\child.txt"),
            ),
        ];
        let (deleted, trashed) = resolve_captured(&src_keys, &captured, &[]);
        assert_eq!(
            deleted,
            vec![PathBuf::from("C:\\dir")],
            "配下は実績にしない"
        );
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].trash, PathBuf::from("C:\\$Recycle.Bin\\x\\$R1"));
    }

    /// 索引を 1 回組んでから引くので、captured の各要素は**1 回だけ**キー化される
    /// （#2042）。旧実装（src_keys n 件 × captured n 件の `find`）では n² の呼び出しに
    /// なるので、そちらのままだと `calls == 64` で落ちる。
    #[test]
    fn resolve_captured_keys_each_capture_once() {
        use crate::infrastructure::local_filesystem::transfer::match_key;

        let n = 64usize;
        let src_keys: Vec<(PathBuf, Vec<u16>)> = (0..n)
            .map(|i| {
                let path = PathBuf::from(format!("C:\\a{i}.txt"));
                let key = match_key(&path);
                (path, key)
            })
            .collect();
        let captured: Vec<(PathBuf, PathBuf)> = (0..n)
            .map(|i| {
                (
                    PathBuf::from(format!("C:\\a{i}.txt")),
                    PathBuf::from(format!("C:\\$Recycle.Bin\\x\\$R{i}.txt")),
                )
            })
            .collect();

        let calls = std::cell::Cell::new(0usize);
        let counting_key = |p: &Path| {
            calls.set(calls.get() + 1);
            match_key(p)
        };
        let (deleted, trashed) = resolve_captured_keyed(&src_keys, &captured, &[], counting_key);

        assert_eq!(
            calls.get(),
            n,
            "captured の各要素は 1 回だけキー化されること（n² にならない）"
        );
        assert_eq!(deleted.len(), n);
        assert_eq!(trashed.len(), n);
    }
}
