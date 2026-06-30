use crate::presentation::components::address_bar::AddressBar;
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::filter_input::FilterInput;
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;

#[derive(Default)]
pub struct UIComponents {
    pub address_bar: Option<AddressBar>,
    /// 即時フィルタ入力欄（#642）。アドレスバー行に重ねて表示し、フィルタモード時のみ可視。
    pub filter_input: Option<FilterInput>,
    pub toolbar: Option<Toolbar>,
    pub status_bar: Option<StatusBar>,
    pub cloud_status_icons: Option<CloudStatusIcons>,
}
