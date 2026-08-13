//! COM アパートメント初期化の RAII ガード。
//!
//! ワーカースレッドで `SHGetFileInfoW` などのシェル API を呼ぶ前に COM を初期化し、
//! スレッド終了時に確実に解放するために使う。COM 初期化は OS ランタイムへの接続で
//! あり UI の関心事ではないため infrastructure に置く。

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

/// COM の初期化とクリーンアップを RAII で管理する。
///
/// `CoInitializeEx` が `S_OK` または `S_FALSE`（同一スレッドで既に初期化済み）を返した
/// 場合のみ Drop 時に `CoUninitialize` を呼び出す。
/// `RPC_E_CHANGED_MODE` 等の失敗時は `CoUninitialize` を呼ばないため、
/// COM 初期化カウントの不整合が生じない。
pub struct ComScope {
    initialized: bool,
}

impl ComScope {
    pub fn new() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self { initialized }
    }
}

impl Default for ComScope {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! `CoInitializeEx` の戻り値と `CoUninitialize` の回数が対応していることを、
    //! **スレッドの初期化カウントの実測**で確かめる（#1592）。
    //!
    //! カウントそのものは読めないが、`CoInitializeEx` の戻り値が
    //! 「新規初期化＝`S_OK` / 既に初期化済み＝`S_FALSE`」を区別するので、
    //! 探りの 1 回で 0 か 1 以上かが判る。これを使って過剰解放と解放漏れの両方を落とす。

    use super::*;
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    /// COM 未初期化のスレッドで `f` を実行する。
    ///
    /// `cargo test` はテストスレッドを使い回すので、現在のスレッドでは他のテストが
    /// 残した初期化カウントと区別が付かない。panic は元のメッセージのまま呼び出し元へ返す。
    fn on_fresh_thread(f: impl FnOnce() + Send + 'static) {
        if let Err(payload) = std::thread::spawn(f).join() {
            std::panic::resume_unwind(payload);
        }
    }

    /// 別のアパートメントモデルで初期化済みのスレッドでは、`CoUninitialize` を**呼ばない**。
    ///
    /// `RPC_E_CHANGED_MODE` は「初期化していない」ので、それでも解放するとそのスレッドの
    /// 既存の初期化カウントを奪う。後から同じスレッドで走るコードが COM 未初期化のまま
    /// `CoCreateInstance` を撃つことになる（#1592 で消した自前 `ComGuard` の穴）。
    #[test]
    fn does_not_release_an_initialization_it_did_not_make() {
        on_fresh_thread(|| unsafe {
            // このスレッドを MTA として初期化する（カウント 1）。
            let outer = CoInitializeEx(None, COINIT_MULTITHREADED);
            assert_eq!(outer, S_OK, "新しいスレッドは COM 未初期化で始まるはず");

            // `ComScope` が要求する STA とは食い違うので、初期化は失敗する経路に入る。
            // ここで確かめているのは前提そのもの——失敗なので解放もしない。
            let changed = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            assert_eq!(
                changed, RPC_E_CHANGED_MODE,
                "MTA のスレッドで STA を要求したら RPC_E_CHANGED_MODE のはず"
            );

            drop(ComScope::new());

            // MTA の初期化が生きていれば「既に初期化済み」の S_FALSE。無条件に解放する実装だと
            // カウントが 0 へ落ちていて、新規初期化の S_OK が返る。
            let probe = CoInitializeEx(None, COINIT_MULTITHREADED);
            assert_eq!(
                probe, S_FALSE,
                "ComScope が自分で作っていない初期化を解放している"
            );

            CoUninitialize(); // probe の分
            CoUninitialize(); // outer の分
        });
    }

    /// 既に初期化済みのスレッドで受ける `S_FALSE` も、Drop で 1 回解放する。
    ///
    /// `S_FALSE` でも初期化カウントは増えるため、`S_OK` のときだけ解放する実装は
    /// カウントを 1 つ残す（#1592 で直したダイアログ 5 箇所の穴）。UI スレッドは起動時に
    /// 初期化済みなので、実アプリで通るのは常にこちらの経路。
    #[test]
    fn releases_the_nested_initialization_reported_as_s_false() {
        on_fresh_thread(|| unsafe {
            let outer = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            assert_eq!(outer, S_OK, "新しいスレッドは COM 未初期化で始まるはず");

            // S_FALSE でカウント 2 → Drop で 1 へ戻るはず。
            drop(ComScope::new());

            // 外側の分を返す。対応が取れていればここでカウントは 0（＝COM は落ちる）。
            CoUninitialize();

            // 落ちていれば新規初期化の S_OK。`ComScope` が S_FALSE を解放し損ねていると
            // カウントが 1 残っていて S_FALSE が返る。
            let probe = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            assert_eq!(probe, S_OK, "ComScope が S_FALSE の初期化を解放していない");

            CoUninitialize(); // probe の分
        });
    }
}
