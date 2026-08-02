//! 列ヘッダー（帯と各項目）のプロバイダ（#1223）。
//!
//! ヘッダーを要素として公開するのは、`ITableProvider::GetColumnHeaders` /
//! `ITableItemProvider::GetColumnHeaderItems` が**ヘッダー要素そのもの**を返す契約だから。ここが
//! 空だと Table パターンを名乗っても支援技術は列に名前を付けられず、「12 KB」がどの列の値か
//! 分からないまま読み上げられる（[`cell`](super::cell) モジュール冒頭）。
//!
//! 列ヘッダーはクリックでソートを切り替えられるが、Invoke パターンは公開しない。ヘッダーの
//! クリックは「押す」ではなく「昇順・降順を切り替える」で、押すたびに意味が変わるため、押す前に
//! どうなるかを説明できない。
//!
//! 帯（[`HeaderProvider`]）と項目（[`HeaderItemProvider`]）は名前の決め方だけが違い、残りは
//! 同型。UIA は要素 1 つにつきプロバイダ 1 つを要求するので型は分けざるを得ないが、中身は
//! このモジュールの自由関数へ寄せて 1 か所にしてある。

use super::*;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderFragment, IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, NavigateDirection, ProviderOptions,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UiaRect,
};
use windows::core::{IUnknown, implement};

// ============================================================
// 帯と項目に共通の実装
// ============================================================

/// 名前以外の UIA プロパティ。名前は要素ごとに決め方が違うので呼び出し側で先に処理する。
fn property(
    hwnd: HWND,
    element: Element,
    propertyid: UIA_PROPERTY_ID,
) -> windows::core::Result<VARIANT> {
    let state = unsafe { live_state(hwnd) }?;
    Ok(common_property(hwnd, state, element, propertyid))
}

/// 木を辿る。行き先が無ければ「該当なし」。
fn navigate(
    hwnd: HWND,
    element: Element,
    direction: NavigateDirection,
) -> windows::core::Result<IRawElementProviderFragment> {
    let state = unsafe { live_state(hwnd) }?;
    let target = model::navigate(shape_of(state), element, direction).ok_or_else(no_value)?;
    Ok(fragment_for(hwnd, target))
}

/// スクリーン座標の矩形。
fn bounds(hwnd: HWND, element: Element) -> windows::core::Result<UiaRect> {
    let state = unsafe { live_state(hwnd) }?;
    let rect = client_rect_of(state, element);
    Ok(bounding_rect(hwnd, rect))
}

/// ランタイム ID の SAFEARRAY。
fn runtime_id(element: Element) -> windows::core::Result<*mut SAFEARRAY> {
    // ヘッダーは行の並びに依存しないので世代を混ぜない（渡す値は無視される）。
    i32_array(
        &element
            .runtime_id(Generation::new(0))
            .ok_or_else(no_value)?,
    )
}

// ============================================================
// ヘッダー帯
// ============================================================

/// 列ヘッダーの帯。個々の見出しを束ねるだけの容器。
#[implement(IRawElementProviderSimple, IRawElementProviderFragment)]
pub(super) struct HeaderProvider {
    hwnd: HWND,
}

impl HeaderProvider {
    pub(super) fn new(hwnd: HWND) -> Self {
        Self { hwnd }
    }
}

impl IRawElementProviderSimple_Impl for HeaderProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    /// ヘッダーは操作パターンを持たない（クリックの意味はモジュール冒頭）。
    fn GetPatternProvider(&self, _patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        Err(no_value())
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        if propertyid == UIA_NamePropertyId {
            return Ok(variant_string(&crate::fl!("acc-name-column-header")));
        }
        property(self.hwnd, Element::Header, propertyid)
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for HeaderProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        navigate(self.hwnd, Element::Header, direction)
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        runtime_id(Element::Header)
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        bounds(self.hwnd, Element::Header)
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    /// ヘッダーはキーボードで到達できない（`IsKeyboardFocusable` も偽）。
    fn SetFocus(&self) -> windows::core::Result<()> {
        Err(no_value())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}

// ============================================================
// ヘッダー項目
// ============================================================

/// 列ヘッダーの 1 項目（「名前」「サイズ」など）。
#[implement(IRawElementProviderSimple, IRawElementProviderFragment)]
pub(super) struct HeaderItemProvider {
    hwnd: HWND,
    column: usize,
}

impl HeaderItemProvider {
    pub(super) fn new(hwnd: HWND, column: usize) -> Self {
        Self { hwnd, column }
    }
}

impl HeaderItemProvider_Impl {
    fn element(&self) -> Element {
        Element::HeaderItem(self.column)
    }

    /// 画面に描かれている見出しそのもの（列レジストリ #887 の i18n ラベル）。
    fn label(&self) -> windows::core::Result<String> {
        let state = unsafe { live_state(self.hwnd) }?;
        state
            .headers
            .get(self.column)
            .cloned()
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))
    }
}

impl IRawElementProviderSimple_Impl for HeaderItemProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, _patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        Err(no_value())
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        if propertyid == UIA_NamePropertyId {
            return Ok(variant_string(&self.label()?));
        }
        property(self.hwnd, self.element(), propertyid)
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for HeaderItemProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        navigate(self.hwnd, self.element(), direction)
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        runtime_id(self.element())
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        bounds(self.hwnd, self.element())
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        Err(no_value())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}
