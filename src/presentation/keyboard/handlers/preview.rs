//! プレビューペインのキー処理（#1362）。
//!
//! プレビューは #1361 まで入力を受けない表示専用の窓だったため、キーの振り分けにも席が無かった。
//! 本文内検索を載せるにあたって [`ActiveControl::Preview`] / [`ActiveControl::PreviewFind`] の
//! 2 レーンを足し、その受け口をここに置く。
//!
//! [`ActiveControl::Preview`]: crate::presentation::key_event_filter
//! [`ActiveControl::PreviewFind`]: crate::presentation::key_event_filter
//!
//! # 一覧のキーは 1 つも奪わない
//!
//! ここで拾うのは**プレビューにフォーカスがある間だけ**で、`should_handle_in_list_view` の
//! 各レーン（インクリメンタルサーチ・束縛テーブル）はそもそも引かれない。だから本文の
//! `Ctrl+C`（EDIT の既定動作）にも束縛は要らず、検索の起動に `/` を使っても一覧の
//! フィルター起動（`handler.rs` の特殊段）とは構造的に別物になる。`Ctrl+A` をここで消費して
//! いるのも同じ理由で、一覧のインクリメンタルサーチからは 1 文字も奪っていない。
//!
//! # ただし「本文のキーはすべて EDIT へ渡る」わけではない
//!
//! このレーンが引かれるのは [`GlobalKeyHandler`](super::global) の**後**なので、そちらが先に
//! 拾う chord はプレビュー本文でも同じ動作になる——`Shift+Q`（クラウド管理）・
//! フォーカス非依存の束縛（`F1` 等）・`Tab`・`Ctrl+{Insert, F4, PageUp, PageDown}`（タブ操作）。
//! **`Ctrl+Insert` は EDIT の標準コピー chord の一方だが、ここでは新規タブになる**（`Ctrl+C` は
//! グローバル段に無いので本文でそのままコピーに使える）。`Ctrl+C` は**矩形選択があるときだけ
//! ここで消費する**（#2003）——無ければ EDIT の既定コピーへ素通しする従来どおりの動作になる。
//!
//! # `Alt` 併用キーは別の経路（`WM_SYSKEYDOWN`）で届く
//!
//! `Alt+Shift+矢印/Home/End`（矩形選択のキーボード伸長、#2050）は `WM_KEYDOWN` ではなく
//! `WM_SYSKEYDOWN` で届く。`KeyEventFilter` の syskey 分岐は束縛表を引く一覧 / ツリーのレーン
//! とは別に、プレビュー本文へフォーカスがあるときだけ [`PreviewKeyHandler::handle_body_syskey`]
//! を呼ぶ。消費するのは `Shift` 併用のその 6 キーだけで、`Alt+←` / `Alt+→`（履歴移動）は
//! `Shift` の有無で区別される——プレビューのレーンでは従来どおり素通し（EDIT は何もしない）。
//!
//! # 詳細タブのタグのチップ（#2611）
//!
//! 詳細タブには EDIT が無く、フォーカスはホスト自身が持つ。そこでは `←` `→` `Home` `End` で
//! チップを選び、`Enter` で押し、`Delete` で「×」を押す。消費するのは [`PreviewBodyState::chips`]
//! が真（詳細タブでキーで選べるチップがある）の間だけ、`Delete` は選択中が「×」付きのときだけで、
//! テキスト・画像の表示中は従来どおり素通し（#1379）。`Ctrl` / `Shift` 併用は別の chord なので奪わない（修飾併用は奪わない）。
//!
//! # 検索の入力欄はグローバル段より手前で打ち切る
//!
//! 入力欄は**テキストを打つ場所**なので、`KeyEventFilter` はここを
//! [`GlobalKeyHandler`](super::global) より手前で処理する。通してしまうと `Shift+Q` が
//! クラウド管理ダイアログを開いて語に `Q` を打てない（インラインリネームの EDIT を
//! 早期 return で守っているのと同じ理由）。

use super::KeyboardStateProvider;
use crate::presentation::components::menu;
use crate::presentation::components::preview_host::block_selection::BlockStep;
use crate::presentation::components::preview_host::info_view::ChipStep;
use crate::presentation::components::preview_host::{
    ImageOp, NFPV_BLOCK_STEP, NFPV_CHIP_ACTIVATE, NFPV_CHIP_REMOVE, NFPV_CHIP_STEP,
    NFPV_CLEAR_BLOCK, NFPV_CLOSE_FIND, NFPV_FIND_NEXT, NFPV_FIND_PREV, NFPV_IMAGE_OP,
    NFPV_OPEN_FIND, NFPV_SELECT_ALL,
};
use crate::presentation::keyboard::constants::{KEY_A, KEY_C, KEY_SLASH};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_OEM_4, VK_OEM_6, VK_RETURN,
    VK_RIGHT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_COMMAND};

/// 本文のキー処理が見るホストの状態（#1362）。
///
/// `PreviewHost` そのものを渡さないのは、窓を作らずに表を固定できるようにするため
/// （他のハンドラーと同じく `RecordingProvider` で「何を送ったか」を観測する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewBodyState {
    /// テキストを映しているか（＝検索できるか）。
    pub shows_text: bool,
    /// 画像を映しているか（＝回転・反転が効くか、#1488）。
    pub shows_image: bool,
    /// 検索バーが開いているか（＝`Esc` に閉じる先があるか）。
    pub find_open: bool,
    /// 矩形選択があるか（＝`Ctrl+C`・`Esc` をこのレーンで消費するか、#2003）。
    pub block_selected: bool,
    /// 詳細タブでタグのチップが 1 つ以上キーで選べるか（＝`←` `→` `Home` `End` `Enter` を
    /// 消費するか、#2611）。
    pub chips: bool,
    /// 選んでいるチップが「×」付きか（＝`Delete` を消費するか、#2611）。
    pub chip_removable: bool,
    /// フローティングの別窓（#1443）で出しているならその窓。`←` `→` を送りに、取り消すものが
    /// 無いときの `Esc` を「閉じる」に使う。右ドックでは `None`（従来どおり素通し）。ホストは
    /// 器を知らないので、`KeyEventFilter` が詰める。
    pub floating_window: Option<HWND>,
}

/// プレビューペインにフォーカスがあるときのキー処理。
pub struct PreviewKeyHandler {
    /// コマンド（`WM_COMMAND`）の宛先。矩形のコピーだけがここへ行く（他はホストへの
    /// 私有メッセージ）。
    main_hwnd: HWND,
}

impl PreviewKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }

    /// 本文（ホスト自身か本文の EDIT）にフォーカスがあるとき。
    ///
    /// 消費するのは検索の開閉だけで、残りは EDIT の既定処理へ渡す——選択・コピー・スクロール・
    /// `PageUp`/`Home` はすべて Win32 の実装が担う。
    pub fn handle_body(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        host_hwnd: HWND,
        state: PreviewBodyState,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // 詳細タブのタグのチップ（#2611）。詳細タブには EDIT が無くフォーカスはホスト自身なので、
        // `←` `→` `Home` `End` `Enter` `Delete` はここへ届く。**チップが無い（テキスト・画像表示や
        // タグ欄なし）ときは消費しない**（#1379）。`Delete` は選んでいるチップが「×」付きのときだけ。
        if !ctrl_pressed && !super::shift_pressed(provider) && state.chips {
            let msg = match vkey {
                v if v == VK_LEFT.0 => Some((NFPV_CHIP_STEP, ChipStep::Prev.to_wparam())),
                v if v == VK_RIGHT.0 => Some((NFPV_CHIP_STEP, ChipStep::Next.to_wparam())),
                v if v == VK_HOME.0 => Some((NFPV_CHIP_STEP, ChipStep::First.to_wparam())),
                v if v == VK_END.0 => Some((NFPV_CHIP_STEP, ChipStep::Last.to_wparam())),
                v if v == VK_RETURN.0 => Some((NFPV_CHIP_ACTIVATE, 0)),
                v if v == VK_DELETE.0 && state.chip_removable => Some((NFPV_CHIP_REMOVE, 0)),
                _ => None,
            };
            if let Some((msg, wparam)) = msg {
                provider.send_message(host_hwnd, msg, WPARAM(wparam), LPARAM(0));
                return true;
            }
        }
        // フローティングの別窓（#1443）では `←` `→` で前後のファイルへ送る（めくり読み）。
        // 送りはコマンドと同じ `IDM_PREVIEW_NEXT` / `PREV` へ落とす（端のトースト・越境の規則も
        // 同じ）。**テキスト表示中は奪わない**——本文の EDIT のキャレット移動に要る。チップ（上）を
        // 選べる詳細タブではそちらが先に取る。右ドックでは従来どおり消費しない（#1379）。
        if state.floating_window.is_some()
            && !ctrl_pressed
            && !super::shift_pressed(provider)
            && !state.shows_text
        {
            let cmd = match vkey {
                v if v == VK_LEFT.0 => Some(menu::IDM_PREVIEW_PREV),
                v if v == VK_RIGHT.0 => Some(menu::IDM_PREVIEW_NEXT),
                _ => None,
            };
            if let Some(cmd) = cmd {
                provider.send_message(self.main_hwnd, WM_COMMAND, WPARAM(cmd), LPARAM(0));
                return true;
            }
        }
        // `/` で検索バーを開く。`Ctrl+/` は別物なので通す。
        //
        // **探す本文が無いときは消費しない。** 画像や PDF を映している間に握り潰すと、
        // 何も起きないのにキーだけ消える「無反応キー」が 1 つ増える（#1379 の原則）。
        if vkey == KEY_SLASH && !ctrl_pressed && state.shows_text {
            provider.send_message(host_hwnd, NFPV_OPEN_FIND, WPARAM(0), LPARAM(0));
            return true;
        }
        // 帯を開いたまま本文をクリックして戻ってきた場合の `Esc`。**開いていないときは
        // 消費しない**——プレビューの `Esc` に別の意味を持たせないためで、閉じるものが無い
        // のに握り潰すと「効かないキー」が 1 つ増える。
        if vkey == VK_ESCAPE.0 && state.find_open {
            provider.send_message(host_hwnd, NFPV_CLOSE_FIND, WPARAM(0), LPARAM(0));
            return true;
        }
        // 帯が閉じている（または無い）ときの `Esc` は矩形選択（#2003）を捨てる。**帯が開いて
        // いればそちらを先に閉じる**（上の分岐）——2 回 `Esc` を押すことになるが、1 回で両方
        // 消すと「何を消したか」が利用者から見えなくなる。矩形が無ければ消費しない（#1379）。
        if vkey == VK_ESCAPE.0 && state.block_selected {
            provider.send_message(host_hwnd, NFPV_CLEAR_BLOCK, WPARAM(0), LPARAM(0));
            return true;
        }
        // 別窓（#1443）では、取り消すもの（検索の帯・矩形）が無いときの `Esc` で別窓を閉じる。
        // 閉じる本体は `×` と同じ（別窓の `WM_CLOSE` → 主窓へ「閉じる」を投函）。右ドックでは
        // `Esc` に別の意味を持たせない（上の 2 分岐のコメント）。修飾つき（`Shift+Esc` など）は
        // 別の chord なので閉じない（`←` `→` と同じ扱い）。
        if vkey == VK_ESCAPE.0
            && !ctrl_pressed
            && !super::shift_pressed(provider)
            && let Some(window) = state.floating_window
        {
            provider.send_message(window, WM_CLOSE, WPARAM(0), LPARAM(0));
            return true;
        }
        // `Ctrl+A` で本文をすべて選ぶ。
        //
        // **読み取り専用（`ES_READONLY`）の EDIT は `Ctrl+A` を実装していない**（実測。同じ窓を
        // `EM_SETREADONLY(0)` で書き込み可へ戻すと効き、書き込み可の検索入力欄でも効く）。
        // `Ctrl+C` と違って既定処理に任せられないので、ここで拾って `EM_SETSEL` へ変える。
        //
        // 一覧のインクリメンタルサーチ（`Ctrl`+英字）は**このレーンでは引かれない**ので、
        // ここで消費しても一覧のキーは 1 つも減らない。
        if vkey == KEY_A && ctrl_pressed && state.shows_text {
            provider.send_message(host_hwnd, NFPV_SELECT_ALL, WPARAM(0), LPARAM(0));
            return true;
        }
        // `Ctrl+C` は**矩形選択があるときだけ**消費する（#2003）。EDIT 自身の（線形の）選択は
        // 既定処理がそのままコピーするので、矩形が無ければここは何もせず素通しにする——
        // グローバル段に `Ctrl+C` は無いので、素通しの先は EDIT の既定コピーになる。
        //
        // **送るのはホストへの私有メッセージではなく `IDM_PREVIEW_COPY_TEXT` のコマンド。**
        // 右クリックの「選択範囲をコピー」と同じ `PreviewController::copy_text` へ落とし、
        // クリップボードに載らなかったときのトーストを 1 か所から出す（ホストは
        // `WindowState` を持たず、ログに書いても利用者には届かない）。
        if vkey == KEY_C && ctrl_pressed && state.block_selected {
            provider.send_message(
                self.main_hwnd,
                WM_COMMAND,
                WPARAM(menu::IDM_PREVIEW_COPY_TEXT),
                LPARAM(0),
            );
            return true;
        }
        // `[` / `]` で画像を左右へ 90 度回す（#1488）。
        if let Some(op) = Self::image_op_for_key(vkey, ctrl_pressed, state) {
            provider.send_message(host_hwnd, NFPV_IMAGE_OP, op.to_wparam(), LPARAM(0));
            return true;
        }
        false
    }

    /// 本文にフォーカスがあるときの `WM_SYSKEYDOWN`（`Alt` 併用、#2050）。
    ///
    /// 消費するのは **`Alt+Shift+{↑, ↓, ←, →, Home, End}`** だけ。矩形選択（#2003）の対角を
    /// 1 歩動かす [`NFPV_BLOCK_STEP`] をホストへ送る（矩形が無ければホスト側がキャレットを
    /// anchor にして始める）。それ以外は `false` で既定処理へ渡す——`Alt+←` / `Alt+→` は
    /// `Shift` の有無で区別され、`Ctrl` 併用は別の chord なので握り潰さない。
    ///
    /// **テキストを映していないときは消費しない**（#1379 の原則。画像や PDF で奪うと無反応キーが
    /// 6 つ増える）。矩形の有無は見ない——無いときが「作る」操作だから。
    pub fn handle_body_syskey(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        shift_pressed: bool,
        host_hwnd: HWND,
        state: PreviewBodyState,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        if ctrl_pressed || !shift_pressed || !state.shows_text {
            return false;
        }
        let Some(step) = Self::block_step_for_key(vkey) else {
            return false;
        };
        provider.send_message(
            host_hwnd,
            NFPV_BLOCK_STEP,
            WPARAM(step.to_wparam()),
            LPARAM(0),
        );
        true
    }

    /// `Alt+Shift+` の 6 キーを矩形の 1 歩へ写す（#2050）。
    fn block_step_for_key(vkey: u16) -> Option<BlockStep> {
        match vkey {
            v if v == VK_UP.0 => Some(BlockStep::Up),
            v if v == VK_DOWN.0 => Some(BlockStep::Down),
            v if v == VK_LEFT.0 => Some(BlockStep::Left),
            v if v == VK_RIGHT.0 => Some(BlockStep::Right),
            v if v == VK_HOME.0 => Some(BlockStep::LineStart),
            v if v == VK_END.0 => Some(BlockStep::LineEnd),
            _ => None,
        }
    }

    /// 画像を映しているあいだのキーを操作へ写す（#1488）。
    ///
    /// # なぜ `[` / `]` なのか
    ///
    /// **この 2 つは `[keybindings]` に書けない。** `parse::key_to_vk` が chord として受ける記号は
    /// `\` `:` `^` `/` の 4 種だけなので、ここで使っても束縛テーブルと**恒久に**衝突せず、
    /// 利用者の割り当て先も 1 つも減らない。単押しの英字は残り 4 個（`F` / `H` / `J` / `W`）
    /// しかなく、#1379 の原則 1（空いていても配らない）に照らすと、プレビュー限定の操作へ
    /// そこから取るのは高くつく。
    ///
    /// 反転と倍率にキーを配らないのも同じ原則による。常設の入口はプレビューの右クリックと
    /// コマンドパレットで、要る人は `[keybindings]` から任意のキーへ割り当てられる。
    ///
    /// **画像を映していないときは消費しない**（#1379）。本文表示中に `[` を奪うと、検索語に
    /// `[` を打てなくなる。
    fn image_op_for_key(vkey: u16, ctrl_pressed: bool, state: PreviewBodyState) -> Option<ImageOp> {
        if ctrl_pressed || !state.shows_image {
            return None;
        }
        match vkey {
            v if v == VK_OEM_4.0 => Some(ImageOp::RotateLeft),
            v if v == VK_OEM_6.0 => Some(ImageOp::RotateRight),
            _ => None,
        }
    }

    /// 検索バーの入力欄にフォーカスがあるとき。
    ///
    /// 語の打鍵そのものは EDIT へ渡し（`EN_CHANGE` を受けたホストが照合し直す）、ここで扱うのは
    /// 候補の巡回と閉じ方だけ。
    pub fn handle_find(
        &self,
        vkey: u16,
        shift_pressed: bool,
        host_hwnd: HWND,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        let msg = match vkey {
            v if v == VK_RETURN.0 => {
                if shift_pressed {
                    NFPV_FIND_PREV
                } else {
                    NFPV_FIND_NEXT
                }
            }
            v if v == VK_ESCAPE.0 => NFPV_CLOSE_FIND,
            // `Tab` は帯を閉じて本文へ戻す。EDIT へ渡しても何も起きず、`Esc` を知らない利用者が
            // 入力欄に閉じ込められるため、抜け道をもう 1 つ用意する（続けて `Tab` を押せば
            // 通常の巡回に戻る）。
            v if v == VK_TAB.0 => NFPV_CLOSE_FIND,
            // それ以外は語の入力。EDIT の既定処理へ渡す。
            _ => return false,
        };
        provider.send_message(host_hwnd, msg, WPARAM(0), LPARAM(0));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::handlers::test_support::{
        RecordingProvider, Sent, test_hwnd,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_HOME, VK_NEXT};

    const HOST: usize = 1;
    const MAIN: usize = 2;

    fn host() -> HWND {
        test_hwnd(HOST)
    }

    fn main() -> HWND {
        test_hwnd(MAIN)
    }

    /// キー 1 打の結果。`Sent::Other` に載る私有メッセージ ID をそのまま見る。
    fn body_in(vkey: u16, ctrl: bool, state: PreviewBodyState) -> (bool, Vec<Sent>) {
        let p = RecordingProvider::new();
        let consumed = PreviewKeyHandler::new(main()).handle_body(vkey, ctrl, host(), state, &p);
        (consumed, p.take_sent())
    }

    /// テキストを映していて検索は閉じている、という既定の状態。
    fn body(vkey: u16, ctrl: bool, find_open: bool) -> (bool, Vec<Sent>) {
        body_in(
            vkey,
            ctrl,
            PreviewBodyState {
                shows_text: true,
                shows_image: false,
                find_open,
                block_selected: false,
                chips: false,
                chip_removable: false,
                floating_window: None,
            },
        )
    }

    /// 画像を映している状態（#1488）。本文は無いので検索も選択も対象が無い。
    fn image(vkey: u16, ctrl: bool) -> (bool, Vec<Sent>) {
        body_in(
            vkey,
            ctrl,
            PreviewBodyState {
                shows_text: false,
                shows_image: true,
                find_open: false,
                block_selected: false,
                chips: false,
                chip_removable: false,
                floating_window: None,
            },
        )
    }

    /// テキストを映していて矩形選択がある状態（#2003）。検索は閉じている。
    fn block(vkey: u16, ctrl: bool, find_open: bool) -> (bool, Vec<Sent>) {
        body_in(
            vkey,
            ctrl,
            PreviewBodyState {
                shows_text: true,
                shows_image: false,
                find_open,
                block_selected: true,
                chips: false,
                chip_removable: false,
                floating_window: None,
            },
        )
    }

    /// `WM_SYSKEYDOWN`（`Alt` 併用）1 打の結果（#2050）。
    fn syskey_in(vkey: u16, ctrl: bool, shift: bool, state: PreviewBodyState) -> (bool, Vec<Sent>) {
        let p = RecordingProvider::new();
        let consumed =
            PreviewKeyHandler::new(main()).handle_body_syskey(vkey, ctrl, shift, host(), state, &p);
        (consumed, p.take_sent())
    }

    fn text_state() -> PreviewBodyState {
        PreviewBodyState {
            shows_text: true,
            shows_image: false,
            find_open: false,
            block_selected: false,
            chips: false,
            chip_removable: false,
            floating_window: None,
        }
    }

    fn find(vkey: u16, shift: bool) -> (bool, Vec<Sent>) {
        let p = RecordingProvider::new();
        let consumed = PreviewKeyHandler::new(main()).handle_find(vkey, shift, host(), &p);
        (consumed, p.take_sent())
    }

    #[test]
    fn slash_opens_the_find_bar() {
        assert_eq!(
            body(KEY_SLASH, false, false),
            (true, vec![Sent::Other(NFPV_OPEN_FIND, 0)])
        );
    }

    /// `Ctrl+/` は別の chord。握り潰すと、将来そこへ割り当てたときに「効かないキー」になる。
    #[test]
    fn ctrl_slash_is_not_the_find_key() {
        assert_eq!(body(KEY_SLASH, true, false), (false, vec![]));
    }

    /// 画像や PDF を映している間の `/` は**消費しない**。探す本文が無いので開いても何も起きず、
    /// 握り潰すと無反応キーが 1 つ増える。
    #[test]
    fn slash_is_left_alone_when_there_is_no_text_to_search() {
        assert_eq!(image(KEY_SLASH, false), (false, vec![]));
    }

    /// **本文のキーはほとんど素通し。** 移動・スクロール・コピーは EDIT の既定処理が担うので、
    /// ここで消費すると全部死ぬ。
    ///
    /// `Ctrl+C` がこちら側にあるのが要点——コピーは既定処理で効く（実測）ので束縛を持たない。
    #[test]
    fn everything_else_reaches_the_read_only_edit() {
        for (vkey, ctrl) in [
            (VK_DOWN.0, false),
            (VK_NEXT.0, false),
            (VK_HOME.0, false),
            (b'C' as u16, true),
        ] {
            assert_eq!(
                body(vkey, ctrl, false),
                (false, vec![]),
                "vkey={vkey:#x} ctrl={ctrl} は EDIT へ渡す"
            );
        }
    }

    /// `Ctrl+A` は**自前で処理する**。
    ///
    /// 読み取り専用の EDIT は `Ctrl+A` を実装していない（実測。同じ窓を書き込み可へ戻すと効く）
    /// ので、素通しにすると「効くと書いてあるのに無反応」になる。ここを素通しへ戻す変更は
    /// このテストが落として気づかせる。
    #[test]
    fn ctrl_a_selects_all_because_the_read_only_edit_will_not() {
        assert_eq!(
            body(KEY_A, true, false),
            (true, vec![Sent::Other(NFPV_SELECT_ALL, 0)])
        );
    }

    /// テキストを映していないときは `Ctrl+A` も消費しない（選ぶ本文が無い）。
    #[test]
    fn ctrl_a_is_left_alone_without_text() {
        assert_eq!(image(KEY_A, true), (false, vec![]));
    }

    /// `[` / `]` で画像を左右へ回す（#1488）。
    ///
    /// **`WPARAM` まで見る。** 左右は同じメッセージ ID でここだけが違うので、載せる値を
    /// 取り違えると「右のつもりが左へ回る」実装がメッセージ ID の一致だけで緑になる。
    #[test]
    fn bracket_keys_rotate_while_an_image_is_shown() {
        assert_eq!(
            image(VK_OEM_4.0, false),
            (
                true,
                vec![Sent::Other(
                    NFPV_IMAGE_OP,
                    ImageOp::RotateLeft.to_wparam().0
                )]
            ),
            "`[` は左回転"
        );
        assert_eq!(
            image(VK_OEM_6.0, false),
            (
                true,
                vec![Sent::Other(
                    NFPV_IMAGE_OP,
                    ImageOp::RotateRight.to_wparam().0
                )]
            ),
            "`]` は右回転"
        );
        assert_ne!(
            ImageOp::RotateLeft.to_wparam(),
            ImageOp::RotateRight.to_wparam(),
            "左右が同じ値なら上の 2 つは区別できていない"
        );
    }

    /// **本文表示中の `[` `]` は消費しない。** 奪うと検索語に `[` を打てなくなる。
    #[test]
    fn bracket_keys_reach_the_text_body() {
        for vkey in [VK_OEM_4.0, VK_OEM_6.0] {
            assert_eq!(body(vkey, false, false), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    /// `Ctrl+[` / `Ctrl+]` は別の chord。握り潰すと、将来そこへ割り当てたときに死ぬ。
    #[test]
    fn ctrl_bracket_is_not_the_rotate_key() {
        for vkey in [VK_OEM_4.0, VK_OEM_6.0] {
            assert_eq!(image(vkey, true), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    /// 画像を映していても、それ以外のキーは奪わない（無反応キーを増やさない）。
    #[test]
    fn other_keys_are_left_alone_while_an_image_is_shown() {
        for vkey in [VK_DOWN.0, VK_HOME.0, b'R' as u16, b'L' as u16] {
            assert_eq!(image(vkey, false), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    /// `Alt+Shift+{↑,↓,←,→,Home,End}` は矩形の 1 歩（#2050）。**`WPARAM` まで見る**——6 つは
    /// 同じメッセージ ID でここだけが違うので、写し間違えても ID の一致だけで緑になる。
    /// 矩形が無い状態でも消費する（無いときが「作る」操作）。
    #[test]
    fn alt_shift_arrows_step_the_block() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_END;
        for (vkey, step) in [
            (VK_UP.0, BlockStep::Up),
            (VK_DOWN.0, BlockStep::Down),
            (VK_LEFT.0, BlockStep::Left),
            (VK_RIGHT.0, BlockStep::Right),
            (VK_HOME.0, BlockStep::LineStart),
            (VK_END.0, BlockStep::LineEnd),
        ] {
            assert_eq!(
                syskey_in(vkey, false, true, text_state()),
                (true, vec![Sent::Other(NFPV_BLOCK_STEP, step.to_wparam())]),
                "vkey={vkey:#x}"
            );
        }
    }

    /// **`Shift` 無し・`Ctrl` 併用・本文なし・6 キー以外は消費しない。** `Alt+←`（履歴移動の
    /// chord）を奪うと将来プレビューでも効かせたいときに死ぬし、画像表示中に奪うと無反応キーが
    /// 6 つ増える。
    #[test]
    fn syskeys_without_shift_or_without_text_are_left_alone() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_END;
        let image = PreviewBodyState {
            shows_text: false,
            shows_image: true,
            find_open: false,
            block_selected: false,
            chips: false,
            chip_removable: false,
            floating_window: None,
        };
        for vkey in [
            VK_UP.0, VK_DOWN.0, VK_LEFT.0, VK_RIGHT.0, VK_HOME.0, VK_END.0,
        ] {
            assert_eq!(
                syskey_in(vkey, false, false, text_state()),
                (false, vec![]),
                "Shift 無し vkey={vkey:#x}"
            );
            assert_eq!(
                syskey_in(vkey, true, true, text_state()),
                (false, vec![]),
                "Ctrl 併用 vkey={vkey:#x}"
            );
            assert_eq!(
                syskey_in(vkey, false, true, image),
                (false, vec![]),
                "画像表示中 vkey={vkey:#x}"
            );
        }
        for vkey in [VK_NEXT.0, KEY_C, KEY_A, VK_ESCAPE.0] {
            assert_eq!(
                syskey_in(vkey, false, true, text_state()),
                (false, vec![]),
                "6 キー以外 vkey={vkey:#x}"
            );
        }
    }

    /// `Esc` は**帯が開いているときだけ**消費する。閉じるものが無いのに握り潰すと、
    /// プレビューにフォーカスがある間だけ `Esc` が死ぬ。
    #[test]
    fn escape_is_consumed_only_while_the_find_bar_is_open() {
        assert_eq!(body(VK_ESCAPE.0, false, false), (false, vec![]));
        assert_eq!(
            body(VK_ESCAPE.0, false, true),
            (true, vec![Sent::Other(NFPV_CLOSE_FIND, 0)])
        );
    }

    /// `Ctrl+C` は矩形選択があるときだけ消費する（#2003）。無ければ EDIT の既定コピーへ素通し。
    ///
    /// **送る先はホストへの私有メッセージではなく、メインウィンドウへの `IDM_PREVIEW_COPY_TEXT`。**
    /// 右クリックと同じ `copy_text` へ落とすことで、載らなかったときのトーストが `Ctrl+C` でも
    /// 出る。ここをホスト宛へ戻す変更は、このテストが落として気づかせる。
    #[test]
    fn ctrl_c_copies_the_block_only_while_one_exists() {
        assert_eq!(
            block(KEY_C, true, false),
            (true, vec![Sent::Command(menu::IDM_PREVIEW_COPY_TEXT)])
        );
        assert_eq!(body(KEY_C, true, false), (false, vec![]));
    }

    /// `Esc` は帯が開いていればそちらを先に閉じ、閉じてから（または最初から帯が無ければ）
    /// 矩形選択を捨てる。どちらも無ければ素通し（#2003）。
    #[test]
    fn escape_closes_the_find_bar_before_dropping_the_block() {
        assert_eq!(
            block(VK_ESCAPE.0, false, true),
            (true, vec![Sent::Other(NFPV_CLOSE_FIND, 0)])
        );
        assert_eq!(
            block(VK_ESCAPE.0, false, false),
            (true, vec![Sent::Other(NFPV_CLEAR_BLOCK, 0)])
        );
        assert_eq!(body(VK_ESCAPE.0, false, false), (false, vec![]));
    }

    /// 矩形が無ければ、`Ctrl` の有無に関わらず `C` は EDIT へ渡る（#2003）。
    #[test]
    fn plain_c_and_ctrl_c_without_a_block_reach_the_edit() {
        assert_eq!(block(KEY_C, false, false), (false, vec![]));
        assert_eq!(image(KEY_C, true), (false, vec![]));
    }

    /// 詳細タブでチップが選べる状態（#2611）。
    fn chips_state(chip_removable: bool) -> PreviewBodyState {
        PreviewBodyState {
            shows_text: false,
            shows_image: false,
            find_open: false,
            block_selected: false,
            chips: true,
            chip_removable,
            floating_window: None,
        }
    }

    /// チップがあるあいだ `←` `→` `Home` `End` `Enter` を消費し、**`wparam` まで**正しく送る
    /// （4 つは同じメッセージ ID で値だけが違う）。チップが無い表示（テキスト・画像）では
    /// 消費せず、`Ctrl` 併用も奪わない。
    #[test]
    fn chip_keys_are_consumed_only_while_chips_are_shown() {
        for (vkey, step) in [
            (VK_LEFT.0, ChipStep::Prev),
            (VK_RIGHT.0, ChipStep::Next),
            (VK_HOME.0, ChipStep::First),
            (VK_END.0, ChipStep::Last),
        ] {
            assert_eq!(
                body_in(vkey, false, chips_state(false)),
                (true, vec![Sent::Other(NFPV_CHIP_STEP, step.to_wparam())]),
                "vkey={vkey:#x}"
            );
            assert_eq!(
                body_in(vkey, true, chips_state(true)),
                (false, vec![]),
                "Ctrl 併用 vkey={vkey:#x}"
            );
            assert_eq!(body(vkey, false, false), (false, vec![]), "テキスト表示");
            assert_eq!(image(vkey, false), (false, vec![]), "画像表示");
        }
        assert_eq!(
            body_in(VK_RETURN.0, false, chips_state(false)),
            (true, vec![Sent::Other(NFPV_CHIP_ACTIVATE, 0)])
        );
        assert_eq!(
            body_in(VK_RETURN.0, true, chips_state(true)),
            (false, vec![])
        );
        assert_eq!(body(VK_RETURN.0, false, false), (false, vec![]));
        assert_eq!(image(VK_RETURN.0, false), (false, vec![]));
    }

    /// `Delete` は選んでいるチップが「×」付きのときだけ消費する。「×」の無いチップで握り潰すと
    /// 何も起きないのにキーだけ消える（#1379）。
    #[test]
    fn delete_removes_only_a_removable_chip() {
        assert_eq!(
            body_in(VK_DELETE.0, false, chips_state(true)),
            (true, vec![Sent::Other(NFPV_CHIP_REMOVE, 0)])
        );
        assert_eq!(
            body_in(VK_DELETE.0, false, chips_state(false)),
            (false, vec![])
        );
        assert_eq!(
            body_in(VK_DELETE.0, true, chips_state(true)),
            (false, vec![])
        );
        assert_eq!(body(VK_DELETE.0, false, false), (false, vec![]));
    }

    /// `Shift` 併用の `Shift+←` `Shift+Enter` `Shift+Delete` はチップ操作として奪わない。
    #[test]
    fn shift_chords_are_not_taken_by_the_chips() {
        for vkey in [VK_LEFT.0, VK_RETURN.0, VK_DELETE.0] {
            let p = RecordingProvider::new();
            p.press_shift();
            let consumed = PreviewKeyHandler::new(main()).handle_body(
                vkey,
                false,
                host(),
                chips_state(true),
                &p,
            );
            assert_eq!((consumed, p.take_sent()), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    #[test]
    fn enter_walks_the_matches_in_both_directions() {
        assert_eq!(
            find(VK_RETURN.0, false),
            (true, vec![Sent::Other(NFPV_FIND_NEXT, 0)])
        );
        assert_eq!(
            find(VK_RETURN.0, true),
            (true, vec![Sent::Other(NFPV_FIND_PREV, 0)])
        );
    }

    /// `Esc` と `Tab` はどちらも帯を閉じる（`Tab` は `Esc` を知らない利用者の抜け道）。
    #[test]
    fn escape_and_tab_both_leave_the_find_bar() {
        for vkey in [VK_ESCAPE.0, VK_TAB.0] {
            assert_eq!(
                find(vkey, false),
                (true, vec![Sent::Other(NFPV_CLOSE_FIND, 0)]),
                "vkey={vkey:#x}"
            );
        }
    }

    /// **語の打鍵は入力欄へ渡す。** ここが素通しでないと検索語を打てない——`/` と英字は
    /// 本文側では意味を持つキーなので、レーンを分けていることの要になる。
    #[test]
    fn typing_reaches_the_find_input() {
        for vkey in [KEY_SLASH, b'A' as u16, b'Z' as u16, VK_DOWN.0] {
            assert_eq!(find(vkey, false), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    // ─── フローティングの別窓（#1443） ───────────────────────────────────────

    const WINDOW: usize = 3;

    fn floating(state: PreviewBodyState) -> PreviewBodyState {
        PreviewBodyState {
            floating_window: Some(test_hwnd(WINDOW)),
            ..state
        }
    }

    fn image_state() -> PreviewBodyState {
        PreviewBodyState {
            shows_image: true,
            shows_text: false,
            ..text_state()
        }
    }

    /// 別窓で画像を見ている間の `←` `→` は前後のファイルへの送り（コマンドと同じ id）。
    #[test]
    fn arrows_advance_in_the_floating_image_view() {
        assert_eq!(
            body_in(VK_RIGHT.0, false, floating(image_state())),
            (true, vec![Sent::Command(menu::IDM_PREVIEW_NEXT)])
        );
        assert_eq!(
            body_in(VK_LEFT.0, false, floating(image_state())),
            (true, vec![Sent::Command(menu::IDM_PREVIEW_PREV)])
        );
    }

    /// 右ドックでは `←` `→` を奪わない（#1379）。落ちる＝別窓の判定が抜けた。
    #[test]
    fn arrows_are_left_alone_in_the_docked_image_view() {
        assert_eq!(body_in(VK_RIGHT.0, false, image_state()), (false, vec![]));
    }

    /// テキスト表示中はキャレット移動に要るので、別窓でも奪わない。
    #[test]
    fn arrows_in_a_floating_text_body_are_left_to_the_edit() {
        assert_eq!(
            body_in(VK_RIGHT.0, false, floating(text_state())),
            (false, vec![])
        );
    }

    /// 修飾つきは別の chord。
    #[test]
    fn ctrl_arrows_are_not_the_advance() {
        assert_eq!(
            body_in(VK_RIGHT.0, true, floating(image_state())),
            (false, vec![])
        );
    }

    /// 詳細タブでチップを選べるときはチップが先に取る（送りに化けない）。
    #[test]
    fn chips_take_the_arrows_before_the_advance() {
        assert_eq!(
            body_in(VK_RIGHT.0, false, floating(chips_state(false))),
            (
                true,
                vec![Sent::Other(NFPV_CHIP_STEP, ChipStep::Next.to_wparam())]
            )
        );
    }

    /// 別窓で取り消すものが無い `Esc` は別窓を閉じる（`×` と同じ `WM_CLOSE`）。
    #[test]
    fn esc_closes_the_floating_window_when_nothing_else_cancels() {
        assert_eq!(
            body_in(VK_ESCAPE.0, false, floating(image_state())),
            (true, vec![Sent::Other(WM_CLOSE, 0)])
        );
    }

    /// 検索の帯が開いていれば先にそちらを閉じる（1 回で両方は閉じない）。
    #[test]
    fn esc_closes_the_find_bar_before_the_floating_window() {
        let state = floating(PreviewBodyState {
            find_open: true,
            ..text_state()
        });
        assert_eq!(
            body_in(VK_ESCAPE.0, false, state),
            (true, vec![Sent::Other(NFPV_CLOSE_FIND, 0)])
        );
    }

    /// 右ドックの `Esc` は従来どおり消費しない。
    #[test]
    fn esc_is_not_consumed_by_the_docked_pane() {
        assert_eq!(body_in(VK_ESCAPE.0, false, image_state()), (false, vec![]));
    }
}
