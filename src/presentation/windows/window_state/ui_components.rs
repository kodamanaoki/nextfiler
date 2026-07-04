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
    /// フィルタモードに入ったときのディレクトリ（canonical URL）。同一ディレクトリの refresh
    /// （ファイル操作完了・監視）ではフィルタを維持し、別ディレクトリへのナビゲーションでのみ
    /// 畳むための基準（#644）。
    pub omnibar_filter_origin: Option<String>,
    /// 検索モード（#649）に入ったときのディレクトリ（canonical URL）。同一ディレクトリの
    /// refresh では入力中の検索語を保持し、別ディレクトリへのナビゲーションでのみ畳むための
    /// 基準（`omnibar_filter_origin` と同型）。
    pub omnibar_search_origin: Option<String>,
    /// コマンドパレット（#42）で現在ドロップダウンに並んでいるコマンドの ID 列（表示順）。
    /// COMBOBOX のリスト位置（`CB_GETCURSEL`）からコマンド ID を引くために保持する。
    /// itemdata ポインタの再解釈を避けるため、対応はこの並列 Vec で行う。
    pub omnibar_command_results: Vec<usize>,
    pub toolbar: Option<Toolbar>,
    pub status_bar: Option<StatusBar>,
    pub cloud_status_icons: Option<CloudStatusIcons>,
}
