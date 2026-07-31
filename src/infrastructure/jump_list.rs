//! タスクバーのジャンプリスト登録（#799）。`ICustomDestinationList` の実装側。
//!
//! 何を載せるかは [`application::jump_list`](crate::application::jump_list) が決め、ここは
//! それを OS へ渡すだけに徹する。項目は「NextFiler 自身を引数付きで起動する」
//! `IShellLinkW` として登録し、クリックはシングルインスタンス IPC の起動引数経路（#487）へ
//! そのまま流れる。
//!
//! # UI スレッドで実行しない
//!
//! `CommitList` はシェルへのプロセス間呼び出しとユーザープロファイルへの書き込みを伴う。
//! ナビゲーションのたびに UI スレッドで待つ理由が無いので、公開は専用スレッド 1 本
//! （[`NativeJumpListPublisher`]）へ逃がして直列化する。
//!
//! # AppUserModelID を明示しない
//!
//! `ICustomDestinationList::SetAppID` は呼ばない。明示 ID を使うと、タスクバーへピン留めする
//! ショートカット側にも同じ `System.AppUserModel.ID` を書いておく必要があり（インストーラーが
//! 無い現状では担保できない）、食い違うとジャンプリストが別 ID 側に登録されて表示されない。
//! 未設定なら実行ファイルのパスから既定 ID が導出され、タスクバーのボタンと確実に一致する。

use crate::domain::error::AppError;
use crate::domain::jump_list::{
    JumpListCategory, JumpListItem, JumpListPublisher, retain_not_removed,
};
use crate::infrastructure::com_scope::ComScope;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::path::Path;
use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, SHStrDupW,
    ShellLink,
};
use windows::core::{HSTRING, Interface};

/// ツールチップ（`IShellLinkW::SetDescription`）の上限。`INFOTIPSIZE` を超える文字列を
/// 渡すと関数ごと失敗するため、長いパスは切り詰める。
const MAX_DESCRIPTION_CHARS: usize = 1000;

/// `GetArguments` 用のバッファ長。こちらが登録した引数（1 パス）しか返って来ないので、
/// 長い UNC パスを見込んで広めに取れば足りる。
const ARGUMENTS_BUF_LEN: usize = 2048;

/// ジャンプリストを専用スレッドで公開する [`JumpListPublisher`] 実装。
///
/// `publish` はチャネルへ積むだけで即座に戻る。ワーカーは受け取った時点での**最新の 1 件**
/// だけを反映する（連続した更新はまとめられる）。
pub struct NativeJumpListPublisher {
    sender: Sender<Vec<JumpListCategory>>,
}

impl NativeJumpListPublisher {
    pub fn new() -> Self {
        let (sender, receiver) = unbounded();
        if let Err(error) = std::thread::Builder::new()
            .name("jump-list".to_string())
            .spawn(move || run_worker(receiver))
        {
            // ジャンプリストは無くても困らない補助機能なので、スレッドを立てられなくても
            // 起動そのものは続ける（`expect` で落とすと、飾りのためにファイラーが使えなくなる）。
            // `receiver` はここで drop 済みなので、以後の `publish` は送信に失敗して無視される。
            log::warn!("failed to spawn the jump list worker thread; jump list disabled: {error}");
        }
        Self { sender }
    }
}

impl Default for NativeJumpListPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl JumpListPublisher for NativeJumpListPublisher {
    fn publish(&self, categories: Vec<JumpListCategory>) {
        // 受け側が落ちている（＝ワーカーが終了した）場合は諦める。ジャンプリストが
        // 更新されないだけで、ファイラーの操作には影響しない。
        let _ = self.sender.send(categories);
    }
}

/// 公開ワーカー。COM はスレッド開始時に 1 度だけ初期化する。
///
/// 送信側（`NativeJumpListPublisher`）が全て drop されるとチャネルが閉じ、ループを抜けて
/// COM を解放する。
fn run_worker(receiver: Receiver<Vec<JumpListCategory>>) {
    let _com = ComScope::new();
    while let Ok(mut categories) = receiver.recv() {
        // 溜まっている更新は捨てて最新だけを反映する（ナビゲーション連打で
        // シェルへの往復を積み上げない）。
        while let Ok(newer) = receiver.try_recv() {
            categories = newer;
        }
        if let Err(error) = commit(categories) {
            // ジャンプリストは無くても困らない補助機能なので、失敗はログのみ。
            log::debug!("failed to update the taskbar jump list: {error}");
        }
    }
}

/// ジャンプリストを `categories` の内容で置き換える。
fn commit(categories: Vec<JumpListCategory>) -> Result<(), AppError> {
    let exe = std::env::current_exe()
        .map_err(|e| AppError::InternalError(format!("実行ファイルのパスを取得できない: {e}")))?;
    // SAFETY: ワーカースレッドは `ComScope` で COM 初期化済み。生成した各インターフェイスは
    // このスコープ内でのみ使い、`windows` クレートの RAII で解放される。
    unsafe {
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER).map_err(to_err)?;
        let mut min_slots = 0u32;
        // `BeginList` はユーザーが自分で消した項目を返す。これを載せ直すと
        // `AppendCategory` が失敗するので、必ず除外してから積む。
        let removed: IObjectArray = list.BeginList(&mut min_slots).map_err(to_err)?;
        let removed_arguments = collect_arguments(&removed);
        let categories = retain_not_removed(categories, &removed_arguments);
        log::debug!(
            "jump list: {} categories, {min_slots} slots available, {} user-removed entries",
            categories.len(),
            removed_arguments.len()
        );

        // 途中で失敗したら `AbortList` で中断する。`BeginList` したまま放置すると、
        // このプロセスの以後の `BeginList` が失敗する。
        match append_all(&list, &exe, &categories) {
            Ok(()) => list.CommitList().map_err(to_err),
            Err(error) => {
                let _ = list.AbortList();
                Err(error)
            }
        }
    }
}

/// 全カテゴリを `list` へ積む。
///
/// # Safety
/// COM 初期化済みスレッドから、`BeginList` 済みの `list` に対して呼ぶこと。
unsafe fn append_all(
    list: &ICustomDestinationList,
    exe: &Path,
    categories: &[JumpListCategory],
) -> Result<(), AppError> {
    for category in categories {
        if category.items.is_empty() {
            continue;
        }
        unsafe {
            let collection: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)
                    .map_err(to_err)?;
            for item in &category.items {
                collection
                    .AddObject(&make_shell_link(exe, item)?)
                    .map_err(to_err)?;
            }
            let array: IObjectArray = collection.cast().map_err(to_err)?;
            list.AppendCategory(&HSTRING::from(&category.title), &array)
                .map_err(to_err)?;
        }
    }
    Ok(())
}

/// 項目 1 件を「NextFiler を引数付きで起動する」ショートカットにする。
///
/// 表示名は `PKEY_Title` で与える。設定しないとシェルはリンク先（＝実行ファイル）の名前を
/// 出すので、全項目が同じ名前に見える。
///
/// # Safety
/// COM 初期化済みスレッドから呼ぶこと。
unsafe fn make_shell_link(exe: &Path, item: &JumpListItem) -> Result<IShellLinkW, AppError> {
    let exe = HSTRING::from(exe);
    // SAFETY: 渡す文字列は全て NUL 終端の `HSTRING` / `PWSTR`。`PROPVARIANT` は
    // `SHStrDupW`（CoTaskMemAlloc）で確保した文字列を保持し、`PropVariantClear` で解放する。
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(to_err)?;
        link.SetPath(&exe).map_err(to_err)?;
        link.SetArguments(&HSTRING::from(quote_argument(&item.argument)))
            .map_err(to_err)?;
        link.SetDescription(&HSTRING::from(truncate_description(&item.description)))
            .map_err(to_err)?;
        // アイコンは実行ファイルのもの。シェルのフォルダーアイコン（`imageres.dll` の
        // インデックス）に頼ると OS のバージョンで番号がずれる。
        link.SetIconLocation(&exe, 0).map_err(to_err)?;

        let store: IPropertyStore = link.cast().map_err(to_err)?;
        // `PROPVARIANT` は共用体の入れ子で、`windows` クレートは型付きコンストラクタを
        // 提供しない。ゼロ初期化してから `VT_LPWSTR` + 文字列ポインタを直接書き込む。
        // 明示の `*` はコンパイラの要求（`ManuallyDrop` の自動 `DerefMut` は不可）。
        // ゼロ初期化直後なので、上書きで失われる前の値は無い。
        let mut title = PROPVARIANT::default();
        let variant = &mut *title.Anonymous.Anonymous;
        variant.vt = VT_LPWSTR;
        variant.Anonymous.pwszVal = SHStrDupW(&HSTRING::from(&item.title)).map_err(to_err)?;
        let result = store.SetValue(&PKEY_Title, &title).map_err(to_err);
        let _ = PropVariantClear(&mut title);
        result?;
        store.Commit().map_err(to_err)?;
        Ok(link)
    }
}

/// `GetRemovedDestinations` が返した項目群から起動引数を取り出す。
///
/// 読めなかった項目は黙って飛ばす（照合できないだけで、公開そのものは続行できる）。
///
/// # Safety
/// COM 初期化済みスレッドから呼ぶこと。
unsafe fn collect_arguments(array: &IObjectArray) -> Vec<String> {
    let mut arguments = Vec::new();
    // SAFETY: `array` は `BeginList` が返した有効なコレクション。
    unsafe {
        let Ok(count) = array.GetCount() else {
            return arguments;
        };
        for index in 0..count {
            let Ok(link) = array.GetAt::<IShellLinkW>(index) else {
                continue;
            };
            let mut buf = vec![0u16; ARGUMENTS_BUF_LEN];
            if link.GetArguments(&mut buf).is_err() {
                continue;
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let raw = String::from_utf16_lossy(&buf[..len]);
            // 登録時にクォートしているので、照合前に外して元のパスへ戻す。
            arguments.push(unquote_argument(&raw));
        }
    }
    arguments
}

fn to_err(error: windows::core::Error) -> AppError {
    AppError::InternalError(format!("ジャンプリストの更新に失敗: {error}"))
}

/// ツールチップを `INFOTIPSIZE` に収まる長さへ切り詰める。
fn truncate_description(description: &str) -> String {
    if description.chars().count() <= MAX_DESCRIPTION_CHARS {
        return description.to_string();
    }
    description.chars().take(MAX_DESCRIPTION_CHARS).collect()
}

/// パス 1 個をコマンドライン引数 1 個として渡せる形へクォートする。
///
/// 空白を含むパスがあるので囲みは必須。加えて **`C:\` のように `\` で終わるパスは、閉じ引用符の
/// 直前の `\` を 2 倍にする**。`CommandLineToArgvW`（`std::env::args_os` の解釈規則）は
/// `\"` を「引用符そのもの」と読むため、`"C:\"` は引数 `C:"` になり、ドライブルートを開けない。
/// 2n 個の `\` は n 個の `\` に畳まれ、続く `"` は区切りとして働く。
///
/// 引数の途中に現れる `"` は扱わない。Windows のファイル名は `"` を禁止しており、クラウド等の
/// 名前は正規 URL 側でパーセントエンコードされる（`%22`）ため、ここへは到達しない。
fn quote_argument(argument: &str) -> String {
    let trailing_backslashes = argument.len() - argument.trim_end_matches('\\').len();
    let mut quoted = String::with_capacity(argument.len() + trailing_backslashes + 2);
    quoted.push('"');
    quoted.push_str(argument);
    for _ in 0..trailing_backslashes {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

/// [`quote_argument`] の逆。前後の `"` を外し、末尾で 2 倍にした `\` を戻す。
///
/// シェルが返して来るのは登録時の文字列そのものなので、消された項目の照合は元のパスへ
/// 戻してから行う（クォート済みのまま比べると、登録側の表記を変えた瞬間に一致しなくなる）。
fn unquote_argument(argument: &str) -> String {
    let Some(inner) = argument.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return argument.to_string();
    };
    let trailing = inner.len() - inner.trim_end_matches('\\').len();
    let kept = inner.len() - trailing.div_ceil(2);
    inner[..kept].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空白を含むパスが 1 引数として渡る。
    #[test]
    fn quotes_paths_with_spaces() {
        assert_eq!(quote_argument(r"C:\My Documents"), "\"C:\\My Documents\"");
    }

    /// **`\` で終わるパスは末尾の `\` を 2 倍にする**。素直に囲むと `"C:\"` となり、
    /// `CommandLineToArgvW` が閉じ引用符をエスケープされたものと解釈して引数が壊れる。
    #[test]
    fn doubles_trailing_backslashes_before_the_closing_quote() {
        assert_eq!(quote_argument(r"C:\"), r#""C:\\""#);
        assert_eq!(quote_argument(r"\\server\share\"), r#""\\server\share\\""#);
    }

    /// 途中の `\` は触らない（`C:\a\b` の区切りを 2 倍にしてはいけない）。
    #[test]
    fn keeps_interior_backslashes_as_is() {
        assert_eq!(quote_argument(r"C:\a\b"), r#""C:\a\b""#);
    }

    /// クォートは往復する。消された項目の照合は元のパスに戻してから行うため。
    #[test]
    fn quoting_round_trips() {
        for path in [
            r"C:\",
            r"C:\a\b",
            r"C:\My Documents",
            r"\\server\share\",
            "gdrive://root:Google%20Drive",
        ] {
            assert_eq!(unquote_argument(&quote_argument(path)), path, "{path}");
        }
    }

    /// クォートされていない文字列はそのまま返す（他アプリ由来・旧版が登録した項目に備える）。
    #[test]
    fn unquoting_passes_through_unquoted_input() {
        assert_eq!(unquote_argument(r"C:\a"), r"C:\a");
        assert_eq!(unquote_argument(""), "");
    }

    /// ツールチップは上限で切り、それ以下はそのまま。
    #[test]
    fn truncates_only_overlong_descriptions() {
        let short = "C:\\a";
        assert_eq!(truncate_description(short), short);

        // マルチバイト文字でも文字数で切る（バイト境界で割らない）。
        let long: String = "あ".repeat(MAX_DESCRIPTION_CHARS + 10);
        assert_eq!(
            truncate_description(&long).chars().count(),
            MAX_DESCRIPTION_CHARS
        );
    }
}
