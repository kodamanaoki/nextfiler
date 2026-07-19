//! アドレスバー（＋ドライブバー）の URL 追従を担う [`Panel`] 実装。
//!
//! Dolphin 同様、アドレスバーはサイドバーのドックウィジェットではないが、Issue #483 の課題
//! では「アクティブ URL の追従」を独自実装している要素として挙げられているため、共通の
//! [`Panel`] 抽象へ載せる。

use super::{Panel, PanelContext};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::StatusUiController;

/// アドレスバー文字列とドライブバー選択をアクティブ URL に追従させる Panel。
#[derive(Default)]
pub struct AddressBarPanel {
    url: Option<VirtualPath>,
}

impl AddressBarPanel {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Panel for AddressBarPanel {
    fn url(&self) -> Option<&VirtualPath> {
        self.url.as_ref()
    }

    fn set_stored_url(&mut self, url: VirtualPath) {
        self.url = Some(url);
    }

    fn on_url_changed(&mut self, ctx: &mut PanelContext) -> bool {
        // URL が実際に変わったときだけ呼ばれる（Push/Back/Forward）。アドレスバー入力中の
        // フォーカスでも表示名・ドライブバーを確実に同期するため force=true で更新する (#531)。
        StatusUiController::refresh_address_drive_bar(ctx.state, true);
        true
    }
}
