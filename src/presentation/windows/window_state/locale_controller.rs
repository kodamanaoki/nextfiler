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
    /// 4. 自前描画コントロールの**支援技術向けの名前**（#802。実体は `SetWindowTextW`）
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

        // 4. 支援技術向けの名前（#802）。`set_accessible_name` の実体は `SetWindowTextW` で、
        //    生成時に 1 度だけ書き込むので**画面の文字列と同じ理由で取り残される**（PR#1676 の
        //    レビュー指摘）。見た目が変わらないぶん気付けず、スクリーンリーダーの利用者だけが
        //    旧言語を読まれ続ける。
        Self::reapply_accessible_names(state);
    }

    /// 自前描画コントロールの名前（#802）を現在のロケールで載せ直す（#1667 / PR#1676 レビュー）。
    ///
    /// 各コンポーネントの `apply_accessible_name` は**生成時と同じ関数**を通すので、カタログの
    /// キーがここと二重にはならない（二重に書くと片方だけ古くなる）。
    ///
    /// 名前を持つのは**帯・ペインの単位**だけで、個々のボタン・タブ・セグメントは自前描画で
    /// 子ウィンドウを持たない（項目単位の公開は #1222 以降の後続 Issue）。
    fn reapply_accessible_names(state: &mut WindowState) {
        // コマンドバーと、その内側のドライブバー（#881）。**委譲は実装側へ持たせない**——
        // 本番とモックの両方に写るので、この配線を落としてもテストが緑のままになる
        // （変異検証で実際に素通りした）。配線はここに置き、ここが唯一の門番になる。
        if let Some(tb) = &state.ui.ui_components.toolbar {
            tb.apply_accessible_name();
            if let Some(db) = tb.get_drive_bar() {
                db.apply_accessible_name();
            }
        }
        // アドレスバーだけは載せ方が違う（`SetWindowTextW` ではなく `IAccPropServices` の
        // 動的アノテーション。ウィンドウテキストが表示中のパスそのものなので名前に使えない）。
        // **1 度きり書き込む点は同じ**なので、ここで一緒に載せ直す（PR#1676 レビュー 2 巡目）。
        if let Some(ab) = &state.ui.ui_components.address_bar {
            ab.apply_accessible_name();
        }
        if let Some(bc) = &state.ui.ui_components.breadcrumb_bar {
            bc.apply_accessible_name();
        }
        if let Some(ph) = &state.ui.ui_components.preview_host {
            ph.apply_accessible_name();
        }
        if let Some(tree) = &state.ui.tree_view_state.view {
            tree.apply_accessible_name();
        }
        for pane in state.ui.pane_manager.panes.iter() {
            if let Some(tc) = &pane.tab_control {
                tc.apply_accessible_name();
            }
            if let Some(hv) = &pane.home_view {
                hv.apply_accessible_name();
            }
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.apply_accessible_name();
                }
            }
        }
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

    /// 支援技術向けの名前（#802）も載せ直すこと（PR#1676 のレビュー指摘）。
    ///
    /// 名前は `SetWindowTextW` で置いてくるだけなので、**画面を見ていても取り残しに気付けない**
    /// ——スクリーンリーダーの利用者だけが旧言語を読まれ続ける。したがってここで固定する。
    ///
    /// 観測できるのは trait 越しに持つ 4 つ（コマンドバー・その内側のドライブバー・ツリー・
    /// タブバー・一覧）まで。パンくず／プレビュー／ホームは具象型（実 HWND が要る）で
    /// テストに置けないため、**同じ 1 か所（`reapply_accessible_names`）へ並べる**ことで
    /// 取り残しを防いでいる。
    #[test]
    fn language_change_reapplies_accessible_names() {
        use crate::tests::mocks::{MockTabControl, MockToolbar, MockTreeView};

        let mut state = create_test_state();
        let views = attach_recording_views(&mut state);

        let toolbar = MockToolbar::new();
        let toolbar_calls = toolbar.accessible_name_calls.clone();
        let drive_bar_calls = toolbar.drive_bar.accessible_name_calls.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));

        let address_bar = crate::tests::mocks::MockAddressBar::new();
        let address_calls = address_bar.accessible_name_calls.clone();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar));

        let tree = MockTreeView::new(Vec::new());
        let tree_calls = tree.accessible_name_calls.clone();
        state.ui.tree_view_state.view = Some(Box::new(tree));

        let tab_control = MockTabControl::new();
        let tab_calls = tab_control.calls.clone();
        state.ui.pane_manager.panes[0].tab_control = Some(Box::new(tab_control));

        LocaleController::reapply(&mut state);

        assert_eq!(
            *toolbar_calls.lock().unwrap(),
            1,
            "コマンドバーの名前が旧言語のまま残る"
        );
        assert_eq!(
            *drive_bar_calls.lock().unwrap(),
            1,
            "ドライブバーの名前が旧言語のまま残る（コマンドバーの内側なので委譲が要る）"
        );
        assert_eq!(
            *address_calls.lock().unwrap(),
            1,
            "アドレスバーの名前が旧言語のまま残る（載せ方が動的アノテーションでも 1 度きり）"
        );
        assert_eq!(
            *tree_calls.lock().unwrap(),
            1,
            "ツリーの名前が旧言語のまま残る"
        );
        assert!(
            tab_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "apply_accessible_name"),
            "タブバーの名前が旧言語のまま残る"
        );
        assert!(
            all_calls(&views)
                .iter()
                .any(|c| c == "apply_accessible_name"),
            "一覧の名前が旧言語のまま残る"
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
