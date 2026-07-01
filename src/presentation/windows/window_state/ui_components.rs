use crate::presentation::components::address_bar::AddressBar;
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;

#[derive(Default)]
pub struct UIComponents {
    /// Omnibar 本体（#644）。パス入力/フィルタ等を単一 COMBOBOX で扱う。
    pub address_bar: Option<AddressBar>,
    /// Omnibar の現在モード（#644）。`address_bar` の意味・通知・背景更新可否を切り替える。
    pub omnibar_mode: OmnibarMode,
    pub toolbar: Option<Toolbar>,
    pub status_bar: Option<StatusBar>,
    pub cloud_status_icons: Option<CloudStatusIcons>,
}
