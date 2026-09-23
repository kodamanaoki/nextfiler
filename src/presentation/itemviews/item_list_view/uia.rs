//! オーナードロー一覧ビューの UI Automation ネイティブプロバイダー（#1223）。
//!
//! #802 で入れた MSAA（[`accessible`](super::accessible)）はナレーター / NVDA から
//! **OS の MSAA-UIA ブリッジ越し**に読まれる。ブリッジは名前・ロール・状態しか運べないため、
//! 選択集合・展開折りたたみ・列といった「パターン」で表される情報が落ちる。ここでは
//! `IRawElementProviderSimple` / `IRawElementProviderFragment` /
//! `IRawElementProviderFragmentRoot` を実装して、それらを直接公開する。
//!
//! MSAA 実装は**併存させる**。`WM_GETOBJECT` は `OBJID_CLIENT` を MSAA へ、`UiaRootObjectId` を
//! こちらへ振り分ける。MSAA クライアント（`tools/dump_accessibility_tree.ps1` を含む）の見え方は
//! 変わらない。
//!
//! # 遅延生成
//!
//! MSAA の `IAccessible` は子を整数 ID だけで表せたが、UIA は要素 1 つにつきプロバイダー
//! オブジェクトを要求する。本ビューは数万件を全件 materialize せずに描く仮想ビューなので、
//! **要求された要素だけ**をその場で作る。各プロバイダーが持つのは HWND と
//! [`Element`](model::Element)（行番号・列番号）だけで、値は呼ばれるたびに `GWLP_USERDATA` から
//! `ViewState` を読み直す。走査コストは 1 要素あたり定数で、木全体を保持しない。
//!
//! # 寿命と再入
//!
//! MSAA 実装と同じ規約。`WM_DESTROY` が `ViewState` を解放して `GWLP_USERDATA` を 0 にするため、
//! ビュー破棄後に生き残ったプロバイダーへの呼び出しは `UIA_E_ELEMENTNOTAVAILABLE` を返せばよい。
//! **`HWND` の値自体が別のウィンドウへ再利用される**ので、`GWLP_USERDATA` を読む前にウィンドウ
//! クラスを照合する（[`live_state`]）。
//!
//! # スレッド
//!
//! UIA は既定でワーカースレッドからプロバイダーを呼ぶ。`ViewState` は UI スレッド単一・非再入の
//! 前提で書かれているため、[`PROVIDER_OPTIONS`] に `ProviderOptions_UseComThreading` を立てて
//! COM のアパートメント（UI スレッドの STA）へ寄せてもらう。これを落とすとデータ競合になる。
//!
//! # 「該当なし」の返し方
//!
//! UIA の規約では「そのパターンは持たない」「その方向に要素は無い」は本来 **S_OK ＋ 出力 NULL**。
//! だが windows-rs 0.62.2 の `#[implement]` が生成する vtable は、戻り値が `Result<I>` で NULL を
//! 表現できず、しかも `Err` のとき**出力へ何も書かずに**その HRESULT を返す。ここでコード 0 の
//! `Error`（`Error::empty()`）を返すと「S_OK なのに出力が未初期化のまま」になり、[out] 引数は
//! 呼び出し元が初期化しない前提の COM 規約に反する——呼び出し元がごみポインタを COM
//! インターフェースとして使い得る。
//!
//! そこで[`no_value`] は**失敗 HRESULT（`E_NOTIMPL`）**を返す。失敗時に [out] 引数を読むことは
//! COM 規約で禁じられているので、書かないままでも安全側に倒れる。UIAutomationCore はこれを
//! 「そのパターン無し」「その方向に要素なし」として扱い、木の走査もパターンの解決も S_OK ＋ NULL
//! を返した場合と同じ結果になる（実測で確認）。
//!
//! ビューが既に無い場合だけは意味が違うので、[`element_not_available`] で
//! `UIA_E_ELEMENTNOTAVAILABLE` を返して区別する。

// UIA のプロパティ ID・パターン ID は windows-rs でも `UIA_NamePropertyId` のような
// キャメルケースの定数として生成されている。`match` の腕に定数を書くとこの lint が鳴るが、
// 名前は OS 側の定義そのもので変えられない。
#![allow(non_upper_case_globals)]

mod cell;
mod group;
mod header;
mod model;
mod root;
mod row;

use super::*;
use model::{Element, Generation, Shape};
use windows::Win32::Foundation::{POINT, RECT, VARIANT_BOOL};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::{
    IRawElementProviderFragment, IRawElementProviderFragmentRoot, IRawElementProviderSimple,
    ProviderOptions, ProviderOptions_ServerSideProvider, ProviderOptions_UseComThreading,
    StructureChangeType_ChildrenInvalidated, ToggleState_Off, ToggleState_On,
    UIA_AutomationFocusChangedEventId, UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE,
    UIA_HasKeyboardFocusPropertyId, UIA_IsContentElementPropertyId, UIA_IsControlElementPropertyId,
    UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId,
    UIA_PROPERTY_ID, UIA_Selection_InvalidatedEventId, UIA_SelectionItem_ElementSelectedEventId,
    UIA_ToggleToggleStatePropertyId, UiaClientsAreListening, UiaDisconnectProvider,
    UiaHostProviderFromHwnd, UiaRaiseAutomationEvent, UiaRaiseAutomationPropertyChangedEvent,
    UiaRaiseStructureChangedEvent, UiaRect, UiaReturnRawElementProvider,
};
use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
use windows::core::{BSTR, Interface};
// `#[implement]` が生成する `*_Impl` 型で `to_interface`（自分の別インターフェースを取り出す）を
// 使うためのトレイト。各パターンの `GetPatternProvider` が要るので、子モジュールへも配る。
use windows_core::IUnknownImpl;

/// プロバイダーの動作オプション。モジュール冒頭「スレッド」を参照。
const PROVIDER_OPTIONS: ProviderOptions =
    ProviderOptions(ProviderOptions_ServerSideProvider.0 | ProviderOptions_UseComThreading.0);

// ============================================================
// 共通ヘルパー
// ============================================================

/// 「そのパターンは持たない」「その方向に要素は無い」（モジュール冒頭「『該当なし』の返し方」）。
///
/// 本来の規約は S_OK ＋ 出力 NULL だが、windows-rs では出力へ NULL を書けない。失敗 HRESULT なら
/// 呼び出し元が [out] を読まないことが規約で保証されるので、こちらへ倒す。
fn no_value() -> windows::core::Error {
    windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL)
}

/// ビューが既に無いことを表す HRESULT。
fn element_not_available() -> windows::core::Error {
    windows::core::Error::from(windows::core::HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

/// 生きているビューの `ViewState` を取り出す。既に無ければ `UIA_E_ELEMENTNOTAVAILABLE`。
///
/// # Safety
///
/// `state_mut` と同じく、UI スレッド単一・非再入の前提で短いスコープでのみ使う
/// （モジュール冒頭「スレッド」で UIA 側の呼び出しを UI スレッドへ寄せている）。
unsafe fn live_state<'a>(hwnd: HWND) -> windows::core::Result<&'a mut ViewState> {
    if !is_item_list_view(hwnd) {
        return Err(element_not_available());
    }
    unsafe { state_mut(hwnd) }.ok_or_else(element_not_available)
}

/// 現在の世代（行の並びと列構成）。
///
/// 各プロバイダーは生成時のこの値を覚え、呼ばれるたびに**自分が依存する軸だけ**を突き合わせる
/// （[`Generation`] / [`Element::depends_on`]）。ビューが既に無ければ既定値を返す——どのみち
/// 以後の呼び出しは [`element_not_available`] で弾かれる。
fn current_generation(hwnd: HWND) -> Generation {
    unsafe { live_state(hwnd) }.map_or(Generation::new(0, 0), |state| generation_of(state))
}

/// `ViewState` から現在の世代を採る。
fn generation_of(state: &ViewState) -> Generation {
    Generation::new(state.selection.structure_epoch(), column_signature(state))
}

/// 生成時の世代 `created` が今も通用するかを確かめてから `ViewState` を渡す。
///
/// 各プロバイダーの `with_state` はこれを通る。素通しすると、並べ替え後や列の切替後に古い要素が
/// **別の項目・別の列**を読み・操作してしまう（#1223 レビュー）。
fn with_generation<R>(
    hwnd: HWND,
    element: Element,
    created: Generation,
    f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
) -> windows::core::Result<R> {
    let state = unsafe { live_state(hwnd) }?;
    if !created.matches(generation_of(state), element.depends_on()) {
        return Err(element_not_available());
    }
    f(state)
}

/// 現在の `ViewState` から木の形を採る。
///
/// グループ行構成を借りるため、返り値は `state` の借用に縛られる（[`Shape`]）。木を辿る側は
/// `with_state` の中で [`model::navigate`] まで済ませること。
fn shape_of(state: &ViewState) -> Shape<'_> {
    Shape::new(
        state.mode,
        state.model.as_deref().map_or(0, |m| m.count()),
        state.metrics.columns.len(),
        state.layouter.group_layout(),
    )
}

/// このビューがキーボードフォーカスを持っているか。
fn view_has_focus(hwnd: HWND) -> bool {
    unsafe { GetFocus() == hwnd }
}

/// 表示順 `index` の行の表示ロールを取り出す。範囲外は `E_INVALIDARG`。
fn roles_at(
    state: &ViewState,
    index: usize,
) -> windows::core::Result<crate::application::item_model::ItemRoles> {
    state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))
}

// ============================================================
// プロバイダーの生成
// ============================================================

/// 要素に対応するフラグメントプロバイダーをその場で作る（モジュール冒頭「遅延生成」）。
///
/// ルート以外には**その時点の世代**（行の並び・列構成）を焼き込む。以後の呼び出しでは現在の値と
/// 突き合わせ、自分が依存する軸で食い違えば `UIA_E_ELEMENTNOTAVAILABLE` にする。並べ替えや列の
/// 切替で添字の指す先が変わったあと、クライアントが握ったままの要素を操作して**別のファイルを
/// 開く**／**別の列の値を読む**のを防ぐ。
fn fragment_for(hwnd: HWND, element: Element) -> IRawElementProviderFragment {
    let generation = current_generation(hwnd);
    match element {
        Element::Root => root::RootProvider::new(hwnd).into(),
        Element::Header => header::HeaderProvider::new(hwnd, generation).into(),
        Element::HeaderItem(column) => {
            header::HeaderItemProvider::new(hwnd, column, generation).into()
        }
        Element::Row(index) => row::RowProvider::new(hwnd, index, generation).into(),
        Element::GroupHeader(g) => group::GroupProvider::new(hwnd, g, generation).into(),
        Element::Cell { row, column } => {
            cell::CellProvider::new(hwnd, row, column, generation).into()
        }
    }
}

/// [`fragment_for`] の `IRawElementProviderSimple` 版。
fn simple_for(hwnd: HWND, element: Element) -> windows::core::Result<IRawElementProviderSimple> {
    fragment_for(hwnd, element).cast()
}

/// このビューのフラグメントルート。
fn fragment_root_for(hwnd: HWND) -> IRawElementProviderFragmentRoot {
    root::RootProvider::new(hwnd).into()
}

/// ルートだけが返すホストプロバイダー。ウィンドウ由来のプロパティ（HWND・非クライアント領域・
/// ランタイム ID の接頭辞）を OS の実装に任せる。
fn host_provider(hwnd: HWND) -> windows::core::Result<IRawElementProviderSimple> {
    unsafe { UiaHostProviderFromHwnd(hwnd) }
}

// ============================================================
// VARIANT / SAFEARRAY
// ============================================================

/// 「このプロパティは持たない」を表す `VT_EMPTY`。UIA は既定値へフォールバックする。
fn variant_empty() -> VARIANT {
    VARIANT::default()
}

/// `VT_I4` の `VARIANT`。
fn variant_i4(value: i32) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    variant
}

/// `VT_BOOL` の `VARIANT`。COM の `VARIANT_TRUE` は `1` ではなく `-1`。
fn variant_bool(value: bool) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = VARIANT_BOOL(if value { -1 } else { 0 });
    }
    variant
}

/// `VT_BSTR` の `VARIANT`。空文字は `VT_EMPTY`（「値なし」）にする。
///
/// `BSTR` の所有権は `VARIANT` ごと呼び出し元（UIAutomationCore）へ渡り、あちらの
/// `VariantClear` が解放する。windows-rs の `VARIANT` は `Drop` を持たないため、
/// `ManuallyDrop` へ入れた時点でこちら側は手を引く。
fn variant_string(value: &str) -> VARIANT {
    if value.is_empty() {
        return variant_empty();
    }
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_BSTR;
        inner.Anonymous.bstrVal = std::mem::ManuallyDrop::new(BSTR::from(value));
    }
    variant
}

/// `i32` の SAFEARRAY を作る（ランタイム ID 用）。
fn i32_array(values: &[i32]) -> windows::core::Result<*mut SAFEARRAY> {
    unsafe {
        let array = SafeArrayCreateVector(VT_I4, 0, values.len() as u32);
        if array.is_null() {
            return Err(windows::core::Error::from(
                windows::Win32::Foundation::E_OUTOFMEMORY,
            ));
        }
        for (i, value) in values.iter().enumerate() {
            let index = i as i32;
            if let Err(e) = SafeArrayPutElement(
                array,
                &index,
                value as *const i32 as *const core::ffi::c_void,
            ) {
                let _ = SafeArrayDestroy(array);
                return Err(e);
            }
        }
        Ok(array)
    }
}

/// プロバイダーの SAFEARRAY を作る（`GetSelection` / `GetColumnHeaders` 用）。
///
/// `SafeArrayPutElement` は `VT_UNKNOWN` 要素に対して自前で `AddRef` するため、渡した
/// インターフェースの参照は呼び出し側が保持したまま（`Vec` の drop で `Release`）でよい。
fn provider_array(
    providers: &[IRawElementProviderSimple],
) -> windows::core::Result<*mut SAFEARRAY> {
    unsafe {
        let array = SafeArrayCreateVector(VT_UNKNOWN, 0, providers.len() as u32);
        if array.is_null() {
            return Err(windows::core::Error::from(
                windows::Win32::Foundation::E_OUTOFMEMORY,
            ));
        }
        for (i, provider) in providers.iter().enumerate() {
            let index = i as i32;
            if let Err(e) = SafeArrayPutElement(array, &index, provider.as_raw()) {
                let _ = SafeArrayDestroy(array);
                return Err(e);
            }
        }
        Ok(array)
    }
}

// ============================================================
// 幾何
// ============================================================

/// 要素のクライアント座標矩形。存在しない要素は `None`。
///
/// 行はスクロールで画面外にもなり得る（そのときの矩形は「スクロールすればそこに出る」位置）。
/// 画面外かどうかは `IsOffscreen` が別に伝える。
fn client_rect_of(state: &ViewState, element: Element) -> Option<Rect> {
    let header_height = state.metrics.header_height;
    match element {
        // ルートの矩形はホストプロバイダー（ウィンドウ）が持つ。
        Element::Root => None,
        Element::Header => Some(Rect {
            x: 0,
            y: 0,
            width: state.layouter.total_columns_width(),
            height: header_height,
        }),
        Element::HeaderItem(column) => {
            let x = state.layouter.column_x(column)?;
            let spec = state.metrics.columns.get(column)?;
            Some(Rect {
                x,
                y: 0,
                width: spec.width,
                height: header_height,
            })
        }
        // 行かセルかの判断は `renderer` の口へ寄せる（#1933）。ここで書き直すと、一覧の
        // 見た目は合っているのに UIA の bounding rect だけ別の場所を指す形で食い違う。
        Element::Row(index) => renderer::item_rect(state.mode, &state.layouter, index),
        Element::GroupHeader(g) => state.layouter.header_rect(g),
        Element::Cell { row, column } => state.layouter.column_rect(row, column),
    }
}

/// クライアント座標の矩形をスクリーン座標の [`UiaRect`] へ写す。`None` は空矩形（＝位置なし）。
fn bounding_rect(hwnd: HWND, rect: Option<Rect>) -> UiaRect {
    let Some(rect) = rect else {
        return UiaRect::default();
    };
    let mut origin = POINT {
        x: rect.x,
        y: rect.y,
    };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut origin);
    }
    UiaRect {
        left: origin.x as f64,
        top: origin.y as f64,
        width: rect.width as f64,
        height: rect.height as f64,
    }
}

/// 要素が現在のスクロール位置で画面に出ていないか。
///
/// ビューごと隠れている（非表示ペイン）場合もすべての要素が画面外。行はスクロール位置で決まり、
/// セルは属する行に従う。列ヘッダーは行領域の外に固定されているのでビューの可視性だけで決まる。
fn is_offscreen(hwnd: HWND, state: &ViewState, element: Element) -> bool {
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return true;
    }
    /// 表示順 `index` の行が可視範囲の外か。
    fn row_offscreen(state: &ViewState, index: usize) -> bool {
        let (first, last) = state.layouter.visible_range();
        index < first || index >= last
    }
    match element {
        Element::Root | Element::Header | Element::HeaderItem(_) => false,
        // 見出しは可視 index を占めない（#880）ので、アイテムの可視範囲では測れない。
        Element::GroupHeader(g) => {
            let (first, last) = state.layouter.visible_group_range();
            g < first || g >= last
        }
        Element::Row(index) => row_offscreen(state, index),
        Element::Cell { row, .. } => row_offscreen(state, row),
    }
}

// ============================================================
// 共通プロパティ
// ============================================================

/// どの要素にも共通する UIA プロパティ。各プロバイダーが自分固有のプロパティを先に処理し、
/// 拾わなかったものをここへ流す。知らないプロパティは `VT_EMPTY`（UIA が既定値へ落とす）。
fn common_property(
    hwnd: HWND,
    state: &ViewState,
    element: Element,
    property: UIA_PROPERTY_ID,
) -> VARIANT {
    match property {
        UIA_ControlTypePropertyId => variant_i4(model::control_type(state.mode, element).0),
        // コントロールビューには全要素が出る。コンテンツビューからは列ヘッダーだけを外す。
        UIA_IsControlElementPropertyId => variant_bool(true),
        UIA_IsContentElementPropertyId => variant_bool(model::is_content_element(element)),
        UIA_IsEnabledPropertyId => variant_bool(true),
        UIA_IsOffscreenPropertyId => variant_bool(is_offscreen(hwnd, state, element)),
        UIA_IsKeyboardFocusablePropertyId => variant_bool(model::is_keyboard_focusable(element)),
        UIA_HasKeyboardFocusPropertyId => variant_bool(has_keyboard_focus(hwnd, state, element)),
        _ => variant_empty(),
    }
}

/// 要素が今キーボードフォーカスを持っているか。
///
/// ビューが非アクティブなら誰も持たない。フォーカス行も見出し（#1292）も無いときだけビュー自身が
/// 持つ（MSAA 側で `FOCUSED` をコンテナへ落とすのと同じ規約）。
fn has_keyboard_focus(hwnd: HWND, state: &ViewState, element: Element) -> bool {
    if !view_has_focus(hwnd) {
        return false;
    }
    let focus = accessible::focus_target(state);
    match (element, focus) {
        (Element::Root, None) => true,
        (Element::Row(index), Some(accessible::Target::Item(current))) => index == current,
        (Element::GroupHeader(g), Some(accessible::Target::Header(current))) => g == current,
        _ => false,
    }
}

// ============================================================
// ビューからの入口
// ============================================================

/// `WM_GETOBJECT`（`UiaRootObjectId`）への応答。
///
/// ルートプロバイダーは `ViewState` に 1 つだけ持って使い回す。UIA はこれを何度も要求するので
/// 都度作ると無駄が出るのと、`WM_DESTROY` で [`on_destroy`] が**渡したのと同じオブジェクト**を
/// `UiaDisconnectProvider` へ渡せるようにするため。
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(root) = cached_root(hwnd) else {
        return LRESULT(0);
    };
    unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &root) }
}

/// `ViewState` が持つルートプロバイダー。初回に作って以降は使い回す。
fn cached_root(hwnd: HWND) -> Option<IRawElementProviderSimple> {
    let state = unsafe { live_state(hwnd) }.ok()?;
    if state.uia_root.is_none() {
        state.uia_root = Some(root::RootProvider::new(hwnd).into());
    }
    state.uia_root.clone()
}

/// 変化した内容を UIA イベントとして送る。
///
/// 何が変わったかの判定は MSAA 側と同じ差分（[`accessible::PendingEvents`]）を使う。変化させた側に
/// 通知を覚えさせない方式なので、送出先が 2 つに増えても取りこぼしの経路は増えない。
///
/// 誰も聞いていないときはプロバイダーを作らずに帰る。行が数万件あるビューでは、毎メッセージごとに
/// COM オブジェクトを作る費用が無視できない。
pub(super) fn notify_changes(hwnd: HWND, events: &accessible::PendingEvents) {
    if !events.any() || !unsafe { UiaClientsAreListening() }.as_bool() {
        return;
    }
    let Some(root) = cached_root(hwnd) else {
        return;
    };
    unsafe {
        // 「子の対応が変わった」。どの子がどう変わったかは持たないので、丸ごと引き直させる。
        // 列構成の変化（可視カラムの切替・「場所」列の増減）も同じ扱い——列ヘッダーとセルは
        // 列番号で自分を指すので、番号と実際の列の対応が変われば要素が別物になる。
        if events.reorder || events.columns {
            let _ = UiaRaiseStructureChangedEvent(
                &root,
                StructureChangeType_ChildrenInvalidated,
                std::ptr::null_mut(),
                0,
            );
        }
        if events.selection {
            // 選択集合の差分は持たない（版数だけ）。個々の要素イベントではなくコンテナの
            // 「選択が無効になった」を送るのが UIA の規約どおりの表明。
            let _ = UiaRaiseAutomationEvent(&root, UIA_Selection_InvalidatedEventId);
        }
    }
    notify_check_changes(hwnd, &events.checks);
    let Some(target) = events.focus else {
        return;
    };
    let element = match target {
        accessible::Target::Container => Element::Root,
        accessible::Target::Item(index) => Element::Row(index),
        accessible::Target::Header(g) => Element::GroupHeader(g),
    };
    let Ok(provider) = simple_for(hwnd, element) else {
        return;
    };
    unsafe {
        let _ = UiaRaiseAutomationEvent(&provider, UIA_AutomationFocusChangedEventId);
        // フォーカス行は Explorer と同じく選択の起点でもある。MSAA 側が
        // `EVENT_OBJECT_SELECTION` を添えるのと同じ意図で、行なら選択イベントも送る。
        if matches!(element, Element::Row(_)) {
            let _ = UiaRaiseAutomationEvent(&provider, UIA_SelectionItem_ElementSelectedEventId);
        }
    }
}

/// `ToggleState` を `VT_I4` の `VARIANT` へ。
fn toggle_state_variant(checked: bool) -> VARIANT {
    variant_i4(if checked {
        ToggleState_On.0
    } else {
        ToggleState_Off.0
    })
}

/// チェック（操作対象）集合の変化を `Toggle` パターンの `UIA_ToggleToggleStatePropertyId` として
/// 送る（#2237）。
///
/// 状態の読み出し（`ViewState` の借用）は先にまとめて終え、`UiaRaiseAutomationPropertyChangedEvent`
/// はその外で呼ぶ（[`uia`](self) モジュール冒頭「寿命と再入」と同じ理由）。**Toggle パターンを
/// 名乗らない行には送らない**——ツリー（チェックを持たない）と保護行（`..`。
/// `controller::is_protected`、[`row`](super::row) の `GetPatternProvider` と同じ判定）。
///
/// [`accessible::CheckEvents::Rows`] の各 index は `take_check_changes` を採った時点では存在した
/// 行でも、この関数を呼ぶまでの間にグループが折りたたまれて表示順から消えていることがある
/// （`accessible::child_id_of` が `None` を返す＝MSAA 側の `notify_changes` が `check_children` を
/// 絞るのと同じ判定）。揃えておかないと、UIA 側だけが存在しない行へプロバイダーを作ろうとして
/// 空振りする。
fn notify_check_changes(hwnd: HWND, checks: &accessible::CheckEvents) {
    struct Change {
        index: usize,
        old: VARIANT,
        new: VARIANT,
    }
    let changes: Vec<Change> = {
        let Ok(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        if state.mode == ViewMode::Tree {
            return;
        }
        let Some(model) = state.model.as_deref() else {
            return;
        };
        let groups = state.layouter.group_layout();
        let rows: Vec<(usize, bool)> = match checks {
            accessible::CheckEvents::None => Vec::new(),
            // `SelectionManager::take_check_changes` は「区間の開始時点から現在値まで実際に
            // 反転した行」だけを `Items` として返す（差し引き済み）。よって `Rows` に載る行は
            // 必ず反転しており、旧値は新値の反転で確実に正しい。
            accessible::CheckEvents::Rows(rows) => rows.iter().map(|&i| (i, false)).collect(),
            // `FocusRow` は縮退通知（何が変わったか特定できない）なので旧値は「不明」。
            accessible::CheckEvents::FocusRow(index) => vec![(*index, true)],
        };
        rows.into_iter()
            .filter(|&(index, _)| {
                index < model.count()
                    && accessible::child_id_of(accessible::Target::Item(index), groups).is_some()
                    && !crate::presentation::itemviews::controller::is_protected(model, index)
            })
            .map(|(index, unknown_old)| {
                let checked = state.selection.is_checked(index);
                let new = toggle_state_variant(checked);
                let old = if unknown_old {
                    variant_empty()
                } else {
                    toggle_state_variant(!checked)
                };
                Change { index, old, new }
            })
            .collect()
    };
    for change in changes {
        let Ok(provider) = simple_for(hwnd, Element::Row(change.index)) else {
            continue;
        };
        unsafe {
            let _ = UiaRaiseAutomationPropertyChangedEvent(
                &provider,
                UIA_ToggleToggleStatePropertyId,
                &change.old,
                &change.new,
            );
        }
    }
}

/// `WM_DESTROY` の先頭で呼ぶ。UIA へ渡した木を切り離すよう頼む。
///
/// `ViewState` がまだ生きているうちに呼ぶこと。`GWLP_USERDATA` を 0 にした後だと
/// `UiaDisconnectProvider` がプロバイダーを辿れず、確実に空振りする。
///
/// **best-effort**。ルートは自前のランタイム ID を持たない（ホストの HWND ベース ID を使う）ので、
/// UIA 側が切り離しに失敗し得る。失敗しても、破棄後のプロバイダーへの呼び出しは
/// `UIA_E_ELEMENTNOTAVAILABLE` を返す（モジュール冒頭「寿命と再入」）ため、クライアントから見た
/// 最終的な状態は同じ。差は「いつ気付くか」だけなので、失敗は握り潰してよい。
pub(super) fn on_destroy(hwnd: HWND) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let Some(root) = state.uia_root.take() else {
        return;
    };
    unsafe {
        let _ = UiaDisconnectProvider(&root);
    }
}

/// クライアント矩形（ヒットテスト用）。
fn client_bounds(hwnd: HWND) -> windows::core::Result<RECT> {
    let mut rc = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rc)? };
    Ok(rc)
}

/// スクリーン座標をクライアント座標へ写す。
fn to_client(hwnd: HWND, x: f64, y: f64) -> POINT {
    let mut point = POINT {
        x: x as i32,
        y: y as i32,
    };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut point);
    }
    point
}
