use super::specs::{ListViewOperation, TabControlOperation};
use crate::presentation::itemviews::item_list_view::ItemListView;
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::HWND;

/// UIコントロールを生成するための抽象インターフェース
pub trait ViewFactory: Send + Sync {
    /// ListView（オーナードロー統一ビュー）を生成する。
    fn create_list_view(
        &self,
        parent: HWND,
        id: i32,
        theme: &Theme,
    ) -> anyhow::Result<Box<dyn ListViewOperation>>;

    /// TabControl を生成する
    fn create_tab_control(
        &self,
        parent: HWND,
        id: i32,
    ) -> anyhow::Result<Box<dyn TabControlOperation>>;
}

pub struct WindowsViewFactory;

impl ViewFactory for WindowsViewFactory {
    fn create_list_view(
        &self,
        parent: HWND,
        id: i32,
        theme: &Theme,
    ) -> anyhow::Result<Box<dyn ListViewOperation>> {
        let lv = ItemListView::new(parent, id, theme)?;
        Ok(Box::new(lv))
    }

    fn create_tab_control(
        &self,
        parent: HWND,
        id: i32,
    ) -> anyhow::Result<Box<dyn TabControlOperation>> {
        let tc = crate::presentation::components::tab_control::TabControl::new(parent, id)?;
        Ok(Box::new(tc))
    }
}
