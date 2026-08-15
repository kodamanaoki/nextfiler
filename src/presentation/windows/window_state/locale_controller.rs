//! ロケール切替（#334 / #1667）で**作り直す表示面**を 1 か所へ集めたコントローラー。
//!
//! `fl!` で作った文字列には 2 種類ある:
//!
//! - **描くたびに引き直すもの**（オーナードローのラベル、`WM_PAINT` で組み立てるテキスト）。
//!   ローダーを差し替えれば次の再描画で勝手に新しい言語になるので、ここに用は無い。
//! - **一度コントロールへ置いてくるもの**（`set_text` / `SetWindowTextW` / メニュー項目）。
//!   [`i18n::change_language`] はローダーを差し替えるだけで、**既に書き込まれた文字列は
//!   書き直さない**。作り直す責任は呼び出し側にあり、それがこのモジュール。
//!
//! **常設表示に「置いてくる」種類の `fl!` を足したら、[`LocaleController::reapply`] にも足すこと。**
//! 足し忘れは「言語を切り替えた直後だけ旧言語が残り、たまたまその表示を書き直す操作をした
//! 瞬間に直る」形で出る——テストも実機の打鍵確認も緑のまま通り、利用者だけが混在した画面を
//! 見る（#1667 のステータスバーがまさにこれで、#334 の実装から取り残されていた）。
//!
//! **場所によっては勝手に直るので、実機で 1 回試して「出ない」を根拠にしないこと。** #1667 の
//! 実測では、ローカルドライブ上のフォルダーだと言語を切り替えた 0.5 秒後には新しい言語になって
//! いた——空き容量の非同期問い合わせ（[`StatusUiController::handle_disk_space_probed`]）が
//! 戻ってきて Part 0 を描き直すため。取り残しがそのまま残るのは、空き容量も監視も走らない場所
//! （ごみ箱などの Shell FS）で、そこでは修正前の実装が 12 秒後も旧言語のままだった。
//!
//! [`i18n::change_language`]: crate::infrastructure::i18n::change_language

use super::{StatusUiController, WindowState};

pub struct LocaleController;

impl LocaleController {
    /// 言語を切り替えた直後に、置いてある表示文字列を新しいロケールで作り直す（#1667）。
    ///
    /// [`i18n::change_language`](crate::infrastructure::i18n::change_language) が**成功した後**に
    /// 呼ぶこと。順序が逆だと旧ロケールで作り直すだけになる。
    ///
    /// 作り直すのは次の 3 つ。**利用者が操作しなくても目に入る常設表示**だけを対象にしている。
    ///
    /// 1. メニューバー（項目テキストを `HMENU` へ置いてある）
    /// 2. 一覧の列ヘッダー（ヘッダーコントロールへ置いてある）
    /// 3. ステータスバー Part 0（合成済みテキストを `set_text` してある）
    ///
    /// ここに**入れていない**もの:
    ///
    /// - ダイアログ類の文言。開くたびに作るので、次に開いた時点で新しい言語になる。
    /// - 描画のたびに `fl!` を引くオーナードローのラベル。再描画で追随する。
    /// - **ツリーのセクション名（`tree-home` などの起動時投入）とパンくずのセグメント。実機で
    ///   取り残しを確認済みだが、#1675 として分けてある**（#1667 の範囲はステータスバーまで）。
    ///   ツリーはノードを作り直すと展開状態・選択・スクロールの保存と復元が要り、パンくずは
    ///   `BreadcrumbBar::set_segments` の「同じ内容なら早期 return」を迂回する必要がある＝
    ///   ステータスバーと同じ値段では済まないため。
    /// - タブのラベル。フォルダー名なので言語に依らない（`fl!` はアクセシブル名だけ）。
    pub fn reapply(state: &mut WindowState) {
        // 1. メニューバーの再構築。実ウィンドウがあるときだけ（テストからは素通りする）。
        if let Some(hwnd) = state.ui.main_window {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, DrawMenuBar, GetMenu};
                let old_menu = GetMenu(hwnd);
                if let Err(e) = crate::presentation::components::menu::create_menu(hwnd) {
                    log::error!("Failed to rebuild menu after language change: {}", e);
                } else {
                    if !old_menu.0.is_null() {
                        let _ = DestroyMenu(old_menu);
                    }
                    let _ = DrawMenuBar(hwnd);
                }
            }
        }

        // 2. 列ヘッダーのテキストだけを更新する（アイテムデータを破壊しない）。非アクティブな
        //    タブの分も含めて全部やる——切り替えてから見えるのでは、そのタブだけ旧言語が残る。
        for pane in state.ui.pane_manager.panes.iter() {
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.update_column_headers(&state.ui.theme_state.theme);
                }
            }
        }

        // 3. ステータスバー Part 0 を合成し直す（#1667）。
        //
        //    フル更新の `update_status_bar` ではなく `update_status_info` を呼ぶ。前者は
        //    `refresh_disk_space` を起こすが、言語が変わっても空き容量は変わらない——問い合わせは
        //    背景スレッドとはいえ、コールドなネットワークドライブでは数秒かかる仕事を、表示文字列を
        //    作り直すためだけに増やす理由が無い。直前に問い合わせた値をそのまま再合成する。
        //
        //    インクリメンタルサーチ中は Part 0 をサーチ側が `status-search` で書いているが、ここでは
        //    `may_repaint_status_part0` で遠慮しない。言語変更は設定ダイアログ（モーダル）を閉じた
        //    直後に届く**利用者起点**の更新で、背景の問い合わせ完了のように入力中へ割り込む類では
        //    ないため（サーチが生きていたとしても、次の 1 打鍵でクエリ表示に戻る）。
        StatusUiController::update_status_info(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// アクティブペインの全タブへ観測可能な `MockListView` を差し込み、呼び出し記録を覗く
    /// ハンドルを返す（`Box<dyn ListViewOperation>` へ入れた後は中を覗けないため）。
    fn attach_recording_views(state: &mut WindowState) -> Vec<Arc<Mutex<Vec<String>>>> {
        let mut handles = Vec::new();
        for tab in state.ui.pane_manager.panes[0].tabs.iter_mut() {
            let view = MockListView::new();
            handles.push(view.calls.clone());
            tab.list_view = Some(Box::new(view));
        }
        handles
    }

    fn all_calls(handles: &[Arc<Mutex<Vec<String>>>]) -> Vec<String> {
        handles
            .iter()
            .flat_map(|h| h.lock().unwrap().clone())
            .collect()
    }

    /// ロケール切替で**列ヘッダーとステータスバーの両方**を作り直すこと（#1667）。
    ///
    /// ステータスバーは合成済みテキストを `set_text` で置いてくる方式で、テストからは書き込み先が
    /// 無い（`status_bar` は実 Win32 なので `None`）。代わりに、合成が必ず通るビューへの
    /// `selection_summary` 問い合わせを観測点にする。**ステータスバーの作り直しを外すとここが
    /// 赤になる**——これが #1667 の不具合そのもの（メニューと列ヘッダーだけ作り直していた）。
    #[test]
    fn language_change_rebuilds_column_headers_and_the_status_bar() {
        let mut state = create_test_state();
        let views = attach_recording_views(&mut state);

        LocaleController::reapply(&mut state);

        let calls = all_calls(&views);
        assert!(
            calls.iter().any(|c| c == "update_column_headers"),
            "列ヘッダーが旧言語のまま残る: {calls:?}"
        );
        assert!(
            calls.iter().any(|c| c == "selection_summary"),
            "ステータスバー Part 0 を合成し直していない（旧言語が残る）: {calls:?}"
        );
    }

    /// 列ヘッダーの作り直しは**非アクティブなタブにも**届くこと。アクティブなタブだけを直すと、
    /// タブを切り替えた先に旧言語が残る。
    #[test]
    fn language_change_reaches_inactive_tabs() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));
        let tabs = state.ui.pane_manager.panes[0].tabs.len();
        assert!(tabs > 1, "前提: タブが 2 つ以上ある");
        let views = attach_recording_views(&mut state);

        LocaleController::reapply(&mut state);

        let headers = all_calls(&views)
            .iter()
            .filter(|c| *c == "update_column_headers")
            .count();
        assert_eq!(headers, tabs, "全タブの列ヘッダーを作り直していない");
    }
}
