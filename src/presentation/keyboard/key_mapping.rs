use super::constants::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F10, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};

/// ナビゲーションキーかどうかを判定
///
/// ここに載せたキーは [`ListViewKeyHandler`] が**既定でリストの既定動作へ素通しする**。
/// [`should_handle_in_list_view`] の 3 レーン（vkey 単位・修飾フォールバックあり）より先に効くので、
/// **そちらでコマンドを持たせたいキーを載せてはいけない**（かつて `F5` がここにあり、更新コマンドが
/// 無反応になっていた・#1044）。
///
/// **「絶対にコマンドにならないキー」ではない**（#1575）。ここに載るキーも
/// [`intercept_pass_through_key`] の完全一致レーンで割り当てられる——利用者が押している修飾と
/// フォーカスに対して明示的に 1 件割り当てたときだけ、素通しをやめて dispatch へ送る。したがって
/// ここは正確には「**完全一致の割当が無いかぎり譲るキー**」の集合。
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
///
/// [`is_navigation_key`] と同じく、完全一致の割当があれば
/// [`intercept_pass_through_key`] が横取りへ回す（#1575）。
pub fn is_tree_navigation_key(vkey: u16) -> bool {
    vkey == VK_UP.0
        || vkey == VK_DOWN.0
        || vkey == VK_LEFT.0
        || vkey == VK_RIGHT.0
        || vkey == VK_PRIOR.0
        || vkey == VK_NEXT.0
}

/// **素通し集合**のキーか（#1575）。
///
/// コントロール既定（カーソル移動・範囲選択・展開/折りたたみ・ページ移動・メニューバー起動）が
/// キーの本体で、**完全一致の割当があるときだけ**それを譲るキーの集合。
/// [`is_navigation_key`] に載るキーと `F10`（Windows がメニューバー起動キーとして
/// `WM_SYSKEYDOWN` で配送する）から成る。
///
/// この集合に入るキーは**押している修飾に依らず** [`intercept_pass_through_key`] だけで
/// 横取りが決まる。他の 4 レーン（[`should_handle_in_list_view`] の 3 つと
/// [`binding::intercept_alt_in_view`]）はこの集合を見ない。
///
/// [`binding::intercept_alt_in_view`]: super::binding::intercept_alt_in_view
pub fn is_pass_through_key(vkey: u16) -> bool {
    is_navigation_key(vkey) || vkey == VK_F10.0
}

/// [`素通し集合`](is_pass_through_key)のキーを、押している修飾と `scope` に**完全一致**する
/// 割当があるという理由で横取りすべきか（#1575）。
///
/// 素通しの早期 return より手前で引く唯一の判定。ここで `true` になったキーだけがコントロール既定を
/// 失う。判定の中身と「なぜ完全一致でなければならないか」は
/// [`binding::intercept_exact_in_view`] に書いてある。
///
/// **`Alt` 併用もここを通る。** `WM_SYSKEYDOWN` 経路（[`KeyEventFilter`]）は素通し集合のキーに
/// 限りこちらを引き、[`binding::intercept_alt_in_view`] の vkey 単位レーンへは渡さない。混ぜると
/// 「書いた chord そのもの・フォーカスした側だけ」という約束が `Alt` 段でだけ破れる——`Alt+PageUp`
/// だけを割り当てると修飾フォールバックで `Shift+Alt+PageUp` も同じコマンドになり、List 専用の
/// 割当がツリー側の `Alt+←` まで飲み込む。
///
/// [`binding::intercept_exact_in_view`]: super::binding::intercept_exact_in_view
/// [`binding::intercept_alt_in_view`]: super::binding::intercept_alt_in_view
/// [`KeyEventFilter`]: crate::presentation::key_event_filter
pub fn intercept_pass_through_key(
    vkey: u16,
    ctrl_pressed: bool,
    shift_pressed: bool,
    alt_pressed: bool,
    scope: super::binding::Scope,
) -> bool {
    super::binding::intercept_exact_in_view(
        super::binding::Chord {
            key: vkey,
            ctrl: ctrl_pressed,
            shift: shift_pressed,
            alt: alt_pressed,
        },
        scope,
    )
}

/// リストビューでコマンドとして処理すべきキーかどうかを判定
///
/// 横取り対象（コントロール既定を抑止して dispatch へ送る）を、chord→Command ID の束縛テーブル
/// （[`binding::intercept_in_view`]）から導出する（#878）。かつての約 30 キーのハードコード OR 列を
/// 置き換える。**併記するのは、dispatch の特殊段が実際に処理するキーだけ**（Omnibar 起動
/// `/`/`:`/`S`・`Esc`）。インクリメンタルサーチの起動キー（設定可能な起動修飾+英字、#1380）・検索中英字は常に横取りする。
///
/// `Insert` / `F4` の単独押下も #878 の置き換えで「抑止のみの予約」として併記が残っていたが、
/// **転送先に処理が無く、未割当のあいだ横取りしても何も起きないだけ**だったので #1576 で外した
/// （`End` が #1525 で素通しへ戻ったのと同じ形）。素通し先にも既定は無い——
/// `ItemListView` の `input::handle_keydown` は `Home` / `Space` / ナビゲーションキーしか見ず、
/// ツリー（同じ `ItemListView` の Tree モード。`input::handle_tree_keydown`）にもこの 2 キーの既定は無い。唯一変わるのはグループ表示で見出しに
/// フォーカスがあるときで、`group_focus` が「無関係なキー」として見出しフォーカスを外す
/// （`F6` など他の未割当キーと同じ扱いになる）。これで本関数の横取りは束縛テーブルから
/// 導出され、既定表を増減すれば自動で追随する——`binding` の `free_keys` テスト
/// （`free_keys_are_not_intercepted_in_views`）が「空きキー表に載る chord は横取りしない」を
/// 等式で固定しているので、同種の併記を足し戻すとそこで落ちる。
///
/// `Shift` 束縛は [`binding::intercept_shift_in_view`]、`Ctrl` 束縛は
/// [`binding::intercept_ctrl_in_view`] という別レーンで、**その修飾を押しているときにだけ**引く
/// （#1574 / #1494）。押下している修飾で引くレーンを分けるのが要点で、混ぜると単独押下
/// （コントロール既定や、単押し側に書いた別の割当）まで奪ってしまう。逆に
/// レーンごと無いと、その修飾専用の割当がそのキーに他の束縛が無い限り届かない。`Alt` 束縛は
/// `WM_SYSKEYDOWN` で届くのでここではなく
/// [`KeyEventFilter`](crate::presentation::key_event_filter) が
/// [`binding::intercept_alt_in_view`] で引く。
///
/// **修飾なしのレーンは `Shift` 押下に依らず引く。** `Shift` まで見て絞ると修飾フォールバックが
/// 横取りの手前で切れる（`F5` だけを割り当てた状態の `Shift+F5`）。
///
/// **素通し集合のキー（矢印 / `PageUp` / `PageDown`）はここへ来ない。** per-control ハンドラーが
/// 本関数の手前で [`intercept_pass_through_key`] を引き、完全一致の割当があればそこで横取りし、
/// 無ければ素通しして終わる（#1575）。
///
/// `scope` はフォーカス中のビュー（リスト / ツリー）。`strict_scope` の束縛（`[keybindings.list]` /
/// `[keybindings.tree]`、#1351）だけが反対側のビューで横取りされなくなる。
///
/// [`binding::intercept_in_view`]: super::binding::intercept_in_view
/// [`binding::intercept_shift_in_view`]: super::binding::intercept_shift_in_view
/// [`binding::intercept_ctrl_in_view`]: super::binding::intercept_ctrl_in_view
/// [`binding::intercept_alt_in_view`]: super::binding::intercept_alt_in_view
pub fn should_handle_in_list_view(
    vkey: u16,
    ctrl_pressed: bool,
    shift_pressed: bool,
    alt_pressed: bool,
    is_alpha: bool,
    is_searching: bool,
    scope: super::binding::Scope,
) -> bool {
    should_handle_in_list_view_with(
        super::binding::Chord {
            key: vkey,
            ctrl: ctrl_pressed,
            shift: shift_pressed,
            alt: alt_pressed,
        },
        is_alpha,
        is_searching,
        super::binding::isearch_keys(),
        scope,
    )
}

/// [`should_handle_in_list_view`] の本体。実効起動修飾 `keys`
/// を引数に取る純関数版（#1380。グローバル
/// [`binding::isearch_keys`] はテストから差し替えられな
/// いため）。押下中の修飾と仮想キーは `chord` にまとめて受ける。
fn should_handle_in_list_view_with(
    chord: super::binding::Chord,
    is_alpha: bool,
    is_searching: bool,
    keys: super::binding::IncrementalSearchKeys,
    scope: super::binding::Scope,
) -> bool {
    let super::binding::Chord {
        key: vkey,
        ctrl: ctrl_pressed,
        shift: shift_pressed,
        ..
    } = chord;

    // 束縛テーブルに修飾なしの束縛があるコマンドキー。Shift 押下時も引く（修飾フォールバックで
    // `Shift+F5` が `F5` へ落ちるため）。
    //
    // **`Ctrl`+英字では引かない**（#2585）。`Ctrl`+英字は素の英字へフォールバックしない
    // （`binding::relaxations`）ので、ここで横取りしても転送先で何も起きず飲み込むだけになる。
    // `Ctrl`+英字の割当は下の `Ctrl` レーンが拾う。
    if !(ctrl_pressed && is_alpha) && super::binding::intercept_in_view(vkey, scope) {
        return true;
    }

    // Shift 専用の束縛があるコマンドキー（#1494）。押下時に Shift が無ければ引かないので、
    // 単押しは上の判定どおりコントロール既定へ素通しする。
    if shift_pressed && super::binding::intercept_shift_in_view(vkey, scope) {
        return true;
    }

    // Ctrl 束縛のあるコマンドキー（#1574）。押下時に Ctrl が無ければ引かないので、単独押下は
    // 上の判定どおりコントロール既定へ素通しする。
    if ctrl_pressed && super::binding::intercept_ctrl_in_view(vkey, scope) {
        return true;
    }

    // テーブル外の特殊段キー。Omnibar 起動（'/'/':'/'S'）と Esc は dispatch の特殊段で処理する。
    // ここへ「転送先に処理が無いキー」を足すと、未割当のあいだコントロール既定も出ない無反応キーに
    // なる（#1576 で外した Insert/F4 がその形だった）。Omnibar 起動の 3 キーは特殊段が `Ctrl` 併用を
    // 見ないので、`Ctrl` 併用では引かない（#2585 で `Ctrl+S` が予約を外れ、無反応キーになるのを防ぐ）。
    if (!ctrl_pressed && matches!(vkey, KEY_SLASH | KEY_COLON | KEY_S)) || vkey == VK_ESCAPE.0 {
        return true;
    }

    // インクリメンタルサーチの起動キー
    // （設定可能な起動修飾+英字、#1380）。
    if is_alpha && keys.direction(chord).is_some() {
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
    shift_pressed: bool,
    alt_pressed: bool,
    is_alpha: bool,
    is_searching: bool,
) -> bool {
    // リストビューと同じロジックを、ツリーの scope で使用
    should_handle_in_list_view(
        vkey,
        ctrl_pressed,
        shift_pressed,
        alt_pressed,
        is_alpha,
        is_searching,
        super::binding::Scope::Tree,
    )
}

#[cfg(test)]
mod tests {
    use super::super::binding::Scope;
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
        assert!(should_handle_in_list_view(
            VK_F5.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(should_handle_in_tree_view(
            VK_F5.0, false, false, false, false, false
        ));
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
        assert!(!should_handle_in_list_view(
            VK_PRIOR.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(!should_handle_in_list_view(
            VK_NEXT.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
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
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_INSERT, VK_NEXT, VK_PRIOR};
        for vkey in [VK_PRIOR.0, VK_NEXT.0, VK_INSERT.0, VK_F4.0] {
            assert!(
                should_handle_in_list_view(vkey, true, false, false, false, false, Scope::List),
                "Ctrl+{vkey:#x} は横取りされるべき"
            );
        }
        // 単押しは従来どおりコントロール既定へ素通しする。`Insert` / `F4` は #1576 で
        // ハードコード併記を外したので、Ctrl 専用束縛を持つ 4 キーが揃ってこの形になった。
        for vkey in [VK_PRIOR.0, VK_NEXT.0, VK_INSERT.0, VK_F4.0] {
            assert!(
                !should_handle_in_list_view(vkey, false, false, false, false, false, Scope::List),
                "単押しの {vkey:#x} は素通しすべき"
            );
        }
        // Ctrl 束縛を持たない空きキーは Ctrl を押しても横取りしない（英字でないので
        // インクリメンタルサーチの経路にも乗らない）。`F6` は #1404 で `focus-other-pane` の
        // 既定キーになったので、未束縛の代表は `F7` に移した。
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F7;
        assert!(!should_handle_in_list_view(
            VK_F7.0,
            true,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
    }

    #[test]
    fn test_should_handle_in_list_view() {
        // Space key
        assert!(should_handle_in_list_view(
            VK_SPACE.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));

        // Command key (e.g. 'K' for MakeDir)
        assert!(should_handle_in_list_view(
            KEY_K,
            false,
            false,
            false,
            true,
            false,
            Scope::List,
        ));

        // Shift + Alpha (Start search, #2585)
        assert!(should_handle_in_list_view(
            KEY_F,
            false,
            true,
            false,
            true,
            false,
            Scope::List,
        ));

        // Ctrl + Alpha without a binding does not start a search and is not intercepted (#2585)
        assert!(!should_handle_in_list_view(
            KEY_J,
            true,
            false,
            false,
            true,
            false,
            Scope::List,
        ));

        // Ctrl + Alpha with a Ctrl binding (Ctrl+K = registered copy) is intercepted
        assert!(should_handle_in_list_view(
            KEY_K,
            true,
            false,
            false,
            true,
            false,
            Scope::List,
        ));

        // Search mode
        assert!(should_handle_in_list_view(
            KEY_F,
            false,
            false,
            false,
            true,
            true,
            Scope::List,
        ));

        // Normal alpha input (not command, not search mode)
        assert!(!should_handle_in_list_view(
            KEY_F,
            false,
            false,
            false,
            true,
            false,
            Scope::List,
        ));
    }

    #[test]
    fn test_should_handle_in_list_view_key_end() {
        // End は #1525 で既定束縛（直前パターンのマークをトグル）を手放したので横取りしない。
        // ItemListView / ツリーの既定（末尾へ移動）へ素通しする。`Home` は
        // `select-all-toggle` の束縛が残るため横取りされたままで、先頭 / 末尾は非対称。
        assert!(!should_handle_in_list_view(
            VK_END.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(!should_handle_in_tree_view(
            VK_END.0, false, false, false, false, false
        ));
        assert!(should_handle_in_list_view(
            VK_HOME.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
    }

    /// 単独 `Insert` / `F4` は素通し（#1576）。
    ///
    /// #878 で束縛テーブル導出へ移した際、この 2 キーだけ「抑止のみの予約」としてハードコードの
    /// 併記が残っていた。転送先（dispatch）に処理が無いので、横取りは**コントロール既定も出ない
    /// 無反応**を作るだけだった。
    ///
    /// `F4` は #1494 で `Shift+F4`（ターミナルをここで開く）が入ったため、**`Shift` 段だけが
    /// 横取りされる**。ここが単押しまで true に戻る変異＝`Shift` レーンを
    /// [`super::super::binding::intercept_in_view`] へ混ぜ戻した状態で、#1576 の素通しが失われる。
    #[test]
    fn test_should_handle_in_list_view_insert_and_f4_pass_through() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_INSERT};
        for vkey in [VK_INSERT.0, VK_F4.0] {
            assert!(
                !should_handle_in_list_view(vkey, false, false, false, false, false, Scope::List),
                "単独の {vkey:#x} はリストの既定へ素通しすべき"
            );
            assert!(
                !should_handle_in_tree_view(vkey, false, false, false, false, false),
                "単独の {vkey:#x} はツリーの既定へ素通しすべき"
            );
        }
        // `Shift+Insert` は未束縛のままなので素通し。`Shift+F4` だけが横取りされる（#1494）。
        assert!(!should_handle_in_list_view(
            VK_INSERT.0,
            false,
            true,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(
            should_handle_in_list_view(VK_F4.0, false, true, false, false, false, Scope::List),
            "Shift+F4 は横取りしてターミナルのコマンドへ送るべき"
        );
        assert!(
            should_handle_in_tree_view(VK_F4.0, false, true, false, false, false),
            "Shift+F4 は横取りしてターミナルのコマンドへ送るべき"
        );
    }

    #[test]
    fn test_should_handle_in_list_view_key_slash() {
        // '/' は即時フィルター（#642）起動キーとしてリスト/ツリーで横取りする。
        assert!(should_handle_in_list_view(
            KEY_SLASH,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(should_handle_in_tree_view(
            KEY_SLASH, false, false, false, false, false
        ));
    }

    #[test]
    fn test_should_handle_in_list_view_key_s() {
        // 'S' は検索モード（#649）起動キーとしてリスト/ツリーで横取りする。
        assert!(should_handle_in_list_view(
            KEY_S,
            false,
            false,
            false,
            true,
            false,
            Scope::List,
        ));
        assert!(should_handle_in_tree_view(
            KEY_S, false, false, false, true, false
        ));
    }

    #[test]
    fn test_should_handle_in_list_view_key_q() {
        // Q は修飾なしでも常にコマンドとして処理される
        assert!(should_handle_in_list_view(
            KEY_Q,
            false,
            false,
            false,
            true,
            false,
            Scope::List,
        ));
        // 検索モード中でも同様
        assert!(should_handle_in_list_view(
            KEY_Q,
            false,
            false,
            false,
            true,
            true,
            Scope::List,
        ));
    }

    /// `Shift` 束縛のあるキーは **`Shift` 押下時にだけ**横取りする（#1494）。
    ///
    /// 既定表で `Shift` 専用束縛を持ちながら**単押しが空いている**のは `F4`（ターミナルを
    /// ここで開く）だけなので、それを代表に取る。`shift_pressed` のゲートを外すと単押しの `F4` が
    /// #1576 で戻した素通しを失う——下段の assert がその変異を捕まえる。
    ///
    /// 単押し側にも束縛があるキー（`Shift+C` / `C` など）は修飾なしのレーンで拾われるので、
    /// この分離では挙動が変わらない。逆に修飾なしのレーンを `Shift` 非押下に絞ると、
    /// `Shift+K`（`K` へ修飾フォールバックする打鍵）が横取りの手前で切れる——最後の assert が
    /// その変異を捕まえる。
    #[test]
    fn test_should_handle_in_list_view_shift_only_bindings() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        assert!(should_handle_in_list_view(
            VK_F4.0,
            false,
            true,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(!should_handle_in_list_view(
            VK_F4.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        // Shift 束縛を持たない空きキーは Shift を押しても横取りしない。
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F7;
        assert!(!should_handle_in_list_view(
            VK_F7.0,
            false,
            true,
            false,
            false,
            false,
            Scope::List,
        ));
        // 修飾なしの束縛は Shift 押下でも引く（`Shift+K` → `K` の修飾フォールバック）。
        assert!(should_handle_in_list_view(
            KEY_K,
            false,
            true,
            false,
            true,
            false,
            Scope::List,
        ));
    }

    /// インクリメンタルサーチの横取りが実効起動修飾（#1380）に追随すること。
    ///
    /// グローバル [`super::binding::isearch_keys`] はプロセスで 1 つの値で、テストから差し替えると並行する他のテストへ漏れる
    /// ため、実効値を明示的に渡せる [`should_handle_in_list_view_with`] を直接叩く。
    #[test]
    fn isearch_intercept_follows_keys() {
        use super::super::binding::{Chord, IncrementalSearchKeys, Modifiers};

        let alt_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: false,
                shift: false,
                alt: true,
            }),
            backward: None,
        };
        // Alt 設定では Ctrl+J（未束縛の英字）はもう起動キーでないので横取りしない。
        assert!(!should_handle_in_list_view_with(
            Chord {
                key: KEY_J,
                ctrl: true,
                shift: false,
                alt: false,
            },
            true,
            false,
            alt_keys,
            Scope::List,
        ));
        // Alt+F はこの設定では起動キーなので横取りする。
        assert!(should_handle_in_list_view_with(
            Chord {
                key: KEY_F,
                ctrl: false,
                shift: false,
                alt: true,
            },
            true,
            false,
            alt_keys,
            Scope::List,
        ));

        let shift_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: false,
                shift: true,
                alt: false,
            }),
            backward: None,
        };
        // Shift 設定では未束縛の Shift+F を横取りする。
        assert!(should_handle_in_list_view_with(
            Chord {
                key: KEY_F,
                ctrl: false,
                shift: true,
                alt: false,
            },
            true,
            false,
            shift_keys,
            Scope::List,
        ));

        let none_keys = IncrementalSearchKeys {
            forward: None,
            backward: None,
        };
        // 割り当てなしでは Ctrl+J（未束縛の英字）も横取りしない。
        assert!(!should_handle_in_list_view_with(
            Chord {
                key: KEY_J,
                ctrl: true,
                shift: false,
                alt: false,
            },
            true,
            false,
            none_keys,
            Scope::List,
        ));

        // 既定（#2585 から forward=Shift）では Shift+F を横取りし、未束縛の Ctrl+J はしない
        // （`Ctrl+F` は #2587 で検索モードの束縛を得たので、束縛の側から横取りされる）。
        let defaults = IncrementalSearchKeys::default();
        assert!(should_handle_in_list_view_with(
            Chord {
                key: KEY_F,
                ctrl: false,
                shift: true,
                alt: false
            },
            true,
            false,
            defaults,
            Scope::List,
        ));
        assert!(!should_handle_in_list_view_with(
            Chord {
                key: KEY_J,
                ctrl: true,
                shift: false,
                alt: false
            },
            true,
            false,
            defaults,
            Scope::List,
        ));

        // `forward = "Ctrl"` を明示した設定では、従来どおり Ctrl+F を横取りする。
        let ctrl_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
            }),
            backward: None,
        };
        assert!(should_handle_in_list_view_with(
            Chord {
                key: KEY_F,
                ctrl: true,
                shift: false,
                alt: false
            },
            true,
            false,
            ctrl_keys,
            Scope::List,
        ));
    }

    /// 割り当てていない `Ctrl`+英字は、素の英字に束縛があっても一覧 / ツリーで横取りしない（#2585）。
    ///
    /// `Ctrl`+英字は素の英字へフォールバックしない（`binding::relaxations`）ので、修飾なしレーンが
    /// `Ctrl` 押下中に引かれると、転送先で何も起きずに飲み込むだけになる。`Ctrl+S` も同じで、
    /// Omnibar の検索モード起動（`S`）は `Ctrl` 併用を見ない。対照として、`Ctrl` レーンに載る
    /// 既定束縛（`Ctrl+K`）は横取りすることも見る。
    #[test]
    fn unbound_ctrl_alpha_is_not_intercepted() {
        use super::super::binding::{Chord, IncrementalSearchKeys};
        let ctrl = |key| Chord {
            key,
            ctrl: true,
            shift: false,
            alt: false,
        };
        let plain = |key| Chord {
            key,
            ctrl: false,
            shift: false,
            alt: false,
        };
        let defaults = IncrementalSearchKeys::default();
        for scope in [Scope::List, Scope::Tree] {
            for key in [KEY_R, KEY_N, KEY_S] {
                assert!(
                    !should_handle_in_list_view_with(ctrl(key), true, false, defaults, scope),
                    "Ctrl+{} を横取りしている（{scope:?}）",
                    char::from(key as u8)
                );
            }
            assert!(
                should_handle_in_list_view_with(ctrl(KEY_K), true, false, defaults, scope),
                "Ctrl+K（登録フォルダーへコピー）は Ctrl レーンで横取りする（{scope:?}）"
            );
        }
        // 素の英字と `S` は従来どおり横取りする。
        assert!(should_handle_in_list_view_with(
            plain(KEY_R),
            true,
            false,
            defaults,
            Scope::List
        ));
        assert!(should_handle_in_list_view_with(
            plain(KEY_S),
            true,
            false,
            defaults,
            Scope::List
        ));
    }
}
