use crate::domain::error::AppError;
use crate::domain::file_system::{DeleteOutcome, RestoreOutcome};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{HANDLE, HWND, PROPERTYKEY};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_FASTPROPERTIESONLY, IPropertyStore, PSGetPropertyKeyFromName,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu,
    IEnumShellItems, ILFree, IShellItem, IShellItem2, SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST,
    SEE_MASK_NOCLOSEPROCESS, SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists,
    SHELLEXECUTEINFOW, SHEmptyRecycleBinW, SHGetIDListFromObject, SHParseDisplayName, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, ShellExecuteExW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, SW_SHOW, SW_SHOWNORMAL,
};
use windows::core::{BSTR, Interface, Owned, PCSTR, PCWSTR, w};

use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;

/// 「元に戻す」の正規 verb（#563）。`InvokeCommand` へ渡すため null 終端 ASCII で持つ。
const UNDELETE_VERB: &[u8] = b"undelete\0";
/// 「完全に削除」の正規 verb（#1600）。
///
/// この 2 つがごみ箱の項目に実在することは `live_shell_tests` が実 API で確かめる。
/// **verb 名は文字列なので、間違えてもコンパイルは通り実行時に `E_INVALIDARG` が返るだけ**
/// になる。テストと実装が同じ定数を見るようにして、片方だけ直る形にしない。
const DELETE_VERB: &[u8] = b"delete\0";

pub(crate) fn execute(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    shell_execute(path, None, window, SW_SHOWNORMAL)
}

/// ごみ箱内のアイテムを元のパスへ復元する（IContextMenu の `undelete` verb, #563）。
///
/// `trash_paths` は削除時に捕捉した **ごみ箱内ファイルの実体パス**（`C:\$Recycle.Bin\<SID>\$R…`）。
/// `undelete` verb はごみ箱 **シェル名前空間** の項目にしか存在しないため、実体パスを直接
/// `SHCreateItemFromParsingName` でパースした素のファイル項目では実行できない（`E_INVALIDARG`）。
/// そこでごみ箱フォルダーを列挙し、各名前空間項目の実体パスを捕捉済み `$R` パスと突き合わせて
/// 対象を特定し、`QueryContextMenu` でメニュー（verb マップ）を初期化したうえで `undelete` を実行する。
/// ローカル FS とシェル名前空間 FS の双方から共有する。
///
/// **実績（[`RestoreOutcome`]）を `Result` と別に返す**（#1784）。この経路はジョブを起こさない
/// 同期実行で完了通知を持たないため、履歴へ積むかどうかはここで返す実績だけが決める。実績は
/// **突き合わせた項目だけ**を見る——見つからなかった項目はこの呼び出しが動かしたものではない。
///
/// # 1 件の失敗で打ち切らない（#1935）
///
/// [`AppError::RestoreFailed`] に載るのは「失敗した件数 ＋ 突き合わせで見つからなかった件数」
/// ——どちらも**戻らなかった**という同じ結果なので、利用者向けの件数としては足して 1 つに
/// する。数え方は [`apply_to_all`]。
pub(crate) fn restore_items(
    trash_paths: &[PathBuf],
    window: Option<isize>,
) -> (RestoreOutcome, Result<(), AppError>) {
    if trash_paths.is_empty() {
        return (RestoreOutcome::none(), Ok(()));
    }
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let (matched, missing) = match match_recycle_bin_items(trash_paths) {
        Ok(v) => v,
        Err(e) => return (RestoreOutcome::none(), Err(e)),
    };
    // **1 件の失敗で打ち切らない**（#1935）。ここだけ `?` で抜ける形が残っていた——元の場所が
    // 失われている項目は Explorer でも戻せないので、そこで打ち切ると**後続の戻せる項目まで
    // 巻き添え**になる。利用者から見れば「選んだうち先頭のいくつかだけ戻った」であり、テストの
    // 後始末（`Recycled`）から見れば残骸がそのままごみ箱に残る。
    let failed = apply_to_all(&matched.items, |child| {
        invoke_undelete(child, hwnd).inspect_err(|e| {
            log::warn!(
                "restore_items: 復元に失敗しました（{}）: {e}",
                display_name(child, SIGDN_NORMALDISPLAY)
            );
        })
    });
    let unrecovered = failed + missing;
    let result = if unrecovered > 0 {
        Err(AppError::RestoreFailed(unrecovered))
    } else {
        Ok(())
    };

    // **実績は戻り値ではなく実体で測る**（#1765 の恒久削除と同じ理由）。`undelete` は衝突
    // ダイアログをキャンセルされても `Ok` を返すので、戻り値からは「戻した」と「見送った」を
    // 区別できない。途中で失敗して打ち切った場合も、そこまでに戻った分はここが拾う。
    let outcome = probe_restore_outcome(&matched.paths);
    (outcome, result)
}

/// 全件に `run` を適用し、**1 件の失敗で打ち切らずに**失敗した件数を返す（#1935）。
///
/// ごみ箱の一括操作はどれもこの規則で回る。だが規則は 3 か所に**別々に**書かれていて、
/// [`restore_items`] だけが `?` で打ち切る形のまま残っていた——「打ち切らない」と doc に
/// 書いてあるのは残りの 2 つだけで、そこに書いた理由（後続の戻せる項目を巻き添えにしない）は
/// 3 つとも同じである。**同じ規則が 3 通りに書かれていれば、いずれ 1 つがずれる**ので、
/// 数え方をこの関数へ寄せて全員が通るようにした。
///
/// 失敗の報告（`log::warn!`）は `run` の中で行う。項目の名指し方が呼び出しごとに違う
/// （表示名 / 元の場所）ので、ここへ持ち上げるとどちらかが痩せる。
///
/// シェルを起こさない純粋部分なので、「打ち切らない」ことを単体テストで固定できる
/// （[`match_position`] と同じ理由）。
fn apply_to_all<T>(items: &[T], mut run: impl FnMut(&T) -> Result<(), AppError>) -> usize {
    let mut failed = 0usize;
    for item in items {
        if run(item).is_err() {
            failed += 1;
        }
    }
    failed
}

/// 戻ったことを**実際に確かめて**復元の実績を組む（#1784）。
///
/// 元の場所へ戻った項目はごみ箱から消えるので、渡された `$R` パスの不在がそのまま実績になる。
/// **1 件でも確かめられた時点で打ち切る**——記録に要るのは「1 件でも戻ったか」だけで、
/// ここは項目数ぶん回りうる経路（選択復元は UI スレッドの同期実行）。
///
/// # 在否は渡された綴りで決まる
///
/// ここが見るのは `$R` パスの実在なので、**渡された綴りが実体と同じであること**に依存する。
/// ごみ箱ビューの行のパスは上流（`ShellFileSystem`）が `OsString` で無損失に組むようになった
/// （#1789）ので、妥当な UTF-16 でない名前（#1563）でもそのまま実体を指す。潰れた綴りが渡って
/// くれば常に「不在」＝「消えた」と答えるが、**印は強気に立てる側へ倒す**方針なので、
/// キャンセルされた回に積んでしまうことはあっても、戻したのに積まないことはない。
/// [`probe_delete_outcome`] も同じ材料を使うので性質は共通。
fn probe_restore_outcome(trash_paths: &[PathBuf]) -> RestoreOutcome {
    for path in trash_paths {
        // `None`（確認そのものに失敗）も実績に数える。**印は強気に**——「戻ったかもしれない」を
        // 「何も起きなかった」へ畳むと、直後の `Z` が一つ前の無関係な操作を取り消す（#1764）。
        if vanished(path, "復元") != Some(false) {
            return RestoreOutcome::restored();
        }
    }
    RestoreOutcome::none()
}

/// ごみ箱名前空間項目の**実体パス**（`C:\$Recycle.Bin\…\$R…`）。取れなければ `None`。
///
/// **2 つの `SIGDN` を両方見る**——ごみ箱項目は `SIGDN_FILESYSPATH` と
/// `SIGDN_DESKTOPABSOLUTEPARSING` のどちらかが実体パスを返す（突き合わせ
/// [`match_recycle_bin_items`] が同じ 2 つを見ているのと同じ理由）。片方だけにすると、もう片方
/// でしか答えない項目で「測れなかった」に落ちる。
fn item_real_path(item: &IShellItem) -> Option<PathBuf> {
    display_name_os(item, SIGDN_FILESYSPATH)
        .or_else(|| display_name_os(item, SIGDN_DESKTOPABSOLUTEPARSING))
        .map(PathBuf::from)
}

/// この 1 件が**ごみ箱から消えたか**。確認そのものに失敗したら `None`（#1765 / #1784）。
///
/// 恒久削除（消えた＝失われた）と復元（消えた＝戻った）で意味は違うが、**見るものは同じ**なので
/// 規則は 1 か所に置く。`what` はログの文言だけに使う。
fn vanished(path: &Path, what: &str) -> Option<bool> {
    match path.try_exists() {
        Ok(exists) => Some(!exists),
        Err(e) => {
            log::warn!(
                "{what}の実績を確認できませんでした（{}）: {e}",
                path.display()
            );
            None
        }
    }
}

/// ごみ箱内の選択項目を恒久削除する（IContextMenu の `delete` verb, #1600）。
///
/// `trash_paths` は [`restore_items`] と同じ **ごみ箱内ファイルの実体パス**。一覧・検索結果の
/// どちらの行もこの形を持つ（シェルの `SIGDN_DESKTOPABSOLUTEPARSING` が絶対パスを返す）。
///
/// **突き合わせた項目は 1 回の `InvokeCommand` へまとめる**。項目ごとに呼ぶと、シェルの確認
/// ダイアログが選択件数ぶん出る（この verb の確認は `CMIC_MASK_FLAG_NO_UI` でも抑止できない）。
/// まとめて渡せば Explorer と同じく件数入りの確認が 1 回で済み、「すべての項目にこれを実行する」
/// も効く。
pub(crate) fn delete_recycle_bin_items(
    trash_paths: &[PathBuf],
    window: Option<isize>,
) -> (DeleteOutcome, Result<(), AppError>) {
    if trash_paths.is_empty() {
        return (DeleteOutcome::none(), Ok(()));
    }
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let (matched, missing) = match match_recycle_bin_items(trash_paths) {
        Ok(v) => v,
        Err(e) => return (DeleteOutcome::none(), Err(e)),
    };
    let mut result = Ok(());
    if !matched.is_empty() {
        result = invoke_delete(&matched.items, hwnd);
    }

    // **実績は戻り値ではなく実体で測る**（#1765）。シェルの確認で「いいえ」を選んでも
    // `InvokeCommand` は `Ok` を返すので、戻り値からキャンセルと成功は区別できない（実測）。
    // 見るのは**突き合わせた項目だけ**——見つからなかった項目はこの呼び出しが消したものでは
    // ないので、その不在を実績に数えると「他のアプリが先に消していた」が自分の実績に化ける。
    //
    // 再列挙ではなく `paths.len()` 回の存在確認にするのは、ごみ箱の列挙が実測 8170 件で
    // 数百 ms〜秒かかるため（#1571）。ここは UI スレッドの同期経路。
    let outcome = probe_delete_outcome(&matched.paths);

    // 見つからなかった項目だけを失敗として返す。verb 自体の失敗はそちらを優先する。
    if result.is_ok() && missing > 0 {
        result = Err(AppError::RecycleBinDeleteFailed(missing));
    }
    (outcome, result)
}

/// 消えたことを**実際に確かめて**削除の実績を組む（#1765）。
///
/// [`DeleteOutcome::from_progress`] の「`Ok` はそのグループの全件」という規則がここでは
/// 成り立たない——シェルはキャンセルでも `Ok` を返すため。3 つの枠の意味は
/// [`DeleteOutcome`] のとおりで、`trashed`（復元の材料）は恒久削除なので常に空:
///
/// - `deleted` … **消えたと確かに言える**もの。存在確認が「無い」と答えたものだけを載せる。
/// - `deleted_any` … **実変更の印**。確認そのものに失敗した項目があれば、名指しできなくても
///   立てる（消えているかもしれないものを「何も起きなかった」に畳むと、直後の Undo が
///   一つ前の無関係な操作を取り消す）。
fn probe_delete_outcome(paths: &[PathBuf]) -> DeleteOutcome {
    let mut deleted = Vec::new();
    let mut unknown = false;
    for path in paths {
        match vanished(path, "削除") {
            Some(true) => deleted.push(path.clone()),
            Some(false) => {}
            None => unknown = true,
        }
    }
    DeleteOutcome {
        trashed: Vec::new(),
        deleted_any: unknown || !deleted.is_empty(),
        deleted,
    }
}

/// 実体パス群に対応する**ごみ箱名前空間項目**を集める（復元 #1326 と恒久削除 #1600 で共有）。
///
/// 返すのは `(見つかった項目, 見つからなかった件数)`。`undelete` verb はごみ箱名前空間の項目に
/// しか存在しないため、実体パスを直接 `SHCreateItemFromParsingName` でパースした素のファイル
/// 項目では実行できない（`E_INVALIDARG`）。`delete` verb も同じで、素のファイルとして消すと
/// 対になる `$I…`（元のパスと削除日時）が取り残される。だから**どちらもこの突き合わせを通る**。
///
/// 列挙は先に全件済ませる（#1326）。以前は「対象が揃った時点で `Next` をやめる」形だったが、
/// `undelete` は列挙中のごみ箱の中身を書き換えるため、列挙子を進めながら復元していた。
/// 重い `GetDisplayName` はこのループ内なので、早期打ち切りは実質そのまま効く。
///
/// # キーは**両側とも生の UTF-16**（#1785）
///
/// 以前はここだけ `display_name`（`PWSTR::to_string()` の厳密変換）でキーを作っていた。
/// 妥当な UTF-16 でない名前（#1563）では変換が失敗し `unwrap_or_default()` で**空文字列**へ
/// 畳まれるため、生の UTF-16 のまま捕捉されている `trash_paths` 側と一致しない——復元も恒久
/// 削除も「ごみ箱に見つかりませんでした」で失敗する。実測でも、拡張子に未対サロゲートを持つ
/// ファイル（`$R` 名は**拡張子だけ**を元の名前から引き継ぐ）で `missing == 1` になった。
fn match_recycle_bin_items(
    trash_paths: &[PathBuf],
) -> Result<(MatchedRecycleBinItems, usize), AppError> {
    // 残り対象（照合キー, 元のパス）。名前空間項目にマッチしたら除去する。キーは列挙の外で
    // 一度だけ組む——ここは項目数ぶん回る（実測 8170 件）UI スレッドの同期経路なので、
    // 子ごとに畳み直すと選択件数 × 項目数の文字列変換になる。
    let mut remaining: Vec<(MatchKey, PathBuf)> = trash_paths
        .iter()
        .map(|p| (MatchKey::of_path(p), p.clone()))
        .collect();

    let mut matched = MatchedRecycleBinItems::with_capacity(trash_paths.len());
    for child in enumerate_recycle_bin()? {
        if remaining.is_empty() {
            break;
        }
        // 名前空間項目の実体パスを、捕捉済みの $R パスと突き合わせる。ごみ箱項目は
        // FILESYSPATH と DESKTOPABSOLUTEPARSING のいずれかが実体パスを返すため両方を見る。
        let names = [
            display_name_os(&child, SIGDN_FILESYSPATH),
            display_name_os(&child, SIGDN_DESKTOPABSOLUTEPARSING),
        ];
        if let Some(pos) = match_position(&remaining, &names) {
            matched.items.push(child);
            matched.paths.push(remaining.swap_remove(pos).1);
        }
    }
    Ok((matched, remaining.len()))
}

/// 名前空間項目の表示名群が、どの残り対象を指すか（#1785）。シェルを起こさない純粋部分。
///
/// # 照合は**生の UTF-16 一本**（#1789）
///
/// 突き合わせる両側とも、綴りは生の UTF-16 である。
///
/// - Undo（削除時に捕捉した `$R` パス）は**生の UTF-16 のまま**（#1563）。
/// - ごみ箱ビュー・その検索結果の行も**生の UTF-16**。`ShellFileSystem` が解析名を
///   `OsString` で組むようになった（#1789）。利用者が通る復元・恒久削除の入口はこちら
///   （`handle_restore_items` / 削除はどちらも選択行のパスを渡す）。
///
/// 比較は [`path_identity::same_wide`]（`CompareStringOrdinal` の大文字小文字非区別）で
/// **コードユニット列のまま**行う。未対サロゲートだけが違う 2 件を取り違えない。
///
/// # なぜ lossy へ畳む 2 段目を置かないか
///
/// #1785 では、上流（`ShellFileSystem`）が行パスを潰していたぶんを拾うために「駄目なら両側を
/// lossy へ畳んで再照合する」段を持っていた。#1789 で上流が潰さなくなったので不要になった
/// ——が、**単に不要になっただけでなく、置いておくと有害**である。畳んだキーでは未対サロゲート
/// だけが違う 2 件が同じキーになり、`position` は**最初の一致**を返す。つまり取り違えたまま
/// 「見つかった」と答え、**無関係な項目を恒久削除する**。
///
/// 万一まだ潰れた綴りを渡してくる入口が残っていたとしても、畳む段はそれを**正しく**しない
/// ——黙って別の項目に当てるだけである。ここで一致しなければ `missing` が立ち、利用者は
/// 「ごみ箱に見つかりませんでした」を受け取る。**取り違えるより見つからないほうがよい。**
///
/// # 名前が取れなかった項目は**何にも一致しない**
///
/// `GetDisplayName` の失敗（`None`）と長さ 0 は、どちらも「この項目を名指しできなかった」で
/// あって「空という名前」ではない。空同士を一致させると、**名指しできなかった項目同士が
/// 結び付いて無関係な項目を恒久削除する**。今は空の捕捉が `build_trashed_items` で落ちるので
/// 残り対象に空は入らないが、その事情はここの外にあるので、この関数自身で塞ぐ。
///
/// [`path_identity::same_wide`]: crate::infrastructure::path_identity::same_wide
fn match_position(
    remaining: &[(MatchKey, PathBuf)],
    names: &[Option<std::ffi::OsString>],
) -> Option<usize> {
    let keys: Vec<MatchKey> = names
        .iter()
        .flatten()
        .map(|n| MatchKey::of_path(Path::new(n)))
        .filter(|k| !k.is_unnamed())
        .collect();
    if keys.is_empty() {
        return None;
    }

    remaining
        .iter()
        .position(|(t, _)| !t.is_unnamed() && keys.iter().any(|k| t.same_raw(k)))
}

/// 突き合わせ 1 件ぶんのキー（#1785）。**生の UTF-16 コードユニット列**（#1789）。
///
/// 列挙の中——ごみ箱の項目数ぶん回るループ——で作り直さずに済むよう、残り対象ぶんは
/// ループの外で一度だけ組む。
struct MatchKey {
    raw: Vec<u16>,
}

impl MatchKey {
    fn of_path(path: &Path) -> Self {
        Self {
            raw: crate::infrastructure::path_identity::wide(path),
        }
    }

    /// 名指しできなかった（長さ 0）。空同士を一致させないための判定。
    fn is_unnamed(&self) -> bool {
        self.raw.is_empty()
    }

    fn same_raw(&self, other: &Self) -> bool {
        crate::infrastructure::path_identity::same_wide(&self.raw, &other.raw)
    }
}

/// 突き合わせで見つかったごみ箱名前空間項目と、**それに対応する実体パス**。
///
/// パスを併せて持つのは、恒久削除の実績を実体の存在で測るため（#1765）。名前空間項目
/// （`IShellItem`）からは消えたかどうかを問い合わせられない——削除後の `GetDisplayName` は
/// 成功しうるし、突き合わせに使った実体パスのほうが「消えたか」を直接表す。
struct MatchedRecycleBinItems {
    items: Vec<IShellItem>,
    /// `items` と**同じ順序・同じ長さ**の実体パス（`C:\$Recycle.Bin\…\$R…`）。
    paths: Vec<PathBuf>,
}

impl MatchedRecycleBinItems {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
            paths: Vec::with_capacity(capacity),
        }
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// ごみ箱の全項目を元のパスへ復元する（#1326）。
///
/// [`restore_items`] と違い突き合わせる対象を持たないので、列挙した項目すべてに `undelete` を
/// 実行する。**1 件の失敗で打ち切らない**——元の場所が失われている項目（削除元のフォルダーごと
/// 消えている等）は Explorer でも復元できず、そこで止めると後続の復元できる項目まで巻き添えに
/// なる。失敗件数だけを集めて最後にまとめて返す。
///
/// **実績（[`RestoreOutcome`]）を `Result` と別に返す**（#1784）。この経路は
/// [`restore_items`] と違いジョブを通るが、`Result` が実変更を表さないのは同じ——このコマンドは
/// **空のごみ箱でも実行できる**（`needs_recycle_bin`）ので、成功で代用すると 1 件も無いのに
/// 履歴へ積まれる。
pub(crate) fn restore_all_items(window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>) {
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let children = match enumerate_recycle_bin() {
        Ok(v) => v,
        Err(e) => return (RestoreOutcome::none(), Err(e)),
    };

    let mut outcome = RestoreOutcome::none();
    // **1 件の失敗で打ち切らない**（数え方は [`apply_to_all`]）。
    let failed = apply_to_all(&children, |child| {
        // 実績を測る材料は **`undelete` の前**に取る。戻った項目はごみ箱から消えるので、後から
        // 名前空間項目を解決し直しても実体パスは得られない。1 件でも戻ったと分かったら以降は
        // 取らない——`GetDisplayName` は項目数ぶん効く（実測 8170 件）。
        let probe = (!outcome.restored_any)
            .then(|| item_real_path(child))
            .flatten();
        invoke_undelete(child, hwnd).inspect_err(|e| {
            log::warn!(
                "restore_all_items: 復元に失敗しました（{}）: {}",
                display_name(child, SIGDN_NORMALDISPLAY),
                e
            );
        })?;
        if !outcome.restored_any {
            // 実体で測る（#1765）。実体パスを取れなかった項目だけは `Ok` を代用する——測れない
            // ことを「何も起きなかった」へ畳まない（#1764 と同じ規則）。
            outcome.restored_any = probe.is_none_or(|p| vanished(&p, "復元") != Some(false));
        }
        Ok(())
    });

    if failed > 0 {
        return (outcome, Err(AppError::RestoreFailed(failed)));
    }
    (outcome, Ok(()))
}

/// [`items_deleted_under`] が持ち帰るもの。
///
/// 掃き出しは「当たった項目」だけでは足りない——**列挙に出なかった項目が在るか**を呼び出し側が
/// 判断するための母数（[`on_volume`](Self::on_volume)）も要る（#1953）。
pub(crate) struct DeletedUnder {
    /// 「元の場所」が `root` 配下だった項目の実体パス（`$R…`）。
    pub(crate) paths: Vec<PathBuf>,
    /// 実体パスを解決できなかった件数。
    pub(crate) unresolved: usize,
    /// 列挙が返した項目のうち、**`volume` のごみ箱に在る**ものの件数（#1953）。
    ///
    /// 呼び出し側は同じディレクトリを素の `read_dir` で数えて、この値と突き合わせる。
    pub(crate) on_volume: usize,
}

/// 「元の場所」が `root` 配下にあるごみ箱項目の**実体パス（`$R…`）を集める**
/// （#1920 / #1922。**テストの掃き出し専用**）。
///
/// `volume` は `root` が在るボリュームのルート（`C:\` 等）。当たり判定には使わず、
/// [`DeletedUnder::on_volume`] を数えるためだけに要る——**呼び出し側が素の `read_dir` で
/// 数える相手と同じボリュームでなければ突き合わせにならない**ので、どちらのボリュームかは
/// 呼び出し側が決めて渡す（#1953。ここで `root` から導き直すと、導き方が 2 か所になる）。
///
/// # 集めるだけで、ここでは消さない（#1922）
///
/// 以前はここで [`invoke_undelete`] して元の場所へ戻していた。だが**シェルの verb 実行は
/// 進捗集約（class `OperationStatusWindow`）へ登録される**——抑止する手段が無く
/// （`CMIC_MASK_FLAG_NO_UI` / `CMIC_MASK_NOASYNC` / `CMINVOKECOMMANDINFOEX` + `CMIC_MASK_UNICODE`
/// の 3 通りとも無効と実測）、`cargo test` の最中に「N 件の実行中のアクション」が開発者の
/// 画面へ出ていた。`IFileOperation` を直に使う経路（copy/move/delete）は `FOF_SILENT` で
/// 抑止できるが、**verb にはそれに当たるフラグが無い**。
///
/// 掃き出しは戻した実体を直後に消すので、**戻す行程そのものが要らない**。ここは選ぶだけに
/// して、`$R` と対の `$I` を素の `std::fs` で消すのは呼び出し側
/// （[`crate::tests::recycle_bin`]）が行う——ごみ箱直下を直接触る判断と、その安全弁を
/// 掃き出しの持ち主に置くため。
///
/// # なぜ `$R` パスでなく「元の場所」で選ぶのか
///
/// [`restore_items`] は削除時に捕捉した `$R` パスで突き合わせる。テストが自分で送った分は
/// それで足りる（#1786 の `Recycled`）が、**ジョブの内部で起きるごみ箱送り**——FS 跨ぎ move の
/// 出所削除（`jobs.rs`）——は捕捉結果を捨てるので、テストへは何も届かない。届く材料は
/// 「出所が自分の一時ディレクトリの下にあった」ことだけなので、突き合わせをそちらへ移す。
///
/// 目印は `TEMP_DIR_PREFIX` と PID が入った一時ディレクトリ名（#1786）なので、`root` を渡す側が
/// 他人の項目を巻き込む余地は無い。**`root` に広いパスを渡してはならない**——この関数は
/// 渡された範囲を無条件に選ぶ（消すのは呼び出し側）。
///
/// # 列挙は 1 回
///
/// 「元の場所で選ぶ → [`restore_items`] へ `$R` パスを渡す」と書くと、選ぶときと突き合わせる
/// ときで**ごみ箱を 2 回列挙する**。ごみ箱の列挙は中身に比例する（実測 8170 件で数百 ms〜秒。
/// #1571）ので、ここは選んだその場で実体パスまで取る。
///
/// # 元の場所は `System.Recycle.DeletedFrom`
///
/// PKEY 定数は windows-rs に無いので [`PSGetPropertyKeyFromName`] で名前から引く。GUID を
/// ソースへ書き写すと**綴りを間違えても静かに 0 件**になる（＝掃き出しが効かないまま緑）が、
/// 名前で引けば失敗が `Err` で出る。
pub(crate) fn items_deleted_under(root: &Path, volume: &Path) -> Result<DeletedUnder, AppError> {
    let key = deleted_from_key()?;
    let children = enumerate_recycle_bin()?;

    let mut trash = Vec::new();
    let mut unresolved = 0usize;
    let mut on_volume = 0usize;
    for child in &children {
        // SAFETY: `child` は列挙が返した有効な IShellItem。COM は呼び出し側で初期化済み。
        let Some(from) = (unsafe { deleted_from(child, &key) }) else {
            // 「元の場所」を読めない項目は、**実体パスのほうで**在り処を決める（#1953）。
            // ここだけ `GetDisplayName` を引くことになるが、読めない項目は稀なので
            // 「ごみ箱全体を舐める」形（下の節）にはならない。
            //
            // 実体パスも取れなければ母数へ**足す**側へ倒す——足りない側へ倒すと、そういう
            // 項目が 1 件でも在るマシンでは毎回「覗けなかった項目がある」と読まれ、掃き出しが
            // 目印を落とさなくなる（＝ `%TEMP%` に残骸が単調に増える #1708 への逆戻り）。
            // 足す向きの代償は、その項目のぶんだけ見落としうることだけである。
            if item_real_path(child).is_none_or(|real| is_under(&real, volume)) {
                on_volume += 1;
            }
            continue;
        };
        // `$R` は元の場所と**同じボリューム**のごみ箱へ入るので、「元の場所」のボリュームが
        // そのまま在り処を表す（実体パスを取ると項目数ぶん `GetDisplayName` が効く。下の節）。
        if is_under(&from, volume) {
            on_volume += 1;
        }
        if !is_under(&from, root) {
            continue;
        }
        // 実体パスを取るのは**当たった項目だけ**なので、ごみ箱全体を舐める `GetDisplayName`
        // にはならない（列挙は実測 8170 件。#1571）。
        match item_real_path(child) {
            Some(path) => trash.push(path),
            // **解決できなかった件数を捨てない。** 捨てると、掃き出せない残骸が 0 件の掃き出しと
            // 同じ顔をして黙って通る——「測れなかった」を「大丈夫」へ畳まない側に倒す。
            None => {
                unresolved += 1;
                log::warn!(
                    "掃き出し: ごみ箱項目の実体パスを解決できませんでした（{}）",
                    from.display()
                );
            }
        }
    }
    Ok(DeletedUnder {
        paths: trash,
        unresolved,
        on_volume,
    })
}

/// `System.Recycle.DeletedFrom` の [`PROPERTYKEY`]。
///
/// **COM 初期化を要求する**（未初期化だと `CO_E_NOTINITIALIZED`。実測）。掃き出しを使う側は
/// これを**構築時に**引いて、COM を張り忘れた回をその場で赤くする
/// （[`temp_dir`](crate::tests::recycle_bin::temp_dir)）——`Drop` の中で気付いても
/// 報告できるのは `eprintln!` だけで、残骸が黙って増える側へ倒れる。
pub(crate) fn deleted_from_key() -> Result<PROPERTYKEY, AppError> {
    let mut key = PROPERTYKEY::default();
    // SAFETY: 名前は静的な null 終端 UTF-16。`key` は有効な書き込み先。
    unsafe { PSGetPropertyKeyFromName(w!("System.Recycle.DeletedFrom"), &mut key) }.map_err(
        |e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to resolve System.Recycle.DeletedFrom: {}",
                e
            )))
        },
    )?;
    Ok(key)
}

/// ごみ箱項目の「元の場所」（削除前の**親フォルダー**）。取れなければ `None`。
///
/// 綴りは **`OsString` で無損失に**取る（#1789）。妥当な UTF-16 でない名前（#1563）を含む
/// パスを lossy へ畳むと、`root` 配下の判定が別のパスの判定に化ける。
///
/// 読み出しは [`GPS_FASTPROPERTIESONLY`]。`GPS_DEFAULT` は値を持たない項目に対して**実体へ
/// 問い合わせに行く**ので、到達できないドライブ 1 件で 513ms ブロックする（`shell_filesystem`
/// の実測）。ごみ箱の項目数ぶん回るループの中なので、ここで遅いハンドラーを踏んではならない。
///
/// # Safety
/// `item` は有効な `IShellItem` で、COM は初期化済みでなければならない。
unsafe fn deleted_from(item: &IShellItem, key: &PROPERTYKEY) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    // SAFETY: 呼び出し側の契約により `item` は有効で COM は初期化済み。`cast` /
    //         `GetPropertyStore` / `GetValue` は失敗を `Result` で返すため、この
    //         プロパティを持たない項目でも `None` へ落ちるだけ。`PROPVARIANT` と `BSTR` は
    //         どちらも RAII で解放される。
    unsafe {
        let item2 = item.cast::<IShellItem2>().ok()?;
        let store = item2
            .GetPropertyStore::<IPropertyStore>(GPS_FASTPROPERTIESONLY)
            .ok()?;
        let value = store.GetValue(key).ok().filter(|v| !v.is_empty())?;
        // `PropVariantToBSTR` 経由。`VT_LPWSTR` で入っている値もここで文字列へ寄る。
        let text = BSTR::try_from(&value).ok()?;
        // `BSTR` は `[u16]` へ `Deref` する。**`String` へは寄せない**——`to_string()` は
        // 妥当な UTF-16 でない綴りを潰す（#1789 と同じ罠）。
        let os = std::ffi::OsString::from_wide(&text);
        (!os.is_empty()).then(|| PathBuf::from(os))
    }
}

/// `path` が `root` と同じか、その配下か。
///
/// 判定は祖先を 1 段ずつ [`same_path`] で比べる。文字列の接頭辞で見ると
/// `…\nextfiler_test_1_a` が `…\nextfiler_test_1_ab` の配下に見えるし、区切り文字を足す形に
/// しても大小の非区別を自前で書く羽目になる。
///
/// [`same_path`]: crate::infrastructure::path_identity::same_path
fn is_under(path: &Path, root: &Path) -> bool {
    path.ancestors()
        .any(|a| crate::infrastructure::path_identity::same_path(a, root))
}

/// ごみ箱を空にする（#1326）。
///
/// 確認ダイアログ・進捗表示・完了音はすべてシェルに任せる（`SHERB_*` を立てない）。恒久削除の
/// 確認をアプリ側でも出すと、シェルの件数入りダイアログと合わせて同じ問いが 2 回出る。
///
/// `pszrootpath` に `None` を渡すと**全ドライブ**のごみ箱が対象になる。Explorer の
/// 「ごみ箱を空にする」と同じ挙動で、ドライブごとに分けて空にする UI は持たない。
///
/// **実績（[`DeleteOutcome`]）を `Result` と別に返す**（#1765）。履歴に積むかはこの実績だけが
/// 決めるので、判定材料を成功へ畳む前に取り出す。
///
/// **戻り値ではキャンセルを判別できない。** Windows 11 の実測では、確認ダイアログで「いいえ」を
/// 選んでも `S_OK` が返る（#1326 に記録した `HRESULT_FROM_WIN32(ERROR_CANCELLED)` は現在の
/// シェルでは返らない。実機でも、戻り値で判断すると**キャンセルしただけで `Z` が塞がれた**）。
/// そこで実績は実体で測る——呼ぶ前にごみ箱の**先頭 1 件**を標本として控え、呼んだ後にそれが
/// 消えているかを見る（[`sample_recycle_bin`]）。
///
/// - 標本が消えた → 何かは失われた（記録する）
/// - 標本が残っている → キャンセル（記録しない）
/// - 元から空 → 失うものが無い（記録しない）
///
/// 実績に載るのは [`DeleteOutcome::deleted_any`] だけ。この API は何を消したかを返さないので、
/// 名指しできるもの（`deleted`）は無い——標本 1 件を載せると「それだけが消えた」に読めてしまう。
pub(crate) fn empty_recycle_bin(window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>) {
    let hwnd = window.map(|w| HWND(w as *mut _));

    // 呼ぶ前に標本を控える。失敗しても致命ではない（下で強気側へ倒す）。
    let sample = sample_recycle_bin();
    if let Err(e) = &sample {
        log::warn!("ごみ箱の標本を取れませんでした: {e}");
    }

    // SAFETY: `hwnd` は呼び出し元のウィンドウか None。`pszrootpath` に PCWSTR::null() を渡すのは
    //         「全ドライブ」を意味する正規の指定（ドキュメント通り）。この API は同期実行で、
    //         確認ダイアログを自前で出すため UI スレッドから呼ぶ。
    let result = match unsafe { SHEmptyRecycleBinW(hwnd, PCWSTR::null(), 0) } {
        Ok(()) => Ok(()),
        // 確認ダイアログで「いいえ」を選んだだけ。**失敗ではない**ので通知もしない
        // （ここを素通しにすると、キャンセルするたび「入出力エラー」のモーダルが出る）。
        // 現在のシェルはこれを返さないが、返す環境でも成功扱いのままにする。
        Err(e) if e.code() == HRESULT_FROM_WIN32_ERROR_CANCELLED => Ok(()),
        Err(e) => Err(AppError::Io(std::io::Error::other(format!(
            "Failed to empty Recycle Bin: {}",
            e
        )))),
    };

    // 実行後の標本は**名指しできなかったときだけ**取る（常に取ると通常経路に無駄な列挙が付く）。
    let after_is_empty = match &sample {
        Ok(RecycleBinSample::Unnamed) | Err(_) => sample_recycle_bin()
            .map(|s| matches!(s, RecycleBinSample::Empty))
            .ok(),
        _ => None,
    };
    let deleted_any = empty_deleted_any(&sample, after_is_empty, result.is_ok());

    (
        DeleteOutcome {
            deleted_any,
            ..DeleteOutcome::none()
        },
        result,
    )
}

/// 「ごみ箱を空にする」で**実体が失われたか**（#1765）。判断の規則はここ 1 か所に置く。
///
/// `sample` は呼び出し**前**に控えたごみ箱の先頭 1 件（[`sample_recycle_bin`]）、
/// `api_ok` は `SHEmptyRecycleBin` が成功を返したか。
///
/// `api_ok` を主材料にしないのは、**キャンセルでも `S_OK` が返る**ため（Windows 11 で実測）。
/// 使うのは標本を取れなかったときだけで、そこでは**強気に倒す**——名指しできないだけで実体が
/// 失われていることがあり、「何も起きなかった」に畳むと直後の Undo が一つ前の無関係な操作を
/// 取り消す（#1764 の「印」の側の規則）。
fn empty_deleted_any(
    before: &Result<RecycleBinSample, AppError>,
    after_is_empty: Option<bool>,
    api_ok: bool,
) -> bool {
    match before {
        // 標本が消えていれば、何かは失われた。残っていればキャンセル。
        Ok(RecycleBinSample::Path(path)) => {
            probe_delete_outcome(std::slice::from_ref(path)).deleted_any
        }
        // 元から空なら失うものが無い。
        Ok(RecycleBinSample::Empty) => false,
        // 名指しできない／そもそも標本を取れなかったときは、**実行後にもう一度測る**。
        // ここで `api_ok` へ逃がすと、キャンセルでも成功が返るぶん空振りで積まれる（レビュー P2）。
        Ok(RecycleBinSample::Unnamed) | Err(_) => match after_is_empty {
            Some(is_empty) => is_empty,
            // 前も後も測れなかったときだけ戻り値に頼る（#1764 の「印」は強気側の枠）。
            // シェル名前空間を 2 回とも読めない状況で、取り返しのつかない削除を履歴から
            // 落とさないための最後の受け皿。
            None => api_ok,
        },
    }
}

/// ごみ箱の先頭 1 件から取った標本（#1765）。
///
/// **3 つを同じ枠に入れない**（レビュー P2）。畳むとどちらかの向きで必ず嘘になる:
///
/// - [`Empty`](Self::Empty) と [`Unnamed`](Self::Unnamed) を畳む → 項目はあるのに名指しできない
///   ときが「空」に化け、**本当に空にしたのに記録が積まれない**（直後の `Z` が一つ前の操作を
///   取り消す）。
/// - [`Unnamed`](Self::Unnamed) を「測れない＝API の成功で代用」に畳む → `SHEmptyRecycleBin` は
///   キャンセルでも成功を返すので、**キャンセルしただけで記録が積まれる**。
///
/// そこで名指しできない項目は `Unnamed` として持ち、実行後にもう一度標本を取って
/// **「空になったか」で測る**（[`empty_deleted_any`]）。
#[derive(Debug)]
pub(crate) enum RecycleBinSample {
    /// ごみ箱は空だった（失うものが無い）。
    Empty,
    /// 先頭 1 件の実体パス。これが消えたかで実績を測る。
    Path(PathBuf),
    /// 項目はあるが名前を取れなかった（`GetDisplayName` が両方とも失敗）。
    Unnamed,
}

/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)`。`SHEmptyRecycleBin` の確認ダイアログでユーザーが
/// 「いいえ」を選んだときに返る（#1326）。
const HRESULT_FROM_WIN32_ERROR_CANCELLED: windows::core::HRESULT =
    windows::core::HRESULT(0x800704C7u32 as i32);

/// ごみ箱の**先頭 1 件**を標本として取る（#1765）。空なら [`RecycleBinSample::Empty`]。
///
/// 「ごみ箱を空にする」が実際に何かを消したかを測るための標本。列挙子を 1 件だけ進めるので、
/// 全件を集める [`enumerate_recycle_bin`] とも `SHQueryRecycleBin`（実測 8170 件で 375〜530ms）
/// とも違い、件数に依らない定数コストで済む（実測 8367 件で初回 32.9ms・以降 0.2ms 未満）。
///
/// **件数ではなく「この 1 件が消えたか」で測る**のは、`SHEmptyRecycleBin` がキャンセルでも
/// `S_OK` を返すため（Windows 11 で実測。#1326 の「キャンセルは `ERROR_CANCELLED`」は
/// 現在のシェルでは成立しない）。件数の前後比較は UI スレッドには重すぎる。
///
/// **項目は取れたのに実体パスを導けなかったときは `Err`**。`Empty` に畳むと「空だった」と
/// 区別できなくなり、実体を失ったのに記録が積まれない側へ倒れる（レビュー P2）。
pub(crate) fn sample_recycle_bin() -> Result<RecycleBinSample, AppError> {
    let bin_wide: Vec<u16> = RECYCLE_BIN_PARSING_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `bin_wide` は null 終端 UTF-16。COM 初期化済みのスレッドから呼ぶ。
    let bin: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(bin_wide.as_ptr()), None) }
        .map_err(|e| {
        AppError::Io(std::io::Error::other(format!(
            "Failed to open Recycle Bin: {}",
            e
        )))
    })?;
    // SAFETY: `bin` は有効な IShellItem。BHID_EnumItems は列挙ハンドラーの正しい BHID。
    let enum_items: IEnumShellItems =
        unsafe { bin.BindToHandler(None, &BHID_EnumItems) }.map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to enumerate Recycle Bin: {}",
                e
            )))
        })?;
    let mut child: [Option<IShellItem>; 1] = [None];
    let mut fetched = 0u32;
    // SAFETY: `enum_items` は有効。1 件だけ要求する。fetched==1 のとき child[0]=Some。
    unsafe { enum_items.Next(&mut child, Some(&mut fetched)) }.map_err(|e| {
        AppError::Io(std::io::Error::other(format!(
            "Failed to read the Recycle Bin: {}",
            e
        )))
    })?;
    // **空かどうかは `fetched` だけで決める**。`Next` の契約で、0 件なら fetched == 0。
    let Some(item) = child[0].take().filter(|_| fetched == 1) else {
        return Ok(RecycleBinSample::Empty);
    };
    // ごみ箱項目は FILESYSPATH と DESKTOPABSOLUTEPARSING のいずれかが実体パスを返す
    // （突き合わせ [`match_recycle_bin_items`] と同じ規則）。**生の UTF-16 のまま**取るので、
    // 不正なサロゲートを含む名前（#1563）でも標本になる。
    Ok(sample_from_names(&[
        display_name_os(&item, SIGDN_FILESYSPATH),
        display_name_os(&item, SIGDN_DESKTOPABSOLUTEPARSING),
    ]))
}

/// 取得済み項目の表示名から標本を組む（#1765）。
///
/// **この関数は [`RecycleBinSample::Empty`] を返さない。** 空かどうかは `Next` の `fetched` だけが
/// 決める——項目は在るのに名指しできないときを `Empty` に畳むと、本当に空にしたのに記録が
/// 積まれない側へ倒れる（レビュー P2）。名前が 1 つも取れなければ
/// [`RecycleBinSample::Unnamed`] とし、これは実行後の再測定へ回す。
fn sample_from_names(names: &[Option<std::ffi::OsString>]) -> RecycleBinSample {
    for name in names.iter().flatten() {
        if !name.is_empty() {
            return RecycleBinSample::Path(PathBuf::from(name));
        }
    }
    RecycleBinSample::Unnamed
}

/// ごみ箱シェル名前空間を列挙して全項目を集める（#1326）。
///
/// 列挙しながら `undelete` すると、ごみ箱の中身が変わる最中に `IEnumShellItems` を進めることに
/// なる。**先に全件を集めてから**復元へ移ることで、列挙子の状態と実際の中身がずれない。
fn enumerate_recycle_bin() -> Result<Vec<IShellItem>, AppError> {
    let bin_wide: Vec<u16> = RECYCLE_BIN_PARSING_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `bin_wide` は null 終端 UTF-16。Shell API（SHCreateItemFromParsingName /
    //         BindToHandler / Next）は COM 初期化済みスレッドで呼ぶ必要があり、本アプリの
    //         メインスレッドは起動時に、ジョブのワーカースレッドは `ComScope` で初期化している。
    let bin: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(bin_wide.as_ptr()), None) }
        .map_err(|e| {
        AppError::Io(std::io::Error::other(format!(
            "Failed to open Recycle Bin: {}",
            e
        )))
    })?;
    // SAFETY: `bin` は有効な IShellItem。BHID_EnumItems は列挙ハンドラーの正しい BHID。
    let enum_items: IEnumShellItems =
        unsafe { bin.BindToHandler(None, &BHID_EnumItems) }.map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to enumerate Recycle Bin: {}",
                e
            )))
        })?;

    let mut items = Vec::new();
    loop {
        let mut child_arr: [Option<IShellItem>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: `enum_items` は有効。Next は child_arr/fetched を埋め、fetched==1 のとき
        //         child_arr[0]=Some。
        //
        // **`is_ok()` でループ条件にしない**（PR#1585 のレビュー指摘）。`Next` は終端の
        // `S_FALSE`（`Ok` + `fetched == 0`）とは別に、列挙の失敗も返す。両方を「抜ける条件」で
        // 束ねると、途中で失敗したときにそこまでの prefix を全件として返してしまう——
        // `restore_all_items` は残りに触れないまま `failed == 0` で成功完了するので、
        // **ごみ箱に項目が残ったまま「すべて復元しました」になる**。終端だけを正常とする。
        unsafe { enum_items.Next(&mut child_arr, Some(&mut fetched)) }.map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to enumerate Recycle Bin: {}",
                e
            )))
        })?;
        if fetched != 1 {
            break;
        }
        let Some(child) = child_arr[0].take() else {
            break;
        };
        items.push(child);
    }
    Ok(items)
}

/// ごみ箱名前空間項目に `undelete`（元に戻す）verb を実行する（#563）。
fn invoke_undelete(item: &IShellItem, hwnd: HWND) -> Result<(), AppError> {
    // SAFETY: `item` は有効な IShellItem。BHID_SFUIObject は UI オブジェクト（IContextMenu）の BHID。
    let ctx_menu: IContextMenu =
        unsafe { item.BindToHandler(None, &BHID_SFUIObject) }.map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to get IContextMenu: {}",
                e
            )))
        })?;
    invoke_verb(&ctx_menu, hwnd, UNDELETE_VERB)
}

/// `IContextMenu` に名前付き verb を実行する（#563 / #1600）。
///
/// `QueryContextMenu` で**ハンドラーのメニュー（verb マップ）を初期化してから** `InvokeCommand`
/// する必要がある（#563）。`verb` は静的な null 終端 ASCII バイト列。
fn invoke_verb(ctx_menu: &IContextMenu, hwnd: HWND, verb: &'static [u8]) -> Result<(), AppError> {
    // SAFETY: CreatePopupMenu は有効な HMENU を返す。失敗時は Err。
    let menu = unsafe { CreatePopupMenu() }.map_err(|e| {
        AppError::Io(std::io::Error::other(format!(
            "Failed to create menu: {}",
            e
        )))
    })?;

    // SAFETY: `ctx_menu`/`menu` は有効。QueryContextMenu はハンドラーの verb マップを構築する。
    //         成功 HRESULT に項目数が載るが本処理では使わない。`verb` は静的な null 終端
    //         バイト列なので、呼び出しの間ポインタは有効。
    let res = unsafe {
        let _ = ctx_menu.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL);
        let invoke_info = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd,
            lpVerb: PCSTR(verb.as_ptr()),
            nShow: 1, // SW_SHOWNORMAL
            ..Default::default()
        };
        ctx_menu.InvokeCommand(&invoke_info).map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to invoke the '{}' verb: {}",
                String::from_utf8_lossy(&verb[..verb.len().saturating_sub(1)]),
                e
            )))
        })
    };
    // SAFETY: `menu` は CreatePopupMenu で得た有効ハンドル。破棄して解放する。
    unsafe {
        let _ = DestroyMenu(menu);
    }
    res
}

/// ごみ箱名前空間項目**群**に `delete`（完全に削除）verb を実行する（#1600）。
///
/// [`invoke_undelete`] と違い項目をまとめて 1 つの `IContextMenu` にする。シェルの確認
/// ダイアログはこの verb では抑止できない（`CMIC_MASK_FLAG_NO_UI` を立てても出る、実測）ため、
/// 項目ごとに呼ぶと確認が件数ぶん出てしまう。複数項目の UI オブジェクトは
/// `IShellItemArray` 経由で取る——`IShellItem::BindToHandler` は 1 項目ぶんしか作れない。
fn invoke_delete(items: &[IShellItem], hwnd: HWND) -> Result<(), AppError> {
    // 絶対 PIDL を集める。1 つでも作れなければ全部解放して諦める（部分的に消すと、
    // 利用者から見て「選んだうち一部だけ消えた」になる）。
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(items.len());
    let mut failure = None;
    for item in items {
        // SAFETY: `item` は列挙で得た有効な IShellItem。成功時は CoTaskMemAlloc 確保の
        //         絶対 PIDL が返るので、下で ILFree する。
        match unsafe { SHGetIDListFromObject(item) } {
            Ok(pidl) if !pidl.is_null() => pidls.push(pidl),
            Ok(_) => {
                failure = Some("SHGetIDListFromObject returned a null PIDL".to_string());
                break;
            }
            Err(e) => {
                failure = Some(format!("SHGetIDListFromObject failed: {e}"));
                break;
            }
        }
    }

    let result = match failure {
        Some(message) => Err(AppError::Io(std::io::Error::other(message))),
        None => {
            let apidl: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
            // SAFETY: `apidl` は上で集めた有効な絶対 PIDL の配列で、この呼び出しの間は生存して
            //         いる。BHID_SFUIObject は UI オブジェクト（IContextMenu）の BHID。
            unsafe {
                SHCreateShellItemArrayFromIDLists(&apidl)
                    .and_then(|array| {
                        array.BindToHandler::<Option<&IBindCtx>, IContextMenu>(
                            None,
                            &BHID_SFUIObject,
                        )
                    })
                    .map_err(|e| {
                        AppError::Io(std::io::Error::other(format!(
                            "Failed to get IContextMenu for {} item(s): {}",
                            apidl.len(),
                            e
                        )))
                    })
                    .and_then(|ctx_menu| invoke_verb(&ctx_menu, hwnd, DELETE_VERB))
            }
        }
    };

    for pidl in pidls {
        // SAFETY: `pidl` は SHGetIDListFromObject が確保した有効な PIDL。上の呼び出しは
        //         同期的に終わっているので、ここで解放してよい。
        unsafe { ILFree(Some(pidl as *const _)) };
    }
    result
}

/// IShellItem の表示名を指定 SIGDN 形式で `String` として取得する（失敗時は空文字列）。
/// **ログ等の表示専用**（#1785）。
///
/// `PWSTR::to_string()` は厳密な UTF-16 デコードなので、妥当な UTF-16 でない名前（#1563）では
/// 失敗し、ここで空文字列へ畳まれる——「名前が取れなかった」と区別が付かない。同一性を測る
/// 用途（突き合わせ・捕捉）には使わず、[`display_name_os`] を通すこと。
fn display_name(item: &IShellItem, kind: SIGDN) -> String {
    // SAFETY: `item` は有効な IShellItem。GetDisplayName 成功時は CoTaskMemAlloc 確保の
    //         null 終端 UTF-16 を返すため、文字列化後に CoTaskMemFree で解放する。
    unsafe {
        match item.GetDisplayName(kind) {
            Ok(pwstr) if !pwstr.is_null() => {
                let s = pwstr.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pwstr.as_ptr() as *const _));
                s
            }
            _ => String::new(),
        }
    }
}

/// 表示名を**生の UTF-16 のまま** `OsString` で取る（#1765 レビュー）。
///
/// [`display_name`] は `String` へ厳密変換するため、**不正なサロゲートを含む名前（#1563）で
/// 変換が失敗し空文字列へ畳まれる**——「名前が取れなかった」と区別できなくなる。標本化では
/// その区別が実績の向きを決め、突き合わせ（[`match_position`]）では**そこが同一性そのもの**
/// になるので、こちらは変換で落とさない形にする。
///
/// 取れなかった（`GetDisplayName` 自体が失敗した / null）ときだけ `None`。
fn display_name_os(item: &IShellItem, kind: SIGDN) -> Option<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    // SAFETY: `item` は有効な IShellItem。GetDisplayName 成功時は CoTaskMemAlloc 確保の
    //         null 終端 UTF-16 を返す。`as_wide` の借用は解放前に `from_wide` が複製し終える。
    unsafe {
        match item.GetDisplayName(kind) {
            Ok(pwstr) if !pwstr.is_null() => {
                let name = std::ffi::OsString::from_wide(pwstr.as_wide());
                CoTaskMemFree(Some(pwstr.as_ptr() as *const _));
                Some(name)
            }
            _ => None,
        }
    }
}

/// `edit` 動詞で開く（`E`, #1886）。
///
/// **`execute` と違い、関連付けの不在（`SE_ERR_NOASSOC`）だけを型のあるエラーへ寄せる。**
/// `edit` 動詞を持つ拡張子は `open` を持つ拡張子よりずっと少なく、ここが最頻の失敗になる
/// （同一環境の実測: 関連付けの無い拡張子で 31 が返り、モーダルは出ない）。生の
/// [`AppError::Io`] のまま返すと、トーストが
/// 「入出力エラーが発生しました: ShellExecuteW failed with error code: 31」になり、
/// 利用者が次に取れる行動へ結び付かない（#1864 の「種別を消さない」と同じ観点）。
///
/// それ以外のコードは畳まずに通す。`SE_ERR_ACCESSDENIED` や `SE_ERR_FNF` を「関連付けが
/// ない」と言い換えると、原因の違う失敗が同じ文言になる。
pub(crate) fn edit(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    shell_execute_code(path, Some(windows::core::w!("edit")), window, SW_SHOW).map_err(edit_error)
}

/// `edit` 動詞で `path` を開き、**起動したプロセスのハンドルを返す**（#1458）。
///
/// リモートファイルの編集で、関連付けのエディターの終了を待つために使う。`ShellExecuteExW` に
/// `SEE_MASK_NOCLOSEPROCESS` を付けるとプロセスのハンドルが `hProcess` で返る。
///
/// - `Ok(None)`: `hProcess` が NULL。DDE での引き渡しや既存インスタンスへの転送で、**待てる
///   プロセスが無い**（失敗ではない）。呼び出し側は終了を追わず、保存の検知だけで続ける。
/// - 関連付けが無い（`SE_ERR_NOASSOC` / `ERROR_NO_ASSOCIATION`）は [`edit`] と同じく
///   [`AppError::EditActionUnavailable`]。それ以外は畳まず [`AppError::Io`]。
///
/// `SEE_MASK_FLAG_NO_UI` でシェルのエラーダイアログを出させない（失敗はこちらがトーストで返す）。
/// パスは [`shell_execute_code`] と同じく `OsStr` から直接 UTF-16 にする。
pub fn shell_edit_tracked(
    path: &Path,
    window: Option<isize>,
) -> Result<Option<Owned<HANDLE>>, AppError> {
    /// `ShellExecuteExW` 失敗時の `GetLastError` で、動詞に応えるアプリが無いことを表す。
    const ERROR_NO_ASSOCIATION: u32 = 1155;
    /// `hInstApp` が運ぶ旧式のエラーコードで、同じ意味（[`edit_error`]）。
    const SE_ERR_NOASSOC: usize = 31;

    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        // 親窓は [`edit`] と同じく渡す（関連付けの選択や昇格の UI の持ち主になる）。
        hwnd: window.map_or(HWND::default(), |w| HWND(w as *mut _)),
        lpVerb: w!("edit"),
        lpFile: PCWSTR(path_wide.as_ptr()),
        nShow: SW_SHOW.0,
        ..Default::default()
    };

    // SAFETY: `info` は `cbSize` を埋めた有効な `SHELLEXECUTEINFOW`。`lpVerb` は static な NUL 終端
    //         文字列、`lpFile` は NUL 終端で呼び出しの間は生存している。
    if let Err(error) = unsafe { ShellExecuteExW(&mut info) } {
        let hresult_code = (error.code().0 as u32) & 0xFFFF;
        return if hresult_code == ERROR_NO_ASSOCIATION || info.hInstApp.0 as usize == SE_ERR_NOASSOC
        {
            Err(AppError::EditActionUnavailable)
        } else {
            Err(AppError::Io(std::io::Error::other(format!(
                "ShellExecuteExW(edit) failed: {error} (hInstApp: {})",
                info.hInstApp.0 as usize
            ))))
        };
    }

    if info.hProcess.is_invalid() {
        Ok(None)
    } else {
        // SAFETY: `SEE_MASK_NOCLOSEPROCESS` を付けた成功呼び出しが返した、呼び出し側が閉じる責任を
        //         持つプロセスハンドル（所有権はここから `Owned` が持つ）。
        Ok(Some(unsafe { Owned::new(info.hProcess) }))
    }
}

/// [`edit`] の失敗コードを畳む。**シェルを起こさない純関数**にしてあるのは、対応そのもの
/// （31 → [`AppError::EditActionUnavailable`]）をコード値だけで検証できるようにするため。
///
/// 実際に `ShellExecuteW` を呼ぶ形で検証すると、**マシンのレジストリ状態に依存する**
/// ——Windows は任意の拡張子を登録できるので、「製品専用の綴りなら未登録」は保証にならない。
/// 登録されている環境では起動が成功して `Ok(())` が返り、テストが落ちるうえ外部アプリの窓が
/// 残る。
fn edit_error(code: usize) -> AppError {
    /// `ShellExecuteW` が「この動詞に応えるアプリがない」ときに返す値。
    const SE_ERR_NOASSOC: usize = 31;

    if code == SE_ERR_NOASSOC {
        AppError::EditActionUnavailable
    } else {
        shell_execute_error(code)
    }
}

/// OS のプロパティシートを開く（#1514）。ローカル FS とシェル名前空間 FS の双方から共有する。
///
/// `properties` verb は **`ShellExecuteW` では起動できない**。同一環境での実測で
/// `ShellExecuteW(hwnd, "properties", …)` は 31（`SE_ERR_NOASSOC`）を返し、
/// `ShellExecuteEx` + `SEE_MASK_INVOKEIDLIST` はプロパティシートの表示まで成功した。
/// プロパティシートはコンテキストメニューハンドラー（`IContextMenu`）経由でしか開けず、
/// その経路に入るにはアイテムの IDList が要る、という Win32 の仕様による。
///
/// アイテムの指定は `lpFile` の文字列ではなく **`SHParseDisplayName` で解決した PIDL**
/// （`lpIDList`）で渡す。この関数にはローカルの実体パスだけでなく、`ShellFileSystem` が持つ
/// シェルの**解析名**（ごみ箱等の `::{CLSID}\…`）も入ってくるため、パス形に依存しない
/// 指定にして 1 経路で両方を扱う。
pub(crate) fn show_properties(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    // `String` を経由すると、Windows では有効な未対サロゲートを含む名前が U+FFFD に化けて
    // 実在しないパスを解決しにいく。`OsStr` から直接 UTF-16 にする。
    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `path_wide` は null 終端 UTF-16。`pidl` は成功時に CoTaskMemAlloc 確保の
    //         ITEMIDLIST を受け取る出力引数（失敗時は書き換えられない）。
    //         SHParseDisplayName は COM 初期化済みスレッドで呼ぶ必要があり、
    //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
    unsafe { SHParseDisplayName(PCWSTR(path_wide.as_ptr()), None, &mut pidl, 0, None) }.map_err(
        |e| AppError::PathNotFound(format!("Failed to parse shell path for properties: {}", e)),
    )?;

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd,
        lpVerb: windows::core::w!("properties"),
        lpIDList: pidl as *mut std::ffi::c_void,
        nShow: SW_SHOW.0,
        ..Default::default()
    };

    // SAFETY: `info` は size を埋めた有効な SHELLEXECUTEINFOW。`lpVerb` は static な null 終端
    //         文字列、`lpIDList` は直前に得た有効な PIDL で、呼び出しの間は生存している。
    let result = unsafe { ShellExecuteExW(&mut info) };
    // SAFETY: `pidl` は SHParseDisplayName が CoTaskMemAlloc で確保したもの。呼び出しは
    //         同期的に終わっている（プロパティシート自身はシェルが別スレッドで持つ）ので、
    //         ここで解放してよい。
    unsafe { CoTaskMemFree(Some(pidl as *const _)) };

    result.map_err(|e| {
        AppError::Io(std::io::Error::other(format!(
            "ShellExecuteExW(properties) failed: {} (hInstApp: {})",
            e, info.hInstApp.0 as usize
        )))
    })
}

fn shell_execute(
    path: &Path,
    verb: Option<PCWSTR>,
    window: Option<isize>,
    show_cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
) -> Result<(), AppError> {
    shell_execute_code(path, verb, window, show_cmd).map_err(shell_execute_error)
}

/// `ShellExecuteW` を呼び、失敗時は**畳まずに生のコードを返す**（#1886）。
///
/// 呼び出し側で動詞ごとに扱いを変えられるようにするための分離で、コードを見ない
/// [`shell_execute`] は従来どおり [`AppError::Io`] へ畳む。
fn shell_execute_code(
    path: &Path,
    verb: Option<PCWSTR>,
    window: Option<isize>,
    show_cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
) -> Result<(), usize> {
    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let hwnd = window.map(|w| HWND(w as *mut _));

    // SAFETY: `path_wide` は null 終端 UTF-16 で、呼び出しのあいだ生存する。`verb` は
    //         静的な `w!` リテラルか null。戻り値は成功時に 32 より大きい擬似 HINSTANCE。
    unsafe {
        let result = ShellExecuteW(
            hwnd,
            verb.unwrap_or(PCWSTR::null()),
            PCWSTR(path_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            show_cmd,
        );

        if result.0 as usize <= 32 {
            return Err(result.0 as usize);
        }
    }
    Ok(())
}

/// 種別を見分けない失敗の既定の畳み方。
fn shell_execute_error(code: usize) -> AppError {
    AppError::Io(std::io::Error::other(format!(
        "ShellExecuteW failed with error code: {code}"
    )))
}

/// `edit` 動詞の失敗の畳み方（#1886）。**シェルは起こさない**。
///
/// 検証はコード値を [`edit_error`] へ直接与えて行う。実際に `ShellExecuteW` を呼ぶ形は
/// マシンのレジストリ状態に依存する——詳細は [`edit_error`] の doc を参照。
#[cfg(test)]
mod edit_verb_tests {
    use super::*;

    /// `edit` に応えるアプリが無いコードは、型のあるエラーへ写す（生の
    /// [`AppError::Io`] へ畳まない）。
    ///
    /// 畳んだままだとトーストが
    /// 「入出力エラーが発生しました: ShellExecuteW failed with error code: 31」になり、
    /// 利用者が次に取れる行動（関連付けを設定する）へ結び付かない。
    #[test]
    fn edit_error_maps_a_missing_association_to_its_own_error() {
        assert!(
            matches!(edit_error(31), AppError::EditActionUnavailable),
            "SE_ERR_NOASSOC は専用のエラーであるべき"
        );
    }

    /// **他のコードは畳まない。** `SE_ERR_ACCESSDENIED`（5）や `SE_ERR_FNF`（2）まで
    /// 「関連付けがない」と言い換えると、原因の違う失敗が同じ文言になる。
    #[test]
    fn edit_error_leaves_other_failures_alone() {
        for code in [2usize, 5, 8, 32] {
            assert!(
                matches!(edit_error(code), AppError::Io(_)),
                "コード {code} を関連付けの不在へ寄せてはいけない"
            );
        }
    }

    /// 「関連付けの無い拡張子で Win32 が返すコードは 31」という**環境の事実**を固定する。
    ///
    /// 既定では走らせない（`--ignored` でのみ実行）。Windows は任意の拡張子を登録できるので
    /// 「本製品専用の綴りなら未登録」は保証にならず、登録済みの環境ではこのテストが
    /// **外部アプリを起動して**落ちる。上の 2 本が対応そのものを押さえているので、CI は
    /// この事実に依存しない。
    ///
    /// 実行:
    /// `cargo test --lib edit_verb_tests::the_shell_returns_no_association -- --ignored`
    #[test]
    #[ignore = "実レジストリに依存し、拡張子が登録されていると外部アプリを起動する"]
    fn the_shell_returns_no_association_for_an_unregistered_extension() {
        use crate::tests::temp_files::TempFile;

        let file = TempFile::with_contents("probe.nfxyz1886", b"x");

        let result = edit(file.path(), None);

        assert!(
            matches!(result, Err(AppError::EditActionUnavailable)),
            "未登録の拡張子は SE_ERR_NOASSOC を返すはず: {result:?}"
        );
    }
}

/// 突き合わせのキーの規則（#1785）。シェルを起こさずに固定できる部分。
#[cfg(test)]
mod match_tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    /// 指定した未対サロゲートを**拡張子**に持つ `$R` パス。ごみ箱の `$R` 名は元の名前から
    /// 拡張子だけを引き継ぐので、不正な UTF-16 がここへ入るのはこの形（実測）。
    /// `lead` を変えると、`to_string_lossy()` を経由する実装では**同じ `U+FFFD` へ潰れて
    /// 区別できなくなる**別々のパスになる。
    fn lone_surrogate_trash_path(lead: u16) -> PathBuf {
        let mut wide: Vec<u16> = r"C:\$Recycle.Bin\S-1-5-21-1\$R056RJY."
            .encode_utf16()
            .collect();
        wide.push(lead);
        wide.extend("txt".encode_utf16());
        PathBuf::from(OsString::from_wide(&wide))
    }

    fn remaining_of(paths: &[PathBuf]) -> Vec<(MatchKey, PathBuf)> {
        paths
            .iter()
            .map(|p| (MatchKey::of_path(p), p.clone()))
            .collect()
    }

    fn name_of(path: &Path) -> Option<OsString> {
        Some(path.as_os_str().to_os_string())
    }

    /// 妥当な UTF-16 でない名前でも突き合わせが成立する（本 Issue の中核, #1785）。
    ///
    /// 修正前はここが `display_name`（`PWSTR::to_string()`）で空文字列へ畳まれ、実機で
    /// `RestoreFailed` / `RecycleBinDeleteFailed` になっていた。
    #[test]
    fn a_lone_surrogate_name_still_matches() {
        let path = lone_surrogate_trash_path(0xD83D);
        let remaining = remaining_of(std::slice::from_ref(&path));

        assert_eq!(match_position(&remaining, &[name_of(&path), None]), Some(0));
        assert_eq!(match_position(&remaining, &[None, name_of(&path)]), Some(0));
    }

    /// **未対サロゲートだけが違う 2 件を取り違えない。**
    ///
    /// `to_string_lossy()` を挟む実装ではどちらも `U+FFFD` へ潰れて同じキーになる。復元なら
    /// 別の項目が戻るだけだが、恒久削除では**別の項目を消す**。
    #[test]
    fn lone_surrogates_stay_distinct() {
        let a = lone_surrogate_trash_path(0xD800);
        let b = lone_surrogate_trash_path(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "前提: lossy 変換では区別できない 2 つのパス"
        );
        let remaining = remaining_of(&[a.clone(), b.clone()]);

        assert_eq!(match_position(&remaining, &[name_of(&a), None]), Some(0));
        assert_eq!(match_position(&remaining, &[name_of(&b), None]), Some(1));
    }

    /// 大文字小文字の綴り揺れは畳む（Windows のパスは大文字小文字を区別しない）。
    #[test]
    fn case_is_folded() {
        let stored = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1\$R056RJY.TXT");
        let remaining = remaining_of(std::slice::from_ref(&stored));
        let seen = PathBuf::from(r"c:\$recycle.bin\s-1-5-21-1\$r056rjy.txt");

        assert_eq!(match_position(&remaining, &[name_of(&seen), None]), Some(0));
    }

    /// **名指しできなかった項目同士を結び付けない。**
    ///
    /// `None`（`GetDisplayName` の失敗）も長さ 0 も「名前が取れなかった」であって「空という
    /// 名前」ではない。ここを一致させると、無関係な項目を復元・恒久削除する。
    #[test]
    fn unnamed_items_match_nothing() {
        let real = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1\$R056RJY.txt");
        let remaining = remaining_of(&[PathBuf::new(), real.clone()]);

        assert_eq!(
            match_position(&remaining, &[None, None]),
            None,
            "取れなかった"
        );
        assert_eq!(
            match_position(&remaining, &[Some(OsString::new()), None]),
            None,
            "長さ 0 は名前ではない"
        );
        assert_eq!(
            match_position(&remaining, &[name_of(&real), None]),
            Some(1),
            "空の残り対象を飛ばして本来の項目に当たる"
        );
    }

    /// **潰れた綴りは何にも一致しない**（#1789 で段 2 を撤去した結果を固定する）。
    ///
    /// #1785 の時点では上流（`ShellFileSystem`）が行のパスを `String::from_utf16_lossy` で
    /// 組んでいたので、潰れた綴りを拾う段を置いていた。#1789 で上流が潰さなくなったため、
    /// この段は「不要になった」だけでなく**有害**である——畳んだキーでは未対サロゲートだけが
    /// 違う 2 件が同じキーになり、`position` は最初の一致を返す。つまり**別の項目を恒久削除
    /// する**。畳む段があっても潰れた入口が正しくなるわけではないので、**取り違えるより
    /// 見つからないほうがよい**。
    ///
    /// このテストは、その方針を「潰れた綴りでは `None`」という等式で固定する。畳む段を
    /// 戻すと落ちる。
    #[test]
    fn a_folded_row_path_matches_nothing() {
        let raw = lone_surrogate_trash_path(0xD83D);
        let folded = PathBuf::from(raw.to_string_lossy().into_owned());
        assert!(
            folded.to_string_lossy().contains('\u{FFFD}'),
            "前提: 潰れた綴りを作れている"
        );

        // 残り対象は潰れた側、シェルの列挙が返すのは生の側。
        let remaining = remaining_of(std::slice::from_ref(&folded));
        assert_eq!(
            match_position(&remaining, &[name_of(&raw), None]),
            None,
            "潰れた綴りに当ててはいけない（取り違えて恒久削除する）"
        );
    }

    /// **潰れた綴りが混ざっていても、生で名指しできる相手を正しく取る。**
    ///
    /// 潰れた行と生の行が同じ残り対象に並ぶことはありうる（入口が混ざる場合）。潰れた側を
    /// 先に置いても、当たるのは生の側だけ。
    #[test]
    fn an_exact_match_is_taken_past_a_folded_one() {
        let raw = lone_surrogate_trash_path(0xD83D);
        let folded = PathBuf::from(raw.to_string_lossy().into_owned());
        // 潰れた側を先に置く——畳む段が残っていれば 0 が返る。
        let remaining = remaining_of(&[folded, raw.clone()]);

        assert_eq!(match_position(&remaining, &[name_of(&raw), None]), Some(1));
    }

    /// 一致しない名前では何も返さない（無関係な項目を掴まない）。
    #[test]
    fn a_different_path_does_not_match() {
        let stored = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1\$R056RJY.txt");
        let other = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1\$RZZZZZZZ.txt");
        let remaining = remaining_of(std::slice::from_ref(&stored));

        assert_eq!(match_position(&remaining, &[name_of(&other), None]), None);
    }
}

/// 一括操作の「1 件の失敗で打ち切らない」規則（#1935）。
#[cfg(test)]
mod apply_to_all_tests {
    use super::*;

    fn run_over(outcomes: &[bool]) -> (usize, Vec<usize>) {
        let mut seen = Vec::new();
        let failed = apply_to_all(outcomes, |ok| {
            seen.push(seen.len());
            if *ok {
                Ok(())
            } else {
                Err(AppError::RestoreFailed(1))
            }
        });
        (failed, seen)
    }

    /// 全部成功すれば失敗は 0 件。
    #[test]
    fn nothing_fails_when_every_item_succeeds() {
        let (failed, seen) = run_over(&[true, true, true]);
        assert_eq!(failed, 0);
        assert_eq!(seen.len(), 3, "全件に適用していない");
    }

    /// **途中の失敗で後続を巻き添えにしない。**
    ///
    /// 件数だけを見ていると、打ち切っても「失敗 1 件」で辻褄が合ってしまうので、
    /// **適用した回数**まで見る。
    ///
    /// **固定できているのは [`apply_to_all`] だけ**である。呼び出し側の配線——
    /// [`restore_items`] が `for … { invoke_undelete(child, hwnd)?; }` へ戻る変異——は
    /// ここでは捕まらない（`seen.len()` は 3 のまま）。あちらはシェルを起こす経路で、
    /// 失敗を作り出す手立てが無い。**規則の置き場所を 1 つにしたことが担保で、テストが
    /// 担保しているわけではない。**
    #[test]
    fn a_failure_in_the_middle_does_not_stop_the_rest() {
        let (failed, seen) = run_over(&[true, false, true]);
        assert_eq!(failed, 1, "失敗件数");
        assert_eq!(
            seen.len(),
            3,
            "失敗の後ろが適用されていない（打ち切っている）"
        );
    }

    /// 全部失敗しても全件に適用し、件数はその総数になる。
    #[test]
    fn every_failure_is_counted() {
        let (failed, seen) = run_over(&[false, false, false]);
        assert_eq!(failed, 3);
        assert_eq!(seen.len(), 3);
    }

    /// 空なら何も呼ばず 0 件（ごみ箱が空の回）。
    #[test]
    fn an_empty_batch_fails_nothing() {
        let (failed, seen) = run_over(&[]);
        assert_eq!(failed, 0);
        assert!(seen.is_empty());
    }
}

/// 掃き出しの範囲判定（#1920）。
#[cfg(test)]
mod sweep_tests {
    use super::*;

    /// 範囲は「同じ」と「配下」の 2 つ。**名前が接頭辞になっているだけの別物を配下と読まない。**
    ///
    /// 突き合わせる相手は**ごみ箱に入っている任意のパス**——利用者自身の項目も含む——なので、
    /// 素の文字列接頭辞で見ると `…\nextfiler_test_1_a` の掃き出しが
    /// `…\nextfiler_test_1_abc` から送られた項目まで巻き込む。
    ///
    /// （[`temp_dir`](crate::tests::recycle_bin::temp_dir) が作る**兄弟同士**はこの形にならない。
    /// `tempfile` の乱数部は固定長 6 文字なので、同じ接頭辞なら名前の長さが揃う。危ないのは
    /// あくまで一時ディレクトリの外にある任意のパスのほう。）
    #[test]
    fn the_scope_is_the_directory_itself_and_below_it_only() {
        let root = Path::new(r"C:\Temp\nextfiler_test_1_a");

        assert!(is_under(root, root), "自分自身は範囲の内");
        assert!(is_under(Path::new(r"C:\Temp\nextfiler_test_1_a\src"), root));
        assert!(is_under(
            Path::new(r"C:\Temp\nextfiler_test_1_a\src\deep"),
            root
        ));

        assert!(
            !is_under(Path::new(r"C:\Temp\nextfiler_test_1_ab"), root),
            "名前が接頭辞なだけの兄弟を配下と読んではならない"
        );
        assert!(
            !is_under(Path::new(r"C:\Temp\nextfiler_test_1_ab\src"), root),
            "その配下も同じ"
        );
        assert!(!is_under(Path::new(r"C:\Temp"), root), "親は範囲の外");
        assert!(!is_under(Path::new(r"D:\Temp\nextfiler_test_1_a"), root));
    }

    /// 大文字小文字は区別しない（シェルが返す綴りと `TempDir` の綴りが揃う保証は無い）。
    #[test]
    fn the_scope_ignores_case() {
        assert!(is_under(
            Path::new(r"C:\TEMP\NEXTFILER_TEST_1_A\SRC"),
            Path::new(r"C:\Temp\nextfiler_test_1_a")
        ));
    }

    /// プロパティ名が実在すること。
    ///
    /// 名前を間違えても**コンパイルは通る**（文字列なので）。間違えたまま気付かないと
    /// 掃き出しは常に 0 件になり、残骸が戻ったことに誰も気付かない——`verb` 名を定数で
    /// 共有している理由（[`UNDELETE_VERB`]）と同じ性質。
    ///
    /// `PSGetPropertyKeyFromName` は **COM 初期化を要求する**（未初期化だと
    /// `CO_E_NOTINITIALIZED` を返す。実測）。掃き出しを使う側も同じなので、
    /// [`SweptTempDir`](crate::tests::recycle_bin::SweptTempDir) は `ComScope` と併せて使う。
    #[test]
    fn the_deleted_from_property_name_resolves() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        deleted_from_key().expect("System.Recycle.DeletedFrom が引けない");
    }
}

/// 削除の実績を実体で測る規則のテスト（#1765）。シェルを起こさずに固定できる部分。
#[cfg(test)]
mod probe_tests {
    use super::*;

    /// 消えたものだけが `deleted` に載り、1 件でも消えていれば印が立つ。
    ///
    /// **残っている項目を `deleted` に載せてはいけない**——シェルの確認をキャンセルすると全件
    /// 残るので、そこで印が立つと「何もしていない操作」で `Z` が塞がれる。
    #[test]
    fn only_the_vanished_paths_are_counted_as_deleted() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let gone = dir.path().join("$RGONE.txt");
        let left = dir.path().join("$RLEFT.txt");
        std::fs::write(&left, b"x").expect("write");

        let all_gone = probe_delete_outcome(std::slice::from_ref(&gone));
        assert_eq!(all_gone.deleted, vec![gone.clone()]);
        assert!(all_gone.deleted_any, "消えていれば印が立つ");
        assert!(all_gone.trashed.is_empty(), "恒久削除に復元の材料は無い");

        let cancelled = probe_delete_outcome(std::slice::from_ref(&left));
        assert!(
            cancelled.deleted.is_empty() && !cancelled.deleted_any,
            "全部残っているなら実績は無い（キャンセル相当）"
        );

        let partial = probe_delete_outcome(&[gone.clone(), left.clone()]);
        assert_eq!(
            partial.deleted,
            vec![gone],
            "残った項目を消えたことにしてはいけない"
        );
        assert!(partial.deleted_any, "1 件でも消えていれば印は立つ");
    }

    /// 復元の実績も**実体で測る**（#1784）。ごみ箱から消えていれば戻ったということ。
    ///
    /// `undelete` は衝突ダイアログをキャンセルされても `Ok` を返すので、戻り値では
    /// 「戻した」と「見送った」を区別できない。ここを戻り値へ戻す変更は「全部残っている」
    /// ケースで落ちる。
    #[test]
    fn restoring_is_measured_by_the_items_leaving_the_bin() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let gone = dir.path().join("$RGONE.txt");
        let left = dir.path().join("$RLEFT.txt");
        std::fs::write(&left, b"x").expect("write");

        assert!(
            probe_restore_outcome(std::slice::from_ref(&gone)).restored_any,
            "ごみ箱から消えていれば戻った"
        );
        assert!(
            !probe_restore_outcome(std::slice::from_ref(&left)).restored_any,
            "全部残っているのはキャンセル——成功が返っていても積んではいけない"
        );
        assert!(
            !probe_restore_outcome(&[]).restored_any,
            "突き合わせが 0 件なら実績は無い（この呼び出しは何も動かしていない）"
        );
        assert!(
            probe_restore_outcome(&[left, gone]).restored_any,
            "1 件でも戻っていれば印は立つ"
        );
    }

    /// 「ごみ箱を空にする」の実績は、**実体が消えたか**で決まる（戻り値では決めない）。
    ///
    /// `SHEmptyRecycleBin` はキャンセルでも `S_OK` を返す（Windows 11 で実測。実機でも、
    /// 戻り値で判断した版はキャンセルしただけで `Z` が塞がれた）。ここを戻り値へ戻す変更は
    /// 「標本が残っている」ケースで落ちる。
    #[test]
    fn emptying_is_measured_by_the_sample_not_by_the_return_value() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let gone = dir.path().join("$RGONE.txt");
        let left = dir.path().join("$RLEFT.txt");
        std::fs::write(&left, b"x").expect("write");

        assert!(
            empty_deleted_any(&Ok(RecycleBinSample::Path(gone)), None, true),
            "標本が消えていれば実体は失われた"
        );
        assert!(
            !empty_deleted_any(&Ok(RecycleBinSample::Path(left)), None, true),
            "標本が残っているのはキャンセル——成功が返っていても積んではいけない"
        );
        assert!(
            !empty_deleted_any(&Ok(RecycleBinSample::Empty), None, true),
            "元から空なら失うものが無い"
        );
    }

    /// 名指しできない標本は、**実行後にもう一度測って**決める（レビュー P2 の 2 巡目）。
    ///
    /// ここを `api_ok` で代用すると、`SHEmptyRecycleBin` がキャンセルでも成功を返すぶん
    /// **キャンセルしただけで記録が積まれる**。逆に一律 `false` にすると、実際に空にしたのに
    /// 積まれない。どちらも実機で `Z` の挙動が狂う向きなので、両側を固定する。
    #[test]
    fn an_unnamed_sample_is_decided_by_the_state_after_the_call() {
        let unnamed = || Ok(RecycleBinSample::Unnamed);
        let unreadable = || Err(AppError::Io(std::io::Error::other("probe failed")));

        for before in [unnamed(), unreadable()] {
            assert!(
                empty_deleted_any(&before, Some(true), true),
                "空になっていれば実体は失われた（{before:?}）"
            );
            assert!(
                !empty_deleted_any(&before, Some(false), true),
                "まだ項目が残っているのはキャンセル——成功が返っていても積まない（{before:?}）"
            );
        }

        // 前も後も測れなかったときだけ戻り値に頼る（印は強気側へ）。
        assert!(
            empty_deleted_any(&unreadable(), None, true),
            "2 度とも測れないなら強気に倒す"
        );
        assert!(
            !empty_deleted_any(&unreadable(), None, false),
            "API 自体が失敗したなら実体は失われていない"
        );
    }

    /// 名前を取れなかった項目は **`Empty` ではなく `Unnamed`**（レビュー P2）。
    ///
    /// `Empty` に倒すと `empty_deleted_any` が `false` を返し、実際に空にしても記録が積まれない
    /// ——直後の `Z` が一つ前の無関係な操作を取り消す。
    #[test]
    fn a_sampled_item_without_a_name_is_unnamed_not_empty() {
        use std::ffi::OsString;

        let named = sample_from_names(&[Some(OsString::from("C:\\$Recycle.Bin\\S-1\\$RAAA.txt"))]);
        assert!(matches!(named, RecycleBinSample::Path(_)));

        // 片方だけ取れた場合も拾う（FILESYSPATH が空でも DESKTOPABSOLUTEPARSING が返る）。
        let fallback = sample_from_names(&[
            None,
            Some(OsString::from("C:\\$Recycle.Bin\\S-1\\$RBBB.txt")),
        ]);
        assert!(matches!(fallback, RecycleBinSample::Path(_)));

        // 空文字列は「名前ではない」ので採らない。
        assert!(matches!(
            sample_from_names(&[Some(OsString::new()), None]),
            RecycleBinSample::Unnamed
        ));
        assert!(matches!(
            sample_from_names(&[None, None]),
            RecycleBinSample::Unnamed
        ));
    }

    /// 対象が空（突き合わせで 1 件も見つからなかった）なら実績も空。
    #[test]
    fn nothing_matched_means_no_outcome() {
        let outcome = probe_delete_outcome(&[]);
        assert_eq!(outcome, DeleteOutcome::none());
    }
}

/// 実際のごみ箱名前空間を叩くテスト（#1600）。
///
/// ここで固定するのは**このモジュールが名前で呼んでいる verb が実在するか**という前提。
/// verb 名は文字列なので、綴りを間違えても・シェルが提供をやめても、コンパイルは通り実行時に
/// `E_INVALIDARG` が返るだけになる。#1564 も #1572 も #1604 も、実機で直接 API を叩くまで
/// 何が起きているか分からなかった。
#[cfg(test)]
mod live_shell_tests {
    use super::*;
    use crate::infrastructure::com_scope::ComScope;
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::recycle_bin::{self, Recycled};
    use windows::Win32::UI::Shell::GCS_VERBW;
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemID};

    /// `item` のコンテキストメニューが公開している**正規 verb** を集める。
    ///
    /// 表示名（「削除(&D)」）ではなく `GCS_VERBW` を見る。表示名はロケール依存で、
    /// `InvokeCommand` へ渡せるのは正規 verb のほう。
    fn canonical_verbs(item: &IShellItem) -> Vec<String> {
        // SAFETY: `item` は列挙で得た有効な IShellItem。BHID_SFUIObject は IContextMenu の BHID。
        let ctx: IContextMenu = unsafe { item.BindToHandler(None, &BHID_SFUIObject) }
            .expect("ごみ箱項目の IContextMenu は取れる");
        // SAFETY: CreatePopupMenu は有効な HMENU を返す。
        let menu = unsafe { CreatePopupMenu() }.expect("menu");
        let mut verbs = Vec::new();
        // SAFETY: `ctx` / `menu` は有効。QueryContextMenu が verb マップを構築し、以降の
        //         GetMenuItemID / GetCommandString はその範囲の id だけを参照する。
        //         `buf` は呼び出しの間だけ渡す固定長バッファで、`cchMax` にはその**要素数**を
        //         渡す（`GCS_VERBW` の `cchMax` はバイト数ではなく文字数。`buf.len() * 2` を
        //         渡すと、ハンドラーには 128 要素のバッファーへ 256 文字書けると伝わる）。
        unsafe {
            let _ = ctx.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL);
            for i in 0..GetMenuItemCount(Some(menu)) {
                let id = GetMenuItemID(menu, i);
                // 実コマンドの id だけを `GetCommandString` へ渡す。サブメニューは `u32::MAX`、
                // セパレーターは識別子を持たない（`0` が返る）ので、どちらも落とす——`0` を
                // 通すと下の `id - 1` が debug ビルドで underflow して panic する。
                if id == 0 || id == u32::MAX {
                    continue;
                }
                let mut buf = [0u16; 128];
                // `idcmd` は QueryContextMenu へ渡した idCmdFirst からのオフセット。
                if ctx
                    .GetCommandString(
                        (id - 1) as usize,
                        GCS_VERBW,
                        None,
                        windows::core::PSTR(buf.as_mut_ptr() as *mut u8),
                        buf.len() as u32,
                    )
                    .is_ok()
                {
                    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    verbs.push(String::from_utf16_lossy(&buf[..end]));
                }
            }
            let _ = DestroyMenu(menu);
        }
        verbs
    }

    /// ごみ箱の項目は `delete` と `undelete` を持ち、`rename` は**持たない**。
    ///
    /// - `delete` が在ることが、[`delete_recycle_bin_items`] の前提（#1600）。
    /// - `rename` が無いことが、`command_registry` の `needs_deletable_target` で削除だけを
    ///   開き、名前の変更を [`needs_writable_target`] のまま据え置いた根拠。
    ///
    /// 自分でごみ箱へ送った項目だけを見る。利用者のごみ箱の中身に依存させない（空のごみ箱で
    /// 黙って通る形にすると、この等式は何も守らなくなる）。**`delete` は実行しない**——この
    /// verb はシェルの確認ダイアログを出し（`CMIC_MASK_FLAG_NO_UI` でも抑止されない、実測）、
    /// 自動実行ではそこで止まる。
    ///
    /// 後始末は [`Recycled`] の `Drop` が行う。以前はここの**最後の 1 行**で `restore_items` を
    /// 呼んでいたので、途中の `assert!` で落ちた回は実ごみ箱に残っていた（#1786）。
    ///
    /// **`undelete` も実行しない**（#2683）。verb の実行はシェルの進捗集約
    /// （`OperationStatusWindow`）へ登録され、抑止する手段が無い（[`items_deleted_under`] の
    /// doc）。実 `undelete` が効くことは手動実行の
    /// [`the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row`] が確かめる。
    #[test]
    fn a_recycled_item_exposes_delete_but_not_rename() {
        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();
        let file = dir.path().join("nextfiler_verb_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (trash, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash_paths: Vec<PathBuf> = trash.trash_paths();
        assert_eq!(
            trash_paths.len(),
            1,
            "ごみ箱内パスを捕捉できていない（#563 の捕捉が壊れると本テストは対象を見失う）"
        );

        let (matched, missing) = match_recycle_bin_items(&trash_paths).expect("ごみ箱を列挙できる");
        assert_eq!(missing, 0, "送ったばかりの項目がごみ箱で見つからない");
        let verbs = canonical_verbs(&matched.items[0]);

        // **実装が渡す定数そのもの**と突き合わせる。ここで文字列リテラルを書き直すと、
        // 実装の綴りを変えてもテストは緑のままになる。
        for verb in [DELETE_VERB, UNDELETE_VERB] {
            let name = std::str::from_utf8(&verb[..verb.len() - 1]).expect("ASCII");
            assert!(
                verbs.iter().any(|v| v == name),
                "ごみ箱項目に {name} verb が無い（得られたのは {verbs:?}）"
            );
        }
        assert!(
            !verbs.iter().any(|v| v == "rename"),
            "ごみ箱項目に rename verb がある——名前の変更を開く判断を見直すこと（{verbs:?}）"
        );
    }

    /// 妥当な UTF-16 でない名前のごみ箱項目でも突き合わせが成立すること（#1785）。
    ///
    /// **`$R` 名が元の名前から引き継ぐのは拡張子だけ**なので、不正な UTF-16 がごみ箱内パスへ
    /// 入るのは拡張子に含まれるときに限られる（本テストがその前提ごと固定する——引き継ぎ方が
    /// 変われば `has_lone_surrogate` の assert が落ちて気づける）。
    ///
    /// 修正前はここが `missing == 1` になり、実機では `RestoreFailed(1)` として利用者に見えた。
    /// 突き合わせまでを測り、`undelete` そのものは実行しない（#2683。理由と代わりの検査は
    /// [`a_recycled_item_exposes_delete_but_not_rename`] の doc）。
    #[test]
    fn an_item_with_a_lone_surrogate_name_is_matched() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();
        // 拡張子に未対サロゲートを持つ名前（`$R` 名へ引き継がれる唯一の部分）。
        let mut wide: Vec<u16> = "nextfiler_surrogate_probe.".encode_utf16().collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let file = dir.path().join(std::ffi::OsString::from_wide(&wide));
        std::fs::write(&file, b"x").expect("write");

        let (trash, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash_paths: Vec<PathBuf> = trash.trash_paths();
        assert_eq!(
            trash_paths.len(),
            1,
            "ごみ箱内パスを捕捉できていない（#563 の捕捉が壊れると本テストは対象を見失う）"
        );
        let has_lone_surrogate = trash_paths[0]
            .as_os_str()
            .encode_wide()
            .any(|c| (0xD800..0xE000).contains(&c));
        assert!(
            has_lone_surrogate,
            "ごみ箱内パスに未対サロゲートが残っていない（{:?}）——\
             `$R` 名が拡張子を引き継がなくなったなら、本テストは #1785 を測れていない",
            trash_paths[0]
        );

        let (matched, missing) = match_recycle_bin_items(&trash_paths).expect("ごみ箱を列挙できる");
        assert_eq!(
            missing, 0,
            "妥当な UTF-16 でない名前の項目が突き合わせで見つからない（#1785）"
        );
        assert_eq!(matched.items.len(), 1);
    }

    /// **ごみ箱ビューの行のパスから突き合わせが成立すること**（利用者が通る入口, #1785）。
    ///
    /// 復元（`handle_restore_items`）も恒久削除も、渡すのは選択行のパスである。その行は
    /// `ShellFileSystem` が組む。#1785 の時点では解析名が `String::from_utf16_lossy` を通って
    /// いて**未対サロゲートが `U+FFFD` へ潰れて**おり、突き合わせ側に lossy へ畳む 2 段目を
    /// 置いて回避していた。#1789 で上流が `OsString` で無損失に組むようになったので、
    /// **行のパスが生のままである**ことと、**生一本の照合で一致する**ことをここで固定する。
    ///
    /// 行が再び潰れるようになれば `U+FFFD` の assert が落ちる。2 段目はもう無いので、
    /// 潰れた行はそのまま `missing` になる——**取り違えるより見つからないほうがよい**
    /// （[`match_position`] のコメント参照）。
    #[test]
    fn a_lone_surrogate_row_from_the_recycle_bin_view_is_matched() {
        use crate::domain::file_system::collect_directory;
        use crate::infrastructure::shell_filesystem::ShellFileSystem;
        use std::os::windows::ffi::OsStringExt;

        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();
        let mut wide: Vec<u16> = "nextfiler_surrogate_row_probe.".encode_utf16().collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let file = dir.path().join(std::ffi::OsString::from_wide(&wide));
        std::fs::write(&file, b"x").expect("write");

        let (trash, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("ごみ箱へ送れる");
        let trash_paths: Vec<PathBuf> = trash.trash_paths();
        assert_eq!(trash_paths.len(), 1, "ごみ箱内パスを捕捉できていない");

        // ごみ箱ビューと同じ経路で列挙し、送ったばかりの項目の行を拾う。`$R` 名のタグ部分は
        // 削除ごとに一意なので、利用者のごみ箱の中身に依存しない。
        let tag: String = trash_paths[0]
            .file_stem()
            .expect("$R 名")
            .to_string_lossy()
            .into_owned();
        let rows = collect_directory(&ShellFileSystem::new(), Path::new(RECYCLE_BIN_PARSING_NAME))
            .expect("ごみ箱を列挙できる");
        let row = rows
            .iter()
            .find(|r| r.path.to_string_lossy().contains(&tag))
            .unwrap_or_else(|| panic!("送った項目の行が見つからない（tag={tag}）"));

        // 潰れているかは**コードユニット列**で見る。`to_string_lossy()` は生のままの未対
        // サロゲートも `U+FFFD` へ写すので、そちらで判定すると正しい行を「潰れている」と読む。
        assert!(
            !crate::infrastructure::path_identity::wide(&row.path).contains(&0xFFFD),
            "行のパスに置換文字が入っている（上流が解析名を lossy で組んでいる, #1789）: {:?}",
            row.path
        );
        assert!(
            crate::infrastructure::path_identity::same_path(&row.path, &trash_paths[0]),
            "行のパスが実体（{:?}）と綴りごと一致しない: {:?}",
            trash_paths[0],
            row.path
        );

        let (matched, missing) =
            match_recycle_bin_items(std::slice::from_ref(&row.path)).expect("ごみ箱を列挙できる");
        assert_eq!(
            missing, 0,
            "ビューの行から突き合わせできない——復元・恒久削除の主経路が直っていない（#1785）"
        );
        assert_eq!(matched.items.len(), 1);
    }

    /// **実 `undelete` verb で元の場所へ戻せること**——普通の名前の項目と、ごみ箱ビューの行から
    /// 拾った未対サロゲート名の項目を、1 回の [`restore_items`] で（#2683 で上の 3 本から移した）。
    /// 以前は「未対サロゲート × `$R` パス」でも実 `undelete` を回していたが、それは省いた——
    /// 突き合わせ（[`match_recycle_bin_items`]）は 3 通りとも既定のテストに残っており、突き合わせた
    /// 後の verb の呼び出しは入口のパスの形によらず同じだから。
    ///
    /// # 手動実行（`#[ignore]`）にしてある理由
    ///
    /// verb の実行はシェルの進捗集約（class `OperationStatusWindow`）へ登録され、抑止する手段が
    /// 無い（[`items_deleted_under`] の doc。別デスクトップへ移したスレッドから叩いても、窓は
    /// シェル自身のスレッドが既定のデスクトップに作る——#2683 で実測）。既定の `cargo test` に
    /// 置くと、実行のたびに開発者の画面へ進捗窓が出る。**`undelete` の呼び出し方を変えたら
    /// 手で回す**:
    ///
    /// ```text
    /// cargo test --lib -- --ignored the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row
    /// ```
    ///
    /// verb を叩くテストを `#[ignore]` 無しで足すと `tests/shell_verb_test_ignored_test.rs` が
    /// 赤くなる。
    #[test]
    #[ignore = "シェルの進捗窓（OperationStatusWindow）が出るため手動実行（#2683）"]
    fn the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row() {
        use crate::domain::file_system::collect_directory;
        use crate::infrastructure::shell_filesystem::ShellFileSystem;
        use std::os::windows::ffi::OsStringExt;

        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();
        let plain = dir.path().join("nextfiler_undelete_probe.txt");
        let mut wide: Vec<u16> = "nextfiler_undelete_surrogate_probe."
            .encode_utf16()
            .collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let surrogate = dir.path().join(std::ffi::OsString::from_wide(&wide));
        for file in [&plain, &surrogate] {
            std::fs::write(file, b"x").expect("write");
        }

        let (trash, result) =
            Recycled::send(&LocalFileSystem::new(), &[plain.clone(), surrogate.clone()]);
        result.expect("ごみ箱へ送れる");
        let trash_paths: Vec<PathBuf> = trash.trash_paths();
        assert_eq!(trash_paths.len(), 2, "ごみ箱内パスを捕捉できていない");
        // `$R` 名は拡張子を引き継ぐので、未対サロゲートの側だけが UTF-8 に写せない。
        let surrogate_trash = trash_paths
            .iter()
            .find(|p| p.to_str().is_none())
            .expect("未対サロゲートを持つ `$R` パスがある")
            .clone();

        // 未対サロゲートの側は**ビューの行のパス**を渡す（`handle_restore_items` が選択行から
        // 渡すのと同じ材料）。
        let tag: String = surrogate_trash
            .file_stem()
            .expect("$R 名")
            .to_string_lossy()
            .into_owned();
        let rows = collect_directory(&ShellFileSystem::new(), Path::new(RECYCLE_BIN_PARSING_NAME))
            .expect("ごみ箱を列挙できる");
        let row = rows
            .iter()
            .find(|r| r.path.to_string_lossy().contains(&tag))
            .unwrap_or_else(|| panic!("送った項目の行が見つからない（tag={tag}）"));
        let plain_trash = trash_paths
            .iter()
            .find(|p| p.to_str().is_some())
            .expect("普通の名前の `$R` パスがある")
            .clone();

        let (outcome, result) = restore_items(&[plain_trash, row.path.clone()], None);
        result.expect("元の場所へ戻せる");
        assert!(plain.exists(), "普通の名前の項目が復元されていない");
        assert!(
            surrogate.exists(),
            "ビューの行から渡した項目が復元されていない"
        );
        // 実績が立つこと（#1784）。ここが立たないと履歴に何も積まれず、直後の `Z` が一つ前の
        // 無関係な操作を取り消す。**実体が戻ったかとは別に測る**——`Ok` は実績を意味しない。
        assert!(
            outcome.restored_any,
            "戻ったのに実績が立っていない（#1784）"
        );
    }
}
