//! 列セル（詳細表示の 1 マス）のプロバイダ（#1223）。
//!
//! MSAA では種類・サイズ・更新日時を 1 本の文字列へ連結して行の説明にしていた（`accDescription`）。
//! UIA では 1 マスずつを要素として出すので、支援技術は「サイズ列は 12 KB」と列を指して読める。
//! そのために [`ITableItemProvider::GetColumnHeaderItems`] が
//! [`Element::HeaderItem`] を返し、値と列名が結び付く。
//!
//! セルはフォーカスも選択も持たない。値を読ませるだけの要素なので Value パターン（読み取り専用）
//! だけを公開する。

use super::*;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    IGridItemProvider, IGridItemProvider_Impl, IRawElementProviderFragment,
    IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, ITableItemProvider, ITableItemProvider_Impl, IValueProvider,
    IValueProvider_Impl, NavigateDirection, ProviderOptions, UIA_GridItemPatternId,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_TableItemPatternId,
    UIA_ValuePatternId, UiaRect,
};
use windows::core::{BSTR, IUnknown, implement};

/// 行 `row` の `column` 列目のセル。
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IGridItemProvider,
    ITableItemProvider,
    IValueProvider
)]
pub(super) struct CellProvider {
    hwnd: HWND,
    row: usize,
    column: usize,
    generation: Generation,
}

impl CellProvider {
    pub(super) fn new(hwnd: HWND, row: usize, column: usize, generation: Generation) -> Self {
        Self {
            hwnd,
            row,
            column,
            generation,
        }
    }
}

impl CellProvider_Impl {
    /// このセルを指す [`Element`]。
    fn element(&self) -> Element {
        Element::Cell {
            row: self.row,
            column: self.column,
        }
    }

    /// `ViewState` を読んで `f` を適用する。
    ///
    /// ビューが既に無い場合と、**並びが作成時から変わっている**場合は
    /// `UIA_E_ELEMENTNOTAVAILABLE`（行と同じ規約。[`row`](super::row) を参照）。
    fn with_state<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        let state = unsafe { live_state(self.hwnd) }?;
        if Generation::new(state.selection.structure_epoch()) != self.generation {
            return Err(element_not_available());
        }
        f(state)
    }

    /// このセルに実際に描かれているテキスト。
    ///
    /// 値が非同期解決で埋まる列（「状態」列 #1105）は描画と同じくビュー側のサイドテーブルから
    /// 引く。未解決なら空文字で、描画されているものと食い違わせない。
    fn text(&self) -> windows::core::Result<String> {
        let row = self.row;
        let column = self.column;
        self.with_state(|state| {
            let spec = state.metrics.columns.get(column).ok_or_else(|| {
                windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG)
            })?;
            let column_id = spec.column;
            let roles = roles_at(state, row)?;
            let stable_id = state.model.as_deref().and_then(|m| m.stable_id(row));
            Ok(
                effective_cell_text(&state.cell_overrides, stable_id, column_id, &roles)
                    .to_string(),
            )
        })
    }
}

impl IRawElementProviderSimple_Impl for CellProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        match patternid {
            UIA_GridItemPatternId => Ok(self.to_interface::<IGridItemProvider>().into()),
            UIA_TableItemPatternId => Ok(self.to_interface::<ITableItemProvider>().into()),
            UIA_ValuePatternId => Ok(self.to_interface::<IValueProvider>().into()),
            _ => Err(no_value()),
        }
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        // 名前と値は同じセルテキスト。Name しか読まないクライアントと Value を読む
        // クライアントの両方が同じ内容を得るようにする。
        if propertyid == UIA_NamePropertyId {
            return Ok(variant_string(&self.text()?));
        }
        let hwnd = self.hwnd;
        let element = self.element();
        self.with_state(|state| Ok(common_property(hwnd, state, element, propertyid)))
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for CellProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        let shape = self.with_state(|state| Ok(shape_of(state)))?;
        let target = model::navigate(shape, self.element(), direction).ok_or_else(no_value)?;
        Ok(fragment_for(self.hwnd, target))
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        i32_array(
            &self
                .element()
                .runtime_id(self.generation)
                .ok_or_else(no_value)?,
        )
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        let hwnd = self.hwnd;
        let element = self.element();
        let rect = self.with_state(|state| Ok(client_rect_of(state, element)))?;
        Ok(bounding_rect(hwnd, rect))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    /// セルはフォーカスを受け取れない（`IsKeyboardFocusable` も偽）。行がフォーカスの単位。
    fn SetFocus(&self) -> windows::core::Result<()> {
        Err(no_value())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}

impl IGridItemProvider_Impl for CellProvider_Impl {
    fn Row(&self) -> windows::core::Result<i32> {
        Ok(self.row as i32)
    }

    fn Column(&self) -> windows::core::Result<i32> {
        Ok(self.column as i32)
    }

    /// セルの結合は無い。
    fn RowSpan(&self) -> windows::core::Result<i32> {
        Ok(1)
    }

    fn ColumnSpan(&self) -> windows::core::Result<i32> {
        Ok(1)
    }

    fn ContainingGrid(&self) -> windows::core::Result<IRawElementProviderSimple> {
        simple_for(self.hwnd, Element::Root)
    }
}

impl ITableItemProvider_Impl for CellProvider_Impl {
    /// 行ヘッダーは持たない（[`root`](super::root) の `GetRowHeaders` と対）。
    fn GetRowHeaderItems(&self) -> windows::core::Result<*mut SAFEARRAY> {
        provider_array(&[])
    }

    /// このセルが属する列のヘッダー項目。これが空だと値だけが読み上げられ、どの列か分からない。
    fn GetColumnHeaderItems(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let header = simple_for(self.hwnd, Element::HeaderItem(self.column))?;
        provider_array(&[header])
    }
}

impl IValueProvider_Impl for CellProvider_Impl {
    /// 一覧は表示専用。書き換え要求は受け付けない（改名はインラインリネーム #899 の担当）。
    fn SetValue(&self, _val: &windows::core::PCWSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_ACCESSDENIED,
        ))
    }

    fn Value(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from(self.text()?))
    }

    fn IsReadOnly(&self) -> windows::core::Result<windows_core::BOOL> {
        Ok(true.into())
    }
}
