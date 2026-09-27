//! サイドバー Panel 共通基底抽象（Issue #483）。
//!
//! Dolphin の `Panel`（`src/panels/panel.h`）に倣い、アクティブ ViewContainer の URL 変更を
//! 受けて自身を更新する要素を共通の [`Panel`] トレイトへ統一する。これまで TreeView /
//! アドレスバー等が個別に実装していた「アクティブ URL の追従」を [`PanelHost`] が一元的に
//! 全 Panel へ通知する。将来 Properties パネル・タグパネル等を足す際の足場にもなる。

mod address_bar_panel;
mod tree_view_panel;

pub use address_bar_panel::AddressBarPanel;
pub use tree_view_panel::TreeViewPanel;

use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::StatusUiController;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;

/// Panel のメソッドへ渡す可変コンテキスト。`WindowState` 全体と対象ウィンドウを束ねる。
///
/// `WindowState` が `panels` を所有するため、ディスパッチ時は [`PanelHost`] が一旦
/// `panels` を取り出してから本コンテキストを構築する（借用の二重化を避ける）。
pub struct PanelContext<'a> {
    pub state: &'a mut WindowState,
    pub window: HWND,
}

/// Panel がコンテキストメニューへ提供するカスタムアクション（Dolphin の
/// `customContextMenuActions()` 相当）。現状は Panel 実装が空 Vec を返すのみで、
/// 将来 Properties/タグパネル等が利用する拡張口（Issue #483 の足場）。
#[allow(dead_code)]
pub struct PanelAction {
    pub id: u32,
    pub label: String,
}

/// サイドバー Panel 共通基底（Dolphin の `Panel`）。
///
/// 派生は [`Panel::on_url_changed`] のみ実装すれば、アクティブ URL の変更追従に乗れる。
/// `set_url` の既定実装が「URL が変化したときだけ `on_url_changed` を呼ぶ」差分判定を担う。
pub trait Panel {
    /// この Panel が最後に受け取った URL（Dolphin の `Panel::url()`）。
    fn url(&self) -> Option<&VirtualPath>;

    /// 内部に保持する URL を更新する（差分判定や強制再同期で [`PanelHost`] が使う）。
    fn set_stored_url(&mut self, url: VirtualPath);

    /// 新しい URL を設定する（Dolphin の `Panel::setUrl` スロット相当）。
    /// 既存 URL と異なる場合のみ保持値を更新して [`Panel::on_url_changed`] を呼ぶ。
    /// 実際に追従処理が走ったら `true` を返す。
    fn set_url(&mut self, url: VirtualPath, ctx: &mut PanelContext) -> bool {
        if self.url() == Some(&url) {
            return false;
        }
        self.set_stored_url(url);
        self.on_url_changed(ctx)
    }

    /// URL 変更に追従して自身を更新する（Dolphin の純粋仮想 `urlChanged()`）。
    fn on_url_changed(&mut self, ctx: &mut PanelContext) -> bool;

    /// 同一 URL のままでも表示内容が変わり得るため、強制再同期 ([`PanelHost::reload`]) の
    /// 対象にすべきかどうか。既定は `false`（表示内容が URL の純粋な関数である Panel、
    /// 例: アドレスバーは同一 URL での再同期が無意味、かつ入力中テキストを上書きし得るため
    /// 除外する）。ツリービューのようにフォルダー内容が URL と独立に変わる Panel は `true`。
    fn supports_forced_reload(&self) -> bool {
        false
    }

    /// コンテキストメニューへ追加するカスタムアクション（既定は無し）。
    fn custom_context_menu_actions(&self) -> Vec<PanelAction> {
        Vec::new()
    }

    /// 設定変更時に呼ばれる（既定は無処理）。
    fn refresh_settings(&mut self, _ctx: &mut PanelContext) {}
}

/// 登録された Panel 群を束ね、アクティブ URL の変更を一括通知する窓口。
///
/// `Vec<Box<dyn Panel>>` は `WindowState.ui.panels` に保持される。各ディスパッチでは
/// `std::mem::take` で一旦取り出し、`PanelContext` 経由で `&mut WindowState` を渡して
/// 反復し、終わったら戻す（Rust の借用規則に沿った定番パターン）。
pub struct PanelHost;

impl PanelHost {
    /// アクティブペインの現在パスを返す。
    fn active_url(state: &WindowState) -> Option<VirtualPath> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .map(|p| p.get_current_path().clone())
    }

    /// アクティブ URL の変更を全 Panel へ通知する（差分判定あり）。併せてステータスバーを更新する。
    /// 同一 URL のときは各 Panel の `set_url` が追従をスキップする。
    pub fn url_changed(state: &mut WindowState, window: HWND) {
        // 一覧側のマウスでのタブ / ペイン切り替えはすべてここを通る（#2296。ホームビューへの
        // 切り替えは通らず、`HVN_GOT_FOCUS` 側で同じ判定をする）。検索を始めたビューから
        // 離れていたら検索を終え、元のビューに一致ハイライトを残さない。
        crate::presentation::windows::window_state::SearchController::end_search_if_active_view_changed(
            state, window,
        );
        let Some(url) = Self::active_url(state) else {
            return;
        };
        let mut panels = std::mem::take(&mut state.ui.panels);
        {
            let mut ctx = PanelContext {
                state: &mut *state,
                window,
            };
            for panel in panels.iter_mut() {
                panel.set_url(url.clone(), &mut ctx);
            }
        }
        state.ui.panels = panels;
        // ステータスバー（件数）/クラウド接続アイコンは URL 追従要素ではないため Panel 化せず、
        // ここで明示的に更新する。
        StatusUiController::update_status_bar(state);
    }

    /// 同一 URL でも内容が変わり得る Panel を強制的に再同期する（差分判定をバイパス）。
    /// ツリービュー表示の ON 切替・ファイル操作後の再描画・明示的なツリー同期要求などで使う。
    ///
    /// アドレスバーのように表示内容が URL の純粋な関数である Panel
    /// ([`Panel::supports_forced_reload`] が `false`) は対象外。これにより、ファイル操作完了が
    /// アドレスバー入力中に割り込んでもユーザー入力を上書きしない。
    pub fn reload(state: &mut WindowState, window: HWND) {
        let Some(url) = Self::active_url(state) else {
            return;
        };
        let mut panels = std::mem::take(&mut state.ui.panels);
        {
            let mut ctx = PanelContext {
                state: &mut *state,
                window,
            };
            for panel in panels.iter_mut() {
                if !panel.supports_forced_reload() {
                    continue;
                }
                panel.set_stored_url(url.clone());
                panel.on_url_changed(&mut ctx);
            }
        }
        state.ui.panels = panels;
    }

    /// 設定変更を全 Panel へ通知する。
    pub fn refresh_settings(state: &mut WindowState, window: HWND) {
        let mut panels = std::mem::take(&mut state.ui.panels);
        {
            let mut ctx = PanelContext {
                state: &mut *state,
                window,
            };
            for panel in panels.iter_mut() {
                panel.refresh_settings(&mut ctx);
            }
        }
        state.ui.panels = panels;
    }
}
