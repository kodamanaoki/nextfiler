use crate::presentation::components::address_bar::AddressBar;
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;

#[derive(Default)]
pub struct UIComponents {
    pub address_bar: Option<AddressBar>,
    pub toolbar: Option<Toolbar>,
    pub status_bar: Option<StatusBar>,
    pub cloud_status_icons: Option<CloudStatusIcons>,
}
