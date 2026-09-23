//! フラグメントルート（ビュー自身）のプロバイダー（#1223）。
//!
//! 一覧・ツリーそのものを表す要素で、木の入口になる。ここだけがホストプロバイダー
//! （`UiaHostProviderFromHwnd`）を返し、ウィンドウ由来のプロパティとランタイム ID の接頭辞を
//! OS の実装へ委ねる。
//!
//! 公開するパターンは 4 つ。
//!
//! | パターン | 意味 | 条件 |
//! | --- | --- | --- |
//! | Selection | 選択集合と多重選択の可否 | 常時 |
//! | Grid | 行数・列数とセルの引き当て | 列があるモード（List） |
//! | Table | 列ヘッダーと行列の主従 | 同上 |
//! | Scroll | 縦スクロール位置と可視割合 | 常時 |

// `super`（[`uia`]）は親の `item_list_view` を丸ごと取り込んでいるので、この 1 行で
// `ViewState` / `state_mut` / `Rect` などビュー側の型もそのまま使える。
use super::*;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    IGridProvider, IGridProvider_Impl, IRawElementProviderFragment,
    IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, IScrollProvider, IScrollProvider_Impl, ISelectionProvider,
    ISelectionProvider_Impl, ITableProvider, ITableProvider_Impl, NavigateDirection,
    ProviderOptions, RowOrColumnMajor, RowOrColumnMajor_RowMajor, ScrollAmount,
    ScrollAmount_NoAmount, UIA_GridPatternId, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
    UIA_ScrollPatternId, UIA_ScrollPatternNoScroll, UIA_SelectionPatternId, UIA_TablePatternId,
    UiaRect,
};
use windows::core::{IUnknown, implement};

/// 一覧ビュー 1 つに対応する UIA フラグメントルート。
///
/// 状態は持たず HWND だけを握る（[`uia`](super) モジュール冒頭「寿命と再入」）。
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    ISelectionProvider,
    IGridProvider,
    ITableProvider,
    IScrollProvider
)]
pub(super) struct RootProvider {
    hwnd: HWND,
}

impl RootProvider {
    pub(super) fn new(hwnd: HWND) -> Self {
        Self { hwnd }
    }
}

impl RootProvider_Impl {
    /// `ViewState` を読んで `f` を適用する。ビューが既に無ければ `UIA_E_ELEMENTNOTAVAILABLE`。
    fn with_state<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        f(unsafe { live_state(self.hwnd) }?)
    }

    /// スクロールオフセットを `offset` へ移す（有効範囲へ丸めるのは `Layouter`）。
    fn scroll_to(&self, offset: i32) -> windows::core::Result<()> {
        self.with_state(|state| {
            state.layouter.set_scroll_offset(offset);
            Ok(())
        })?;
        // 借用を手放してから描画・スクロールバー同期を行う（hover の hit-test でビューを読み返す）。
        let Some(state) = (unsafe { state_mut(self.hwnd) }) else {
            return Err(element_not_available());
        };
        sync_scroll_pos(self.hwnd, state);
        Ok(())
    }
}

impl IRawElementProviderSimple_Impl for RootProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        let has_columns = self.with_state(|state| Ok(shape_of(state).has_columns()))?;
        match patternid {
            UIA_SelectionPatternId => Ok(self.to_interface::<ISelectionProvider>().into()),
            UIA_ScrollPatternId => Ok(self.to_interface::<IScrollProvider>().into()),
            // 列が無いモード（ツリー・グリッド）で表を名乗ると、行数 × 0 列の空の表になる。
            UIA_GridPatternId if has_columns => Ok(self.to_interface::<IGridProvider>().into()),
            UIA_TablePatternId if has_columns => Ok(self.to_interface::<ITableProvider>().into()),
            _ => Err(no_value()),
        }
    }

    /// 名前はウィンドウテキスト（`SetWindowTextW` で載せた i18n 名, #802）。
    ///
    /// ここで返さなくてもホストプロバイダーが同じ値を出すが、木を辿らずに名前だけを問い合わせる
    /// クライアントのために自前でも返す。
    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        let hwnd = self.hwnd;
        self.with_state(|state| {
            Ok(match propertyid {
                UIA_NamePropertyId => {
                    variant_string(&crate::presentation::accessibility::accessible_name(hwnd))
                }
                other => common_property(hwnd, state, Element::Root, other),
            })
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        host_provider(self.hwnd)
    }
}

impl IRawElementProviderFragment_Impl for RootProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        // `Shape` はビューのグループ行構成を借りるので、走査も借用の中で済ませる。
        let target = self.with_state(|state| {
            model::navigate(&shape_of(state), Element::Root, direction).ok_or_else(no_value)
        })?;
        Ok(fragment_for(self.hwnd, target))
    }

    /// ルートは自前のランタイム ID を持たない。ホスト（HWND）の ID がそのまま使われる。
    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        let rc = client_bounds(self.hwnd)?;
        Ok(bounding_rect(
            self.hwnd,
            Some(Rect {
                x: rc.left,
                y: rc.top,
                width: rc.right - rc.left,
                height: rc.bottom - rc.top,
            }),
        ))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for RootProvider_Impl {
    /// スクリーン座標の直下にある最も深い要素。
    ///
    /// 行の上ならセル（列があるモード）まで降りる。ヘッダー帯の上ならヘッダー項目。どれにも
    /// 当たらない余白ならルート自身を返す（クライアントは「ここは容器の地の部分」と読む）。
    fn ElementProviderFromPoint(
        &self,
        x: f64,
        y: f64,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        let hwnd = self.hwnd;
        let point = to_client(hwnd, x, y);
        let rc = client_bounds(hwnd)?;
        if point.x < rc.left || point.x >= rc.right || point.y < rc.top || point.y >= rc.bottom {
            return Err(no_value());
        }
        let element = self.with_state(|state| {
            let shape = shape_of(state);
            let column_at = |x: i32| {
                state
                    .layouter
                    .hit_test_column(x)
                    .filter(|c| *c < shape.columns)
            };
            // ヘッダー帯（行領域の外）。列があるモードでしか存在しない。
            if shape.has_columns() && point.y < state.metrics.header_height {
                return Ok(match column_at(point.x) {
                    Some(column) => Element::HeaderItem(column),
                    None => Element::Header,
                });
            }
            let Some(row) = state.layouter.hit_test(point.x, point.y) else {
                // 見出し行はアイテムの当たり判定に出てこない（#880）ので、別に問い合わせる。
                // 見出しは子（セル）を持たないのでここで打ち止め。
                return Ok(state
                    .layouter
                    .hit_test_group_header(point.x, point.y)
                    .map_or(Element::Root, Element::GroupHeader));
            };
            Ok(match column_at(point.x).filter(|_| shape.has_columns()) {
                Some(column) => Element::Cell { row, column },
                None => Element::Row(row),
            })
        })?;
        Ok(fragment_for(hwnd, element))
    }

    /// キーボードフォーカスのある子孫（行またはグループ見出し, #1292）。
    /// ビューにフォーカスが無い、またはどこにも無ければ「該当なし」。
    fn GetFocus(&self) -> windows::core::Result<IRawElementProviderFragment> {
        if !view_has_focus(self.hwnd) {
            return Err(no_value());
        }
        let target = self
            .with_state(|state| Ok(accessible::focus_target(state)))?
            .ok_or_else(no_value)?;
        let element = match target {
            accessible::Target::Item(index) => Element::Row(index),
            accessible::Target::Header(g) => Element::GroupHeader(g),
            accessible::Target::Container => return Err(no_value()),
        };
        Ok(fragment_for(self.hwnd, element))
    }
}

impl ISelectionProvider_Impl for RootProvider_Impl {
    /// 選択中の行すべてのプロバイダー。
    ///
    /// 全選択された数万件のフォルダーではその件数ぶんの要素を作ることになるが、これは
    /// クライアントが明示的に要求した集合であり、間引くとクライアントは「これで全部」と読む。
    fn GetSelection(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let hwnd = self.hwnd;
        let selected = self.with_state(|state| Ok(state.selection.selected_indices()))?;
        let providers = selected
            .into_iter()
            .map(|index| simple_for(hwnd, Element::Row(index)))
            .collect::<windows::core::Result<Vec<_>>>()?;
        provider_array(&providers)
    }

    /// ツリーは選択が常に 1 つ。一覧（List / Grid）は複数選択できる（[`ViewMode::selects_multiple`]。
    /// この契約に反する選択要求は行側が同じモードの判定で断る, #2238）。
    fn CanSelectMultiple(&self) -> windows::core::Result<windows_core::BOOL> {
        self.with_state(|state| Ok(state.mode.selects_multiple().into()))
    }

    /// 選択 0 件の状態を取り得る（起動直後・全解除後）。
    fn IsSelectionRequired(&self) -> windows::core::Result<windows_core::BOOL> {
        Ok(false.into())
    }
}

impl IGridProvider_Impl for RootProvider_Impl {
    fn GetItem(&self, row: i32, column: i32) -> windows::core::Result<IRawElementProviderSimple> {
        let hwnd = self.hwnd;
        let element = self.with_state(|state| {
            let shape = shape_of(state);
            let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) else {
                return Err(windows::core::Error::from(E_INVALIDARG));
            };
            if row >= shape.count || column >= shape.columns {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            Ok(Element::Cell { row, column })
        })?;
        simple_for(hwnd, element)
    }

    fn RowCount(&self) -> windows::core::Result<i32> {
        self.with_state(|state| Ok(shape_of(state).count as i32))
    }

    fn ColumnCount(&self) -> windows::core::Result<i32> {
        self.with_state(|state| Ok(shape_of(state).columns as i32))
    }
}

impl ITableProvider_Impl for RootProvider_Impl {
    /// 行ヘッダーは持たない（行の見出しは名前列そのもの）。
    fn GetRowHeaders(&self) -> windows::core::Result<*mut SAFEARRAY> {
        provider_array(&[])
    }

    /// 列ヘッダー項目。これが空だと支援技術は「12 KB」がどの列の値か言えない。
    fn GetColumnHeaders(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let hwnd = self.hwnd;
        let columns = self.with_state(|state| Ok(shape_of(state).columns))?;
        let providers = (0..columns)
            .map(|column| simple_for(hwnd, Element::HeaderItem(column)))
            .collect::<windows::core::Result<Vec<_>>>()?;
        provider_array(&providers)
    }

    fn RowOrColumnMajor(&self) -> windows::core::Result<RowOrColumnMajor> {
        Ok(RowOrColumnMajor_RowMajor)
    }
}

impl IScrollProvider_Impl for RootProvider_Impl {
    /// 1 刻み＝1 行、大刻み＝1 ページ。横スクロールは持たないので `NoAmount` 以外は不正。
    fn Scroll(
        &self,
        horizontalamount: ScrollAmount,
        verticalamount: ScrollAmount,
    ) -> windows::core::Result<()> {
        if horizontalamount != ScrollAmount_NoAmount {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        let offset = self.with_state(|state| {
            let delta = model::scroll_delta(
                verticalamount,
                state.metrics.row_height,
                state.rows_viewport_height(),
            )
            .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
            Ok(state.layouter.scroll_offset() + delta)
        })?;
        self.scroll_to(offset)
    }

    fn SetScrollPercent(
        &self,
        horizontalpercent: f64,
        verticalpercent: f64,
    ) -> windows::core::Result<()> {
        if horizontalpercent != UIA_ScrollPatternNoScroll {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        let offset = self.with_state(|state| {
            model::offset_for_percent(verticalpercent, state.layouter.max_scroll_offset())
                .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
        })?;
        self.scroll_to(offset)
    }

    /// 横スクロールは持たない（列は表示幅で切り詰める）。
    fn HorizontalScrollPercent(&self) -> windows::core::Result<f64> {
        Ok(UIA_ScrollPatternNoScroll)
    }

    fn VerticalScrollPercent(&self) -> windows::core::Result<f64> {
        self.with_state(|state| {
            Ok(model::scroll_percent(
                state.layouter.scroll_offset(),
                state.layouter.max_scroll_offset(),
            ))
        })
    }

    fn HorizontalViewSize(&self) -> windows::core::Result<f64> {
        Ok(100.0)
    }

    fn VerticalViewSize(&self) -> windows::core::Result<f64> {
        self.with_state(|state| {
            Ok(model::view_size_percent(
                state.rows_viewport_height(),
                state.layouter.content_height(),
            ))
        })
    }

    fn HorizontallyScrollable(&self) -> windows::core::Result<windows_core::BOOL> {
        Ok(false.into())
    }

    fn VerticallyScrollable(&self) -> windows::core::Result<windows_core::BOOL> {
        self.with_state(|state| Ok((state.layouter.max_scroll_offset() > 0).into()))
    }
}
