//! COM アパートメント初期化の RAII ガード。
//!
//! ワーカースレッドで `SHGetFileInfoW` などのシェル API を呼ぶ前に COM を初期化し、
//! スレッド終了時に確実に解放するために使う。COM 初期化は OS ランタイムへの接続で
//! あり UI の関心事ではないため infrastructure に置く。

use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
};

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
        Self::with_model(COINIT_APARTMENTTHREADED)
    }

    /// MTA で初期化する（WPD、#1401）。STA で初期化済みのスレッドでは `RPC_E_CHANGED_MODE` で
    /// 失敗し、何もしない（解放もしない）——契約は [`new`](Self::new) と同じ。
    pub fn new_mta() -> Self {
        Self::with_model(COINIT_MULTITHREADED)
    }

    fn with_model(model: COINIT) -> Self {
        let initialized = unsafe { CoInitializeEx(None, model).is_ok() };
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

    /// 現在のスレッドが COM 初期化済みかを、カウントを変えずに測る。
    ///
    /// 探りの `CoInitializeEx` は「未初期化＝`S_OK`（新規）／初期化済み＝`S_FALSE`」を
    /// 区別する。探り自身がカウントを 1 増やすので、その場で 1 回返して元へ戻す。
    ///
    /// **測るのは解放の直後**にする。最後にカウントが 0 かどうかだけを見ると
    /// 過剰解放を取りこぼす——0 まで落ちた後の解放は無視されるので、後段の解放が
    /// 帳尻を合わせてしまう（この形で変異が 3 本とも緑になった）。
    unsafe fn is_initialized() -> bool {
        unsafe {
            let probe = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let already = probe == S_FALSE;
            if probe.is_ok() {
                CoUninitialize();
            }
            already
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

            // **解放しすぎていないこと。** 外側の分が残っているので初期化済みのまま。
            // 2 回解放する実装だとここで 0 まで落ちている。
            assert!(is_initialized(), "ComScope が外側の初期化まで解放している");

            // 外側の分を返す。対応が取れていればここでカウントは 0（＝COM は落ちる）。
            CoUninitialize();

            // **解放し損ねていないこと。** `S_OK` のときだけ解放する実装だと
            // カウントが 1 残っていて、まだ初期化済みに見える。
            assert!(
                !is_initialized(),
                "ComScope が S_FALSE の初期化を解放していない"
            );
        });
    }

    /// MTA 版も同じ収支: 未初期化のスレッドでは初期化して Drop で戻し、STA のスレッドでは
    /// 何もしない（STA の初期化を削らない）。
    #[test]
    fn mta_scope_balances_and_leaves_sta_alone() {
        on_fresh_thread(|| unsafe {
            drop(ComScope::new_mta());
            assert!(!is_initialized(), "new_mta が初期化を解放し損ねている");

            let outer = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            assert_eq!(outer, S_OK);
            drop(ComScope::new_mta());
            assert!(is_initialized(), "new_mta が STA の初期化を削っている");
            CoUninitialize();
        });
    }

    /// UI スレッドの実際の前提——`OleInitialize` 済みのスレッドでも収支が合うこと。
    ///
    /// 上の 2 本は外側の初期化を `CoInitializeEx` で作っているが、本アプリの UI スレッドを
    /// 初期化しているのは `OleInitialize`（`RegisterDragDrop` の前提でもあるため）。
    /// ダイアログのフォルダー/ファイル選択が通るのはこの組み合わせだけなので、
    /// **同じ初期化カウントを共有していること**をここで実測する。共有していなければ
    /// `ComScope` の解放が OLE 側の初期化を削り、UI スレッドの COM が落ちる。
    ///
    /// アプリを起動して同じ経路（設定ダイアログの「参照」）を通す検証も行ったが、
    /// **過剰解放を仕込んだ対照ビルドでも同じように緑になった**（プロパティ表示など
    /// 外から駆動できる操作は、UI スレッドの COM が落ちていても動く）。アプリ経由では
    /// 判別できないので、収支そのものはここで見る。
    #[test]
    fn shares_the_initialization_count_with_ole_initialize() {
        use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

        on_fresh_thread(|| unsafe {
            // `OleInitialize` は windows-rs では `Result` になり `S_OK` と `S_FALSE` を
            // 区別できない。スレッドが未初期化で始まること自体は上の 2 本が `S_OK` で
            // 確かめているので、ここでは成功したことだけを前提として置く。
            OleInitialize(None).expect("新しいスレッドの OleInitialize は成功するはず");

            // 同じカウントを共有していれば S_FALSE でカウント 2 → Drop で 1 へ戻る。
            drop(ComScope::new());

            // **これが UI スレッドで守りたい一点。** ダイアログを閉じた後も OLE 側の
            // 初期化が生きていること（削っていれば以後のシェル API が COM 未初期化になる）。
            assert!(
                is_initialized(),
                "ComScope が OleInitialize の初期化を削っている"
            );

            // OLE 側の分を返す。ここでカウントが 0 になるのが正しい収支。
            OleUninitialize();

            // 解放し損ねていればカウントが残り、まだ初期化済みに見える。
            assert!(
                !is_initialized(),
                "OleInitialize と ComScope の初期化カウントの収支が合っていない"
            );
        });
    }
}
