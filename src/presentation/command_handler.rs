//! `WM_COMMAND` のディスパッチ。
//!
//! # 「宣言した表がそのままディスパッチ」（#1197）
//!
//! 各ハンドラーの分岐は [`dispatch_commands!`] が生成する。マクロは同じ入力から
//! `handle`（`match`）と、そのハンドラーが処理する id の一覧 `HANDLED_IDS` を**同時に**導くため、
//! 「表には載っているのに分岐が無い」というずれが原理的に起きない。チェーン自身も
//! [`command_chain!`] が生成し、全ハンドラーの `HANDLED_IDS` を束ねた
//! [`HANDLED_ID_TABLES`] を同じ列挙から作る（ハンドラーを足して束ね忘れる、も塞ぐ）。
//!
//! これは #1183 の再発防止。`IDM_HELP_ABOUT` は id 定義・メニューバー掲載・コマンド
//! レジストリ登録まで揃っていたのにここへ分岐が無く、**コンパイルも clippy も `cargo test` も
//! 全緑のまま、実機で「メニュー項目を押しても何も起きない」としてだけ**現れた。
//! `every_command_id_reaches_a_handler`（`tests.rs`）が `HANDLED_ID_TABLES` の網羅を見張る。
//! 検査は表を読むだけでハンドラーを一度も呼ばないので、モーダルダイアログも実ファイル操作も
//! 起きない（総当たりで実行する形は CI で復帰しなくなる）。

use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

/// コマンド id ごとの分岐と、その id 一覧 `HANDLED_IDS` を同じ入力から生成する（#1197）。
///
/// 呼び出し側は「id → 処理」だけを並べる。`Some(LRESULT(0))` の return は生成側が付けるため
/// 各アームには書かない（該当なしは `None` を返して次のハンドラーへ落ちる）。
///
/// ```ignore
/// dispatch_commands! {
///     /// ハンドラーの説明。
///     NetworkHandler(window, state, id_val);
///     // 固定 id ではない前処理（動的な id 帯など）は prelude へ。ここで宣言した変数は
///     // 各アームから見える。
///     prelude {
///         let active_idx = state.ui.pane_manager.active_pane_index;
///     }
///     /// アームの説明。
///     menu::IDM_NET_SMB_CONNECT => { Self::handle_smb_connect(window, state); }
///     // 同じ処理へ合流する id は `|` で並べる（どちらも HANDLED_IDS に載る）。
///     menu::IDM_EDIT_MOVE | menu::IDM_EDIT_CUT => { Self::transfer(state, window, true); }
/// }
/// ```
///
/// `window` / `state` / `id_val` の名前を呼び出し側が渡すのは、マクロ内で作った束縛が
/// 衛生性（hygiene）により呼び出し側のトークンから見えないため。
macro_rules! dispatch_commands {
    (
        $(#[$handler_attr:meta])*
        $handler:ident($window:ident, $state:ident, $id_val:ident);
        $( prelude { $($prelude:tt)* } )?
        $(
            $(#[$arm_attr:meta])*
            $( menu::$id:ident )|+ => $body:block
        )*
    ) => {
        impl $handler {
            /// このハンドラーが処理するコマンド id の一覧（#1197）。下の `handle` の `match` と
            /// 同じ入力から生成されるので、片方だけ足す/消すことができない。
            pub const HANDLED_IDS: &'static [usize] = &[$($(menu::$id,)+)*];

            $(#[$handler_attr])*
            pub fn handle(
                $window: HWND,
                $state: &mut WindowState,
                id: u32,
            ) -> Option<LRESULT> {
                let $id_val = id as usize;
                $($($prelude)*)?
                match $id_val {
                    $(
                        $(#[$arm_attr])*
                        $(menu::$id)|+ => {
                            $body
                            Some(LRESULT(0))
                        }
                    )*
                    _ => None,
                }
            }
        }
    };
}

// `macro_rules!` の可視範囲はテキスト順なので、これを使う子モジュールの宣言は必ずこの下に置く。
pub mod auth_orchestrator;
pub mod control;
pub mod file_ops;
pub mod navigation;
pub mod network;
pub mod view;

#[cfg(test)]
mod tests;

pub struct CommandHandler;

/// id ベースのハンドラーを順に試すチェーンと、その `HANDLED_IDS` を束ねた
/// [`HANDLED_ID_TABLES`] を同じ列挙から生成する（#1197）。
///
/// 並びがそのまま優先順位。id 単位で重複が無いため実際には順序に依存しないが、先に置いた
/// ハンドラーが勝つ点は従来どおり。
///
/// コントロール通知（`ControlEventHandler`）はコマンド id ではなくコントロール ID と
/// 通知コードで分岐するため、この列挙には載せずチェーンの最後へ手で置く。
macro_rules! command_chain {
    ($($module:ident::$handler:ident),* $(,)?) => {
        /// id ベースの各ハンドラーが処理する id の一覧（#1197）。網羅検査の基準。
        pub const HANDLED_ID_TABLES: &[&[usize]] = &[$($module::$handler::HANDLED_IDS),*];

        impl CommandHandler {
            /// # Safety
            ///
            /// This function is unsafe because it handles Win32 messages which may involve raw pointers.
            pub unsafe fn handle(
                window: HWND,
                state: &mut WindowState,
                wparam: WPARAM,
                _lparam: LPARAM,
            ) -> LRESULT {
                let id = (wparam.0 as u32) & 0xFFFF;
                let code = ((wparam.0 >> 16) as u32) & 0xFFFF;

                $(
                    if let Some(res) = $module::$handler::handle(window, state, id) {
                        return res;
                    }
                )*

                if let Some(res) = control::ControlEventHandler::handle(window, state, id, code) {
                    return res;
                }

                LRESULT(0)
            }
        }
    };
}

command_chain! {
    navigation::NavigationHandler,
    view::ViewHandler,
    file_ops::FileOpsHandler,
    network::NetworkHandler,
}
