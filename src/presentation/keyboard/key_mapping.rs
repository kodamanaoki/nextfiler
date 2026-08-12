use super::constants::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};

/// ナビゲーションキーかどうかを判定
///
/// ここに載せたキーは [`ListViewKeyHandler`] が無条件で `false` を返し、リストの既定動作へ
/// 素通しする。**束縛テーブルより先に効く**ため、コマンドを持つキーを載せてはいけない
/// （かつて `F5` がここにあり、更新コマンドが無反応になっていた・#1044）。
///
/// [`ListViewKeyHandler`]: super::handlers::list_view::ListViewKeyHandler
pub fn is_navigation_key(vkey: u16) -> bool {
    vkey == VK_UP.0
        || vkey == VK_DOWN.0
        || vkey == VK_LEFT.0
        || vkey == VK_RIGHT.0
        || vkey == VK_PRIOR.0
        || vkey == VK_NEXT.0
        || vkey == VK_SHIFT.0
        || vkey == VK_CONTROL.0
        || vkey == VK_MENU.0
        || vkey == VK_TAB.0
        || vkey == VK_RETURN.0
        || vkey == VK_BACK.0
}

/// ツリービューの基本操作キー
///
/// PageUp/Down はリストと同様に ItemListView の既定（1 ページ分フォーカス移動）へ
/// 素通しさせる。これらを `should_handle_in_list_view` に横取りさせると `handler.rs`
/// 側に処理が無いため no-op になり、リストとの挙動が非対称になる。
pub fn is_tree_navigation_key(vkey: u16) -> bool {
    vkey == VK_UP.0
        || vkey == VK_DOWN.0
        || vkey == VK_LEFT.0
        || vkey == VK_RIGHT.0
        || vkey == VK_PRIOR.0
        || vkey == VK_NEXT.0
}

/// リストビューでコマンドとして処理すべきキーかどうかを判定
///
/// 横取り対象（コントロール既定を抑止して dispatch へ送る）を、chord→Command ID の束縛テーブル
/// （[`binding::intercept_in_view`]）から導出する（#878）。かつての約 30 キーのハードコード OR 列を
/// 置き換える。テーブルに載らない特殊段のキー（Omnibar 起動 `/`/`:`/`S`・`Esc`）と、抑止のみの
/// 予約キー（`Insert`/`F4` の単独押下）だけを明示的に併記する。Ctrl+英字 / 検索中英字は
/// インクリメンタルサーチのため常に横取りする。
///
/// `Ctrl` 束縛は [`binding::intercept_ctrl_in_view`] という別レーンで、**`Ctrl` 押下時にだけ**
/// 引く（#1574）。押下している修飾で引くレーンを分けるのが要点で、`Ctrl` 束縛を
/// [`binding::intercept_in_view`] 側へ混ぜると単独押下（`Insert` / `PageUp` のコントロール既定）
/// まで奪ってしまう。逆にレーンごと無いと、`Ctrl` 専用の割当がそのキーに非 `Ctrl` 束縛が無い限り
/// 届かない。`Alt` 束縛は `WM_SYSKEYDOWN` で届くのでここではなく
/// [`KeyEventFilter`](crate::presentation::key_event_filter) が
/// [`binding::intercept_alt_in_view`] で引く。
///
/// [`binding::intercept_in_view`]: super::binding::intercept_in_view
/// [`binding::intercept_ctrl_in_view`]: super::binding::intercept_ctrl_in_view
/// [`binding::intercept_alt_in_view`]: super::binding::intercept_alt_in_view
pub fn should_handle_in_list_view(
    vkey: u16,
    ctrl_pressed: bool,
    is_alpha: bool,
    is_searching: bool,
) -> bool {
    // 束縛テーブルに非 Ctrl 束縛のあるコマンドキー。
    if super::binding::intercept_in_view(vkey) {
        return true;
    }

    // Ctrl 束縛のあるコマンドキー（#1574）。押下時に Ctrl が無ければ引かないので、単独押下は
    // 上の判定どおりコントロール既定へ素通しする。
    if ctrl_pressed && super::binding::intercept_ctrl_in_view(vkey) {
        return true;
    }

    // テーブル外の特殊段キー。Omnibar 起動（'/'/':'/'S'）と Esc は dispatch の特殊段で処理する。
    // Insert/F4 の単独押下は抑止のみの予約（Ctrl 併用は GlobalKeyHandler がタブ操作として横取り）。
    if matches!(vkey, KEY_SLASH | KEY_COLON | KEY_S | KEY_INSERT | KEY_F4) || vkey == VK_ESCAPE.0 {
        return true;
    }

    // Ctrl+A-Z でインクリメンタルサーチ開始
    if ctrl_pressed && is_alpha {
        return true;
    }

    // 検索モード中の A-Z
    if is_searching && is_alpha {
        return true;
    }

    false
}

/// ツリービューでコマンドとして処理すべきキーかどうかを判定
pub fn should_handle_in_tree_view(
    vkey: u16,
    ctrl_pressed: bool,
    is_alpha: bool,
    is_searching: bool,
) -> bool {
    // リストビューと同じロジックを使用
    should_handle_in_list_view(vkey, ctrl_pressed, is_alpha, is_searching)
}

#[cfg(test)]
mod tests {
    use super::*;
    // 束縛テーブル導出後は本体で参照しないが、テストのアサーションで使う VK。
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME, VK_SPACE};

    #[test]
    fn test_is_navigation_key() {
        assert!(is_navigation_key(VK_UP.0));
        assert!(is_navigation_key(VK_DOWN.0));
        assert!(is_navigation_key(VK_RETURN.0));
        assert!(!is_navigation_key(KEY_A));
    }

    /// `F5` は更新コマンドの実束縛（#1044）。素通し集合に戻すと束縛より先に効いて
    /// 更新が無反応になるため、ここで固定する。
    #[test]
    fn test_f5_is_not_a_navigation_key() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F5;
        assert!(!is_navigation_key(VK_F5.0));
        assert!(should_handle_in_list_view(VK_F5.0, false, false, false));
        assert!(should_handle_in_tree_view(VK_F5.0, false, false, false));
    }

    #[test]
    fn test_is_tree_navigation_key() {
        assert!(is_tree_navigation_key(VK_UP.0));
        assert!(is_tree_navigation_key(VK_LEFT.0));
        // PageUp/Down はリストと同様にコンポーネント既定（ページ移動）へ素通しさせる。
        assert!(is_tree_navigation_key(VK_PRIOR.0));
        assert!(is_tree_navigation_key(VK_NEXT.0));
        assert!(!is_tree_navigation_key(VK_RETURN.0));
    }

    #[test]
    fn test_should_handle_in_list_view_page_keys_pass_through() {
        // PageUp/Down はリスト/ツリーとも is_(tree_)navigation_key で素通しさせるため、
        // コマンドとして横取りしない（横取りすると handler.rs に処理が無く no-op になる）。
        assert!(!should_handle_in_list_view(VK_PRIOR.0, false, false, false));
        assert!(!should_handle_in_list_view(VK_NEXT.0, false, false, false));
    }

    /// `Ctrl` 束縛のあるキーは **`Ctrl` 押下時にだけ**横取りする（#1574）。
    ///
    /// 既定表で `Ctrl` 専用束縛を持つのはタブ操作の 4 キーだけなので、それを代表に取る
    /// （実機ではこの 4 つを `GlobalKeyHandler` が手前で消費するため、ここが true になっても
    /// 挙動は変わらない。ユーザーが `[keybindings]` へ書いた `Ctrl` 専用の割当が届くように
    /// なるのが本題で、そちらは `merge` の
    /// `binding_a_ctrl_only_chord_reaches_dispatch_without_swallowing_the_plain_key` が見る）。
    ///
    /// `ctrl_pressed` のゲートを外すと単押しの `PageUp` / `PageDown` がコントロール既定の
    /// ページ移動を失う——下段の assert がその変異を捕まえる。
    #[test]
    fn test_should_handle_in_list_view_ctrl_only_bindings() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_INSERT, VK_NEXT, VK_PRIOR};
        for vkey in [VK_PRIOR.0, VK_NEXT.0, VK_INSERT.0] {
            assert!(
                should_handle_in_list_view(vkey, true, false, false),
                "Ctrl+{vkey:#x} は横取りされるべき"
            );
        }
        // 単押しは従来どおりコントロール既定へ素通しする（`Insert` は束縛テーブル外の
        // ハードコード予約で横取りされ続けるので、ここでは対象外。#1576）。
        for vkey in [VK_PRIOR.0, VK_NEXT.0] {
            assert!(
                !should_handle_in_list_view(vkey, false, false, false),
                "単押しの {vkey:#x} は素通しすべき"
            );
        }
        // Ctrl 束縛を持たない空きキーは Ctrl を押しても横取りしない（英字でないので
        // インクリメンタルサーチの経路にも乗らない）。
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F6;
        assert!(!should_handle_in_list_view(VK_F6.0, true, false, false));
    }

    #[test]
    fn test_should_handle_in_list_view() {
        // Space key
        assert!(should_handle_in_list_view(VK_SPACE.0, false, false, false));

        // Command key (e.g. 'K' for MakeDir)
        assert!(should_handle_in_list_view(KEY_K, false, true, false));

        // Ctrl + Alpha (Start search)
        assert!(should_handle_in_list_view(KEY_F, true, true, false));

        // Search mode
        assert!(should_handle_in_list_view(KEY_F, false, true, true));

        // Normal alpha input (not command, not search mode)
        assert!(!should_handle_in_list_view(KEY_F, false, true, false));
    }

    #[test]
    fn test_should_handle_in_list_view_key_end() {
        // End は #1525 で既定束縛（直前パターンのマークをトグル）を手放したので横取りしない。
        // ItemListView / ツリーの既定（末尾へ移動）へ素通しする。`Home` は
        // `select-all-toggle` の束縛が残るため横取りされたままで、先頭 / 末尾は非対称。
        assert!(!should_handle_in_list_view(VK_END.0, false, false, false));
        assert!(!should_handle_in_tree_view(VK_END.0, false, false, false));
        assert!(should_handle_in_list_view(VK_HOME.0, false, false, false));
    }

    #[test]
    fn test_should_handle_in_list_view_key_slash() {
        // '/' は即時フィルタ（#642）起動キーとしてリスト/ツリーで横取りする。
        assert!(should_handle_in_list_view(KEY_SLASH, false, false, false));
        assert!(should_handle_in_tree_view(KEY_SLASH, false, false, false));
    }

    #[test]
    fn test_should_handle_in_list_view_key_s() {
        // 'S' は検索モード（#649）起動キーとしてリスト/ツリーで横取りする。
        assert!(should_handle_in_list_view(KEY_S, false, true, false));
        assert!(should_handle_in_tree_view(KEY_S, false, true, false));
    }

    #[test]
    fn test_should_handle_in_list_view_key_q() {
        // Q は修飾なしでも常にコマンドとして処理される
        assert!(should_handle_in_list_view(KEY_Q, false, true, false));
        // 検索モード中でも同様
        assert!(should_handle_in_list_view(KEY_Q, false, true, true));
    }
}
