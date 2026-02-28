use super::specs::{ListViewOperation, TabControlOperation};
use windows::Win32::Foundation::HWND;

/// UIコントロールを生成するための抽象インターフェース
pub trait ViewFactory: Send + Sync {
    /// ListView を生成する
    fn create_list_view(&self, parent: HWND, id: i32)
    -> anyhow::Result<Box<dyn ListViewOperation>>;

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
    ) -> anyhow::Result<Box<dyn ListViewOperation>> {
        let lv = crate::presentation::components::listview::ListView::new(parent, id)?;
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
