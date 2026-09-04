//! モーダルダイアログが親（オーナー）を無効化している間、その無効化を**入れ子で**保つ（#1973）。
//!
//! # なぜ要るか
//!
//! `EnableWindow` は真偽値で、入れ子を数えない。`DialogHelper::run_modal_loop` が入口で
//! `EnableWindow(parent, FALSE)`・出口で `TRUE` を打ち、`restore_parent_and_close` も
//! `TRUE` を打つ形だと、モーダルが 2 枚重なった状態で**内側**が閉じた時点で親の無効化が
//! 解ける。外側がまだ答えを待っているのに主ウィンドウが動く（#1973 の実測: About の上に
//! ショートカット一覧を重ねて内側だけ閉じると `IsWindowEnabled(main)` が `TRUE` に戻る）。
//!
//! 2 枚目が開く経路に利用者の入力は要らない。`run_modal_loop` は `GetMessageW` /
//! `DispatchMessageW` を回すので、**投函済みの `AppMessage` は主窓が無効でも `wnd_proc` へ
//! 配送され**、そこからもう 1 枚が開く。ワーカースレッドのモーダル（`Win32JobUiDelegate`）と
//! UI スレッドのモーダルが重なる形でも、UI スレッド 1 本の入れ子でも同じ（#1958 で対照を実測）。
//!
//! # 数ではなく「押さえているダイアログの集合」で持つ
//!
//! 解放は**同じダイアログについて 2 回走る**——`restore_parent_and_close` が閉じ、その直後に
//! `run_modal_loop` が `!IsWindow(handle)` で抜けて出口へ来る。単なるカウントだと二重減算で
//! 数が負へ振れるので、どちらか片方を消したくなる。ところが**消せない**:
//!
//! - `restore_parent_and_close` の側は消せない。再有効化は `DestroyWindow` より**前**で
//!   なければならない（無効なオーナーを残したまま破棄すると、活性化が親ではなく他アプリの
//!   ウィンドウへ飛ぶ）
//! - `run_modal_loop` の出口も消せない。`restore_parent_and_close` を通らずに閉じる経路が
//!   ある（親ごと壊れる `WM_CLOSE`・自前の `DestroyWindow`）
//!
//! そこで**ダイアログの `HWND` という同一性**で集合から外す。2 度目は集合に居ないので
//! 何も起きない no-op になり、両方の呼び出し地点をそのまま残せる。
//!
//! # ここが数えないもの
//!
//! OS のモーダル——`MessageBoxW` と `IFileDialog::Show`——は**自分でオーナーを無効化して
//! 閉じるときに戻す**ので、この集合の外にある。我々のモーダルが親を押さえている間に同じ親で
//! OS のモーダルが開閉すると、閉じた時点で親が有効に戻り、ここの記録と実際の状態がずれる。
//! 同じ症状の別経路であり、#1957 が扱ったのと同じ族（src 全体で 12 か所）。ここでは扱わない。

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};

/// 親ウィンドウ → その親を今押さえているモーダルダイアログの集合。
///
/// `HWND` は `Send` でないので `isize` で持つ。スレッドを跨ぐのは、ワーカースレッドが開く
/// モーダル（`Win32JobUiDelegate` / `auth_orchestrator::run_login`）と UI スレッドのモーダルが
/// 同じ親を押さえうるため。
static HOLDERS: LazyLock<Mutex<HashMap<isize, HashSet<isize>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `dialog` が `parent` を押さえ始めたことを記録する。**最初の 1 枚のときだけ**親を無効化する。
pub fn hold(parent: HWND, dialog: HWND) {
    let (p, d) = (parent.0 as isize, dialog.0 as isize);
    if p == 0 || d == 0 {
        return;
    }

    let is_first = {
        let mut holders = HOLDERS.lock().unwrap_or_else(|e| e.into_inner());
        let set = holders.entry(p).or_default();
        let was_empty = set.is_empty();
        set.insert(d);
        was_empty
    };

    if is_first {
        unsafe {
            let _ = EnableWindow(parent, false);
        }
    }
}

/// `dialog` が `parent` を押さえるのをやめたことを記録する。**最後の 1 枚だったときだけ**
/// 親を有効へ戻す。既に外れているダイアログを渡しても何も起きない。
///
/// 戻り値は呼び出し後の `IsWindowEnabled(parent)`——**フォーカスを親へ戻してよいか**。
/// 外側のモーダルがまだ押さえていれば `false` になり、無効なウィンドウへフォーカスを
/// 移そうとせずに済む。モードレスのダイアログ（集合に居ない）では親が元から有効なので
/// `true` になり、従来どおりフォーカスが戻る。
pub fn release(parent: HWND, dialog: HWND) -> bool {
    let (p, d) = (parent.0 as isize, dialog.0 as isize);
    if p == 0 {
        return false;
    }

    let is_last = {
        let mut holders = HOLDERS.lock().unwrap_or_else(|e| e.into_inner());
        let mut emptied = false;
        if let Some(set) = holders.get_mut(&p) {
            emptied = set.remove(&d) && set.is_empty();
        }
        if emptied {
            holders.remove(&p);
        }
        emptied
    };

    unsafe {
        if is_last {
            let _ = EnableWindow(parent, true);
        }
        IsWindowEnabled(parent).as_bool()
    }
}
