//! グループ見出しのプロバイダー（#1292）。
//!
//! 見出しは行と同じ並びに交ざる Root の子で、配下の行を**含まない**（[`model`](super::model)
//! モジュール冒頭「グループ見出しは行の兄弟」）。`ViewState` は持たず、HWND・グループ位置・
//! 生成時の並びの世代だけを握る（[`uia`](super) モジュール冒頭「遅延生成」）。
//!
//! | パターン | 意味 |
//! | --- | --- |
//! | ExpandCollapse | 折りたたみ・展開 |
//! | Invoke | 既定の操作（＝折りたたみ状態の反転） |
//! | ScrollItem | 画面内へスクロール |
//!
//! 折りたたみは利用者操作（見出しのクリック・← キー）と同じ
//! [`view_ops::reorder_with_selection`] を通す。畳んだグループの項目を選択から落とす作法を
//! ここへ書き写すと、片方だけ直る。
//!
//! SelectionItem は名乗らない。見出しは選択集合に入らず、ルートの `GetSelection` にも現れない。

use super::*;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, IExpandCollapseProvider, IExpandCollapseProvider_Impl, IInvokeProvider,
    IInvokeProvider_Impl, IRawElementProviderFragment, IRawElementProviderFragment_Impl,
    IRawElementProviderFragmentRoot, IRawElementProviderSimple, IRawElementProviderSimple_Impl,
    IScrollItemProvider, IScrollItemProvider_Impl, NavigateDirection, ProviderOptions,
    UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_NamePropertyId, UIA_PATTERN_ID,
    UIA_PROPERTY_ID, UIA_ScrollItemPatternId, UiaRect,
};
use windows::core::{IUnknown, implement};

/// グループ位置 `group` の見出し 1 つに対応する UIA プロバイダー。
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IExpandCollapseProvider,
    IInvokeProvider,
    IScrollItemProvider
)]
pub(super) struct GroupProvider {
    hwnd: HWND,
    group: usize,
    generation: Generation,
}

impl GroupProvider {
    pub(super) fn new(hwnd: HWND, group: usize, generation: Generation) -> Self {
        Self {
            hwnd,
            group,
            generation,
        }
    }
}

impl GroupProvider_Impl {
    /// この見出しを指す [`Element`]。
    fn element(&self) -> Element {
        Element::GroupHeader(self.group)
    }

    /// `ViewState` を読んで `f` を適用する。ビューが既に無い・**この見出しが今の木に無い**なら
    /// `UIA_E_ELEMENTNOTAVAILABLE`。
    ///
    /// 世代（[`Element::depends_on`](super::model::Element::depends_on)）だけでは足りない。
    /// **グループ基準の解除は `structure_epoch` を進める経路を必ずしも通らず**、見出しは列構成にも
    /// 依存しないので、解除前に作られたプロバイダーがそのまま通ってしまう。モデルの `group_spans`
    /// はビューの幾何と別に更新されるため、素通しすると「木に出ていない見出し」の名前が読め、
    /// ExpandCollapse / Invoke / SetFocus まで成功する——どこにも見えない要素を畳んだり、
    /// そこへフォーカスを置けたりする。
    ///
    /// そこで**幾何が見出しを持つこと**（`Layouter::group_layout`。グループ解除では `None`。
    /// 表示モードは詳細・グリッドとも持つ。#1291）と**グループが実在すること**を毎回ここで確かめる。
    fn with_state<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        let group = self.group;
        with_generation(self.hwnd, self.element(), self.generation, move |state| {
            if state.layouter.group_layout().is_none() {
                return Err(element_not_available());
            }
            if group >= state.model.as_deref().map_or(0, |m| m.group_spans().len()) {
                return Err(element_not_available());
            }
            f(state)
        })
    }

    /// 折りたたみを `collapsed` へ揃える。既にその状態なら何もしない。
    fn set_collapsed(&self, collapsed: bool) -> windows::core::Result<()> {
        let group = self.group;
        let changed = self.with_state(|state| Ok(span_of(state, group)?.collapsed != collapsed))?;
        if !changed {
            return Ok(());
        }
        self.toggle()
    }

    /// 折りたたみ状態を反転する。利用者操作と同じ経路（モジュール冒頭）。
    fn toggle(&self) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let group = self.group;
        // 存在確認は借用の中で済ませ、実際の変更は借用を手放してから行う
        // （`reorder_with_selection` が自分で `ViewState` を取り直す）。
        self.with_state(|_| Ok(()))?;
        view_ops::reorder_with_selection(hwnd, |model| model.toggle_group_collapsed(group));
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
        Ok(())
    }
}

/// グループ `g` の定義。範囲外なら `E_INVALIDARG`。
fn span_of(
    state: &ViewState,
    g: usize,
) -> windows::core::Result<&crate::application::item_model::GroupSpan> {
    state
        .model
        .as_deref()
        .and_then(|m| m.group_spans().get(g))
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

impl IRawElementProviderSimple_Impl for GroupProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        match patternid {
            UIA_ExpandCollapsePatternId => {
                Ok(self.to_interface::<IExpandCollapseProvider>().into())
            }
            UIA_InvokePatternId => Ok(self.to_interface::<IInvokeProvider>().into()),
            UIA_ScrollItemPatternId => Ok(self.to_interface::<IScrollItemProvider>().into()),
            _ => Err(no_value()),
        }
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        let hwnd = self.hwnd;
        let group = self.group;
        let element = self.element();
        self.with_state(|state| {
            Ok(match propertyid {
                // 画面に描いているのと同じ「ラベル (件数)」（`group_header_text`）。
                UIA_NamePropertyId => variant_string(&group_header_text(span_of(state, group)?)),
                other => common_property(hwnd, state, element, other),
            })
        })
    }

    /// 見出しはウィンドウを持たない。ホストプロバイダーはルートだけが返す。
    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for GroupProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        let element = self.element();
        // `Shape` はビューのグループ行構成を借りるので、走査も借用の中で済ませる。
        let target = self.with_state(|state| {
            model::navigate(&shape_of(state), element, direction).ok_or_else(no_value)
        })?;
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

    /// キーボードフォーカスをこの見出しへ移す。ビュー自身のフォーカスも取る。
    fn SetFocus(&self) -> windows::core::Result<()> {
        let group = self.group;
        self.with_state(|state| {
            group_focus::set(state, group);
            Ok(())
        })?;
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}

impl IExpandCollapseProvider_Impl for GroupProvider_Impl {
    fn Expand(&self) -> windows::core::Result<()> {
        self.set_collapsed(false)
    }

    fn Collapse(&self) -> windows::core::Result<()> {
        self.set_collapsed(true)
    }

    /// 見出しは必ず展開・折りたたみのどちらかで、`LeafNode` にはならない。
    fn ExpandCollapseState(&self) -> windows::core::Result<ExpandCollapseState> {
        let group = self.group;
        self.with_state(|state| {
            Ok(model::expand_collapse_state(
                true,
                !span_of(state, group)?.collapsed,
            ))
        })
    }
}

impl IInvokeProvider_Impl for GroupProvider_Impl {
    /// 既定の操作は折りたたみ状態の反転（見出しのクリックと同じ）。
    fn Invoke(&self) -> windows::core::Result<()> {
        self.toggle()
    }
}

impl IScrollItemProvider_Impl for GroupProvider_Impl {
    fn ScrollIntoView(&self) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let group = self.group;
        self.with_state(|state| {
            let offset = state
                .layouter
                .offset_to_reveal_header(group)
                .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
            state.layouter.set_scroll_offset(offset);
            Ok(())
        })?;
        // 借用を手放してから描画・スクロールバー同期を行う（hover の hit-test でビューを読み返す）。
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return Err(element_not_available());
        };
        sync_scroll_pos(hwnd, state);
        Ok(())
    }
}
