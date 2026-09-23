//! 行（一覧の項目 / ツリーのノード）のプロバイダー（#1223）。
//!
//! `ViewState` は持たず、HWND・表示順インデックス・生成時の並びの世代だけを握る。数万件のうち
//! UIA が要求した行のぶんだけ作られ、クライアントが手放した時点で消える
//! （[`uia`](super) モジュール冒頭「遅延生成」）。
//!
//! | パターン | 意味 | 条件 |
//! | --- | --- | --- |
//! | SelectionItem | 選択・選択への追加／除外 | 常時 |
//! | Invoke | 開く（フォルダーは進入、ファイルは実行） | 常時 |
//! | ScrollItem | 画面内へスクロール | 常時 |
//! | ExpandCollapse | 展開・折りたたみ | ツリーの展開し得るノード |
//! | Toggle | 操作対象チェック（#480） | 一覧（List / Grid）の `..` 以外 |
//!
//! 操作はすべて**利用者の操作と同じ経路**へ流す。展開はキー操作と同じ
//! [`input::on_tree_toggle`] を通し（子が未ロードなら遅延ロードが要るため、可視状態だけを変える
//! `expand_node` では中身が空のまま開く）、実行は Enter と同じ `ILVN_ITEM_ACTIVATED` を親へ送り、
//! チェックは [`ItemListController::on_toggle_check`] を通す（`SelectionManager` を直接触ると
//! `..` の保護規約を迂回する）。選択は [`ItemListController::on_accessible_select`] を通し、
//! 一覧ではクリックと同じくチェックも連動させる（#2231。直接触るとハイライトだけが動き、
//! 反転表示されているのに操作対象にならない）。
//!
//! 公開した契約と操作も食い違わせない。ツリーはルートが `CanSelectMultiple = false` を返すので、
//! 結果が単独選択に収まらない要求（他のノードが選ばれている状態の `AddToSelection`）は
//! `UIA_E_INVALIDOPERATION` で断る。判定は MSAA `accSelect` と共有する
//! [`accessible_select_keeps_single`](crate::presentation::itemviews::controller::accessible_select_keeps_single)（#2238）。

use super::*;
use crate::presentation::itemviews::controller::{
    AccessibleSelect, accessible_select_keeps_single,
};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, ExpandCollapseState_LeafNode, IExpandCollapseProvider,
    IExpandCollapseProvider_Impl, IInvokeProvider, IInvokeProvider_Impl,
    IRawElementProviderFragment, IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, IScrollItemProvider,
    IScrollItemProvider_Impl, ISelectionItemProvider, ISelectionItemProvider_Impl, IToggleProvider,
    IToggleProvider_Impl, NavigateDirection, ProviderOptions, ToggleState, ToggleState_Off,
    ToggleState_On, UIA_E_INVALIDOPERATION, UIA_ExpandCollapsePatternId,
    UIA_FullDescriptionPropertyId, UIA_InvokePatternId, UIA_LevelPropertyId, UIA_NamePropertyId,
    UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_ScrollItemPatternId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UiaRect,
};
use windows::core::{IUnknown, implement};

/// 表示順 `index` の行 1 つに対応する UIA プロバイダー。
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    ISelectionItemProvider,
    IExpandCollapseProvider,
    IInvokeProvider,
    IScrollItemProvider,
    IToggleProvider
)]
pub(super) struct RowProvider {
    hwnd: HWND,
    index: usize,
    generation: Generation,
}

impl RowProvider {
    pub(super) fn new(hwnd: HWND, index: usize, generation: Generation) -> Self {
        Self {
            hwnd,
            index,
            generation,
        }
    }
}

impl RowProvider_Impl {
    /// この行を指す [`Element`]。
    fn element(&self) -> Element {
        Element::Row(self.index)
    }

    /// `ViewState` を読んで `f` を適用する。
    ///
    /// ビューが既に無い場合と、**並びが作成時から変わっている**場合は
    /// `UIA_E_ELEMENTNOTAVAILABLE`。クライアントはこのプロバイダーを並べ替え・フィルター・
    /// 差し替えを跨いで握り続けるが、表示順インデックスの指す先はそこで変わる。素通しすると
    /// 「同じ要素」のつもりで別の項目を読み・選択し・**別のファイルを開く**（#1223 レビュー）。
    fn with_state<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        with_generation(self.hwnd, self.element(), self.generation, f)
    }

    /// 行が今も存在することを確かめてから `f` を適用する。
    ///
    /// 世代が同じでも件数だけが減ることはある（`set_count` は世代を進めるので実際には
    /// 前段で弾かれるが、範囲チェックを外すと `SelectionManager` を範囲外の index で操作する
    /// 経路が残る）。
    fn with_live_row<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        let index = self.index;
        self.with_state(|state| {
            if index >= shape_of(state).count {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            f(state)
        })
    }

    /// 支援技術からの選択要求を、利用者のクリックと同じ
    /// [`ItemListController::on_accessible_select`] へ流す（#2231）。`SelectionManager` を直接
    /// 触るとハイライトだけが動き、チェック（操作対象）が連動しない。ツリーはチェックを持たない
    /// ので連動させない。呼び出し元は [`Self::with_live_row`] で行の生存を確かめていること。
    ///
    /// ツリーは選択が常に 1 つ（ルートの `CanSelectMultiple` も偽）なので、結果が単独選択に
    /// 収まらない要求は `UIA_E_INVALIDOPERATION` で断る。判定は MSAA `accSelect` と同じ述語
    /// （#2238）。
    fn apply_select(
        &self,
        state: &mut ViewState,
        req: AccessibleSelect,
    ) -> windows::core::Result<()> {
        let Some(model) = state.model.as_deref() else {
            return Err(element_not_available());
        };
        if state.mode == ViewMode::Tree
            && !accessible_select_keeps_single(&state.selection, self.index, req)
        {
            return Err(invalid_operation());
        }
        let link_checks = state.mode != ViewMode::Tree;
        ItemListController::on_accessible_select(
            &mut state.selection,
            model,
            self.index,
            req,
            link_checks,
        );
        Ok(())
    }

    /// この行がチェック対象にできない保護行（`..`）か。
    ///
    /// 判定は利用者操作と同じ [`ItemListController`] の規約を使う。ここで別に書くと、規約が
    /// 変わったときに支援技術の経路だけ取り残される。
    fn is_protected_row(&self) -> windows::core::Result<bool> {
        let index = self.index;
        self.with_state(|state| {
            Ok(state.model.as_deref().is_some_and(|model| {
                crate::presentation::itemviews::controller::is_protected(model, index)
            }))
        })
    }

    /// 展開状態。ツリー以外・展開し得ないノードは `LeafNode`。
    fn expand_state(&self) -> windows::core::Result<ExpandCollapseState> {
        let index = self.index;
        self.with_state(|state| {
            if state.mode != ViewMode::Tree {
                return Ok(ExpandCollapseState_LeafNode);
            }
            let roles = roles_at(state, index)?;
            Ok(model::expand_collapse_state(
                roles.expandable,
                roles.expanded,
            ))
        })
    }

    /// 展開状態を `expanded` へ揃える。既にその状態なら何もしない。
    ///
    /// 選択は動かさない（`select = false`）。UIA の Expand / Collapse は「開く／閉じる」だけを
    /// 意味し、ナビゲーションを伴わない。トグル glyph のクリックと同じ扱いにする。
    fn set_expanded(&self, expanded: bool) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let index = self.index;
        let changed = self.with_live_row(|state| {
            if state.mode != ViewMode::Tree {
                return Err(invalid_operation());
            }
            let roles = roles_at(state, index)?;
            if !roles.expandable {
                return Err(invalid_operation());
            }
            if roles.expanded == expanded {
                return Ok(false);
            }
            input::on_tree_toggle(hwnd, state, index, false);
            Ok(true)
        })?;
        if !changed {
            return Ok(());
        }
        // 借用を手放してから親へ同期送信する（親はこのビューを読み返す）。展開で子が未ロードなら
        // ここで遅延ロードが走る。
        notify_expand_if_pending(hwnd);
        notify_tree_expansion_changed_if_pending(hwnd);
        notify_viewport_changed(hwnd);
        Ok(())
    }

    /// 選択変更を反映して再描画する。
    fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

/// 「その操作はこの要素では成り立たない」を表す HRESULT。
fn invalid_operation() -> windows::core::Error {
    windows::core::Error::from(windows::core::HRESULT(UIA_E_INVALIDOPERATION as i32))
}

impl IRawElementProviderSimple_Impl for RowProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        match patternid {
            UIA_SelectionItemPatternId => Ok(self.to_interface::<ISelectionItemProvider>().into()),
            UIA_InvokePatternId => Ok(self.to_interface::<IInvokeProvider>().into()),
            UIA_ScrollItemPatternId => Ok(self.to_interface::<IScrollItemProvider>().into()),
            // 展開し得ないノードで名乗ると「開けば中身がある」と誤解される。
            UIA_ExpandCollapsePatternId if self.expand_state()? != ExpandCollapseState_LeafNode => {
                Ok(self.to_interface::<IExpandCollapseProvider>().into())
            }
            // チェックボックスはツリーには無い（一覧の操作対象集合, #480）。`..` は利用者操作でも
            // チェックできないので、支援技術にも「できる」と言わない。
            UIA_TogglePatternId
                if self.with_state(|s| Ok(s.mode != ViewMode::Tree))?
                    && !self.is_protected_row()? =>
            {
                Ok(self.to_interface::<IToggleProvider>().into())
            }
            _ => Err(no_value()),
        }
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        let hwnd = self.hwnd;
        let index = self.index;
        let element = self.element();
        self.with_state(|state| {
            Ok(match propertyid {
                // 支援技術へ渡すのも**画面に出ている綴り**（#1987）。名前セル
                // （`cell::text` → `effective_cell_text`）が既に開いた綴りを返すので、
                // ここを実名のままにすると同じ項目が行と名前セルで別の文字列を名乗る。
                UIA_NamePropertyId => {
                    variant_string(&super::super::display_name(&roles_at(state, index)?))
                }
                // セルの無いモードでは、MSAA の accDescription と同じ内容をここへ載せる
                // （List はセルが同じ値を持つので載せない, [`model::wants_full_description`]）。
                UIA_FullDescriptionPropertyId if model::wants_full_description(state.mode) => {
                    let roles = roles_at(state, index)?;
                    let separator = crate::fl!("acc-detail-separator");
                    variant_string(&accessible::join_details(
                        &[&roles.type_text, &roles.size_text, &roles.modified_text],
                        &separator,
                    ))
                }
                // ツリーの階層（1 始まり）。支援技術が「レベル 3」と読み上げる。
                UIA_LevelPropertyId if state.mode == ViewMode::Tree => {
                    variant_i4(roles_at(state, index)?.level as i32 + 1)
                }
                other => common_property(hwnd, state, element, other),
            })
        })
    }

    /// 行はウィンドウを持たない。ホストプロバイダーはルートだけが返す。
    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for RowProvider_Impl {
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

    /// キーボードフォーカスをこの行へ移す。ビュー自身のフォーカスも取る。
    fn SetFocus(&self) -> windows::core::Result<()> {
        let index = self.index;
        self.with_live_row(|state| {
            state.selection.set_focus(index);
            Ok(())
        })?;
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
        self.invalidate();
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}

impl ISelectionItemProvider_Impl for RowProvider_Impl {
    /// この行だけを選択する（他は解除）。無修飾クリック相当で、チェックは変えない。
    fn Select(&self) -> windows::core::Result<()> {
        self.with_live_row(|state| self.apply_select(state, AccessibleSelect::Take))?;
        self.invalidate();
        Ok(())
    }

    /// 既存の選択を保ったまま加える（Ctrl クリック相当）。一覧ではハイライト中の行をすべて
    /// チェックする（既に選ばれている行なら何も変えない）。
    ///
    /// ツリーでは、他の項目が選ばれている状態なら [`Self::apply_select`] が
    /// `UIA_E_INVALIDOPERATION` で断る（自分だけが選ばれている／何も選ばれていないなら、
    /// 結果が単独選択に一致するので受け付ける）。
    fn AddToSelection(&self) -> windows::core::Result<()> {
        self.with_live_row(|state| self.apply_select(state, AccessibleSelect::Add))?;
        self.invalidate();
        Ok(())
    }

    /// 選択から外す（Ctrl クリックでの解除相当）。一覧ではチェックも外す。
    fn RemoveFromSelection(&self) -> windows::core::Result<()> {
        self.with_live_row(|state| self.apply_select(state, AccessibleSelect::Remove))?;
        self.invalidate();
        Ok(())
    }

    fn IsSelected(&self) -> windows::core::Result<windows_core::BOOL> {
        let index = self.index;
        self.with_state(|state| Ok(state.selection.is_selected(index).into()))
    }

    fn SelectionContainer(&self) -> windows::core::Result<IRawElementProviderSimple> {
        simple_for(self.hwnd, Element::Root)
    }
}

impl IExpandCollapseProvider_Impl for RowProvider_Impl {
    fn Expand(&self) -> windows::core::Result<()> {
        self.set_expanded(true)
    }

    fn Collapse(&self) -> windows::core::Result<()> {
        self.set_expanded(false)
    }

    fn ExpandCollapseState(&self) -> windows::core::Result<ExpandCollapseState> {
        self.expand_state()
    }
}

impl IInvokeProvider_Impl for RowProvider_Impl {
    /// 既定の操作は「開く」。フォーカスを移してから、Enter と同じ活性化通知を親へ送る。
    fn Invoke(&self) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let index = self.index;
        self.with_live_row(|state| {
            state.selection.select_single(index);
            Ok(())
        })?;
        // 借用を手放してから親へ同期送信する（親はこのビューを読み返す）。
        notify_activated(hwnd);
        Ok(())
    }
}

impl IScrollItemProvider_Impl for RowProvider_Impl {
    fn ScrollIntoView(&self) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let index = self.index;
        self.with_live_row(|state| {
            let offset = state.layouter.offset_to_reveal(index);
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

impl IToggleProvider_Impl for RowProvider_Impl {
    /// ファイル操作の対象集合（#480 のチェックボックス）を反転する。
    ///
    /// `SelectionManager` を直接触らず、利用者操作と同じ [`ItemListController::on_toggle_check`]
    /// を通す。あちらが持つ `..` の保護規約を迂回すると、支援技術からだけ親フォルダーを操作対象に
    /// でき、以後のコマンドの対象へ混ざる（#1223 レビュー）。
    fn Toggle(&self) -> windows::core::Result<()> {
        let index = self.index;
        self.with_live_row(|state| {
            if state.mode == ViewMode::Tree {
                return Err(invalid_operation());
            }
            let Some(model) = state.model.as_deref() else {
                return Err(invalid_operation());
            };
            if crate::presentation::itemviews::controller::is_protected(model, index) {
                return Err(invalid_operation());
            }
            ItemListController::on_toggle_check(&mut state.selection, model, index);
            Ok(())
        })?;
        self.invalidate();
        Ok(())
    }

    fn ToggleState(&self) -> windows::core::Result<ToggleState> {
        let index = self.index;
        self.with_state(|state| {
            Ok(if state.selection.is_checked(index) {
                ToggleState_On
            } else {
                ToggleState_Off
            })
        })
    }
}
