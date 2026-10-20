//! ロケール切替（#334 / #1667 / #1675）で**作り直す表示面**を 1 か所へ集めたコントローラー。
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
//! （ごみ箱などの Shell FS）で、そこでは修正前の実装が 12 秒後も旧言語のままだった。ツリーの
//! 見出しとパンくずは**ナビゲーションを挟むと直る**（#1675）——どちらも「操作すると消える」型。
//!
//! **アプリの言語で訳し直してよいのは、アプリが名付けたものだけ。** シェルの表示名
//! （デスクトップ／ダウンロード／ネットワーク／ごみ箱）は OS の表示言語に従うのが正しく、
//! ここで上書きすると Explorer と食い違う。
//!
//! [`i18n::change_language`]: crate::infrastructure::i18n::change_language

use super::{StatusUiController, TreeController, WindowState};

pub struct LocaleController;

impl LocaleController {
    /// 言語を切り替えた直後に、置いてある表示文字列を新しいロケールで作り直す（#1667）。
    ///
    /// [`i18n::change_language`](crate::infrastructure::i18n::change_language) が**成功した後**に
    /// 呼ぶこと。順序が逆だと旧ロケールで作り直すだけになる。
    ///
    /// 作り直すのは次の 6 つ。**利用者が操作しなくても目に入る常設表示**だけを対象にしている。
    ///
    /// 1. メニューバー（項目テキストを `HMENU` へ置いてある）
    /// 2. 一覧の列ヘッダー（ヘッダーコントロールへ置いてある）
    /// 3. ステータスバー Part 0（合成済みテキストを `set_text` してある）
    /// 4. ツリーの見出し（起動時に `fl!` で作った `FileItem` を持ち回る, #1675）
    /// 5. パンくずとアドレスバーとタブの見出し（セクション名を含む場所を開いていると残る, #1675）
    /// 6. 自前描画コントロールの**支援技術向けの名前**（#802。実体は `SetWindowTextW`）
    ///
    /// ここに**入れていない**もの:
    ///
    /// - ダイアログ類の文言。開くたびに作るので、次に開いた時点で新しい言語になる。
    /// - 描画のたびに `fl!` を引くオーナードローのラベル（ホーム画面のカード見出し、一覧の
    ///   プレースホルダー）。**ここから明示的に無効化はしない。** 上の 1〜3 が一覧と帯を
    ///   描き直すので巻き添えで新しい言語になり、ホーム画面は空き容量の問い合わせが戻って
    ///   描き直す。念のため `RedrawWindow` で全面を無効化する案は実機で試したが、対照ビルド
    ///   （この関数から追加ぶんを全部抜いたもの）でも同じ絵になり**差が出なかった**ので入れて
    ///   いない——効果を測れないものを常時 1 回の全面再描画と引き換えにはしない。
    /// - シェルの表示名（デスクトップ／ダウンロード／ネットワーク／ごみ箱）。**OS の表示言語に
    ///   従うのが正しい**ので、アプリの言語で訳し直してはならない。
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
        //    インクリメンタルサーチ中なら、合成が検索表示（`status-search`）を新しい言語で返す
        //    （#2315）。
        StatusUiController::update_status_info(state);

        // 4. ツリーの見出し（#1675）。文言は scheme レジストリから引き直し、ノードのテキストだけ
        //    差し替える。ここで `rebuild_tree_roots` を呼ぶと展開状態・選択・スクロール位置が
        //    全部飛ぶ——言語を変えただけで見ていた場所を見失う。
        TreeController::reapply_scheme_labels(state);

        // 5. パンくず・アドレスバー（#1675）。どちらも現在地の表示名を**置いてくる**方式で、
        //    セクション見出し（`home://` 等）を開いていると旧言語が残る。作り直しは
        //    ナビゲーション時と同じ 1 か所（`refresh_address_drive_bar`）に任せる。
        //
        //    `force` は `false`。パンくずは force 判定より手前で必ず更新されるので取り残しは
        //    残らず、アドレスバーだけは**入力中なら書き込まない**という既存の約束を守れる
        //    （設定ダイアログを開く前に打ちかけたパスを、言語変更のついでに消さない）。
        StatusUiController::refresh_address_drive_bar(state, false);

        // 6. タブの見出し（#1675）。`Tab::get_name` はセクション見出しをローカライズ名で返すので、
        //    `home://` や `drives://` を開いているタブは旧言語のまま残る。背面タブも含めて
        //    全部見る（切り替えてから見えるのでは、そのタブだけ旧言語が残る）。実際に書き換わる
        //    のはセクション見出しのタブだけで、フォルダーのタブには触らない
        //    （[`Pane::relabel_tab_for_locale`] に理由がある——一律の作り直しは実パスへの
        //    シェル問い合わせを起こし、到達不能な場所のタブで UI スレッドが止まる）。
        for pane in state.ui.pane_manager.panes.iter_mut() {
            for index in 0..pane.tabs.len() {
                pane.relabel_tab_for_locale(index);
            }
        }

        // 7. 支援技術向けの名前（#802）。`set_accessible_name` の実体は `SetWindowTextW` で、
        //    生成時に 1 度だけ書き込むので**画面の文字列と同じ理由で取り残される**（PR#1676 の
        //    レビュー指摘）。見た目が変わらないぶん気付けず、スクリーンリーダーの利用者だけが
        //    旧言語を読まれ続ける。
        Self::reapply_accessible_names(state);

        // 8. サイドペインのタブ見出しと詳細の行（#1507）。ホストへ**置いてくる**文字列なので、
        //    言語を切り替えても次に詳細を組み直すまで旧言語のまま残る。
        super::PreviewController::reapply_locale(state);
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
        if let Some(fb) = &state.ui.ui_components.folder_bar {
            fb.apply_accessible_name();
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
    use crate::presentation::components::specs::TreeViewOperation;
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

    /// ツリーへ `roots`（`(item_map へ登録する VirtualPath, 見出しに置く名前)` 列）を据え、
    /// ルートハンドルを入力順で返す。`Box<dyn TreeViewOperation>` へ入れた後もモデルは
    /// `node_text` 越しに読めるので、観測ハンドルの複製は要らない。
    fn install_tree(state: &mut WindowState, roots: &[(VirtualPath, &str)]) -> Vec<usize> {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockTreeView;

        let items: Vec<FileItem> = roots
            .iter()
            .map(|(vpath, name)| {
                FileItem::new(
                    (*name).to_string(),
                    vpath.to_path_buf(),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let view = MockTreeView::new(items);
        let handles = view.root_nodes();
        for ((vpath, _), &node) in roots.iter().zip(&handles) {
            state
                .ui
                .tree_view_state
                .item_map
                .insert(node, vpath.clone());
        }
        state.ui.tree_view_state.view = Some(Box::new(view));
        handles
    }

    fn node_text(state: &WindowState, node: usize) -> String {
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .expect("ツリーを据えてある")
            .node_text(node)
            .expect("ノードが存在する")
    }

    /// ロケール切替でツリーのセクション見出しを載せ直すこと（#1675）。
    ///
    /// 期待値は `fl!` のキー文字列ではなく [`section_display_name`] と突き合わせる。前者は
    /// 「i18n 未初期化なら `fl!` はキーを返す」という**同一プロセス内の他テスト次第で崩れる
    /// 前提**（#1663）に乗ってしまい、並行実行の順序で色が変わる。
    ///
    /// [`section_display_name`]: crate::presentation::utils::section_display_name
    #[test]
    fn language_change_relabels_tree_section_headers() {
        use crate::presentation::utils::section_display_name;

        let mut state = create_test_state();
        let home = VirtualPath::from_string("home://");
        let drives = VirtualPath::from_string("drives://");
        let roots = install_tree(
            &mut state,
            &[(home.clone(), "旧ホーム"), (drives.clone(), "旧ドライブ")],
        );

        LocaleController::reapply(&mut state);

        assert_eq!(
            node_text(&state, roots[0]),
            section_display_name(&home).expect("ホームの見出し名が引けること"),
            "ツリーのホームが旧言語のまま残る"
        );
        assert_eq!(
            node_text(&state, roots[1]),
            section_display_name(&drives).expect("ドライブの見出し名が引けること"),
            "ツリーのドライブ見出しが旧言語のまま残る"
        );
    }

    /// **シェルの表示名は訳し直さない**こと（#1675 の受け入れ条件）。ごみ箱・ネットワーク・
    /// ピン留めしたユーザーフォルダーの名前は OS の表示言語に従うのが正しく、アプリの言語で
    /// 上書きすると Explorer と食い違う。
    #[test]
    fn language_change_leaves_shell_display_names_alone() {
        let mut state = create_test_state();
        let recycle_bin =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        let desktop = VirtualPath::from_string("C:\\Users\\test\\Desktop");
        let roots = install_tree(
            &mut state,
            &[(recycle_bin, "ごみ箱"), (desktop, "デスクトップ")],
        );

        LocaleController::reapply(&mut state);

        assert_eq!(node_text(&state, roots[0]), "ごみ箱");
        assert_eq!(node_text(&state, roots[1]), "デスクトップ");
    }

    /// `parent` へ `children`（`(item_map へ登録する VirtualPath, 見出しに置く名前)` 列）を
    /// 固定順で取り付け、子ハンドルを入力順で返す。
    fn attach_children(
        state: &mut WindowState,
        parent: usize,
        children: &[(VirtualPath, &str)],
    ) -> Vec<usize> {
        use crate::domain::file_system::{FileItem, FileType};

        let items: Vec<FileItem> = children
            .iter()
            .map(|(vpath, name)| {
                FileItem::new(
                    (*name).to_string(),
                    vpath.to_path_buf(),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let handles = {
            let tv = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .expect("ツリーを据えてある");
            tv.set_children_ordered(parent, items)
        };
        for ((vpath, _), &node) in children.iter().zip(&handles) {
            state
                .ui
                .tree_view_state
                .item_map
                .insert(node, vpath.clone());
        }
        handles
    }

    /// クラウドセクション直下のサービス見出しも載せ直すこと。ブランド名は今のところ ja/en で
    /// 同じ綴りだが、**文言はカタログにある**ので訳された時点で同じ取り残しになる。
    ///
    /// **ID ベースの 2 サービス（Google Drive / Box）を必ず入れる**。ルートの `VirtualPath` を
    /// パス文字列へ落として照合すると、この 2 つだけ登録キーと一致せず静かに取り残される
    /// （PR#1684 のレビュー指摘。`to_path_buf()` は末尾 ID の `root` / `0` に潰れる）。
    /// URL 形の SharePoint だけで測るとその経路を通り抜ける。
    ///
    /// 一方**ピン留め直下は触らない**。ピンにはクラウドのサービスルートも登録でき、レジストリで
    /// 引けてしまうが、そちらの表示名は `pinned_display_name` が決める別系統で、ここで上書き
    /// すると同じ行の名前の出所が 2 つになる。
    #[test]
    fn language_change_relabels_cloud_services_but_not_pins() {
        use crate::application::navigator::{descriptor_for, root_vpath_for};
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH;

        let mut state = create_test_state();
        let roots = install_tree(
            &mut state,
            &[
                (VirtualPath::from_string(CLOUD_ROOT_PATH), "旧クラウド"),
                (VirtualPath::from_string(PINNED_ROOT_PATH), "旧ピン留め"),
            ],
        );
        // ツリーへ積むクラウドルートは本番（`build_tree_roots`）と同じく `root_vpath` から作る。
        let root_vpath = |path: &str| root_vpath_for(path).expect("正規ルートが引けること");
        let service = attach_children(
            &mut state,
            roots[0],
            &[
                (root_vpath(SHAREPOINT_ROOT_PATH), "旧 SharePoint"),
                (root_vpath("gdrive://root"), "旧 Google Drive"),
                (root_vpath("box://0"), "旧 Box"),
            ],
        );
        // ピン留めしたクラウドのサービスルート。**レジストリで引ける**が対象外。
        let pin = attach_children(
            &mut state,
            roots[1],
            &[(
                VirtualPath::from_string(SHAREPOINT_ROOT_PATH),
                "ピンの表示名",
            )],
        );

        LocaleController::reapply(&mut state);

        for (node, key) in service
            .iter()
            .zip([SHAREPOINT_ROOT_PATH, "gdrive://root", "box://0"])
        {
            let expected = (descriptor_for(key)
                .unwrap_or_else(|| panic!("{key} の記述子が引けること"))
                .display_name)();
            assert_eq!(
                node_text(&state, *node),
                expected,
                "クラウドのサービス見出し（{key}）が旧言語のまま残る"
            );
        }
        assert_eq!(
            node_text(&state, pin[0]),
            "ピンの表示名",
            "ピン留めの表示名を別系統の名前で上書きしている"
        );
    }

    /// 見出しの載せ直しで**展開状態・選択・子ノードが動かない**こと（#1675 の受け入れ条件）。
    /// ルートを作り直す実装（`rebuild_tree_roots`）だとここが落ちる——言語を変えただけで
    /// 見ていた場所を見失う。
    #[test]
    fn relabeling_keeps_the_tree_where_the_user_left_it() {
        use crate::domain::file_system::{FileItem, FileType};

        let mut state = create_test_state();
        let drives = VirtualPath::from_string("drives://");
        let roots = install_tree(&mut state, &[(drives, "旧ドライブ")]);
        let child = {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(roots[0]);
            let handles = tv.set_children(
                roots[0],
                vec![FileItem::new(
                    "C:\\".to_string(),
                    std::path::PathBuf::from("C:\\"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )],
            );
            tv.select_node(handles[0]);
            handles[0]
        };

        LocaleController::reapply(&mut state);

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            tv.is_node_expanded(roots[0]),
            "展開したセクションが畳まれた"
        );
        assert_eq!(
            tv.node_children(roots[0]),
            vec![child],
            "子ノードが作り直された"
        );
        assert_eq!(tv.selected_node(), Some(child), "選択が失われた");
        assert_eq!(
            tv.node_text(child).as_deref(),
            Some("C:\\"),
            "子の名前まで書き換えた"
        );
    }

    /// セクション見出しを開いているタブの見出しも載せ直すこと（#1675）。
    ///
    /// `Tab::get_name` はセクションをローカライズ名で返すので、`home://` のタブは旧言語のまま
    /// 残る。**背面タブ**（ここでは index 1）まで届くこと、そして**フォルダーのタブには
    /// 触らない**ことの両方を測る。後者は速度ではなく安全の問題で、見出しの作り直しは FS へ
    /// 表示名を問い合わせるため、到達不能な NAS のタブがあると UI スレッドが止まる。
    #[test]
    fn language_change_relabels_tabs_that_sit_on_a_section() {
        use crate::presentation::utils::section_display_name;
        use crate::tests::mocks::MockTabControl;

        let mut state = create_test_state();
        let home = VirtualPath::from_string("home://");
        let background = state.ui.pane_manager.panes[0].add_tab(home.clone());
        assert_ne!(
            background,
            state.ui.pane_manager.panes[0].active_tab_index(),
            "前提: ホームのタブは背面にある"
        );
        let tab_control = MockTabControl::new();
        let calls = tab_control.calls.clone();
        state.ui.pane_manager.panes[0].tab_control = Some(Box::new(tab_control));

        LocaleController::reapply(&mut state);

        let calls = calls.lock().unwrap().clone();
        let expected = format!(
            "set_item_text({background}, {})",
            section_display_name(&home).expect("ホームの見出し名が引けること")
        );
        assert!(
            calls.contains(&expected),
            "ホームを開いている背面タブの見出しが旧言語のまま残る: {calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("set_item_text(0,")),
            "フォルダーのタブまで作り直している（言語で変わらないのに FS へ問い合わせる）: {calls:?}"
        );
    }

    /// 現在地の表示（アドレスバー・パンくず）も載せ直すこと（#1675）。
    ///
    /// **パンくずは単体テストから観測できない**（`breadcrumb_bar` は実 `HWND` を要する具象型で、
    /// テストでは `None`）。ただし作り直しはアドレスバーと同じ 1 か所
    /// （`refresh_address_drive_bar`）に任せてあるので、ここが緑ならその呼び出しは配線されて
    /// いる——パンくずの見た目そのものは実機で確認する。
    #[test]
    fn language_change_relabels_the_current_location() {
        use crate::presentation::utils::section_display_name;

        let mut state = create_test_state();
        let home = VirtualPath::from_string("home://");
        let index = state.ui.pane_manager.panes[0].add_tab(home.clone());
        state.ui.pane_manager.panes[0].set_active_tab_index(index);

        // 編集中かの判定はフォーカス窓との一致で行う（`refresh_address_drive_bar`）。既定の
        // NULL ハンドルだと、ウィンドウを持たないテストスレッドの `GetFocus()`（＝ NULL）と
        // 一致して「入力中だから書かない」に落ちるため、非 NULL の擬似ハンドルを据える。
        let mut address_bar = crate::tests::mocks::MockAddressBar::new();
        address_bar.handle = crate::presentation::keyboard::handlers::test_support::test_hwnd(1);
        state.ui.ui_components.address_bar = Some(Box::new(address_bar));

        LocaleController::reapply(&mut state);

        let shown = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .expect("アドレスバーを据えてある")
            .get_path();
        assert_eq!(
            shown,
            section_display_name(&home).expect("ホームの見出し名が引けること"),
            "現在地の表示（アドレスバー／パンくず）が旧言語のまま残る"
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
