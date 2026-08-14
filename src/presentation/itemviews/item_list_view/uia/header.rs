//! 列ヘッダー（帯と各項目）のプロバイダー（#1223）。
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
//! 同型。UIA は要素 1 つにつきプロバイダー 1 つを要求するので型は分けざるを得ないが、中身は
//! このモジュールの自由関数へ寄せて 1 か所にしてある。
//!
//! どちらも生成時の**列構成の世代**を握る。可視カラムの切替（#836）や「場所」列（#653）の増減で
//! 同じ列番号が別の列を指すようになるため、素通しすると古い `HeaderItem(1)` が別の列名を返す。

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
    generation: Generation,
    propertyid: UIA_PROPERTY_ID,
) -> windows::core::Result<VARIANT> {
    with_generation(hwnd, element, generation, |state| {
        Ok(common_property(hwnd, state, element, propertyid))
    })
}

/// 木を辿る。行き先が無ければ「該当なし」。
fn navigate(
    hwnd: HWND,
    element: Element,
    generation: Generation,
    direction: NavigateDirection,
) -> windows::core::Result<IRawElementProviderFragment> {
    let target = with_generation(hwnd, element, generation, |state| {
        model::navigate(&shape_of(state), element, direction).ok_or_else(no_value)
    })?;
    Ok(fragment_for(hwnd, target))
}

/// スクリーン座標の矩形。
fn bounds(hwnd: HWND, element: Element, generation: Generation) -> windows::core::Result<UiaRect> {
    let rect = with_generation(hwnd, element, generation, |state| {
        Ok(client_rect_of(state, element))
    })?;
    Ok(bounding_rect(hwnd, rect))
}

/// ランタイム ID の SAFEARRAY。
fn runtime_id(element: Element, generation: Generation) -> windows::core::Result<*mut SAFEARRAY> {
    i32_array(&element.runtime_id(generation).ok_or_else(no_value)?)
}

// ============================================================
// ヘッダー帯
// ============================================================

/// 列ヘッダーの帯。個々の見出しを束ねるだけの容器。
#[implement(IRawElementProviderSimple, IRawElementProviderFragment)]
pub(super) struct HeaderProvider {
    hwnd: HWND,
    generation: Generation,
}

impl HeaderProvider {
    pub(super) fn new(hwnd: HWND, generation: Generation) -> Self {
        Self { hwnd, generation }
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
        property(self.hwnd, Element::Header, self.generation, propertyid)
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
        navigate(self.hwnd, Element::Header, self.generation, direction)
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        runtime_id(Element::Header, self.generation)
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        bounds(self.hwnd, Element::Header, self.generation)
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
    generation: Generation,
}

impl HeaderItemProvider {
    pub(super) fn new(hwnd: HWND, column: usize, generation: Generation) -> Self {
        Self {
            hwnd,
            column,
            generation,
        }
    }
}

impl HeaderItemProvider_Impl {
    fn element(&self) -> Element {
        Element::HeaderItem(self.column)
    }

    /// 画面に描かれている見出しそのもの（列レジストリ #887 の i18n ラベル）。
    fn label(&self) -> windows::core::Result<String> {
        let column = self.column;
        with_generation(self.hwnd, self.element(), self.generation, |state| {
            state
                .headers
                .get(column)
                .cloned()
                .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))
        })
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
        property(self.hwnd, self.element(), self.generation, propertyid)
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
        navigate(self.hwnd, self.element(), self.generation, direction)
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        runtime_id(self.element(), self.generation)
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        bounds(self.hwnd, self.element(), self.generation)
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
