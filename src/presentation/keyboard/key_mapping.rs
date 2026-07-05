use super::constants::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_HOME, VK_LEFT, VK_MENU,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};

/// ナビゲーションキーかどうかを判定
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
        || vkey == VK_F5.0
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
pub fn should_handle_in_list_view(
    vkey: u16,
    ctrl_pressed: bool,
    is_alpha: bool,
    is_searching: bool,
) -> bool {
    // 常にコマンドとして扱うキー
    if vkey == VK_SPACE.0
        || vkey == KEY_1
        || vkey == KEY_2
        || vkey == KEY_3
        || vkey == KEY_4
        || vkey == VK_HOME.0
        // End は ItemListView の既定（末尾移動）を使わせず、NextFiler のキーバインドとして
        // 横取りする。現状は何もしない予約キー（将来別コマンドへ割り当て可能）。
        || vkey == VK_END.0
        || vkey == KEY_K
        || vkey == KEY_C
        || vkey == KEY_M
        || vkey == KEY_N
        || vkey == KEY_E
        || vkey == KEY_I
        || vkey == KEY_P
        || vkey == KEY_U
        || vkey == KEY_T
        || vkey == KEY_B
        || vkey == VK_DELETE.0
        || vkey == KEY_D
        || vkey == KEY_L
        || vkey == KEY_A
        || vkey == KEY_R
        || vkey == KEY_X
        || vkey == KEY_Q
        || vkey == KEY_Z
        || vkey == KEY_Y
        || vkey == KEY_S
        || vkey == KEY_INSERT
        || vkey == KEY_F4
        || vkey == KEY_BACKSLASH
        || vkey == KEY_SLASH
        || vkey == KEY_COLON
        || vkey == KEY_CARET
        || vkey == VK_ESCAPE.0
    {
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

    #[test]
    fn test_is_navigation_key() {
        assert!(is_navigation_key(VK_UP.0));
        assert!(is_navigation_key(VK_DOWN.0));
        assert!(is_navigation_key(VK_RETURN.0));
        assert!(!is_navigation_key(KEY_A));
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
        // End は NextFiler のキーバインドとして横取りする（予約キー）。
        // ItemListView の既定（末尾移動）には到達させない。
        assert!(should_handle_in_list_view(VK_END.0, false, false, false));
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
