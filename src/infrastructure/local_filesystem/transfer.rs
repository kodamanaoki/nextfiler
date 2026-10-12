use crate::domain::error::AppError;
use crate::domain::file_system::{
    FailureDetail, NativeCopyOutcome, TransferDest, UnfinishedItem, UnfinishedKind,
};
use crate::domain::job_ui::{ConflictResolver, UnattendedPolicy};
use crate::infrastructure::local_filesystem::display_names;
use crate::infrastructure::local_filesystem::progress_sink::{ProgressSink, TransferCapture};
use crate::infrastructure::local_filesystem::total_bytes;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::local_filesystem::win32_error_codes::PostItemVerdict;
use crate::infrastructure::local_filesystem::write_denied::is_access_denied;
use crate::infrastructure::process_launch::to_wide;
use crate::infrastructure::restart_manager;
use crate::infrastructure::win32_path;
use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR, FOF_NOERRORUI,
    FOF_RENAMEONCOLLISION, FOF_SILENT, FOFX_KEEPNEWERFILE, FileOperation, IFileOperation,
    IFileOperationProgressSink, IShellItem, SHCreateItemFromParsingName,
};
use windows::Win32::UI::WindowsAndMessaging::CharLowerBuffW;
use windows::core::PCWSTR;

/// パスを照合用キー（長形・小文字）へ正規化する。
///
/// シェルの `SIGDN_FILESYSPATH` は常に長形パスを返すが、`tempfile` 等は 8.3 短縮名
/// （例 `RUNNER~1`）を含むパスを返すことがある。照合前に `GetLongPathNameW` で長形へ
/// 揃え、Windows の大文字小文字非依存に合わせて小文字化する。存在しない/失敗時は
/// 入力の小文字化にフォールバックする（捕捉済みパスは既に長形のため一致する）。
///
/// キーが `String` ではなく UTF-16 のままなのは、**キーが同一性の判定そのもの**だから
/// （#1563）。`String` を挟むと妥当な UTF-16 でない名前がすべて U+FFFD へ潰れ、未対
/// サロゲートだけが異なる複数項目を一度に copy/move/delete したときに
/// [`build_outcomes`] / `build_trashed_items` の `find` が 2 件目にも 1 件目の捕捉結果を
/// 返す——Undo の宛先やごみ箱内パスを取り違える。
///
/// 小文字化は `CharLowerBuffW`（UTF-16 バッファをその場で写像）で行う。サロゲート域は
/// 触られないので未対サロゲートはそのまま残る。
///
/// `GetLongPathNameW` へは `\\?\` 付きで渡す（`MAX_PATH` 超で失敗させないため。#1327）が、
/// **キーからは必ず剥がす**。突き合わせる相手はシェルが `SIGDN_FILESYSPATH` で返す通常形式の
/// パスで、片側だけ接頭辞が付くと 1 件も一致しなくなる——長パスの copy/move/delete で
/// Undo の宛先とごみ箱内パスを丸ごと取りこぼす。
///
/// 失敗時のフォールバックが `wide`（変換後）ではなく **`path` を読み直している**のも同じ理由。
/// 変換後を使い回すと、`GetLongPathNameW` が失敗した長パスのキーにだけ接頭辞が残る。
pub(crate) fn match_key(path: &Path) -> Vec<u16> {
    let wide = win32_path::file_api_wide(path);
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
                buf.truncate(written as usize);
                Some(win32_path::strip_verbatim_prefix(&buf))
            }
        }
    };
    let mut key = key.unwrap_or_else(|| path.as_os_str().encode_wide().collect());
    // SAFETY: `key` は借用中の可変スライスで、CharLowerBuffW は長さぶんだけをその場で書き換える。
    unsafe { CharLowerBuffW(&mut key) };
    key
}

/// `entries` を `key` でキー化した索引へ組む（#2042）。
///
/// もとは呼び出し側が intended n 件それぞれについて captured n 件を `find` しており、
/// 比較のたびに `match_key`（= `GetLongPathNameW` のシステムコール）を呼んでいたため
/// n²/2 回の syscall になっていた（実測: 2000 件のコピーで転送後だけに 286 秒）。
/// ここで各パスを**1 度だけ**キー化して索引を組み、以降は `get` で引く。
///
/// 同じキーが 2 度来たら**先勝ち**（`entry().or_insert()`）——`find` と同じ意味を保つ。
/// キーが同一なのは未対サロゲートだけが異なる複数項目のときで（#1563）、そこで 2 件目の
/// 結果が返るように変えると Undo の宛先やごみ箱内パスの取り違えが起きる。
pub(crate) fn index_by_key<'a, T>(
    entries: impl IntoIterator<Item = (&'a Path, &'a T)>,
    key: impl Fn(&Path) -> Vec<u16>,
) -> std::collections::HashMap<Vec<u16>, &'a T> {
    let mut index = std::collections::HashMap::new();
    for (path, value) in entries {
        index.entry(key(path)).or_insert(value);
    }
    index
}

/// 実行前にスナップショットするトップレベル項目 1 件の情報（#560）。
struct IntendedItem {
    /// 元の src パス（`TransferDest.src` にそのまま使う）。
    src: PathBuf,
    /// 捕捉した src と突き合わせる照合キー（実行前に算出＝move で消える前に長形化）。
    src_key: Vec<u16>,
    /// 捕捉漏れ時のフォールバック宛先（`dest_dir/src名`）。
    intended_dest: PathBuf,
    /// この項目を積む宛先フォルダー。ふつうは転送先そのものだが、無人モードの「スキップ」で
    /// 既存フォルダーへマージするとき（#1448）は、その配下のフォルダーを指す。
    dest_dir: PathBuf,
    /// 想定宛先の照合キー（上書き判定用）。事前存在ありなら長形が得られる。
    dest_key: Vec<u16>,
    /// 想定宛先が実行前に既存だったか（上書き判定の前提）。
    pre_existed: bool,
    /// 宛先で名乗る名前（集中複写 / 集中移動 #1479）。`None` ＝ 出所の名前のまま。
    /// `CopyItem` / `MoveItem` の `pszCopyName` へそのまま渡す。
    ///
    /// **[`expand_colliding_folders`] が降りた先の子は常に `None`**。改名するのはトップレベル
    /// 項目だけで、開いたフォルダーの中身の名前は変わらない（[`intended_dest`](Self::intended_dest)
    /// が既に新しい名前を指しているので、子はその下へそのままの名前で入る）。
    copy_name: Option<String>,
}

/// 転送する 1 項目と、それが**宛先で名乗る名前**（#1479）。`None` ＝ 出所の名前のまま。
///
/// 対で持つのは、異常名を外す `partition` が列を割るから——index で引く形にすると、外した
/// 瞬間に名前が 1 つずれて**別の項目の名前で置く**ことになる。
type NamedSrc = (PathBuf, Option<String>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransferMode {
    Copy,
    Move,
}

/// 衝突をシェルへどう任せるかの指示（#940 / #1448）。
///
/// ローカル同士の転送は `IFileOperation` に丸ごと預けるので、[`ConflictResolver`] の
/// `resolve()` を 1 度も呼ばない——**方針をフラグへ翻訳して渡すのが唯一の伝え方**になる。
/// リゾルバそのものを引き回さずこの値へ落とすのは、フラグ写像を COM 抜きで単体テスト
/// できる形（[`native_flags`]）に保つため。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConflictHandling {
    /// 上書きの可否を実行前に利用者へ提示し、承認を得てある（フォルダー同期 #940）。
    pub preapproved: bool,
    /// 無人モードの既定動作（#1448）。`None` は OS の確認ダイアログに委ねる現行挙動。
    pub unattended: Option<UnattendedPolicy>,
}

impl ConflictHandling {
    /// 何も抑止しない（OS の確認ダイアログに委ねる）現行挙動。
    pub const ASK: Self = Self {
        preapproved: false,
        unattended: None,
    };

    /// 上書きが実行前に承認済み（フォルダー同期 #940）。
    pub const PREAPPROVED: Self = Self {
        preapproved: true,
        unattended: None,
    };

    /// 無人モードの方針だけを持つ（#1448）。
    pub const fn unattended(policy: UnattendedPolicy) -> Self {
        Self {
            preapproved: false,
            unattended: Some(policy),
        }
    }

    /// リゾルバから解く。呼び出し側が 2 つの getter を別々に読むと、片方だけ渡し忘れても
    /// 型が通ってしまう。
    pub fn of(conflict: &ConflictResolver<'_>) -> Self {
        Self {
            preapproved: conflict.is_preapproved(),
            unattended: conflict.unattended(),
        }
    }
}

/// [`ConflictHandling`] を `IFileOperation` のフラグへ写す。
///
/// `FOF_SILENT` は常に付ける（#1021。シェル標準の進捗ダイアログを抑止する。確認 UI とは
/// 独立したフラグなので、これだけでは上書き確認は消えない）。`FOF_ALLOWUNDO` も常に付ける
/// ——ローカル転送を Undo できるのはシェルのごみ箱経由の記録があるからで、無人かどうかとは
/// 関係が無い。
///
/// # スキップに対応するフラグは無い
///
/// `FOF_*` / `FOFX_*` に「衝突したら書かない」は存在しない。代わりに
/// [`expand_colliding_folders`] が**シェルへ渡す前に**衝突した項目を外す。
///
/// # 「両方残す」はフォルダーをマージしない
///
/// `FOF_RENAMEONCOLLISION` は衝突したフォルダーを丸ごと別名で作り、既存のフォルダーには 1 件も
/// 足さない（実 FS で確認済み）。ファイル単位の改名に落とすのも
/// [`expand_colliding_folders`] の役目。付く別名の綴りは OS とロケールが決めるので、
/// **こちらから綴りを約束しない**——日本語 Windows の実測は `dup - コピー.txt` で、同じ環境の
/// OS 確認ダイアログが名乗る `dup (2).txt` とすら違った。
fn native_flags(handling: ConflictHandling) -> FILEOPERATION_FLAGS {
    let mut flags = FOF_ALLOWUNDO | FOF_SILENT;
    // 同期（#940）と無人モード（#1448）は**別々に見る**。片方を消しても他方が確認を抑止し
    // 続ける形にしておくと、どちらのゲートも単独では効いていることを測れない。
    if handling.preapproved {
        flags |= FOF_NOCONFIRMATION | FOF_NOCONFIRMMKDIR;
    }
    if let Some(policy) = handling.unattended {
        // フォルダー作成の確認はどの方針でも出さない（方針と無関係な問いなので）。
        flags |= FOF_NOCONFIRMMKDIR;
        // **エラー UI も出さない**（#1904）。付けないと、項目が 1 件失敗しただけでシェルの
        // モーダルが出て無人運転がそこで止まる（実測: 宛先を排他で開いたまま copy すると
        // 「使用中のフォルダー」が出た。`transfer_outcome_probe`）。失敗を黙らせるのでは
        // なく、**顛末を捕まえて完了時の一覧で見せる**ほうへ寄せる——エラー UI は 1 件ごとに
        // 止めるので、大量転送では「確認で止まらない」という公開契約と両立しない。
        //
        // **無人モードのときだけ**付ける。既定（`unattended` が `None`）は現行どおり OS の
        // エラー UI が出る——そこは利用者が張り付いている前提の経路で、その場で再試行を
        // 選べるほうが速い。
        flags |= FOF_NOERRORUI;
        // **上書き確認の抑止はスキップにだけ付けない。**
        //
        // 他の 3 方針は「衝突したらこうする」をシェルへ預けているので、抑止しないと預けた
        // 判断がダイアログに化ける。スキップは衝突項目を**渡していない**ので、抑止しなくても
        // 通常は確認が出ない——出るとしたら [`expand_colliding_folders`] の存在確認から
        // `PerformOperations` までの間に別プロセスが同名を作った本物のレースだけで、そこで
        // 抑止していると `Skip` が**既存を無確認で上書きする**（公開契約と正反対）。
        //
        // レースで確認が出れば無人運転は止まるが、**止まるほうが壊すよりよい**。項目を
        // 一括で積んでから実行する以上、競合窓は理屈のうえで必ず開く。
        if policy != UnattendedPolicy::Skip {
            flags |= FOF_NOCONFIRMATION;
        }
        match policy {
            UnattendedPolicy::Overwrite | UnattendedPolicy::Skip => {}
            // シェルの自動改名。付く綴りは OS とロケールが決める（実測: 日本語 Windows は
            // `dup - コピー.txt`）ので、他の FS の `foo~1.txt`（#801）とも、同じ環境の OS 確認
            // ダイアログが名乗る `dup (2).txt` とも一致しない。**どこにも綴りを書かない。**
            // フォルダー衝突をマージしないぶんは `expand_colliding_folders` が開く。
            UnattendedPolicy::KeepBoth => flags |= FOF_RENAMEONCOLLISION,
            UnattendedPolicy::KeepNewer => flags |= FOFX_KEEPNEWERFILE,
        }
    }
    flags
}

/// 出所として**中へ降りてよいフォルダー**か。reparse point（ジャンクション / シンボリック
/// リンク）は偽——自分の祖先を指すジャンクションで走査が際限なく深くなる（#1516 と同じ規約）。
fn is_plain_dir(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}

/// 衝突したフォルダーへ降りて、シェルへ渡す項目を組み直す（#1448）。
///
/// `intended` は転送前スナップショットなので、`pre_existed` がそのまま「衝突する」を意味する。
///
/// # なぜ降りるのか
///
/// 宛先に既にあるフォルダーへは**配下をマージする**のがコピー / 移動の意味で、方針が効くのは
/// 衝突した**個々のファイル**である。クロス FS のストリーミング経路が `create_dir` でマージして
/// ファイル単位に解決するのと同じ粒度に揃える——揃えないと、同じ設定・同じ操作が宛先の種類で
/// 別物になる。
///
/// # 方針ごとに要るか
///
/// シェルの側でマージが成立する方針は触らない:
///
/// - **上書き**（`FOF_NOCONFIRMATION`）と**新しい方を残す**（`FOFX_KEEPNEWERFILE`）はマージの
///   中でファイル単位に効く（実 FS で確認済み）。
/// - **スキップ**は対応するフラグが無いので、衝突した葉をここで落とす。降りずにトップレベルの
///   フォルダーごと落とすと、宛先に同名フォルダーが在るというだけで配下 900 件が 1 件も運ばれ
///   ないまま**成功で返る**。
/// - **両方残す**（`FOF_RENAMEONCOLLISION`）は**フォルダーをマージせず丸ごと別名で作る**
///   （実 FS で確認済み。`box` が在ると `box - コピー` ができ、既存の `box` には 1 件も足さない）。
///   そこで衝突したフォルダーだけをここで開き、シェルには葉を渡して**ファイルだけを改名させる**。
///
/// 降りるのは**両側にフォルダーがあるときだけ**なので、この関数が宛先のフォルダーを作ることは
/// 無い（降りた先の親は必ず既存）。出所の reparse point には降りない（#1516 と同じ規約。
/// 自分の祖先を指すジャンクションで際限なく深くなる）。
///
/// # 戻り値
///
/// 1. シェルへ積む項目。
/// 2. **運ぶつもりだったのに渡せなかった**項目——列挙に失敗したフォルダーと、シェルで指せない
///    名前の子（[`transfer_items`] の冒頭が top-level に対して行うのと同じ選別）。これは
///    `ItemsNotTransferred`（#1720）の対象で、**方針どおりスキップした項目とは別に数える**。
/// 3. **降りた出所のフォルダー**。move では子だけが `MoveItem` に積まれ、開いた出所の
///    フォルダー自身には何も発行されないので、全部運び終えても空の殻が残る（＝移動したのに
///    コピー相当に見える）。呼び出し側が転送後に [`remove_emptied_sources`] で始末する。
/// 4. **方針どおり落とした項目**（#1904）。2 とは別に返す——`ItemsNotTransferred` には
///    載せないが、完了時の一覧には載せる。ここを `log::info!` だけで済ませていたのが
///    「スキップした 900 件がどこにも残らない」の出どころだった。
fn expand_colliding_folders(
    handling: ConflictHandling,
    intended: Vec<IntendedItem>,
) -> (Vec<IntendedItem>, Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>) {
    // 降りきった先（フォルダーでない衝突）をシェルへ渡すか、落とすか。
    let drop_leaves = match handling.unattended {
        Some(UnattendedPolicy::Skip) => true,
        Some(UnattendedPolicy::KeepBoth) => false,
        // 上書き・新しい方はシェルがマージの中でファイル単位に適用する。既定と事前承認も同じ。
        _ => return (intended, Vec::new(), Vec::new(), Vec::new()),
    };
    let mut kept = Vec::new();
    let mut unresolved = Vec::new();
    let mut opened = Vec::new();
    let mut skipped = Vec::new();
    // 明示スタックで降りる。再帰にすると呼び出し段数が階層の深さになる。
    let mut stack = intended;
    stack.reverse();
    while let Some(item) = stack.pop() {
        if !item.pre_existed {
            kept.push(item);
            continue;
        }
        if !(is_plain_dir(&item.src) && item.intended_dest.is_dir()) {
            // 降りられない衝突。スキップは落とし、両方残すはシェルへ渡して改名させる。
            if drop_leaves {
                log::info!("無人モード（スキップ）のため転送しない: {:?}", item.src);
                // 落とした項目は**呼び出し側へ返す**（#1904）。ログにしか残さないと、
                // 一覧が「スキップ 0 件」で出て「全部運べた」と読める。
                skipped.push(item.src);
            } else {
                kept.push(item);
            }
            continue;
        }
        // ここから先は「降りる」ことが確定している。move の後始末のために控える。
        opened.push(item.src.clone());
        let mut children = Vec::new();
        match std::fs::read_dir(&item.src) {
            Ok(entries) => {
                let mut unreadable = 0usize;
                for entry in entries {
                    match entry {
                        Ok(entry) => children.push(entry.path()),
                        Err(_) => unreadable += 1,
                    }
                }
                if unreadable > 0 {
                    log::warn!("マージ中に {unreadable} 件の子を読めない: {:?}", item.src);
                    unresolved.push(item.src.clone());
                }
            }
            Err(e) => {
                log::warn!("マージのため列挙できない: {:?} ({e})", item.src);
                unresolved.push(item.src);
                continue;
            }
        }
        for child in children {
            // シェルで指せない名前は top-level と同じく外す（渡すと隣の項目を掴む。#1720）。
            if win32_path::has_shell_unaddressable_component(&child) {
                unresolved.push(child);
                continue;
            }
            let child_dest = match child.file_name() {
                Some(name) => item.intended_dest.join(name),
                // `read_dir` が返すパスは必ず名前を持つ。念のため落とす。
                None => continue,
            };
            stack.push(IntendedItem {
                src_key: match_key(&child),
                dest_key: match_key(&child_dest),
                dest_dir: item.intended_dest.clone(),
                pre_existed: child_dest.exists(),
                src: child,
                intended_dest: child_dest,
                // 降りた先の子は改名しない（#1479。`IntendedItem::copy_name` 参照）。
                copy_name: None,
            });
        }
    }
    (kept, unresolved, opened, skipped)
}

/// [`expand_colliding_folders`] が開いた出所フォルダーのうち、**空になったものだけ**を消す
/// （move の後始末。PR#1909 の P2）。
///
/// 降りた先の子は個別に `MoveItem` へ積まれるので、開いたフォルダー自身は移動されない。
/// 全部運び終えても空の殻が出所に残り、利用者からは「移動したのにコピーされただけ」に見える。
///
/// **深い順に消す**——親を先に試すと、まだ子フォルダーが残っていて失敗する。空でない
/// フォルダー（スキップした子・運べなかった子が残っている）は `remove_dir` が失敗するので、
/// 「空のときだけ」は追加の判定を書かずに成立する。**`remove_dir_all` は使わない**
/// （残っている子ごと消してしまう）。
///
/// 削除そのものは crud::remove_empty_dir の規約（#2029）へ寄せる——reparse point を対象外に
/// する判定もそちら 1 か所にある。
fn remove_emptied_sources(opened: Vec<PathBuf>) {
    let mut opened = opened;
    // 深い順。`components()` の数で比べる（文字列長では、5 字で 3 段の `a\b\c` より
    // 8 字で 2 段の `aaaaaa\b` を先に取ってしまう）。
    opened.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in opened {
        match super::crud::remove_empty_dir(&dir) {
            Ok(()) => log::info!("空になった出所フォルダーを削除: {dir:?}"),
            // 空でなければ失敗する。それが正しい振る舞いなので警告にしない。
            Err(e) => log::debug!("出所フォルダーは空でないため残す: {dir:?} ({e})"),
        }
    }
}

/// copy しつつトップレベル項目の実宛先と上書き有無を返す（Undo 基盤 #560）。
///
/// **転送済みの実績まで要るならこちらではなく [`copy_items_partial`] を呼ぶこと**——`Err` に
/// なった転送でも一部は転送済みでありうる（#1720）。この関数は失敗すると実績を捨てる。
///
/// `handling` は衝突をシェルへどう任せるか（#940 / #1448）。詳細は [`transfer_items`] の
/// ドキュメントを参照。
///
/// **宛先で改名して置くことはできない**（#1479）。集中複写 / 集中移動が要る呼び出し元は
/// [`copy_items_partial`] を呼ぶ。渡す口を持たせないのは、`dest_names` を受けて黙って捨てる
/// 経路を作らないため。
pub fn copy_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: ConflictHandling,
) -> Result<Vec<TransferDest>, AppError> {
    let (outcome, result) = copy_items_partial(
        srcs,
        None,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        handling,
        false,
    );
    result.map(|()| outcome.dests)
}

/// move しつつトップレベル項目の実宛先と上書き有無を返す（Undo 基盤 #560）。
///
/// 実績が要るときの注意は [`copy_items`] と同じ（[`move_items_partial`] を使う）。改名して
/// 置けないのも同じ（#1479）。
pub fn move_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: ConflictHandling,
) -> Result<Vec<TransferDest>, AppError> {
    let (outcome, result) = move_items_partial(
        srcs,
        None,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        handling,
    );
    result.map(|()| outcome.dests)
}

/// copy の「**失敗しても転送済みの実績を返す**」版（#1720）。
///
/// 取りこぼしがあっても他の項目は実際に転送されているので、実績を捨てると履歴に何も載らず、
/// 直後の Undo が一つ前の無関係な操作を取り消す。詳細は
/// [`WritableFileSystem::copy_items_partial`](crate::domain::file_system::WritableFileSystem::copy_items_partial)。
#[allow(clippy::too_many_arguments)]
pub fn copy_items_partial(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: ConflictHandling,
    collect_verify_pairs: bool,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    transfer_items(
        srcs,
        dest_names,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Copy,
        handling,
        collect_verify_pairs,
    )
}

/// move の「失敗しても転送済みの実績を返す」版（#1720）。意味は [`copy_items_partial`] と同じ。
pub fn move_items_partial(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: ConflictHandling,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    transfer_items(
        srcs,
        dest_names,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Move,
        handling,
        false,
    )
}

/// copy/move の共通実装。ProgressSink でトップレベル項目の実宛先を捕捉し、事前存在
/// スナップショットと突き合わせて `Vec<TransferDest>` を返す（Undo 基盤 #560）。
///
/// 競合（同名宛先）は既定では OS のネイティブ確認ダイアログ（置換/スキップ/比較）と
/// フォルダーマージに委ねる（`FOF_NOCONFIRMATION` は付けない）。これにより Explorer と同一の
/// 上書き挙動になる（#576）。上書きが起きた項目は逆操作で旧内容を失うため Undo 対象外。
///
/// `handling.preapproved` が `true` のときだけ `FOF_NOCONFIRMATION | FOF_NOCONFIRMMKDIR` を足して
/// 確認を抑止する。フォルダー同期（#940）は「何を上書きするか」を一覧で見せて承認を得てから
/// 実行するため、ここでもう一度尋ねると二重確認になるうえ、無応答のまま操作が止まる
/// （プレビューを承認した先で OS ダイアログが待ち続ける）。呼び出し側の意思表示は
/// [`ConflictResolver::is_preapproved`](crate::domain::job_ui::ConflictResolver::is_preapproved)
/// で運ぶ。通常のコピー/移動は従来どおり確認が出る。
///
/// `handling.unattended` は無人モードの既定動作（#1448）。翻訳は [`native_flags`]（フラグへ
/// 写せる 3 方針）と [`expand_colliding_folders`]（写せないスキップと、フォルダーをマージ
/// しない「両方残す」）が持つ。
///
/// 一方 `FOF_SILENT` は常に指定し、シェル標準の進捗ダイアログは抑止する（#1021）。進捗表示と
/// キャンセルは上の `ProgressSink` 経由で自前の進捗ダイアログが担っており、シェル側を出すと
/// 二重表示になるため。`FOF_SILENT` は確認 UI・エラー UI とは独立したフラグなので、これだけでは
/// 上書き確認は消えない。
///
/// # 転送できなかった src は黙って落とさない（#1720）
///
/// シェルの転送は 1 回の `IFileOperation` に全項目を積むので、**1 件でも積めていれば
/// `PerformOperations()` は成功する**。積めなかった src を捨てると「コピーしたのに宛先に無い」が
/// 無言で起きるため、集めて [`AppError::ItemsNotTransferred`] で返す。
///
/// # シェルで指せない名前は**渡す前に**外す
///
/// 異常名（末尾ピリオド / スペース・裸の予約デバイス名）を `SHCreateItemFromParsingName` へ
/// 渡すと、失敗するとは限らない——通常名前空間が末尾を落として解決するため、同じ親に `dot` が
/// 在れば `dot.` の要求が**隣の `dot`** を掴む。実測（2026-08-16）では copy が隣を複製し、
/// move は**利用者が選んでいない隣を移動していた**。名前の形で分かるものは渡す前に外す
/// （[`crud::run_delete`] と同じ構え。判定は
/// [`win32_path::has_shell_unaddressable_component`]）。
///
/// 外した項目を非シェル経路（`CopyFileExW` 等）で救済するのは #1720 のスコープ外——上書き確認
/// （#576）・進捗・シェル通知・Undo の捕捉を自前で持ち直すことになるため、まず取りこぼしを
/// 可視化する。
///
/// [`crud::run_delete`]: crate::infrastructure::local_filesystem::crud
#[allow(clippy::too_many_arguments)]
fn transfer_items(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    mode: TransferMode,
    handling: ConflictHandling,
    collect_verify_pairs: bool,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    let srcs: Vec<PathBuf> = srcs
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();
    let dest = crate::domain::virtual_path::normalize_path_buf(dest);

    // 宛先で名乗る名前（#1479）を**この時点でパスと対にする**。下の `partition` が列を割るので、
    // あとから index で引く形にすると異常名を外した瞬間に名前が 1 つずれる。
    let named_srcs: Vec<NamedSrc> = srcs
        .iter()
        .enumerate()
        .map(|(i, p)| {
            (
                p.clone(),
                dest_names.and_then(|names| names.get(i)).cloned().flatten(),
            )
        })
        .collect();

    // **投入時のトップレベル項目**（#1904）。`expand_colliding_folders` が降りたあとの
    // `intended` は葉に置き換わっているので、一覧の項目をどのトップレベルへ結び付けるかは
    // ここで控えた元の列から導く（[`attribute_to_top_level`]）。渡せなかった異常名も含める
    // ——利用者が選んだのはその項目なので、再試行の単位もそれ。
    //
    // 宛先で名乗る名前も**対のまま**控える（#2246）。配下の行の置き場所は器が宛先で名乗る
    // 名前から始まるので、別名で運んだフォルダーの配下を実名で積むと再試行が別の場所へ落ちる。
    let top_levels = TopLevels::new(named_srcs.clone());

    // シェルで指せない名前は**渡す前に**外す（渡すと隣の項目を掴む。関数のドキュメント参照）。
    let (addressable, unaddressable): (Vec<NamedSrc>, Vec<NamedSrc>) = named_srcs
        .into_iter()
        .partition(|(p, _)| !win32_path::has_shell_unaddressable_component(p));
    let unaddressable: Vec<PathBuf> = unaddressable.into_iter().map(|(p, _)| p).collect();

    // 転送できなかった src。名前の形で分かるものは最初から入っている。
    let mut unresolved: Vec<PathBuf> = unaddressable;
    // シェルへ 1 件でも積めたか。積めていなければ `PerformOperations()` は呼ばない。
    let mut queued = 0usize;

    // トップレベル項目の照合キー・想定宛先・事前存在を実行前にスナップショットする。
    // src_key は move で出所が消える前に長形化しておく（捕捉側の src も長形のため一致する）。
    let intended: Vec<IntendedItem> = addressable
        .iter()
        .map(|(src, copy_name)| {
            // 想定宛先は**改名後の名前**で組む（#1479）。ここを出所の名前のままにすると、
            // 上書き判定・捕捉漏れのフォールバック・突き合わせのキーが揃って別の項目を指す。
            let intended_dest = match copy_name {
                Some(name) => dest.join(name),
                None => match src.file_name() {
                    Some(name) => dest.join(name),
                    None => dest.clone(),
                },
            };
            let pre_existed = intended_dest.exists();
            IntendedItem {
                src_key: match_key(src),
                dest_key: match_key(&intended_dest),
                src: src.clone(),
                intended_dest,
                dest_dir: dest.clone(),
                pre_existed,
                copy_name: copy_name.clone(),
            }
        })
        .collect();

    // 衝突したフォルダーはここで開く（#1448。シェルがマージしない方針だけ。
    // [`expand_colliding_folders`] 参照）。
    // **方針どおり落とした項目は `unresolved` へ入れない**——利用者が選んだとおりに転送しなかった
    // のであって、「宛先に無い」と報せる `ItemsNotTransferred`（#1720）の対象ではない。運ぶ
    // つもりで渡せなかったぶんだけが第 2 の戻り値で返る。
    let (intended, undeliverable, opened_sources, policy_skipped) =
        expand_colliding_folders(handling, intended);
    unresolved.extend(undeliverable);
    // シェルへ渡す src は `intended` から導く。2 つの列を別々に作ると、片方だけ絞ったときに
    // 突き合わせ（`build_outcomes`）が黙ってずれる。
    let shell_srcs: Vec<PathBuf> = intended.iter().map(|item| item.src.clone()).collect();

    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    // 届かなかった項目の顛末（#1904）。到着順・重複あり——畳むのは `fold_verdicts`。
    let verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>> =
        Rc::new(RefCell::new(Vec::new()));

    // 実行**後**に決まる失敗（`PerformOperations` の失敗・キャンセル・中断）。ここで早期 return
    // すると転送済みの実績を捨ててしまうので、出口を 1 つにして捕捉結果と一緒に返す（#1720）。
    // 実行前に決まる失敗（COM・宛先の検証・宛先の作成）は何も転送していないので早期 return でよい。
    let mut failure: Option<AppError> = None;
    // `PerformOperations` は成功したのに中断の印だけが立っていたか（#578 / #1904）。
    // 意味づけは項目の顛末と突き合わせてからでないと決まらないので、ここでは事実だけ持つ。
    let mut aborted_without_error = false;

    // シェルへ渡すものが 1 件も無いなら `IFileOperation` は組み立てない。空のまま
    // `PerformOperations()` を呼ぶと `E_UNEXPECTED`(0x8000FFFF)＝「致命的なエラーです。」に
    // なり、理由の分からないエラーだけが利用者に出る（実測。`crud::run_delete` と同じ）。
    if !shell_srcs.is_empty() {
        let transfer_capture = Some(TransferCapture {
            captured: captured.clone(),
            verdicts: verdicts.clone(),
        });
        // 転送速度・残り時間の分母（#904 / #1234）。フォルダーが混ざるときは別スレッドが
        // 走査し、確定するまでは「計算中」になる。ガードを持っている間だけ走査を続け、
        // この関数を抜けた時点（成功・失敗・キャンセルのいずれでも）で中止する。
        // 走査するのは**シェルへ渡すものだけ**——外した分を数えると、転送されないバイトが
        // 分母に残って進捗が 100% に届かない。
        let total_bytes_scan = total_bytes::ScanGuard::start(&shell_srcs);

        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation =
            match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
                Ok(op) => op,
                Err(e) => return (NativeCopyOutcome::default(), Err(AppError::Io(e.into()))),
            };

        unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            if let Err(e) = file_op.SetOperationFlags(native_flags(handling)) {
                return (NativeCopyOutcome::default(), Err(AppError::Io(e.into())));
            }

            let cancel_ptr = cancellation_token.map(|t| t as *const _);
            let cb_ptr = progress_callback.map(|cb| {
                let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
                std::mem::transmute(p)
            });
            let sink: IFileOperationProgressSink = ProgressSink::with_capture(
                cancel_ptr,
                cb_ptr,
                transfer_capture,
                Some(total_bytes_scan.handle()),
            )
            .into();
            let cookie = file_op.Advise(&sink).unwrap_or(0);

            // 宛先ディレクトリのバリデーション。**この検査が転送の取り違えも止めている**——
            // 外すと `dotdir.` への転送が隣の `dotdir` へ着地して `Ok` を返す（実測。#1720 の
            // `transfer_into_an_abnormal_destination_does_not_land_in_the_neighbour`）。
            // 判定を 2 か所に割ると片方を外しても緑になるので、ここを唯一の門番のままにする。
            if let Some(name) = dest.file_name()
                && let Err(e) = validation::validate_new_file_name(&name.to_string_lossy())
            {
                return (NativeCopyOutcome::default(), Err(e));
            }

            // **宛先も同じ解決を通る**（#1720）。祖先が異常名だと通常名前空間が末尾を落とし、
            // `dotdir.\sub` への転送が隣の `dotdir\sub` へ**着地して `Ok` を返す**（実測。#1719 で
            // 末尾ピリオドのフォルダーへ入れるようになったため UI から到達できる）。
            //
            // 上の `validate_new_file_name` は宛先の**葉**しか見ないので、この検査と守備範囲が
            // 重ならない（葉が異常名なら向こうが `InvalidFileName` で止める）。二重の門番ではなく、
            // それぞれ別の入力で初めて効く。
            //
            // 名指しするのは**宛先のフォルダー名**（転送元の名前ではない）。転送元と同じ文言に
            // すると、何ともないファイル名を見て同じ操作を繰り返すことになる。
            //
            // **下の `create_dir_all` より前に置くこと**（PR#1729 のレビュー P2）。`dest.exists()` も
            // `create_dir_all` も通常形式で解決するので、隣がまだ無いときは「宛先が無い」と判定して
            // **隣の `dotdir\sub` を作ってから**エラーを返すことになる——転送しないのに隣へ触る。
            if let Some(bad) = win32_path::first_shell_unaddressable_component(&dest) {
                log::warn!("宛先をシェルで指せないため転送しない: {dest:?}");
                return (
                    NativeCopyOutcome::default(),
                    Err(AppError::UnaddressableDestination(
                        bad.to_string_lossy().into_owned(),
                    )),
                );
            }

            if !dest.exists()
                && let Err(e) = std::fs::create_dir_all(&dest)
            {
                log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
                return (NativeCopyOutcome::default(), Err(AppError::Io(e)));
            }

            // 宛先フォルダーの `IShellItem`。**項目ごとに違いうる**——無人モードの「スキップ」で
            // 既存フォルダーへマージするとき（#1448）、配下の項目はそのフォルダーへ直接積む。
            // 解決した結果はパスで引けるようにしておく（同じ宛先を何度も解決しない）。
            let mut dst_items: std::collections::HashMap<PathBuf, IShellItem> =
                std::collections::HashMap::new();

            // **飛ばした src は数えて持ち帰る**（#1720）。1 件でも queue できていれば
            // `PerformOperations()` は成功するので、ここで落とした項目を捨てると
            // 「コピーしたのに宛先に無い」が無言になる。`CopyItem` / `MoveItem` の失敗も同じ。
            for item in &intended {
                let src = &item.src;
                let dst_item = match dst_items.get(&item.dest_dir) {
                    Some(resolved) => Ok(resolved.clone()),
                    None => {
                        let wide = to_wide(item.dest_dir.as_os_str());
                        SHCreateItemFromParsingName::<
                            PCWSTR,
                            Option<&windows::Win32::System::Com::IBindCtx>,
                            IShellItem,
                        >(PCWSTR(wide.as_ptr()), None)
                        .inspect(|resolved| {
                            dst_items.insert(item.dest_dir.clone(), resolved.clone());
                        })
                    }
                };
                // 転送先そのものを解決できないなら 1 件も運べない——`create_dir_all` の直後で
                // あり、これが失敗するのは COM 側の異常。従来どおり即座に返す。
                let dst_item = match dst_item {
                    Ok(resolved) => resolved,
                    Err(e) if item.dest_dir == dest => {
                        return (NativeCopyOutcome::default(), Err(AppError::Io(e.into())));
                    }
                    // マージ先（既存フォルダー）を解決できないのはその枝だけの問題なので、
                    // 他の項目は運ぶ。
                    Err(e) => {
                        log::warn!(
                            "マージ先を解決できないため飛ばす: {:?} ({e})",
                            item.dest_dir
                        );
                        unresolved.push(src.clone());
                        continue;
                    }
                };
                let src_wide = to_wide(src.as_os_str());
                let failure = match SHCreateItemFromParsingName::<
                    PCWSTR,
                    Option<&windows::Win32::System::Com::IBindCtx>,
                    IShellItem,
                >(PCWSTR(src_wide.as_ptr()), None)
                {
                    // 名前の形で落とせるものは上で分けてあるので、ここへ来るのは転送までの間に
                    // 実体が消えた等の実行時の理由。
                    Err(e) => Some(("解決できない", e.code())),
                    Ok(src_item) => {
                        // 宛先で名乗る名前（#1479）。`None` なら `PCWSTR::null()` ＝ 出所の
                        // 名前のまま置く（シェルの既定）。**バッファはこの呼び出しより長生き
                        // させる**——一時値のポインタを渡すと解放済みを読む。
                        let copy_name_wide = item
                            .copy_name
                            .as_deref()
                            .map(|name| to_wide(std::ffi::OsStr::new(name)));
                        let copy_name = copy_name_wide
                            .as_ref()
                            .map(|w| PCWSTR(w.as_ptr()))
                            .unwrap_or_else(PCWSTR::null);
                        let queue_result = match mode {
                            TransferMode::Copy => {
                                file_op.CopyItem(&src_item, &dst_item, copy_name, None)
                            }
                            TransferMode::Move => {
                                file_op.MoveItem(&src_item, &dst_item, copy_name, None)
                            }
                        };
                        match queue_result {
                            Ok(()) => {
                                queued += 1;
                                None
                            }
                            Err(e) => Some(("queue できない", e.code())),
                        }
                    }
                };
                if let Some((reason, code)) = failure {
                    log::warn!("転送元を{reason}ため飛ばす: {src:?} ({code:?})");
                    unresolved.push(src.clone());
                }
            }

            if queued > 0 {
                let op_result = file_op.PerformOperations();
                if cookie != 0 {
                    let _ = file_op.Unadvise(cookie);
                }
                failure = match op_result {
                    Err(e) => {
                        let code = e.code().0 as u32;
                        if win32_error_codes::is_cancelled(code) {
                            Some(AppError::OperationCancelled)
                        } else {
                            Some(AppError::Io(e.into()))
                        }
                    }
                    // PerformOperations はユーザーが OS のネイティブ競合ダイアログでキャンセル/中断
                    // しても成功コード（S_OK）を返し得る。GetAnyOperationsAborted で中断を検出し、
                    // 成功扱いで履歴へ Opaque を積んで古い Undo を塞がないよう
                    // OperationCancelled を返す（#578）。
                    //
                    // **ただし「中断」は「キャンセル」とは限らない**（#1904）。
                    // `GetAnyOperationsAborted()` は**利用者が何も止めていなくても**真になる。
                    // 実測（`transfer_outcome_probe`。日本語 Windows 11）:
                    //
                    // | 起きたこと | `PerformOperations` | 中断 | 項目の hr |
                    // | --- | --- | --- | --- |
                    // | 宛先が排他ロック（エラー UI 抑止） | `Ok` | **真** | `COPYENGINE_E_SHARING_VIOLATION_DEST` |
                    // | エラー UI で利用者が「スキップ」 | `Ok` | **真** | `COPYENGINE_S_USER_IGNORED` |
                    // | エラー UI で利用者が「キャンセル」 | `Err` | 真 | `COPYENGINE_E_USER_CANCELLED` |
                    // | 上書き確認で利用者が「キャンセル」 | **`Err`** | 真 | `COPYENGINE_E_USER_CANCELLED` |
                    //
                    // ここを一律 `OperationCancelled` にしていたため、**利用者が自分で
                    // 「スキップ」を選んだ転送まで「キャンセルされました」になっていた**
                    // （他の項目は運ばれているのに）。排他ロック 1 件でも同じ。
                    //
                    // 中断の扱いは下の [`abort_verdict`] が決める。**判定を関数へ出してある**
                    // のは、ここが #578 の保護（説明の付かない中断を成功にしない）と #1904 の
                    // 修正（説明の付く中断まで殺さない）の境目で、両側を単体で測れる形にして
                    // おきたいから。
                    Ok(()) => {
                        aborted_without_error = file_op
                            .GetAnyOperationsAborted()
                            .map(|b| b.as_bool())
                            .unwrap_or(false);
                        None
                    }
                };
            } else if cookie != 0 {
                let _ = file_op.Unadvise(cookie);
            }
        }
    }

    // 転送できた分は転送したうえで、**取りこぼしを名指しで返す**（#1720）。ここを `Ok` にすると
    // 呼び出し側は全件転送できたものとして扱い、利用者には「宛先に無い」だけが残る。
    //
    // 削除（`crud::run_delete`）は「まだ在るか」で報告対象を絞るが、転送では絞らない——削除は
    // 実体が消えていれば利用者の望んだ状態が既に成立しているのに対し、転送は**転送されていない
    // 時点で望んだ状態が成立していない**（src が消えていたとしても宛先には無い）。
    //
    // シェル自体の失敗（`PerformOperations`・キャンセル）を優先するのは、そちらのほうが
    // 起きたことを説明できるから（`crud::run_delete` が `shell_failure` を先に返すのと同じ）。
    //
    // 届かなかった項目（#1904）を 3 つの出どころから 1 本に束ねる。**出どころで意味が違う**:
    //
    // - `unresolved`: 運ぶつもりで**シェルへ渡せなかった**（異常名・実体が消えた・queue 失敗）
    // - `policy_skipped`: 無人モードのスキップで**意図して外した**
    // - sink の顛末: シェルが**転送しようとして**スキップ / 失敗した
    //
    // **畳むのは 1 回だけ**。`match_key` は 1 件ごとに `GetLongPathNameW` を呼ぶので、
    // 900 件スキップした転送で 2 度組むとそのぶん往復が増える。
    let (folded, folded_keys) = fold_verdicts_keyed(&verdicts.borrow());
    let sink_unfinished = unfinished_from_verdicts(&folded, &top_levels, &dest);
    // 置き場所は**シェルが実際に作った宛先**から導く（#2257。[`ShellPlacements`]）。
    let captured = captured.borrow();
    let placements = ShellPlacements::new(&dest, &captured);
    // ローカルは実パス系なので、名前も投入時トップレベルとの関係もパスから導ける
    // （[`attribute_to_top_level`]）。フラット id 系はこの経路を通らない。
    let mut unfinished: Vec<UnfinishedItem> = unresolved
        .iter()
        .map(|src| {
            attribute_to_top_level(
                &top_levels,
                &placements,
                src.clone(),
                UnfinishedKind::Failed {
                    // **理由を空にしない**。ここへ来る項目は「シェルで指せない名前」か
                    // 「解決 / queue に失敗した」かのどちらかで、どちらも説明できる。
                    detail: FailureDetail::Localized {
                        key: "transfer-report-detail-not-queued",
                        args: Vec::new(),
                    },
                },
            )
        })
        .chain(policy_skipped.into_iter().map(|src| {
            attribute_to_top_level(&top_levels, &placements, src, UnfinishedKind::Skipped)
        }))
        .collect();
    unfinished.extend(
        sink_unfinished
            .into_iter()
            .map(|item| attribute_to_top_level(&top_levels, &placements, item.src, item.kind)),
    );

    let failure = failure
        // **説明の付かない中断は従来どおりキャンセル扱い**（#578 の保護。[`abort_verdict`]）。
        .or_else(|| abort_verdict(aborted_without_error, &folded))
        .or_else(|| {
            (!unresolved.is_empty())
                .then(|| AppError::ItemsNotTransferred(display_names(&unresolved)))
        })
        // **シェルの中で失敗した項目も名指しで返す**（#1904）。`PerformOperations` は 1 件
        // 失敗しても `Ok` を返しうるので（実測）、ここを足さないと「成功」で終わって
        // 「宛先に無い」だけが残る。スキップは対象外——利用者が選んだとおりの結果なので、
        // 取りこぼし（`ItemsNotTransferred`）として報せてはいけない。
        .or_else(|| {
            let failed: Vec<PathBuf> = unfinished
                .iter()
                .filter(|u| matches!(u.kind, UnfinishedKind::Failed { .. }))
                .map(|u| u.src.clone())
                .collect();
            (!failed.is_empty()).then(|| AppError::ItemsNotTransferred(display_names(&failed)))
        });

    // 捕捉した実宛先と事前存在スナップショットを突き合わせて TransferDest を組み立てる。
    // **失敗しても実績は返す**（#1720）——転送済みの項目を捨てると履歴に何も載らず、直後の
    // Undo が一つ前の無関係な操作を取り消す。ただし失敗時の捕捉漏れは
    // [`Uncaptured::Drop`]＝「転送していない」として扱う（成功時の安全側の推定は、
    // 全項目が queue できたと分かっているからこそ成り立つ）。
    // 開いた出所フォルダーの後始末（PR#1909 の P2）。**move だけ**——copy では出所が残るのが
    // 正しい。**失敗しても通す**（運べた子のぶんだけ空になっていることがあり、そこを残すと
    // 「移動したのにコピーされただけ」の殻が積み上がる）。空でないフォルダーは残る。
    if mode == TransferMode::Move && !opened_sources.is_empty() {
        remove_emptied_sources(opened_sources);
    }

    // コピー後の検証の材料（#1387）。Post イベントで捕捉した、実際に書かれた全対（配下・
    // フォルダー込み。ファイルへの絞り込みは検証側）。一覧へ載りうるので、再試行の材料は
    // 未完了の行と同じ [`attribute_to_top_level`] で決める——`from_paths` で組むと配下の
    // ファイルの再試行が宛先の直下へ置き直す。
    // 要求されたときだけ組む——捕捉した全件の帰属計算（`owner_of` の線形走査・NAS での
    // `match_key`）を、検証しない転送（設定オフのコピー・すべての移動）に払わせない。
    let verify_pairs: Option<Vec<crate::domain::file_system::VerifyPair>> = collect_verify_pairs
        .then(|| {
            captured
                .iter()
                .map(|(src, placed)| {
                    let item = attribute_to_top_level(
                        &top_levels,
                        &placements,
                        src.clone(),
                        UnfinishedKind::Unknown,
                    );
                    let dest_name = placed
                        .file_name()
                        .unwrap_or(placed.as_os_str())
                        .to_string_lossy()
                        .into_owned();
                    crate::domain::file_system::VerifyPair {
                        src: item.src,
                        dest: placed.clone(),
                        name: item.name,
                        dest_name,
                        top_src: item.top_src,
                        rel_dir: item.rel_dir,
                    }
                })
                .collect()
        });

    let mut assumed: Vec<PathBuf> = Vec::new();
    let (dests, result) = match failure {
        Some(e) => (
            build_outcomes(intended, &captured, Uncaptured::Drop),
            Err(e),
        ),
        None => {
            // 成功時の推定から**届かなかったと名乗った項目**を外す（#2502）。キーは畳んだときのもの。
            let not_arrived = not_arrived_keys(&folded, &folded_keys);
            let (dests, assumed_srcs) = build_outcomes_keyed(
                intended,
                &captured,
                Uncaptured::AssumeTransferred(&not_arrived),
                match_key,
            );
            assumed = assumed_srcs;
            (dests, Ok(()))
        }
    };
    // 捕捉漏れで「運べた」と推定した項目は、書いた対が無いので検証できない。黙って抜けず
    // 「未検証」の行にする（#1387）。**`failure` を決めた後に足す**——失敗の判定は `Failed` だけを
    // 見るが、念のため混ぜない順にしている。
    if collect_verify_pairs {
        unfinished.extend(assumed.into_iter().map(|src| {
            attribute_to_top_level(&top_levels, &placements, src, UnfinishedKind::NotVerified)
        }));
    }
    (
        NativeCopyOutcome {
            dests,
            // シェル転送は階層を再現しない（器を作るのは OS）。日時の書き戻しはジョブ層が
            // 転送**前**に採った相対セグメント列から行う（#1854 の規約）。
            reproduced_dir_times: Vec::new(),
            unfinished,
            verify_pairs,
            server_copied: Vec::new(),
        },
        result,
    )
}

/// Post イベントの列を**項目ごとの最後の 1 件**へ畳む（#1904）。
///
/// **同じ項目に複数のイベントが来る。** `COPYENGINE_S_PENDING`（エラー UI が出ている最中）の
/// 後に本当の結末が続く——実測では `COPYENGINE_S_PENDING` → `COPYENGINE_E_USER_CANCELLED`
/// の順で 2 件届いた。最初のイベントで確定すると、保留のまま「スキップ」として一覧に載る。
///
/// 並びは**初出の順**を保つ。一覧の行順が転送の順と揃っていないと、どこで何が起きたのかを
/// 追えない。
///
/// 照合キーは [`match_key`]（長形・小文字）。`build_outcomes` と同じ規約で、短縮名↔長形や
/// ケース差を吸収する。
pub(super) fn fold_verdicts(
    raw: &[(PathBuf, PostItemVerdict, u32)],
) -> Vec<(PathBuf, PostItemVerdict, u32)> {
    fold_verdicts_keyed(raw).0
}

/// 畳んだ顛末 1 件 `(出所, 顛末, hr)`。
type FoldedVerdict = (PathBuf, PostItemVerdict, u32);

/// [`fold_verdicts`] の本体。畳んだ列と**同順・同数の照合キー**も返す——キー化は 1 件ごとに
/// `GetLongPathNameW` を呼ぶので、後段（[`not_arrived_keys`]）が組み直さずに使い回す（#2502）。
fn fold_verdicts_keyed(
    raw: &[(PathBuf, PostItemVerdict, u32)],
) -> (Vec<FoldedVerdict>, Vec<Vec<u16>>) {
    let mut order: Vec<(PathBuf, PostItemVerdict, u32)> = Vec::new();
    let mut keys: Vec<Vec<u16>> = Vec::new();
    let mut index: std::collections::HashMap<Vec<u16>, usize> = std::collections::HashMap::new();
    for (src, verdict, hr) in raw {
        let key = match_key(src);
        match index.get(&key) {
            // 後から来たイベントで**上書きする**（最後が本当の結末）。
            Some(&at) => order[at] = (src.clone(), *verdict, *hr),
            None => {
                index.insert(key.clone(), order.len());
                order.push((src.clone(), *verdict, *hr));
                keys.push(key);
            }
        }
    }
    (order, keys)
}

/// 届かなかった項目に、**投入時トップレベルとの関係**を付ける（#1904）。
///
/// ローカルは実パス系なので、包含から導ける——`C:\src\box` を運んで
/// `C:\src\box\inner\b.txt` が残ったなら `(top_src = C:\src\box, rel_dir = ["box","inner"])`。
/// 再試行はこの 2 つだけを見て着地点を決める（[`retry_sources`] はパスの算術をしない）。
///
/// **`rel_dir` の先頭は器が宛先で名乗る名前**（#2246。[`UnfinishedItem::rel_dir`] の規約）。
/// `box` を別名 `renamed` で運んだなら `["renamed","inner"]`——実名を積むと、再試行が
/// 別名で作った `宛先\renamed\` ではなく存在しない `宛先\box\` を作ってそこへ落ちる。
///
/// **ただしシェルが器を別名で作ったなら、その名前が勝つ**（#2257）。無人モードの「両方残す」で
/// 降りられない衝突（出所フォルダー×宛先ファイル、出所がジャンクション）は
/// `FOF_RENAMEONCOLLISION` が器ごと `box - コピー` として作る。要求した名前を積むと、再試行が
/// 宛先のファイルの下を掘ろうとして失敗するか、**利用者の既存の `宛先\box\` へ黙って混ざる**。
/// 実際の名前は `placements`（捕捉した実宛先）が知っている——[`ShellPlacements::placed_dir`]。
/// 捕捉が無い器（マージのために降りた・シェルへ渡す前に落ちた）は要求どおりの名前で宛先に
/// 在るので、従来の [`relative_dir_segments`] で足りる。
///
/// **いちばん深いトップレベル項目に付ける。** 入れ子の選択（`box` と `box\inner` を同時に
/// 運んだ）では両方が祖先になりうるが、浅いほうに付けると相対階層が深くなり、元の転送とは
/// 違う場所へ着地する。
///
/// どれにも属さない項目は自分自身をトップレベルとして扱う（宛先直下）。実際には起こらない
/// ——ここへ来る項目はすべて投入した列から降りてきたもの——が、推測で他人の配下へ入れるより
/// 自分の名前で宛先直下へ置くほうが被害が小さい。
///
/// [`retry_sources`]:
///     crate::presentation::windows::window_state::transfer_report_controller::retry_sources
fn attribute_to_top_level(
    top_levels: &TopLevels,
    placements: &ShellPlacements,
    src: PathBuf,
    kind: UnfinishedKind,
) -> UnfinishedItem {
    let Some(((top, dest_name), depth)) = top_levels.owner_of(&src) else {
        return UnfinishedItem::from_path(src, kind);
    };
    let rel_dir = placements
        .placed_dir(&src, depth)
        .unwrap_or_else(|| relative_dir_segments(&src, depth, dest_name.as_deref()));
    UnfinishedItem {
        name: src
            .file_name()
            .unwrap_or(src.as_os_str())
            .to_string_lossy()
            .into_owned(),
        top_src: top.clone(),
        rel_dir,
        src,
        kind,
        landed_name: None,
    }
}

/// 投入時のトップレベル項目の列（#1904）と、その照合キー。
///
/// **owner は表記でなく同一性で引く**（PR#2259 のレビュー）。シェルから届く行の `src` は
/// `SIGDN_FILESYSPATH`（長形・実際の大文字小文字）だが、投入時の項目は利用者が渡した表記の
/// まま（8.3 短縮名や大文字小文字違いがありうる）。文字どおりの包含だけで引くと owner が
/// 見つからず `from_path` へ落ち、`top_src` が投入した項目と食い違って**再試行が行を捨てる**。
/// [`build_outcomes`] がこの差を [`match_key`] で吸収しているのと同じ同一性に揃える。
struct TopLevels {
    items: Vec<NamedSrc>,
    /// `items` と同順の照合キー。表記がそろっていれば引かずに済むので、要るときまで作らない
    /// （1 件ごとに `GetLongPathNameW` を呼ぶ。#2042）。
    keys: std::cell::OnceCell<Vec<Vec<u16>>>,
}

impl TopLevels {
    fn new(items: Vec<NamedSrc>) -> Self {
        Self {
            items,
            keys: std::cell::OnceCell::new(),
        }
    }

    /// `src` の owner（**いちばん深い**トップレベル項目）と、`src` が owner の親から数えて
    /// 何段目か（owner 自身なら 1）。
    ///
    /// 段数で返すのは、`src` と owner の表記が違っても置き場所を `src` の末尾の名前から
    /// 組めるようにするため——名前はシェルが報告した長形・実際の綴りのまま残る。
    ///
    /// **文字どおりに一致した候補があっても、それより深い項目はキーで比べる**（PR#2259 の
    /// レビュー）。入れ子の選択で `C:\src\box` と `C:\SRC\BOX\inner` を投入し、行が
    /// `C:\src\box\inner\b.txt` で届くと、文字どおりには浅い `box` しか一致しない。そこで
    /// 止めると owner が `box` になり、再試行は `dest\inner\` でなく `dest\box\inner\` へ
    /// 落ちる。より深い項目が 1 つも無ければ（単独の選択はすべてこれ）キーは作らない。
    fn owner_of(&self, src: &Path) -> Option<(&NamedSrc, usize)> {
        // 表記がそろっていれば文字どおりの包含で足りる（システムコール無し）。
        let literal = self
            .items
            .iter()
            .filter(|(top, _)| src.starts_with(top))
            .max_by_key(|(top, _)| top.components().count());
        let literal_depth = literal.map_or(0, |(top, _)| top.components().count());
        let deeper_unmatched = self
            .items
            .iter()
            .any(|(top, _)| top.components().count() > literal_depth);
        let literal = literal.and_then(|top| {
            let below = src.strip_prefix(&top.0).ok()?.components().count();
            Some((top, below + 1))
        });
        if !deeper_unmatched {
            return literal;
        }
        self.owner_by_key(src).or(literal)
    }

    /// [`Self::owner_of`] の表記違いを吸収する側。文字どおりに一致する項目もキーで一致する
    /// （同じ長形へ揃う）ので、ここだけで「いちばん深い」が決まる。
    fn owner_by_key(&self, src: &Path) -> Option<(&NamedSrc, usize)> {
        const SEP: u16 = b'\\' as u16;
        let keys = self
            .keys
            .get_or_init(|| self.items.iter().map(|(top, _)| match_key(top)).collect());
        let src_key = match_key(src);
        self.items
            .iter()
            .zip(keys)
            .filter_map(|(top, key)| {
                let rest = src_key.strip_prefix(key.as_slice())?;
                // `box` が `box2\a.txt` を拾わないよう、区切りの位置でだけ一致とみなす。
                if rest.first().is_some_and(|&c| c != SEP) {
                    return None;
                }
                let below = rest.split(|&c| c == SEP).filter(|s| !s.is_empty()).count();
                Some((top, key.len(), below + 1))
            })
            .max_by_key(|(_, len, _)| *len)
            .map(|(top, _, depth)| (top, depth))
    }
}

/// `src` の末尾 `depth` 段の名前（owner の名前から `src` 自身の名前まで）。
fn tail_names(src: &Path, depth: usize) -> Vec<String> {
    let mut names: Vec<String> = src
        .components()
        .rev()
        .take(depth)
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    names.reverse();
    names
}

/// `src` が転送先で作られるはずのパスを、投入時トップレベル項目から組み立てる（#1348）。
///
/// # なぜ組む必要があるのか
///
/// `IFileOperationProgressSink` の Post イベントは常に**転送元**（`src`）しか運ばない
/// （実測。[`hresult_detail`] の呼び出し元と同じ顛末バッファを見ている）。ところが
/// `COPYENGINE_E_SHARING_VIOLATION_DEST` / `COPYENGINE_E_ACCESS_DENIED_DEST` が握っている
/// ロックは**宛先**側にあるため、`src` を Restart Manager へ照会しても何も引っかからない。
/// 宛先はシェルへ渡す前に決まっている情報（投入時トップレベル項目とその宛先フォルダー）から
/// 機械的に再構成できるので、ここで組む。
///
/// [`TopLevels::owner_of`] と同じ同一性判定（表記違いを [`match_key`] で吸収）で owner を
/// 引き当て、宛先直下での名前（owner が指定名（`copy_name`。[`intended_dest`] と同じ規則）を
/// 持っていればそれ、無ければ `src` 側（シェルが通知した長形）の**実名**）を `dest_dir` の下へ足し、owner から
/// `src` までの中間セグメントをそのまま積む。
///
/// `src` がどの投入時トップレベル項目にも属さなければ [`None`]（本来起こらないが、起きたときに
/// 他人の配下を推測で指すよりは何も照会しない側を選ぶ）。
fn expected_dest(top_levels: &TopLevels, dest_dir: &Path, src: &Path) -> Option<PathBuf> {
    let (top, depth) = top_levels.owner_of(src)?;
    let mut names = tail_names(src, depth).into_iter();
    // owner の名前は `src` 側（シェルが通知した長形の実名）から取る。`top.0` は選択時の表記の
    // ままで、8.3 短縮名（`LONGFI~1.TXT`）や大文字小文字違いがありうる——そこから組むと
    // シェルが実際に扱う宛先とは別のパスを照会する（PR#2286 のレビュー指摘 P2）。
    let real_top_name = names.next()?;
    let top_name = top.1.clone().unwrap_or(real_top_name);
    let mut dest = dest_dir.join(top_name);
    for seg in names {
        dest = dest.join(seg);
    }
    Some(dest)
}

/// owner の**親から見た** `src` の置き場所（`src` 自身の名前は含まない）。`depth` は
/// [`TopLevels::owner_of`] の段数。
///
/// owner 自身（`depth == 1`）なら空。`top = C:\src\box`・`src = C:\src\box\inner\b.txt` なら
/// `["box", "inner"]`——`box` が入るのは、宛先に作られるのが `dest\box\…` だから。
/// 同じ理由で、`top` を別名（`dest_name`）で運んだなら先頭はその名前になる
/// （宛先に作られるのは `dest\<別名>\…`。#2246）。
fn relative_dir_segments(src: &Path, depth: usize, dest_name: Option<&str>) -> Vec<String> {
    let mut segments = tail_names(src, depth);
    // 末尾はその項目自身の名前なので落とす（残すと自分の名前のフォルダーの中へ入る）。
    segments.pop();
    // 先頭は `top` 自身の実名。器が宛先で別の名前を名乗っているならそちらへ差し替える。
    if let (Some(head), Some(name)) = (segments.first_mut(), dest_name) {
        *head = name.to_string();
    }
    segments
}

/// シェルが**実際に作った**宛先の索引（#2257）。捕捉（`captured`）の `(出所, 実宛先)` を
/// 出所で引けるようにしたもの。
///
/// 捕捉にはトップレベルだけでなく**配下のイベントも混ざる**（実測）。そのおかげで、トップ
/// レベルの器に限らず、途中の段でシェルが別名を付けた器（マージした `box` の中の、ジャンクション
/// の `sub` が `sub - コピー` になった等）も同じ 1 本で拾える。
struct ShellPlacements<'a> {
    /// 転送の宛先フォルダー。実宛先をここからの相対セグメントへ直す。
    dest: &'a Path,
    /// 出所 → 実宛先。同じ出所が複数あるのは入れ子の選択（`box` と `box\inner` を同時に
    /// 運ぶと `inner` が `宛先\box\inner` と `宛先\inner` の 2 か所へ写る）。
    by_src: std::collections::HashMap<&'a Path, Vec<&'a Path>>,
    /// `dest` の照合キー（[`match_key`]）。表記がそろっていれば引かずに済むので、要る
    /// ときまで作らない（1 回ごとに `GetLongPathNameW` を呼ぶ。#2042）。
    dest_key: std::cell::OnceCell<Vec<u16>>,
}

impl<'a> ShellPlacements<'a> {
    fn new(dest: &'a Path, captured: &'a [(PathBuf, PathBuf)]) -> Self {
        let mut by_src: std::collections::HashMap<&Path, Vec<&Path>> =
            std::collections::HashMap::new();
        for (src, placed) in captured {
            by_src
                .entry(src.as_path())
                .or_default()
                .push(placed.as_path());
        }
        Self {
            dest,
            by_src,
            dest_key: std::cell::OnceCell::new(),
        }
    }

    /// 実宛先 `placed` が宛先フォルダーから `depth` 段下にあるなら、その `depth` 段の名前。
    ///
    /// **宛先フォルダーとの一致は [`match_key`] で見る。** シェルは長形・実際の大文字小文字で
    /// 報告するが、`dest` は利用者が渡した表記のまま（8.3 短縮名や大文字小文字違いがありうる。
    /// `match_key` の doc）。表記どおりの `strip_prefix` では外れて要求名へ倒れ、直したはずの
    /// 「既存の `宛先\box\` へ混ざる」が黙って戻る（PR のセルフレビュー）。名前そのものは
    /// `placed` の末尾から採るので、シェルが名乗った綴りのまま残る。
    fn segments_below_dest(&self, placed: &Path, depth: usize) -> Option<Vec<String>> {
        let mut segments: Vec<String> = placed
            .components()
            .rev()
            .take(depth)
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if segments.len() != depth {
            return None;
        }
        segments.reverse();
        let parent = placed.ancestors().nth(depth)?;
        let same = parent == self.dest
            || match_key(parent) == *self.dest_key.get_or_init(|| match_key(self.dest));
        same.then_some(segments)
    }

    /// `top` を器として運んだ `src` の置き場所を、**`src` のいちばん深い捕捉済み祖先**の
    /// 実宛先から組む（`src` 自身の名前は含まない。[`relative_dir_segments`] と同じ形）。
    ///
    /// `top` の外（`top` より浅い祖先）は見ない——置き場所は `top` を起点に組むのが
    /// [`UnfinishedItem::rel_dir`] の規約で、浅い祖先の写しは別の器の中の話。
    ///
    /// **深さの合わない写しは採らない。** 改名は名前を変えるだけで段数を変えないので、正しい
    /// 写しの実宛先は `top` の親から見た出所と同じ段数を持つ。入れ子の選択で `宛先\box\inner`
    /// と `宛先\inner` が並んだとき、`top = box\inner` の行が採るのは段数 1 の後者だけ。
    ///
    /// 捕捉した実宛先が宛先フォルダーの下に無いときも採らない（表記の違いは
    /// [`Self::segments_below_dest`] が吸収する）。どちらも `None` を返し、呼び出し側は
    /// 要求どおりの名前へ倒す。
    ///
    /// `depth` は [`TopLevels::owner_of`] の段数。祖先は `src` 側の表記のまま辿る——捕捉の
    /// 出所もシェルが報告した表記なので、シェルから届いた行とは文字どおりに一致する。
    /// 表記が揃わないのは実行前に外した行（`unresolved` / 方針どおりのスキップ）だけで、
    /// その祖先は降りたために**シェルへ渡していない**フォルダーなので、もともと捕捉に無い。
    fn placed_dir(&self, src: &Path, depth: usize) -> Option<Vec<String>> {
        let rel = tail_names(src, depth);
        if rel.len() != depth {
            return None;
        }
        // 祖先を深いほうから owner まで辿る。`src` 自身は置き場所に関わらないので飛ばす。
        for (depth_from_src, ancestor) in src.ancestors().enumerate().take(depth).skip(1) {
            let depth = depth - depth_from_src;
            let Some(placed) = self.by_src.get(ancestor).and_then(|placed| {
                placed
                    .iter()
                    .rev()
                    .find_map(|p| self.segments_below_dest(p, depth))
            }) else {
                continue;
            };
            let mut segments = placed;
            // 祖先より下は出所の名前のまま（そこはシェルが改名していない——改名していれば
            // もっと深い祖先の写しが先に見つかる）。末尾は `src` 自身の名前なので落とす。
            segments.extend(rel[depth..rel.len() - 1].iter().cloned());
            return Some(segments);
        }
        None
    }
}

/// 使用中コードの失敗で保持者を名指しできたときの i18n キー（#1348）。
///
/// テスト側もこの定数越しに比較する——`assert_eq!` の期待値に生のキー文字列を直書きすると
/// i18n の走査ガード（`i18n_key_expectation_test`）に引っかかる（`fl!` はローダー未初期化の
/// ときだけキーを返すため、期待値も生成側と同じソースから取る規約）。
pub(crate) const TRANSFER_REPORT_DETAIL_IN_USE_KEY: &str = "transfer-report-detail-in-use";

/// 1 回の転送で Restart Manager へ照会するパスの上限（#1348）。
///
/// [`restart_manager::holders_for_failures`] の上限と同じ考え方——一括転送は数百件になり
/// 得るが、利用者へ見せられるのは一言に収まる数件で、照会自体はプロセス列挙を伴う相応に
/// 重い呼び出し。ここでは 1 項目につき最大 2 パス（src と想定宛先）照会しうるので、上限は
/// パスの延べ本数（項目数ではない）で数える。
const MAX_LOCK_QUERIES: usize = 10;

/// 畳んだ顛末から、届かなかった項目の列を組む（#1904 / #1348）。
///
/// **[`PostItemVerdict::Transferred`] はここで落とす。** sink は運べた項目も顛末バッファへ
/// 入れる——入れないと `COPYENGINE_S_PENDING`（確認 UI の表示中）が最後のイベントとして
/// 残り、**運べた項目が理由「不明」で一覧に並ぶ**（PR#1915 の実機検証で発覚）。
/// 除外は「最後のイベントで確定させた後」でなければ意味を持たない。
///
/// # 使用中コードは Restart Manager で保持者を名指しする（#1348）
///
/// `hr` が [`restart_manager::is_in_use_code`] に当たる失敗だけ、以下の順で照会先を選ぶ:
///
/// - `COPYENGINE_E_*_DEST`（宛先が排他ロック / アクセス拒否）: [`expected_dest`] で組んだ
///   想定宛先**だけ**。Post イベントは `src` しか運ばないが、握られているのは宛先側。
/// - `COPYENGINE_E_*_SRC`（転送元が排他ロック / アクセス拒否）: `src` だけ。
/// - それ以外（Win32 生コード 32/33/5 とその HRESULT 形）: どちらが握っているか分からない
///   ので `src` → 想定宛先の順に照会し、最初に保持者が取れたほうを採る。
///
/// 保持者が 1 件も取れなければ（照会失敗・対応コードでない・owner を特定できない・誰も
/// 掴んでいない）従来どおり [`FailureDetail::Raw`]（生の HRESULT 文言）へ落ちる。
fn unfinished_from_verdicts(
    folded: &[(PathBuf, PostItemVerdict, u32)],
    top_levels: &TopLevels,
    dest_dir: &Path,
) -> Vec<UnfinishedItem> {
    use crate::infrastructure::local_filesystem::win32_error_codes::{
        COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
        COPYENGINE_E_SHARING_VIOLATION_DEST, COPYENGINE_E_SHARING_VIOLATION_SRC,
    };

    let mut queries_left = MAX_LOCK_QUERIES;
    folded
        .iter()
        .filter_map(|(src, verdict, hr)| {
            let kind = match verdict {
                PostItemVerdict::Transferred => return None,
                PostItemVerdict::Skipped => UnfinishedKind::Skipped,
                PostItemVerdict::Failed => {
                    let holders = if restart_manager::is_in_use_code(*hr) {
                        let dest_only = *hr == COPYENGINE_E_SHARING_VIOLATION_DEST
                            || *hr == COPYENGINE_E_ACCESS_DENIED_DEST;
                        let src_only = *hr == COPYENGINE_E_SHARING_VIOLATION_SRC
                            || *hr == COPYENGINE_E_ACCESS_DENIED_SRC;
                        let mut candidates: Vec<PathBuf> = Vec::new();
                        if !dest_only {
                            candidates.push(src.clone());
                        }
                        if dest_only || !src_only {
                            candidates.extend(expected_dest(top_levels, dest_dir, src));
                        }
                        query_lock_holders(&mut queries_left, &candidates)
                    } else {
                        Vec::new()
                    };
                    let detail = if holders.is_empty() {
                        // OS が名乗った文言はそのまま出す（訳せない）。
                        FailureDetail::Raw(hresult_detail(*hr))
                    } else {
                        FailureDetail::Localized {
                            key: TRANSFER_REPORT_DETAIL_IN_USE_KEY,
                            args: vec![
                                ("reason", hresult_detail(*hr).into()),
                                (
                                    "apps",
                                    crate::domain::file_system::format_lock_holders(&holders)
                                        .into(),
                                ),
                            ],
                        }
                    };
                    UnfinishedKind::Failed { detail }
                }
                // 保留のまま結末が来なかった項目。**「運べた」へ倒さない**——
                // 在ること≠届くこと（#1659 と同じ規約）。
                PostItemVerdict::Pending => UnfinishedKind::Unknown,
            };
            Some(UnfinishedItem::from_path(src.clone(), kind))
        })
        .collect()
}

/// `candidates` を順に Restart Manager へ照会し、最初に保持者が取れたものを返す。
///
/// `queries_left` は呼び出し元が持つ残り照会回数（[`MAX_LOCK_QUERIES`]）で、1 パス照会する
/// たびに減らす。尽きたら以降は照会せず空を返す——複数の失敗項目にまたがる上限なので、
/// 呼び出し元が同じカウンタを使い回す。
fn query_lock_holders(
    queries_left: &mut usize,
    candidates: &[PathBuf],
) -> Vec<crate::domain::file_system::LockHolder> {
    for path in candidates {
        if *queries_left == 0 {
            break;
        }
        *queries_left -= 1;
        let holders = restart_manager::locking_processes(path);
        if !holders.is_empty() {
            return holders;
        }
    }
    Vec::new()
}

/// `PerformOperations` が成功したのに中断の印だけが立っていたとき、それをどう報告するか
/// （#578 / #1904）。
///
/// # 2 つの要求がぶつかる場所
///
/// - #578: **説明の付かない中断を成功にしてはいけない**。成功扱いで履歴へ積むと、直後の
///   取り消しが一つ前の無関係な操作を取り消す。
/// - #1904: **説明の付く中断まで失敗にしてはいけない**。項目が 1 件スキップ / 失敗しただけでも
///   中断の印は立つので、一律キャンセル扱いにすると**利用者が自分で「スキップ」を選んだ転送
///   まで「キャンセルされました」になる**（実測）。
///
/// そこで「中断を説明できる顛末が項目側に在るか」で分ける:
///
/// 1. 項目に `COPYENGINE_E_USER_CANCELLED` が届いている → **利用者のキャンセル**（最も強い証拠）
/// 2. 顛末が 1 件も無い → **誰も中断を説明していない**。#578 の保護をそのまま残す
/// 3. スキップ / 失敗が在る → それが中断の理由。ここでは `None` を返し、失敗のぶんは
///    呼び出し側が `ItemsNotTransferred` で名指しし、スキップのぶんは成功のまま一覧へ載せる
///
/// # 2 を残すのはなぜか
///
/// 実測できた 2 つのキャンセル経路（エラー UI・上書き確認）は**どちらも
/// `PerformOperations` が `Err` を返す**ので、本来この関数は通らない。それでも
/// 「顛末が空なら中断＝キャンセル」を残すのは、#578 が「S_OK でも中断しうる」と書いている
/// 以上、こちらが測れていない経路が在ると考えるべきだから——**測っていないものを
/// 「起きない」とは言わない**。安全側は「成功と言い切らない」ほう。
fn abort_verdict(
    aborted_without_error: bool,
    folded: &[(PathBuf, PostItemVerdict, u32)],
) -> Option<AppError> {
    if !aborted_without_error {
        return None;
    }
    let cancelled = folded.iter().any(|(_, verdict, hr)| {
        *verdict == PostItemVerdict::Failed && win32_error_codes::is_cancelled(*hr)
    });
    let explained = folded.iter().any(|(_, verdict, _)| {
        matches!(verdict, PostItemVerdict::Skipped | PostItemVerdict::Failed)
    });
    (cancelled || !explained).then_some(AppError::OperationCancelled)
}

/// 失敗の HRESULT を利用者に見せられる短い綴りへ落とす（#1904）。
///
/// OS が文言を持つコードはそれを使う。`COPYENGINE_E_*` のように文言を持たないものは
/// **生の HRESULT を隠さず出す**——「原因不明」とだけ書くより、検索できる値が残るほうがよい
/// （#1673 で生 HRESULT がそのままモーダルに出た件とは向きが違う。あちらは Win32 コードの
/// 取り出しを誤って**説明できたはずの原因**を捨てていた）。
fn hresult_detail(hr: u32) -> String {
    let message = windows::core::Error::from_hresult(windows::core::HRESULT(hr as i32))
        .message()
        .trim()
        .to_string();
    if message.is_empty() {
        format!("0x{hr:08X}")
    } else {
        message
    }
}

/// `intended`（実行前スナップショット）と `captured`（全 Post イベントの src・実宛先）から
/// トップレベル項目ごとの `TransferDest` を組む。
///
/// 照合は `match_key`（長形・小文字）で行い、短縮名↔長形やケース差を吸収する。配下項目は
/// どの intended の `src_key` とも一致しないため自然に除外される。上書き判定 = 事前存在あり
/// かつ 実宛先が想定宛先と一致（自動リネーム時は別パスのため上書きではない）。`captured` の
/// キー化以外は純粋ロジック。
///
/// 捕捉漏れの扱いは呼び出し側が決める（[`Uncaptured`]）。
///
/// 索引を 1 回組んでから引く（#2042）——[`build_outcomes_keyed`] を見よ。
fn build_outcomes(
    intended: Vec<IntendedItem>,
    captured: &[(PathBuf, PathBuf)],
    uncaptured: Uncaptured<'_>,
) -> Vec<TransferDest> {
    build_outcomes_keyed(intended, captured, uncaptured, match_key).0
}

/// [`build_outcomes`] の本体。`key` を引数に取るのは、索引化が効いていることを
/// キー化の呼び出し回数で数えるテストのため（#2042）。
fn build_outcomes_keyed(
    intended: Vec<IntendedItem>,
    captured: &[(PathBuf, PathBuf)],
    uncaptured: Uncaptured<'_>,
    key: impl Fn(&Path) -> Vec<u16>,
) -> (Vec<TransferDest>, Vec<PathBuf>) {
    let index = index_by_key(captured.iter().map(|(s, d)| (s.as_path(), d)), &key);
    // 捕捉漏れを「運べた」と推定した項目の出所。推定の規則はこの 1 か所だけ——呼び出し側が
    // 同じ判定を写さず、ここから受け取る（#1387。検証できない項目を「未検証」で報せる材料）。
    let mut assumed: Vec<PathBuf> = Vec::new();
    let dests = intended
        .into_iter()
        .filter_map(|item| match index.get(&item.src_key) {
            Some(actual_dest) => {
                let overwrote = item.pre_existed && key(actual_dest) == item.dest_key;
                Some(TransferDest {
                    src: item.src,
                    dest: (*actual_dest).clone(),
                    overwrote,
                })
            }
            None => match uncaptured {
                Uncaptured::AssumeTransferred(not_arrived)
                    if !not_arrived.contains(&item.src_key) =>
                {
                    assumed.push(item.src.clone());
                    Some(TransferDest {
                        src: item.src,
                        dest: item.intended_dest,
                        overwrote: true,
                    })
                }
                Uncaptured::AssumeTransferred(_) | Uncaptured::Drop => None,
            },
        })
        .collect();
    (dests, assumed)
}

/// 畳んだ顛末のうち、**最後のイベントが「運べた」でない**項目のキー（#2502）。
///
/// スキップ（エラー UI の［スキップ］・`FOFX_KEEPNEWERFILE`）は成功で返るので、成功時の推定
/// （[`Uncaptured::AssumeTransferred`]）の対象になる。そこから外すための材料。保留のまま結末が
/// 来なかった項目（`Pending`）も外す——在ること≠届くこと（[`unfinished_from_verdicts`] と同じ規約）。
///
/// `keys` は `folded` と同順・同数の照合キー（[`fold_verdicts_keyed`]）。ここでキー化し直さない
/// ——900 件スキップした転送で `GetLongPathNameW` の往復が倍になる。
fn not_arrived_keys(
    folded: &[(PathBuf, PostItemVerdict, u32)],
    keys: &[Vec<u16>],
) -> std::collections::HashSet<Vec<u16>> {
    folded
        .iter()
        .zip(keys)
        .filter(|((_, verdict, _), _)| *verdict != PostItemVerdict::Transferred)
        .map(|(_, key)| key.clone())
        .collect()
}

/// 捕捉できなかったトップレベル項目をどう扱うか（#560 / #1720）。
///
/// 転送そのものは成功したのに Post イベントを取り逃がすことがある（`ProgressSink` は
/// シェルからの通知に依存する）。**成功したと分かっているとき**は取りこぼしを「転送された」側に
/// 倒し、上書き扱い＝非可逆にして安全側へ寄せる。一方**失敗したとき**は「転送されていない」ほうが
/// 実態に近い——`queue` できなかった項目がそのまま捕捉漏れとして現れるので、転送された扱いに
/// すると存在しない宛先を Undo の対象に載せることになる。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Uncaptured<'a> {
    /// 転送されたものとして扱う（実宛先は想定宛先・上書き扱い）。成功時。
    ///
    /// **推定するのは何も名乗らなかった項目だけ**（#2502）。持っているキー（[`not_arrived_keys`]）
    /// の項目はシェルが「届かなかった」と名乗っているので落とす。スキップは成功で返るため、
    /// ここで推定に巻き込むと、移動の Undo / Redo で［スキップ］した項目が「運べた」として
    /// 実績に載り、記録ごと向こう側のスタックへ移って次の操作で破棄された。
    AssumeTransferred(&'a std::collections::HashSet<Vec<u16>>),
    /// 実績から落とす。失敗時。
    ///
    /// キャンセルはここへ来る**最悪の形**（#2038）——未転送の (n−k) 件は索引に無く、旧実装の
    /// `find` では 1 件ごとに captured k 件を**全部**走査した。6000 件中 329 件で止めた転送で、
    /// 転送は即止まったのに完了通知が 552 秒後（`match_key` の syscall 約 190 万回）。
    Drop,
}

/// 複製に渡すシェルのフラグ——**owner ウィンドウを持たない呼び出しだけ `FOF_SILENT`**（#1922）。
///
/// owner がある＝アプリの窓から出た複製では `FOF_SILENT` を付けない（#1021 の設計判断。
/// [`duplicate_item`] の doc を見よ）。付けないままだと、owner を持たないヘッドレス呼び出し
/// ——実シェルまで通す複製のテスト——でもシェルの進捗集約（class `OperationStatusWindow`）が
/// 作られ、**テストプロセス自身が「N 件の実行中のアクション」を表示する**（実測: 複製の
/// テストを 5 回回すと 5 個）。
///
/// 判定が `owner: Option<isize>` の `is_none()` ではなく **HWND が null か**なのは、
/// 直下の `SetOwnerWindow` の出し分けと同じ材料を使うため。`Some(0)` で来る呼び出しも
/// 「owner が無い」であり、2 つの判定が食い違う形にしない。
fn duplicate_flags(owner_hwnd: HWND) -> FILEOPERATION_FLAGS {
    if owner_hwnd.0.is_null() {
        FOF_ALLOWUNDO | FOF_SILENT
    } else {
        FOF_ALLOWUNDO
    }
}

/// 単一項目を同じ親フォルダーへ別名でコピーする（複製）。
///
/// copy/move と違い、**owner を持つ呼び出しでは `FOF_SILENT` を付けない**（#1021。判定は
/// [`duplicate_flags`]）。この関数が `Advise` する [`ProgressSink`] は**中止の旗だけを見る**
/// （進捗コールバック無し）ので、シェルからの通知はここで止まり、上の `DuplicateJob` へ
/// バイト進捗が届くことはない。自前の進捗ダイアログを出す材料は `DuplicateJob` が項目ごとに
/// 出す件数の進捗だけで、1 件の複製では表示条件（`processed_items > 0`）に届かず生成されない
/// （`docs/dev/specs/ui/dialogs/progress.md`）。だからここでシェル進捗まで消すと、大きな
/// ファイルの複製中に進捗表示が無くなる。owner を持たない呼び出し（テスト）だけは抑止する
/// ——そちらに見せる相手は居ない（#1922）。
///
/// # 中止はシェルの窓とアプリの「中止」の 2 口、合流点は `PerformOperations` の中断（#2066）
///
/// `cancellation_token` は `DuplicateJob` が `JobContext` の旗をそのまま渡す。旗が立つと sink の
/// 各コールバック（[`ProgressSink::check_cancel`]）が `ERROR_CANCELLED` を返し、シェルが操作を
/// 中断する。以前は sink を `Advise` していなかったので、ジョブ一覧の「ジョブを中止」は
/// **項目の間でしか効かず**、利用者が選ぶのは大抵 1 件なので 2 GB のファイルも 20000 件の
/// フォルダーも完走した（#2020 の実機検証）。シェルの窓の「キャンセル」はそれ以前から
/// 効いていて、どちらも `PerformOperations` の結末に集まる。
///
/// 結末の読み方は [`transfer_items`] と同じ 2 段。`Err` はコードで
/// [`win32_error_codes::is_cancelled`]、`Ok` でも `GetAnyOperationsAborted()` が真なら
/// **成功とは言わない**（#578）。1 件の操作なので、#1904 が転送で分けた「スキップで説明の付く
/// 中断」は起きない。
///
/// # 戻り値の `.0`——**一時名**で自分の生成物だけを返す（PR#2067 レビュー P1）
///
/// フォルダーの複製を途中で止めると、シェルは運び終えた子を消さない（実測: 20000 件中 89 件が
/// 残った。ファイル 1 件なら部分ファイルは消される）。残った宛先を実績に載せないと、履歴が
/// 積まれず次の `Z` が 1 つ前の無関係な操作を取り消す。ただし**他人の項目を返してはならない**
/// （Undo がそれをごみ箱へ送る）。シェルは中止したトップレベルの `PostCopyItem` を成功として
/// 通知しないので、捕捉で宛先の実体を引くこともできない。
///
/// そこで**この呼び出しに固有の一時名**（[`duplicate_temp_name`]）でコピーさせ、成功したら
/// 置換なしの `MoveFileExW`（[`rename_no_replace`]）で本来の名前へ改名する。一時名の下に在る
/// ものは何であれこの操作が作ったものなので、中止・失敗で残った部分生成物は所有権を問わずに
/// 返せる（[`settle_partial`]。本来の名前が空いていればそこへ寄せ、空いていなければ一時名の
/// まま返す）。「呼ぶ前後で宛先が在るか」を比べる形は採らない——名前入力ダイアログは既存名を
/// 弾かないので、利用者が既存名を打ってシェルの上書き確認で「置き換える」を選ぶと前から在った
/// 項目を生成物として記録し、他プロセスが同じ名前を同時に作る窓でも他人の物を掴む。
///
/// **呼ぶ前から宛先が在れば [`AppError::AlreadyExists`] で返し、シェルを呼ばない。** 複製は
/// 一意名を解決してから呼ぶ操作で、上書きは契約に無い（S3 / WebDAV / Graph の複製も既存名を
/// 拒む）。この検査と一時名の間に他プロセスが本来の名前を取っても、コピーは一時名へ着地して
/// 改名だけが `AlreadyExists` で失敗し、完成した複製は一時名のまま `.0` で返る（利用者が名前を
/// 直せる。上書きは起きない）。
///
/// 費用: シェルの進行状況窓には一時名（`名前.nfdup-…`）が出る。
///
/// [`ProgressSink::check_cancel`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink
pub fn duplicate_item(
    src: &Path,
    new_name: &str,
    owner: Option<isize>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (Option<PathBuf>, Result<(), AppError>) {
    if let Err(e) = validation::validate_new_file_name(new_name) {
        return (None, Err(e));
    }
    let src = crate::domain::virtual_path::normalize_path_buf(src);
    // 複製も [`transfer_items`] と同じシェル解決を通るので、末尾ピリオド / スペースの名前を
    // 渡すと**隣の項目を複製する**（実測 2026-08-16: `dot.` の複製が `Ok` を返し、できた
    // ファイルの中身は隣の `dot` のものだった。エラーにならないぶん転送より気付けない）。
    // 名前の形で分かるのでシェルへ渡す前に返す（#1720）。
    if win32_path::has_shell_unaddressable_component(&src) {
        return (
            None,
            Err(AppError::ItemsNotTransferred(display_names(
                std::slice::from_ref(&src),
            ))),
        );
    }
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation =
        match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
            Ok(f) => f,
            Err(e) => return (None, Err(AppError::Io(e.into()))),
        };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        if let Err(e) = file_op.SetOperationFlags(duplicate_flags(owner_hwnd)) {
            return (None, Err(AppError::Io(e.into())));
        }

        // 中止の旗だけを見る sink（#2066）。進捗コールバックを渡さないので、シェルの通知は
        // ここで止まり、自前の進捗ダイアログの生成条件（進捗通知）には触れない。
        // `Advise` の失敗（cookie 0）は無視する——旗が届かないだけで複製そのものは成立する。
        let cancel_ptr = cancellation_token.map(|t| t as *const _);
        let sink: IFileOperationProgressSink = ProgressSink::new(cancel_ptr, None).into();
        let cookie = file_op.Advise(&sink).unwrap_or(0);

        let src_wide = to_wide(src.as_os_str());
        let src_item: IShellItem =
            match SHCreateItemFromParsingName(PCWSTR(src_wide.as_ptr()), None) {
                Ok(item) => item,
                Err(e) => return (None, Err(AppError::Io(e.into()))),
            };

        let Some(parent_path) = src.parent() else {
            return (
                None,
                Err(AppError::InvalidPath(
                    "Source has no parent".to_string().into(),
                )),
            );
        };
        let parent_wide = to_wide(parent_path.as_os_str());
        let parent_item: IShellItem =
            match SHCreateItemFromParsingName(PCWSTR(parent_wide.as_ptr()), None) {
                Ok(item) => item,
                Err(e) => return (None, Err(AppError::Io(e.into()))),
            };
        // 複製は上書きしない（doc の節）。在るなら他 FS と同じ `AlreadyExists` で、シェルは呼ばない。
        let dest = parent_path.join(new_name);
        if dest.exists() {
            return (None, Err(AppError::AlreadyExists(new_name.to_string())));
        }
        // シェルには一時名で作らせ、成功後に本来の名前へ改名する（doc の節）。
        let temp_name = duplicate_temp_name(new_name);
        let temp_path = parent_path.join(&temp_name);
        let temp_name_wide: Vec<u16> = temp_name.encode_utf16().chain(std::iter::once(0)).collect();

        // queue の失敗を捨てない（#1720）。捨てると空の `PerformOperations()` が返す
        // `E_UNEXPECTED`＝「致命的なエラーです。」だけが出て、理由が利用者に伝わらない。
        if let Err(e) = file_op.CopyItem(
            &src_item,
            &parent_item,
            PCWSTR(temp_name_wide.as_ptr()),
            None,
        ) {
            return (None, Err(AppError::Io(e.into())));
        }
        let op_res = file_op.PerformOperations();
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
        let failure = match op_res {
            Err(e) => {
                let code = e.code().0 as u32;
                if win32_error_codes::is_cancelled(code) {
                    Some(AppError::OperationCancelled)
                } else {
                    Some(AppError::Io(e.into()))
                }
            }
            // `S_OK` でも中断の印が立っていれば成功と言わない（#578。読み方は doc）。
            Ok(()) => file_op
                .GetAnyOperationsAborted()
                .map(|b| b.as_bool())
                .unwrap_or(false)
                .then_some(AppError::OperationCancelled),
        };
        match failure {
            Some(e) => (settle_partial(&temp_path, &dest), Err(e)),
            None => match finish_duplicate_rename(&temp_path, &dest, owner_hwnd) {
                Ok(()) => (Some(dest), Ok(())),
                // 完成した複製は一時名のまま残っている。実績としては返す（Undo で戻せる）。
                Err(e) => (Some(temp_path), Err(e)),
            },
        }
    }
}

/// 複製がシェルに作らせる**この呼び出しに固有の一時名**（[`duplicate_item`] の doc）。
///
/// 本来の名前を先頭に置くのは、進行状況窓や途中で残った項目を見た利用者が何の複製か分かる
/// ように。プロセス id と時刻で修飾し、同じ名前の複製が並行しても衝突しない。末尾が英数字なので
/// [`validation::validate_new_file_name`] を通った `new_name` に足しても異常名にはならない。
///
/// **成分の上限（[`MAX_NAME_UTF16_UNITS`] = 255）に収める**（PR#2067 レビュー P2）。
/// `validate_new_file_name` は長さを見ないので、255 単位ぎりぎりの有効な名前に接尾辞を足すと
/// 一時名だけが上限を超えて `CopyItem` が拒み、**従来は複製できた名前が複製できなくなる**。
/// 元名の側を UTF-16 単位で切り詰め、識別用の接尾辞は必ず残す。切る位置がサロゲート対の間なら
/// 上位サロゲートも落とす——未対のサロゲートを作ると `String` に戻せない。
///
/// [`MAX_NAME_UTF16_UNITS`]: crate::domain::file_name::MAX_NAME_UTF16_UNITS
fn duplicate_temp_name(new_name: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let suffix = format!(".nfdup-{:x}-{nanos:x}", std::process::id());
    let budget = crate::domain::file_name::MAX_NAME_UTF16_UNITS - suffix.encode_utf16().count();
    let mut stem: Vec<u16> = new_name.encode_utf16().take(budget).collect();
    if matches!(stem.last(), Some(u) if (0xD800..=0xDBFF).contains(u)) {
        stem.pop();
    }
    let mut name = String::from_utf16(&stem).expect("UTF-16 境界で切っている");
    name.push_str(&suffix);
    name
}

/// 複製の仕上げの改名（一時名 → 本来の名前）。
///
/// 通常は [`rename_no_replace`]。**アクセス拒否のときだけシェルの `RenameItem` でやり直す**
/// （#1450）。管理者だけが書ける場所では、シェルのコピーは利用者の同意（UAC）で昇格して
/// 一時名まで作れるが、続く `MoveFileExW` はこのプロセスの権限で拒まれ、完成した複製が
/// 一時名のまま残っていた（実測: `elevation_probe`）。シェル経由なら改名も昇格できる。
///
/// 代償として **UAC は 2 回目が出る**——昇格はシェルの操作（`PerformOperations`）ごとで、
/// 前の操作の昇格は引き継がれない（実測）。
///
/// **昇格が要るかどうかはシェルに判断させる**（`FOFX_REQUIREELEVATION` を付けない。
/// self-review M2）。`MoveFileExW` のアクセス拒否は権限不足に限らず、配下を他プロセス
/// （インデクサー・AV）が開いているフォルダーの改名でも返る。そこで直接 UAC にすると、
/// 保護されていない場所で理由の無い UAC が突然出る。シェルなら権限不足のときだけ
/// 「管理者の権限が必要です」の確認を出す。
///
/// **シェルでもできなかったら、元のアクセス拒否をそのまま返す**（self-review M3）。
/// 利用者が確認や UAC を断った結果を `OperationCancelled` にすると、`DuplicateJob` は中止と
/// 同じく黙って残りの項目を止め、一時名の複製が説明なく残る。元のエラーなら修正前と同じく
/// 失敗として伝わり、完成した複製は一時名の実績として返る（呼び出し側）。
fn finish_duplicate_rename(temp: &Path, dest: &Path, owner_hwnd: HWND) -> Result<(), AppError> {
    match rename_no_replace(temp, dest) {
        Err(e) if is_access_denied(&e) => match rename_via_shell(temp, dest, owner_hwnd) {
            Ok(()) => Ok(()),
            Err(shell) => {
                log::warn!("複製の改名をシェルでやり直せなかった: {temp:?} ({shell})");
                Err(e)
            }
        },
        other => other,
    }
}

/// シェルでやり直す改名のフラグ（[`finish_duplicate_rename`]）。
///
/// `FOF_RENAMEONCOLLISION` は付けない——付けると衝突時に別名で着地し、複製が利用者の選んだ
/// 名前にならない。衝突は [`rename_no_replace`] が先に `AlreadyExists` で返しており、ここへ
/// 来るのはその後に他プロセスが同名を作った競争だけで、そのときはシェルの上書き確認が出る
/// （`FOF_NOCONFIRMATION` も付けないので黙って置換はしない）。`FOFX_REQUIREELEVATION` も
/// 付けない（昇格の要否はシェルが決める。[`finish_duplicate_rename`] の doc）。
fn shell_rename_flags() -> FILEOPERATION_FLAGS {
    FOF_ALLOWUNDO | FOF_SILENT
}

/// シェルの `RenameItem` で `temp` を `dest` の名前へ改名する（[`finish_duplicate_rename`]）。
///
/// `S_OK` でも中断の印が立っていれば、または改名後に `dest` が無ければ失敗とする（#578 と同じ
/// 読み方）——その場合、複製は一時名のまま残り、呼び出し側が一時名を実績として返す。
fn rename_via_shell(temp: &Path, dest: &Path, owner_hwnd: HWND) -> Result<(), AppError> {
    let new_name = dest
        .file_name()
        .ok_or_else(|| AppError::InvalidPath("Destination has no name".to_string().into()))?;
    let temp_wide = to_wide(temp.as_os_str());
    let name_wide = to_wide(new_name);
    // SAFETY: 渡すワイド文字列は null 終端で、呼び出しの間生きている。COM は呼び出し側
    // （`duplicate_item` と同じスレッド）で初期化済み。
    unsafe {
        let file_op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
            .map_err(|e| AppError::Io(e.into()))?;
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op
            .SetOperationFlags(shell_rename_flags())
            .map_err(|e| AppError::Io(e.into()))?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(temp_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;
        file_op
            .RenameItem(&item, PCWSTR(name_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;
        match file_op.PerformOperations() {
            Err(e) if win32_error_codes::is_cancelled(e.code().0 as u32) => {
                return Err(AppError::OperationCancelled);
            }
            Err(e) => return Err(AppError::Io(e.into())),
            Ok(()) => {}
        }
        let aborted = file_op
            .GetAnyOperationsAborted()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if aborted || !dest.exists() {
            return Err(AppError::OperationCancelled);
        }
    }
    Ok(())
}

/// 置換なしの改名（`MoveFileExW`、フラグ 0）。宛先が在れば [`AppError::AlreadyExists`]。
///
/// `std::fs::rename` は Windows で `MOVEFILE_REPLACE_EXISTING` を付けるので使わない——同名の
/// 既存項目をごみ箱にも残さず消す（`crud::rename_without_shell` と同じ判断）。
///
/// パスは [`win32_path`] の入口を通す（PR#2067 レビュー P2）。`to_wide` を直に渡すと
/// `MAX_PATH` 超で黙って失敗し、**シェルのコピーは成功したのに最後の改名だけが落ちて**、利用者
/// には複製失敗と一時名の生成物が残る。`from` はアプリが作らせた実在の項目
/// （[`win32_path::existing_item_wide`]）、`to` はこれから作る名前（[`win32_path::file_api_wide`]）。
fn rename_no_replace(from: &Path, to: &Path) -> Result<(), AppError> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};

    let from_wide = win32_path::existing_item_wide(from);
    let to_wide_ = win32_path::file_api_wide(to);
    unsafe {
        MoveFileExW(
            PCWSTR(from_wide.as_ptr()),
            PCWSTR(to_wide_.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|e| match win32_error_codes::win32_code(&e) {
        Some(code) if code == ERROR_ALREADY_EXISTS.0 || code == ERROR_FILE_EXISTS.0 => {
            AppError::AlreadyExists(
                to.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        }
        _ => AppError::Io(e.into()),
    })
}

/// 中止・失敗のあとに一時名の下に残った**部分生成物**の始末（[`duplicate_item`] の doc）。
///
/// 一時名の下に在るものはこの操作が作ったものなので、所有権を問わずに返せる。本来の名前が
/// 空いていればそこへ寄せる（利用者から見て「途中まで複製された `docs~1`」になり、一時名を
/// 使わなかった頃と同じ見え方）。空いていなければ一時名のまま返す——置換はしない。
/// 何も残っていなければ `None`（ファイル 1 件の中止はシェルが部分ファイルを消す）。
fn settle_partial(temp_path: &Path, dest: &Path) -> Option<PathBuf> {
    if !temp_path.exists() {
        return None;
    }
    match rename_no_replace(temp_path, dest) {
        Ok(()) => Some(dest.to_path_buf()),
        Err(_) => Some(temp_path.to_path_buf()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// シェルでやり直す改名は、衝突で別名にも黙った置換にもならず、昇格の要否をシェルに任せる
    /// （#1450。`FOFX_REQUIREELEVATION` は保護されていない場所でも UAC を強いる。self-review M2）。
    #[test]
    fn shell_rename_flags_neither_rename_on_collision_nor_overwrite_silently() {
        use windows::Win32::UI::Shell::FOFX_REQUIREELEVATION;
        let f = shell_rename_flags().0;
        assert_eq!(f & FOF_RENAMEONCOLLISION.0, 0);
        assert_eq!(f & FOF_NOCONFIRMATION.0, 0);
        assert_eq!(f & FOFX_REQUIREELEVATION.0, 0);
    }

    /// 一時名は本来の名前で始まり、呼ぶたびに違い、異常名にならない（#2066 PR#2067 レビュー P1）。
    #[test]
    fn duplicate_temp_name_is_unique_and_keeps_the_intended_name_visible() {
        let a = duplicate_temp_name("docs~1");
        let b = duplicate_temp_name("docs~1");
        assert!(a.starts_with("docs~1.nfdup-"), "{a}");
        assert_ne!(a, b, "同じ名前の複製が並行しても衝突しない");
        validation::validate_new_file_name(&a).expect("一時名が異常名にならないこと");
    }

    /// 上限ぎりぎりの名前でも一時名は 255 UTF-16 単位に収まり、接尾辞は必ず残る
    /// （PR#2067 レビュー P2）。元名側を切り詰めない実装では 255 を超えて赤。
    #[test]
    fn duplicate_temp_name_stays_within_the_component_limit() {
        use crate::domain::file_name::MAX_NAME_UTF16_UNITS;
        for len in [240usize, 254, 255] {
            let name: String = std::iter::repeat_n('あ', len).collect();
            let temp = duplicate_temp_name(&name);
            let units = temp.encode_utf16().count();
            assert!(
                units <= MAX_NAME_UTF16_UNITS,
                "{len} 単位の名前 → {units} 単位"
            );
            assert!(temp.contains(".nfdup-"), "識別用の接尾辞が残ること");
            assert!(temp.starts_with('あ'), "元名の先頭は残ること");
        }
    }

    /// 切る位置がサロゲート対の間に当たっても未対のサロゲートを作らない（PR#2067 レビュー P2）。
    /// 対の上位半分を落とさない実装は `String::from_utf16` で panic して赤。
    #[test]
    fn duplicate_temp_name_does_not_split_a_surrogate_pair() {
        use crate::domain::file_name::MAX_NAME_UTF16_UNITS;
        // 接尾辞の長さを実測して、ちょうど budget の直前に対の上位半分が来る名前を組む。
        let suffix_units = duplicate_temp_name("").encode_utf16().count();
        let budget = MAX_NAME_UTF16_UNITS - suffix_units;
        // budget-1 単位の 'a' の後ろに U+1F600（サロゲート対 = 2 単位）。切り位置は対の間。
        let mut name: String = std::iter::repeat_n('a', budget - 1).collect();
        name.push('\u{1F600}');
        name.push('z');
        let temp = duplicate_temp_name(&name);
        assert!(temp.encode_utf16().count() <= MAX_NAME_UTF16_UNITS);
        assert!(
            !temp.contains('\u{1F600}'),
            "対が入りきらないなら対ごと落とす: {temp}"
        );
        assert!(temp.starts_with(&"a".repeat(budget - 1)));
    }

    /// 中止・失敗後の部分生成物の始末（#2066 PR#2067 レビュー P1）。実シェルで「途中まで作って
    /// 止める」を決定的に起こす手が無いので、一時名の下に残った器をこちらで作って測る。
    ///
    /// 本来の名前が空いていればそこへ寄せ、取られていれば**置換せず**一時名のまま返す。
    /// 「後に在る宛先を返す」形へ変異させると 2 つ目で他人の `docs~1` を返して赤。
    #[test]
    fn settle_partial_moves_to_the_intended_name_only_when_it_is_free() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("docs~1");

        // 何も残っていない。
        assert_eq!(settle_partial(&dir.path().join("nothing"), &dest), None);

        // 空いている → 本来の名前へ。
        let temp = dir.path().join(duplicate_temp_name("docs~1"));
        std::fs::create_dir(&temp).expect("partial");
        std::fs::write(temp.join("a.bin"), b"x").expect("child");
        assert_eq!(settle_partial(&temp, &dest), Some(dest.clone()));
        assert!(dest.join("a.bin").exists() && !temp.exists());

        // 取られている → 一時名のまま。他人の `docs~1` には触れない。
        let temp2 = dir.path().join(duplicate_temp_name("docs~1"));
        std::fs::create_dir(&temp2).expect("partial 2");
        std::fs::write(temp2.join("b.bin"), b"y").expect("child 2");
        assert_eq!(settle_partial(&temp2, &dest), Some(temp2.clone()));
        assert!(dest.join("a.bin").exists(), "他人の宛先は無傷");
        assert!(!dest.join("b.bin").exists(), "置換もマージもしない");
        assert!(temp2.join("b.bin").exists());
    }

    // 合成パス（非存在）の照合キーは `match_key` のフォールバック（小文字化）になる。
    // 捕捉側も同じ `match_key` を通すため一致する。
    fn intended(src: &str, dest: &str, pre_existed: bool) -> IntendedItem {
        let src = PathBuf::from(src);
        let intended_dest = PathBuf::from(dest);
        IntendedItem {
            src_key: match_key(&src),
            dest_key: match_key(&intended_dest),
            dest_dir: intended_dest
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
            src,
            intended_dest,
            pre_existed,
            copy_name: None,
        }
    }

    /// フラグに含まれるビットが立っているか（`FILEOPERATION_FLAGS` は Copy な newtype）。
    fn has(flags: FILEOPERATION_FLAGS, bit: FILEOPERATION_FLAGS) -> bool {
        flags.0 & bit.0 == bit.0
    }

    /// 既定（確認する）では確認 UI を**抑止しない**（#576。Explorer と同じ上書き挙動）。
    ///
    /// ここが抑止側へ倒れると、設定を触っていない利用者のコピーが黙って上書きし始める。
    #[test]
    fn asking_never_suppresses_the_shell_confirmation() {
        let flags = native_flags(ConflictHandling::ASK);
        assert!(!has(flags, FOF_NOCONFIRMATION));
        assert!(!has(flags, FOF_RENAMEONCOLLISION));
        assert!(!has(flags, FOFX_KEEPNEWERFILE));
        // 進捗ダイアログの抑止（#1021）と Undo（#560）は方針と無関係に常に付く。
        assert!(has(flags, FOF_SILENT));
        assert!(has(flags, FOF_ALLOWUNDO));
        // **エラー UI は既定では抑止しない**（#1904）。利用者が張り付いている前提の経路で、
        // 失敗したその場で「再試行 / スキップ」を選べるほうが速い。
        assert!(!has(flags, FOF_NOERRORUI));
    }

    /// 複製は **owner を持たない呼び出しのときだけ**進捗を抑止する（#1021 / #1922）。
    ///
    /// **両方向を見る。** owner ありで `FOF_SILENT` が付く変異は #1021 の設計判断を壊し
    /// （大きなファイルの複製で進捗もキャンセル手段も消える）、owner 無しで付かない変異は
    /// #1922 を戻す（テストプロセス自身がシェルの進捗窓を出す）。片方だけだと
    /// 「常に付ける」「常に付けない」のどちらかが緑で通る。
    ///
    /// `FOF_ALLOWUNDO` は owner の有無と無関係に常に付く（#560）。
    #[test]
    fn duplicate_suppresses_the_shell_progress_only_without_an_owner() {
        let headless = duplicate_flags(HWND(std::ptr::null_mut()));
        assert!(
            has(headless, FOF_SILENT),
            "owner の無い複製がシェルの進捗窓を出す（#1922）"
        );
        assert!(has(headless, FOF_ALLOWUNDO));

        // 判定材料は null かどうかだけで、この HWND は**辿られない**（`SetOwnerWindow` へは
        // 渡らない）。だから指し先の要らない `dangling_mut` でよい。
        let owned = duplicate_flags(HWND(std::ptr::dangling_mut()));
        assert!(
            !has(owned, FOF_SILENT),
            "アプリからの複製で進捗もキャンセル手段も消える（#1021）"
        );
        assert!(has(owned, FOF_ALLOWUNDO));
    }

    /// **無人モードのときだけエラー UI を抑止する**（#1904）。
    ///
    /// 付けないと、項目が 1 件失敗しただけでシェルのモーダルが出て**無人運転がそこで止まる**
    /// （実測: 宛先を排他で開いたまま copy すると「使用中のフォルダー」が出た。
    /// `transfer_outcome_probe::probe_error_ui_appears_without_noerrorui`）。
    ///
    /// 既定側（`ASK`）と事前承認（`PREAPPROVED`）に**付かない**ことも同じテストで見る——
    /// 片方だけを見ていると、「常に付ける」へ倒す変異が緑で通る。事前承認（フォルダー同期
    /// #940）は上書きの可否を承認しただけで、**エラーの扱いまで委ねられてはいない**。
    #[test]
    fn only_unattended_suppresses_the_shell_error_ui() {
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            assert!(
                has(
                    native_flags(ConflictHandling::unattended(policy)),
                    FOF_NOERRORUI
                ),
                "{policy:?} でエラー UI が抑止されていない（1 件の失敗で無人運転が止まる）"
            );
        }
        assert!(
            !has(native_flags(ConflictHandling::ASK), FOF_NOERRORUI),
            "既定でエラー UI を抑止すると、失敗がその場で見えなくなる"
        );
        assert!(
            !has(native_flags(ConflictHandling::PREAPPROVED), FOF_NOERRORUI),
            "承認されたのは上書きの可否だけで、エラーの扱いではない"
        );
    }

    /// 事前承認（#940）は無人モードと**独立に**確認を抑止する。片方を消しても他方が抑止し
    /// 続ける形にすると、どちらのゲートも単独では効いていることを測れない。
    #[test]
    fn preapproval_suppresses_confirmation_on_its_own() {
        let flags = native_flags(ConflictHandling::PREAPPROVED);
        assert!(has(flags, FOF_NOCONFIRMATION));
        assert!(has(flags, FOF_NOCONFIRMMKDIR));
        assert!(!has(flags, FOF_RENAMEONCOLLISION), "同期は改名しない");
        assert!(!has(flags, FOFX_KEEPNEWERFILE), "同期は日時で選ばない");
    }

    /// 方針ごとの写像（#1448）。**方針を取り違えると起きるのは「確認が出ない」ではなく
    /// 「違う動作が黙って走る」**なので、方針ごとに立つビットと立たないビットの両方を見る。
    #[test]
    fn each_policy_maps_to_its_own_shell_flags() {
        let flags = |p| native_flags(ConflictHandling::unattended(p));

        // 方針と無関係な問い（フォルダー作成）はどの方針でも出さない。
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            assert!(has(flags(policy), FOF_NOCONFIRMMKDIR), "{policy:?}");
        }

        // 上書き確認の抑止は、判断をシェルへ預けた 3 方針だけ。
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            assert!(has(flags(policy), FOF_NOCONFIRMATION), "{policy:?}");
        }
        // **スキップには付けない**（PR#1909 の P1）。衝突項目は渡していないので通常は確認が
        // 出ず、出るとしたら判定から実行までに別プロセスが同名を作ったレースだけ。そこで
        // 抑止していると「スキップ＝既存を残し、書かない」が黙って上書きへ化ける。
        assert!(!has(flags(UnattendedPolicy::Skip), FOF_NOCONFIRMATION));

        // 上書きは「確認しない」だけ（＝シェルの既定動作が置換）。
        let overwrite = flags(UnattendedPolicy::Overwrite);
        assert!(!has(overwrite, FOF_RENAMEONCOLLISION));
        assert!(!has(overwrite, FOFX_KEEPNEWERFILE));

        // 両方残すはシェルの自動改名。日時では選ばない。
        let keep_both = flags(UnattendedPolicy::KeepBoth);
        assert!(has(keep_both, FOF_RENAMEONCOLLISION));
        assert!(!has(keep_both, FOFX_KEEPNEWERFILE));

        // 新しい方はシェルの日時比較。改名はしない（改名すると両方残ってしまう）。
        let newer = flags(UnattendedPolicy::KeepNewer);
        assert!(has(newer, FOFX_KEEPNEWERFILE));
        assert!(!has(newer, FOF_RENAMEONCOLLISION));

        // スキップに写せるフラグは無い。**改名や日時比較で代用してはいけない**
        // （代用すると、スキップしたはずの項目が別名や上書きで宛先に現れる）。
        let skip = flags(UnattendedPolicy::Skip);
        assert!(!has(skip, FOF_RENAMEONCOLLISION));
        assert!(!has(skip, FOFX_KEEPNEWERFILE));
    }

    /// スキップは**シェルへ渡す前に**衝突するファイルを外す（#1448）。
    ///
    /// 実在しないパスなので `is_plain_dir` は偽——「フォルダーでない衝突は落とす」枝を通る。
    /// フォルダーのマージは実 FS が要るので `tests.rs` 側で測る。
    #[test]
    fn skipping_drops_only_the_colliding_items() {
        let items = vec![
            intended("C:\\s\\hit.txt", "C:\\d\\hit.txt", true),
            intended("C:\\s\\new.txt", "C:\\d\\new.txt", false),
        ];
        let (kept, undeliverable, opened, skipped) =
            expand_colliding_folders(ConflictHandling::unattended(UnattendedPolicy::Skip), items);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].src, PathBuf::from("C:\\s\\new.txt"));
        assert!(
            undeliverable.is_empty(),
            "方針どおり落とした項目を取りこぼしとして数えている"
        );
        assert!(
            opened.is_empty(),
            "降りていないのに出所フォルダーを控えている"
        );
        // **落とした項目は返る**（#1904）。ここが空だと完了時の一覧が「スキップ 0 件」で
        // 出て、900 件外したのに「全部運べた」と読める。
        assert_eq!(
            skipped,
            vec![PathBuf::from("C:\\s\\hit.txt")],
            "方針どおり落とした項目を名指しで返すこと"
        );
    }

    /// スキップ以外の方針・既定・事前承認では 1 件も落とさない。
    ///
    /// ここが `pre_existed` で無条件に絞ると、**上書きを選んだ利用者の転送が 1 件も起きない**
    /// （しかも成功として返る）。`pre_existed` は元々「上書き判定の前提」で、意味を二役に
    /// させないための門番でもある。
    #[test]
    fn every_other_policy_keeps_the_colliding_items() {
        let handlings = [
            ConflictHandling::ASK,
            ConflictHandling::PREAPPROVED,
            ConflictHandling::unattended(UnattendedPolicy::Overwrite),
            ConflictHandling::unattended(UnattendedPolicy::KeepBoth),
            ConflictHandling::unattended(UnattendedPolicy::KeepNewer),
        ];
        for handling in handlings {
            let items = vec![
                intended("C:\\s\\hit.txt", "C:\\d\\hit.txt", true),
                intended("C:\\s\\new.txt", "C:\\d\\new.txt", false),
            ];
            assert_eq!(
                expand_colliding_folders(handling, items).0.len(),
                2,
                "{handling:?} が項目を落としている"
            );
        }
    }

    // ─── 投入時トップレベルとの関係づけ（#1904）──────────────────────────

    /// 別名なしのトップレベル列（宛先で出所の名前のまま名乗る）。
    fn unnamed(paths: &[&str]) -> TopLevels {
        TopLevels::new(paths.iter().map(|p| (PathBuf::from(p), None)).collect())
    }

    /// 何も捕捉していない（シェルが器を作らなかった / 要求どおりの名前で作った）。
    fn nothing_captured() -> ShellPlacements<'static> {
        ShellPlacements::new(Path::new("C:\\dest"), &[])
    }

    /// トップレベル項目そのものは自分が owner で、宛先直下（相対階層は空）。
    #[test]
    fn a_top_level_item_owns_itself() {
        let tops = unnamed(&["C:\\src\\file.txt"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\file.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\file.txt"));
        assert_eq!(item.name, "file.txt");
        assert!(item.rel_dir.is_empty(), "{:?}", item.rel_dir);
    }

    // ─── 想定宛先の組み立て（#1348）──────────────────────────────────────

    /// トップレベル項目自身なら、想定宛先は宛先フォルダー直下のその名前。
    #[test]
    fn expected_dest_of_a_top_level_item_is_directly_under_dest() {
        let tops = unnamed(&["C:\\src\\file.txt"]);
        let dest = expected_dest(&tops, Path::new("C:\\dest"), Path::new("C:\\src\\file.txt"));
        assert_eq!(dest, Some(PathBuf::from("C:\\dest\\file.txt")));
    }

    /// トップレベル項目の配下は、宛先の下にトップレベルの名前を挟んだ場所。
    #[test]
    fn expected_dest_of_a_descendant_is_under_the_top_level_name() {
        let tops = unnamed(&["C:\\src\\box"]);
        let dest = expected_dest(
            &tops,
            Path::new("C:\\dest"),
            Path::new("C:\\src\\box\\inner\\b.txt"),
        );
        assert_eq!(dest, Some(PathBuf::from("C:\\dest\\box\\inner\\b.txt")));
    }

    /// 指定名が無いとき、宛先直下の名前は**選択時の表記ではなくシェルが通知した `src` 側の
    /// 実名**から取る（PR#2286 のレビュー指摘 P2）。選択時の表記は 8.3 短縮名や大文字小文字
    /// 違いでありうる——ここでは大文字小文字違いで、表記どおりに組むと別のパスを照会する。
    #[test]
    fn expected_dest_takes_the_top_level_name_from_the_notified_src() {
        let tops = unnamed(&["C:\\src\\LONGFI~1.TXT"]);
        let dest = expected_dest(
            &tops,
            Path::new("C:\\dest"),
            Path::new("C:\\src\\longfi~1.txt"),
        );
        assert_eq!(dest, Some(PathBuf::from("C:\\dest\\longfi~1.txt")));
    }

    /// どのトップレベル項目にも属さない `src` は組めない。他人の配下を推測で指すより、
    /// 何も照会しない側を選ぶ。
    #[test]
    fn expected_dest_of_an_unrelated_path_is_none() {
        let tops = unnamed(&["C:\\src\\box"]);
        let dest = expected_dest(&tops, Path::new("C:\\dest"), Path::new("C:\\other\\a.txt"));
        assert_eq!(dest, None);
    }

    /// 指定名（`copy_name`。#1479）で運んだトップレベル項目は、宛先直下でその指定名を名乗る
    /// ——出所の実名のままでは、宛先で名前が変わる転送（別名コピー等）で組んだ想定宛先が
    /// 実際にシェルが使う名前と食い違う（#1348 self-review M1）。
    #[test]
    fn expected_dest_uses_the_copy_name_when_given() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\a.txt"),
            Some("a_1.txt".to_string()),
        )]);
        let dest = expected_dest(&tops, Path::new("C:\\dest"), Path::new("C:\\src\\a.txt"));
        assert_eq!(dest, Some(PathBuf::from("C:\\dest\\a_1.txt")));
    }

    /// 指定名を持つトップレベル項目の配下も、指定名を挟んだ場所になる。
    #[test]
    fn expected_dest_of_a_descendant_uses_the_copy_name_of_its_top_level() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\box"),
            Some("box_renamed".to_string()),
        )]);
        let dest = expected_dest(
            &tops,
            Path::new("C:\\dest"),
            Path::new("C:\\src\\box\\inner\\b.txt"),
        );
        assert_eq!(
            dest,
            Some(PathBuf::from("C:\\dest\\box_renamed\\inner\\b.txt"))
        );
    }

    /// 配下の葉は、**トップレベルの親から見た置き場所**を持つ（自分の名前は含まない）。
    /// ここが空だと、再試行が宛先直下へ落ちて階層が潰れる。
    #[test]
    fn a_descendant_gets_its_place_under_the_top_level() {
        let tops = unnamed(&["C:\\src\\box"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box"));
        assert_eq!(item.rel_dir, vec!["box".to_string(), "inner".to_string()]);
    }

    /// トップレベル直下のファイルは、トップレベルの名前だけを階層に持つ。
    #[test]
    fn a_direct_child_gets_only_the_top_level_name() {
        let tops = unnamed(&["C:\\src\\box"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.rel_dir, vec!["box".to_string()]);
    }

    /// **入れ子の選択ではいちばん深いトップレベル項目に付ける。** `box` と `box\inner` を
    /// 同時に運んだとき葉の祖先は両方だが、`box\inner` もトップレベルとして `dest\inner` へ
    /// 運ばれている。浅いほうを選ぶと、宛先に無い `dest\box\inner\` を作ってしまう。
    #[test]
    fn the_deepest_matching_top_level_item_wins() {
        let tops = unnamed(&["C:\\src\\box", "C:\\src\\box\\inner"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box\\inner"));
        assert_eq!(item.rel_dir, vec!["inner".to_string()]);
    }

    /// **接頭辞が一致するだけの隣は配下ではない。** `C:\s\box2` は `C:\s\box` で始まるが
    /// 別のフォルダーで、文字列の前方一致で拾うと隣の項目を巻き込む（`Path::starts_with` は
    /// セグメント単位なので拾わない——その性質に乗っていることをここで固定する）。
    #[test]
    fn a_sibling_sharing_a_name_prefix_is_not_a_descendant() {
        let tops = unnamed(&["C:\\src\\box"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box2\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_ne!(
            item.top_src,
            PathBuf::from("C:\\src\\box"),
            "隣のフォルダーを配下として拾っている"
        );
        assert_eq!(
            item.top_src,
            PathBuf::from("C:\\src\\box2\\a.txt"),
            "属さない項目は自分自身を owner にする"
        );
    }

    /// **別名で運んだ器の配下は、器が宛先で名乗る名前から始まる**（#2246）。`box` を
    /// `renamed` として運んだなら宛先に在るのは `dest\renamed\inner\`——実名 `box` を積むと、
    /// 再試行が存在しない `dest\box\inner\` を作ってそこへ落ちる。
    #[test]
    fn a_renamed_top_level_heads_its_descendants_with_the_dest_name() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\box"),
            Some("renamed".to_string()),
        )]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box"));
        assert_eq!(item.name, "b.txt", "葉は出所の名前のまま");
        assert_eq!(
            item.rel_dir,
            vec!["renamed".to_string(), "inner".to_string()]
        );
    }

    /// 別名で運んだ器**そのもの**の行は宛先直下のまま（空）。別名は再試行が owner の
    /// `dest_name` から引き継ぐので、ここへ積むと `dest\renamed\renamed` になる。
    #[test]
    fn a_renamed_top_level_itself_keeps_an_empty_rel_dir() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\box"),
            Some("renamed".to_string()),
        )]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box"),
            UnfinishedKind::Skipped,
        );
        assert!(item.rel_dir.is_empty(), "{:?}", item.rel_dir);
    }

    /// `(出所, 実宛先)` の捕捉列を作る近道。
    fn caps(pairs: &[(&str, &str)]) -> Vec<(PathBuf, PathBuf)> {
        pairs
            .iter()
            .map(|(s, d)| (PathBuf::from(s), PathBuf::from(d)))
            .collect()
    }

    fn segs(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    /// **シェルが器を別名で作ったなら、配下の行はその名前から始まる**（#2257）。
    /// 「両方残す」の `FOF_RENAMEONCOLLISION` が `box` を `box - コピー` として作ったのに
    /// `box` を積むと、再試行が利用者の既存 `dest\box\` へ混ざる。要求した別名よりも勝つ。
    #[test]
    fn a_top_level_the_shell_renamed_heads_its_descendants_with_the_real_name() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\box"),
            Some("renamed".to_string()),
        )]);
        let captured = caps(&[
            ("C:\\src\\box", "C:\\dest\\renamed - コピー"),
            ("C:\\src\\box\\inner", "C:\\dest\\renamed - コピー\\inner"),
        ]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box"));
        assert_eq!(item.rel_dir, segs(&["renamed - コピー", "inner"]));
    }

    /// **途中の段の改名も拾う。** マージのために降りた `box`（捕捉されない）の中で、
    /// ジャンクションの `sub` をシェルが `sub - コピー` として作った形。先頭は要求どおりの
    /// `box` のまま、改名された段だけが実名になる。
    #[test]
    fn a_renamed_folder_below_a_merged_top_level_keeps_the_merged_head() {
        let tops = unnamed(&["C:\\src\\box"]);
        let captured = caps(&[("C:\\src\\box\\sub", "C:\\dest\\box\\sub - コピー")]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\sub\\deep\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.rel_dir, segs(&["box", "sub - コピー", "deep"]));
    }

    /// **入れ子の選択では段数の合う写しだけを採る。** `box` と `box\inner` を同時に運ぶと
    /// `inner` は `dest\box\inner` と `dest\inner` の 2 か所へ写る。owner は深いほうの
    /// `box\inner` なので置き場所は `["inner"]`——`box` の中の写しを採ると `["box","inner"]`
    /// になり、owner（宛先直下の `inner`）と食い違う。
    #[test]
    fn a_copy_at_the_wrong_depth_is_not_taken() {
        let tops = unnamed(&["C:\\src\\box", "C:\\src\\box\\inner"]);
        // 深さの合わない写しを後ろに置く（後勝ちで拾う実装を落とすため）。
        let captured = caps(&[
            ("C:\\src\\box\\inner", "C:\\dest\\inner - コピー"),
            ("C:\\src\\box\\inner", "C:\\dest\\box\\inner"),
        ]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box\\inner"));
        assert_eq!(item.rel_dir, segs(&["inner - コピー"]));
    }

    /// **宛先フォルダーの表記違いでは要求名へ倒れない。** 利用者が渡した宛先（8.3 短縮名や
    /// 大文字小文字違い）とシェルが報告する長形がずれても、[`match_key`] で同じフォルダーと
    /// 見る。表記どおりに比べると `["box", …]` へ黙って戻り、既存の `dest\box\` へ混ざる。
    /// 名前はシェルが名乗った綴りのまま採る。
    #[test]
    fn a_differently_spelled_destination_still_matches_the_capture() {
        let tops = unnamed(&["C:\\src\\box"]);
        let captured = caps(&[("C:\\src\\box", "C:\\Dest\\box - コピー")]);
        let placements = ShellPlacements::new(Path::new("c:\\DEST"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.rel_dir, segs(&["box - コピー"]));
    }

    /// **owner は表記違いでも引く**（PR#2259 のレビュー）。投入した項目の表記（8.3 短縮名・
    /// 大文字小文字違い）とシェルが報告する行の表記がずれても、[`match_key`] で同じ項目と
    /// 見る。文字どおりの包含だけだと `from_path` へ落ち、`top_src` が投入した項目と食い違って
    /// 再試行が行を捨てる。置き場所の名前は行の `src`（シェルの綴り）から採り、捕捉の出所と
    /// 文字どおりに一致する祖先の改名も拾う。区切りでない位置の一致（`box` と `box2`）は拾わない。
    #[test]
    fn an_owner_spelled_differently_from_the_row_is_still_found() {
        let tops = unnamed(&["C:\\SRC\\Box", "C:\\SRC\\Box2x"]);
        let captured = caps(&[("C:\\src\\box\\sub", "C:\\dest\\Box\\sub - コピー")]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\sub\\deep\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(
            item.top_src,
            PathBuf::from("C:\\SRC\\Box"),
            "owner は投入した項目"
        );
        assert_eq!(item.rel_dir, segs(&["Box", "sub - コピー", "deep"]));

        let plain = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(plain.top_src, PathBuf::from("C:\\SRC\\Box"));
        assert_eq!(plain.rel_dir, segs(&["box"]), "名前は行の綴りから採る");

        let sibling = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box2\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(
            sibling.top_src,
            PathBuf::from("C:\\src\\box2\\a.txt"),
            "名前の接頭辞が同じだけの兄弟を配下とみなしている"
        );
    }

    /// **入れ子の選択で、浅い項目だけが行と同じ表記でも、深い項目を owner にする**
    /// （PR#2259 のレビュー）。文字どおりに一致した浅い `box` で止めると、再試行は
    /// `dest\inner\` ではなく `dest\box\inner\` へ落ちる。
    #[test]
    fn a_deeper_owner_spelled_differently_wins_over_a_literal_shallow_one() {
        let tops = unnamed(&["C:\\src\\box", "C:\\SRC\\BOX\\inner"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\SRC\\BOX\\inner"));
        assert_eq!(item.rel_dir, segs(&["inner"]));
    }

    /// **器の外の写しは見ない。** トップレベル項目自身の行（`src == top`）は、捕捉が
    /// あっても空のまま——別名は再試行が owner から引き継ぐ。宛先フォルダーの外を指す写しも
    /// 採らず、要求どおりの名前へ倒す。
    #[test]
    fn captures_outside_the_top_level_or_the_destination_are_ignored() {
        let tops = unnamed(&["C:\\src\\box"]);
        let captured = caps(&[
            ("C:\\src", "C:\\dest\\src"),
            ("C:\\src\\box", "D:\\elsewhere\\box - コピー"),
        ]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let top_row = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box"),
            UnfinishedKind::Skipped,
        );
        assert!(top_row.rel_dir.is_empty(), "{:?}", top_row.rel_dir);
        let child = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(child.rel_dir, segs(&["box"]));
    }

    // ─── Post イベントの畳み込みと中断の解釈（#1904）────────────────────────

    /// `(パス, 顛末, hr)` の組を作る近道。
    fn ev(path: &str, verdict: PostItemVerdict, hr: u32) -> (PathBuf, PostItemVerdict, u32) {
        (PathBuf::from(path), verdict, hr)
    }

    /// **同じ項目には最後のイベントが効く。** シェルは `COPYENGINE_S_PENDING`（エラー UI
    /// 表示中）を先に寄越してから本当の結末を送る（実測）。最初を残す変異を入れると、
    /// 「スキップ」と「キャンセル」が保留のまま同じ顔になる。
    #[test]
    fn folding_keeps_the_last_event_for_an_item() {
        let raw = vec![
            ev("C:\\s\\a.txt", PostItemVerdict::Pending, 0x0027_000B),
            ev("C:\\s\\a.txt", PostItemVerdict::Failed, 0x8027_0000),
        ];
        let folded = fold_verdicts(&raw);
        assert_eq!(folded.len(), 1, "同じ項目は 1 行に畳まれること");
        assert_eq!(folded[0].1, PostItemVerdict::Failed);
        assert_eq!(folded[0].2, 0x8027_0000, "hr も最後のものであること");
    }

    /// **上書き確認を経て運べた項目は一覧に載らない**（PR#1915 の実機検証で見つかった穴の回帰）。
    ///
    /// OS の確認 UI が出ている間は `COPYENGINE_S_PENDING` が届き、利用者が「コピーして
    /// 置き換える」を選ぶと成功イベントが続く。成功を顛末バッファへ入れていなかったときは
    /// `Pending` が最後のまま残り、**実際には上書きできた項目が理由「不明」で一覧に並んだ**。
    #[test]
    fn an_item_that_succeeded_after_the_confirmation_is_not_listed() {
        let raw = vec![
            ev("C:\\s\\dup.txt", PostItemVerdict::Pending, 0x0027_000B),
            ev("C:\\s\\dup.txt", PostItemVerdict::Transferred, 0),
        ];
        let folded = fold_verdicts(&raw);
        assert_eq!(folded[0].1, PostItemVerdict::Transferred, "最後が結末");
        let tops = TopLevels::new(Vec::new());
        let dest = Path::new("C:\\dest");
        assert!(
            unfinished_from_verdicts(&folded, &tops, dest).is_empty(),
            "運べた項目が一覧に残っている: {:?}",
            unfinished_from_verdicts(&folded, &tops, dest)
        );
    }

    /// 畳んだ結果の並びは**初出の順**。並べ替えると、転送のどこで何が起きたのかを追えない。
    #[test]
    fn folding_keeps_first_appearance_order() {
        let raw = vec![
            ev("C:\\s\\z.txt", PostItemVerdict::Skipped, 0x0027_0005),
            ev("C:\\s\\a.txt", PostItemVerdict::Skipped, 0x0027_0005),
            // z.txt の 2 度目。**順番は動かさず、中身だけ入れ替わる**。
            ev("C:\\s\\z.txt", PostItemVerdict::Failed, 0x8027_0028),
        ];
        let folded = fold_verdicts(&raw);
        let names: Vec<_> = folded.iter().map(|(p, _, _)| p.clone()).collect();
        assert_eq!(
            names,
            vec![PathBuf::from("C:\\s\\z.txt"), PathBuf::from("C:\\s\\a.txt")]
        );
        assert_eq!(folded[0].1, PostItemVerdict::Failed);
    }

    /// 畳んだ顛末を一覧の行へ落とす写像。**保留のまま終わった項目は `Unknown`**——
    /// 運ばれたかどうかが分かっていないので、「運べた」側へも「スキップ」側へも倒さない。
    #[test]
    fn unfinished_items_carry_their_reason() {
        let folded = vec![
            ev("C:\\s\\skip.txt", PostItemVerdict::Skipped, 0x0027_0005),
            ev("C:\\s\\fail.txt", PostItemVerdict::Failed, 0x8027_0028),
            ev("C:\\s\\hang.txt", PostItemVerdict::Pending, 0x0027_000B),
            // 運べた項目はここには来ない（sink が `captured` へ回す）が、写像としても落とす。
            ev("C:\\s\\ok.txt", PostItemVerdict::Transferred, 0),
        ];
        let tops = TopLevels::new(Vec::new());
        let out = unfinished_from_verdicts(&folded, &tops, Path::new("C:\\dest"));
        let kinds: Vec<_> = out
            .iter()
            .map(|u| (u.src.clone(), std::mem::discriminant(&u.kind)))
            .collect();
        assert_eq!(kinds.len(), 3, "運べた項目は一覧に入らない: {out:?}");
        assert_eq!(out[0].src, PathBuf::from("C:\\s\\skip.txt"));
        assert!(matches!(out[0].kind, UnfinishedKind::Skipped));
        assert!(matches!(out[1].kind, UnfinishedKind::Failed { .. }));
        assert!(
            matches!(out[2].kind, UnfinishedKind::Unknown),
            "保留のまま終わった項目はスキップへ畳まないこと: {:?}",
            out[2].kind
        );
    }

    /// 中断の印が立っていないなら、顛末に何が在っても報告は変わらない。
    #[test]
    fn no_abort_means_no_cancellation() {
        let folded = vec![ev("C:\\s\\a.txt", PostItemVerdict::Failed, 0x8027_0000)];
        assert!(abort_verdict(false, &folded).is_none());
    }

    /// **説明の付かない中断は従来どおりキャンセル**（#578 の保護）。顛末が 1 件も無いのに
    /// 中断の印だけが立っている状態がそれで、ここを成功へ倒すと、何も運ばなかった転送が
    /// 「完了」として履歴に載る。
    #[test]
    fn an_unexplained_abort_stays_a_cancellation() {
        assert!(matches!(
            abort_verdict(true, &[]),
            Some(AppError::OperationCancelled)
        ));
    }

    /// **利用者のキャンセルが項目に届いていれば、他に何が在ってもキャンセル。**
    /// スキップが混ざっているだけで成功へ倒れると、止めたはずの転送が完了扱いになる。
    #[test]
    fn a_user_cancellation_among_the_items_wins() {
        let folded = vec![
            ev("C:\\s\\skipped.txt", PostItemVerdict::Skipped, 0x0027_0005),
            ev("C:\\s\\stopped.txt", PostItemVerdict::Failed, 0x8027_0000),
        ];
        assert!(matches!(
            abort_verdict(true, &folded),
            Some(AppError::OperationCancelled)
        ));
    }

    /// **スキップが中断を説明しているなら、キャンセルにはしない**（#1904 が直した側）。
    /// ここが `Some` に戻ると、利用者が自分で「スキップ」を選んだ転送が
    /// 「キャンセルされました」になる——他の項目は運ばれているのに。
    #[test]
    fn an_abort_explained_by_a_skip_is_not_a_cancellation() {
        let folded = vec![ev(
            "C:\\s\\skipped.txt",
            PostItemVerdict::Skipped,
            0x0027_0005,
        )];
        assert!(
            abort_verdict(true, &folded).is_none(),
            "利用者が選んだスキップをキャンセルとして報告している"
        );
    }

    /// 失敗が中断を説明している場合も同じ。**キャンセルではなく取りこぼし**として、
    /// 呼び出し側が `ItemsNotTransferred` で項目を名指しする。
    #[test]
    fn an_abort_explained_by_a_failure_is_not_a_cancellation() {
        let folded = vec![ev(
            "C:\\s\\locked.txt",
            PostItemVerdict::Failed,
            0x8027_0028, // COPYENGINE_E_SHARING_VIOLATION_DEST（キャンセルではない）
        )];
        assert!(abort_verdict(true, &folded).is_none());
    }

    /// **運べた項目だけでは中断を説明したことにならない。** `Transferred` を「説明」に
    /// 数える変異を入れると、説明の付かない中断が成功へ倒れて #578 の保護が消える。
    #[test]
    fn transferred_items_do_not_explain_an_abort() {
        let folded = vec![ev("C:\\s\\ok.txt", PostItemVerdict::Transferred, 0)];
        assert!(matches!(
            abort_verdict(true, &folded),
            Some(AppError::OperationCancelled)
        ));
    }

    #[test]
    fn build_outcomes_no_conflict_is_not_overwrite() {
        // 事前存在なし＆実宛先が想定どおり → overwrote=false。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", false)];
        let captured = vec![(PathBuf::from("C:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&HashSet::new()),
        );
        assert_eq!(out.len(), 1);
        assert!(!out[0].overwrote);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\a.txt"));
    }

    #[test]
    fn build_outcomes_existing_dest_is_overwrite() {
        // 事前存在あり＆実宛先＝想定宛先 → overwrote=true（OS が置換した）。大文字小文字差は無視。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", true)];
        let captured = vec![(PathBuf::from("c:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&HashSet::new()),
        );
        assert!(out[0].overwrote);
    }

    #[test]
    fn build_outcomes_auto_renamed_is_not_overwrite() {
        // 事前存在ありでも、OS が自動リネーム（別パス）したなら既存は失われていない → overwrote=false。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", true)];
        let captured = vec![(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a (2).txt"),
        )];
        let out = build_outcomes(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&HashSet::new()),
        );
        assert!(!out[0].overwrote);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\a (2).txt"));
    }

    #[test]
    fn build_outcomes_missing_capture_is_unclean() {
        // 捕捉漏れ（成功したが Post コールバック未到達）は安全側で overwrote=true。
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", false)];
        let out = build_outcomes(items, &[], Uncaptured::AssumeTransferred(&HashSet::new()));
        assert!(out[0].overwrote);
    }

    /// #2502: 成功時の推定は、**届かなかったと名乗った項目**（スキップ・保留）を巻き込まない。
    /// 何も名乗らなかった項目だけを従来どおり「運べた（上書き扱い）」と推定する。推定の除外を
    /// 消すと、スキップした `skip.txt` が実績に載って落ちる——移動の Undo / Redo でその項目が
    /// 記録ごと向こう側へ移り、次の操作の投入前チェックで記録が破棄される。
    #[test]
    fn assume_transferred_spares_items_that_reported_a_skip() {
        let items = vec![
            intended("C:\\s\\ok.txt", "C:\\d\\ok.txt", false),
            intended("C:\\s\\skip.txt", "C:\\d\\skip.txt", true),
            intended("C:\\s\\pending.txt", "C:\\d\\pending.txt", false),
            intended("C:\\s\\silent.txt", "C:\\d\\silent.txt", false),
        ];
        let captured = vec![(
            PathBuf::from("C:\\s\\ok.txt"),
            PathBuf::from("C:\\d\\ok.txt"),
        )];
        // 大文字小文字の違う綴りで名乗っても同じ項目として外す（照合は `match_key`）。
        // `skip.txt` は保留の後に結末が来る（最後のイベントで判定する）。
        let raw = vec![
            ev("C:\\s\\ok.txt", PostItemVerdict::Transferred, 0),
            ev("C:\\s\\skip.txt", PostItemVerdict::Pending, 0x0027_000B),
            ev("C:\\S\\SKIP.TXT", PostItemVerdict::Skipped, 0x0027_0005),
            ev("C:\\s\\pending.txt", PostItemVerdict::Pending, 0x0027_000B),
        ];
        let (folded, keys) = fold_verdicts_keyed(&raw);
        assert_eq!(folded.len(), keys.len(), "キーは畳んだ列と同数であること");
        let not_arrived = not_arrived_keys(&folded, &keys);
        let out = build_outcomes(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&not_arrived),
        );
        let srcs: Vec<&Path> = out.iter().map(|d| d.src.as_path()).collect();
        assert_eq!(
            srcs,
            vec![Path::new("C:\\s\\ok.txt"), Path::new("C:\\s\\silent.txt")],
            "スキップ・保留と名乗った項目は実績に載らないこと"
        );
        assert!(!out[0].overwrote);
        assert!(
            out[1].overwrote,
            "何も名乗らなかった項目は従来どおり推定する"
        );
    }

    /// 捕捉漏れで「運べた」と推定した項目だけが返る（#1387。検証できない項目を「未検証」で報せる材料）。
    /// 捕捉できた項目は対象外（検証できる）、シェルが届かなかったと名乗った項目も対象外
    /// （運べたと推定していない）、どちらでもない項目だけが対象。
    #[test]
    fn build_outcomes_reports_only_the_items_it_assumed() {
        let items = vec![
            intended("C:\\s\\captured.txt", "C:\\d\\captured.txt", false),
            intended("C:\\s\\skipped.txt", "C:\\d\\skipped.txt", false),
            intended("C:\\s\\silent.txt", "C:\\d\\silent.txt", false),
        ];
        let captured = vec![(
            PathBuf::from("C:\\s\\captured.txt"),
            PathBuf::from("C:\\d\\captured.txt"),
        )];
        let not_arrived: HashSet<Vec<u16>> =
            HashSet::from([match_key(Path::new("C:\\s\\skipped.txt"))]);
        let (dests, assumed) = build_outcomes_keyed(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&not_arrived),
            match_key,
        );
        assert_eq!(dests.len(), 2, "捕捉できた分と推定した分");
        assert_eq!(assumed, vec![PathBuf::from("C:\\s\\silent.txt")]);
    }

    /// 失敗時（`Uncaptured::Drop`）は推定しないので、推定した項目の列も空。
    #[test]
    fn build_outcomes_assumes_nothing_on_failure() {
        let items = vec![intended("C:\\s\\silent.txt", "C:\\d\\silent.txt", false)];
        let (dests, assumed) = build_outcomes_keyed(items, &[], Uncaptured::Drop, match_key);
        assert!(dests.is_empty());
        assert!(assumed.is_empty());
    }

    /// 失敗時の捕捉漏れは**実績から落とす**（#1720）。
    ///
    /// 成功時の「安全側で転送された扱い」は全項目を queue できたと分かっているからこそ成り立つ。
    /// 失敗時は queue できなかった項目がそのまま捕捉漏れとして現れるので、同じ扱いをすると
    /// **存在しない宛先**を Undo の対象に載せることになる（copy の Undo は dest をごみ箱送りする）。
    #[test]
    fn build_outcomes_drops_uncaptured_items_on_failure() {
        let items = vec![
            intended("C:\\s\\ok.txt", "C:\\d\\ok.txt", false),
            intended("C:\\s\\dot.", "C:\\d\\dot.", false),
        ];
        let captured = vec![(
            PathBuf::from("C:\\s\\ok.txt"),
            PathBuf::from("C:\\d\\ok.txt"),
        )];
        let out = build_outcomes(items, &captured, Uncaptured::Drop);
        assert_eq!(out.len(), 1, "転送できた分だけが残ること: {out:?}");
        assert_eq!(out[0].src, PathBuf::from("C:\\s\\ok.txt"));
        assert!(!out[0].overwrote);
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
        let out = build_outcomes(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&HashSet::new()),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\dir"));
    }

    /// 同じキーが 2 度来たら**先勝ち**（`find` と同じ意味）。2 件目が返ると落ちる（#2042）。
    ///
    /// `match_key` は小文字化するので大文字小文字違いは同キーになる。
    #[test]
    fn index_by_key_keeps_the_first_entry_for_a_duplicate_key() {
        let first = PathBuf::from("C:\\s\\a.txt");
        let second = PathBuf::from("c:\\s\\A.TXT");
        let first_value = 1;
        let second_value = 2;
        let entries = vec![
            (first.as_path(), &first_value),
            (second.as_path(), &second_value),
        ];
        let index = index_by_key(entries, match_key);
        assert_eq!(index.len(), 1, "同じキーは 1 件にまとまること");
        assert_eq!(
            index.get(&match_key(&first)),
            Some(&&first_value),
            "先勝ちで 1 件目が残ること"
        );
    }

    /// 索引を 1 回組んでから引くので、captured の各要素は**1 回だけ**キー化される
    /// （#2042）。旧実装（intended n 件 × captured n 件の `find`）では 64·65/2 = 2080 回
    /// キー化されるので、そちらのままだと `calls == 64` で落ちる。
    #[test]
    fn build_outcomes_keys_each_capture_once() {
        let n = 64usize;
        let items: Vec<IntendedItem> = (0..n)
            .map(|i| {
                intended(
                    &format!("C:\\s\\f{i}.txt"),
                    &format!("C:\\d\\f{i}.txt"),
                    false,
                )
            })
            .collect();
        let captured: Vec<(PathBuf, PathBuf)> = (0..n)
            .map(|i| {
                (
                    PathBuf::from(format!("C:\\s\\f{i}.txt")),
                    PathBuf::from(format!("C:\\d\\f{i}.txt")),
                )
            })
            .collect();

        let calls = std::cell::Cell::new(0usize);
        let counting_key = |p: &Path| {
            calls.set(calls.get() + 1);
            match_key(p)
        };
        let (out, _) = build_outcomes_keyed(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&HashSet::new()),
            counting_key,
        );

        assert_eq!(
            calls.get(),
            n,
            "captured の各要素は 1 回だけキー化されること（n² にならない）"
        );
        assert_eq!(out.len(), n);
        for (i, dest) in out.iter().enumerate() {
            assert_eq!(dest.dest, PathBuf::from(format!("C:\\d\\f{i}.txt")));
        }
    }

    /// **途中で止めた転送（大半が未一致・`Drop`）でも、キー化は captured の件数で済むこと（#2038）。**
    ///
    /// 上の `build_outcomes_keys_each_capture_once` は全件一致の形しか固定していない。実際に
    /// 痛かったのはキャンセル——intended n 件のうち一致が無い (n−k) 件が、旧実装の `find` では
    /// captured k 件を**毎回最後まで**走査する。6000 件中 329 件で止めた転送で完了通知が
    /// 552 秒遅れた（転送自体は即止まっていたので、利用者には「止まったのに窓が閉じない」）。
    ///
    /// 旧実装なら (64−8)×8 + 8·9/2 = 484 回キー化されるので `calls == 8` で落ちる。
    #[test]
    fn a_cancelled_transfer_keys_each_capture_once_even_when_most_items_are_uncaptured() {
        let n = 64usize;
        let k = 8usize;
        let items: Vec<IntendedItem> = (0..n)
            .map(|i| {
                intended(
                    &format!("C:\\s\\f{i}.txt"),
                    &format!("C:\\d\\f{i}.txt"),
                    false,
                )
            })
            .collect();
        // 先頭 k 件だけが運ばれたところで止まった形。
        let captured: Vec<(PathBuf, PathBuf)> = (0..k)
            .map(|i| {
                (
                    PathBuf::from(format!("C:\\s\\f{i}.txt")),
                    PathBuf::from(format!("C:\\d\\f{i}.txt")),
                )
            })
            .collect();

        let calls = std::cell::Cell::new(0usize);
        let counting_key = |p: &Path| {
            calls.set(calls.get() + 1);
            match_key(p)
        };
        let (out, _) = build_outcomes_keyed(items, &captured, Uncaptured::Drop, counting_key);

        assert_eq!(
            calls.get(),
            k,
            "未一致の intended が captured を走査し直している（キャンセルで n·k になる形）"
        );
        assert_eq!(
            out.len(),
            k,
            "運ばれた分だけが実績に残ること（未一致は落とす）"
        );
        for (i, dest) in out.iter().enumerate() {
            assert_eq!(dest.dest, PathBuf::from(format!("C:\\d\\f{i}.txt")));
        }
    }
}
