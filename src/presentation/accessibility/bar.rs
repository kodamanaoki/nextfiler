//! 自前描画バーの項目を支援技術へ公開する共通プロバイダー（#1222）。
//!
//! コマンドバー・タブバー・パンくず・ドライブバーはいずれも 1 枚の HWND に項目を自前描画して
//! おり、子ウィンドウを持たない。#802 で帯そのものには名前が付いたが、そこに**どんなボタンが
//! あるか・今どのタブが選ばれているか**は支援技術から見えないままだった。ここで
//! `WM_GETOBJECT` に応答して項目を要素として公開する。
//!
//! # なぜ 4 バーで実装を共有するのか
//!
//! 技術は 4 つとも同じ（`WM_GETOBJECT` → `IAccessible`、子は child id、変化は `NotifyWinEvent`）
//! で、違うのは「項目をどこから取るか」だけ。COM の作法（`VARIANT` の組み立て・`IDispatch` の
//! 空実装・寿命の扱い）を 4 回書き写すと、直しも 4 箇所へ散る。ここではバー側から
//! [`BarSnapshot`] を受け取る形にして、各バーには「現在の項目を数え上げる関数」だけを書かせる。
//!
//! # なぜスナップショットを毎回作るのか
//!
//! [`ItemListView`](crate::presentation::itemviews::item_list_view) は数万件を全件 materialize
//! しない仮想ビューなので、`ViewState` を直接読む形になっている。対してバーの項目は多くて
//! 20 個程度で、呼び出しのたびに [`BarItem`] の `Vec` を作っても割に合う。COM オブジェクトへ
//! 状態の借用を渡さずに済むぶん、再入（WinEvent フックがインプロセスで走り、クライアントが
//! バーを読み返す）で借用が競合する余地が消える。
//!
//! # child id の規約
//!
//! `CHILDID_SELF`（0）はバー自身（コンテナ）。項目は **表示順インデックス + 1**。
//! [`target_of`] / [`child_id_of`] が単一の定義元で、両方向の写像を突き合わせてテストしている。
//!
//! # 寿命
//!
//! 公開する COM オブジェクトは **HWND と関数ポインタだけ**を持つ。バーが破棄されたあとに
//! 生き残ったオブジェクトを呼ばれても、スナップショット関数が「そのクラスの生きたウィンドウ
//! ではない」と判定して `None` を返すので `E_FAIL` で応じられる。クラス名の照合は
//! [`is_class`] が担う（破棄済みの HWND は**値が別のウィンドウへ再利用される**ため、
//! `GWLP_USERDATA` を読む前に必ずクラスを確かめる）。

use std::hash::{Hash, Hasher};
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, HWND, LPARAM, LRESULT, POINT, RECT, S_FALSE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, PtInRect, ScreenToClient};
use windows::Win32::System::Com::{
    DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Impl, ITypeInfo,
};
use windows::Win32::System::Variant::{VARIANT, VT_EMPTY, VT_I4};
use windows::Win32::UI::Accessibility::{
    IAccessible, IAccessible_Impl, LresultFromObject, NAVDIR_DOWN, NAVDIR_FIRSTCHILD,
    NAVDIR_LASTCHILD, NAVDIR_LEFT, NAVDIR_NEXT, NAVDIR_PREVIOUS, NAVDIR_RIGHT, NAVDIR_UP,
    NotifyWinEvent, SELFLAG_ADDSELECTION, SELFLAG_EXTENDSELECTION, SELFLAG_REMOVESELECTION,
    SELFLAG_TAKEFOCUS, SELFLAG_TAKESELECTION,
};
// `STATE_SYSTEM_FOCUSABLE` / `_INVISIBLE` / `_OFFSCREEN` / `_PRESSED` / `_UNAVAILABLE` は
// windows-rs のメタデータ上 `COMBOBOXINFO_BUTTON_STATE` 型として `UI::Controls` に置かれている
// （値は winuser.h の STATE_SYSTEM_* と同一で、コンボボックス専用ではない）。素の u32 として
// 使うため `.0` を取る。
use windows::Win32::UI::Controls::{
    STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_OFFSCREEN, STATE_SYSTEM_PRESSED,
    STATE_SYSTEM_UNAVAILABLE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_FOCUS, EVENT_OBJECT_REORDER, EVENT_OBJECT_SELECTION,
    EVENT_OBJECT_STATECHANGE, GetClassNameW, GetClientRect, IsWindowVisible, OBJID_CLIENT,
    STATE_SYSTEM_FOCUSED, STATE_SYSTEM_SELECTABLE, STATE_SYSTEM_SELECTED,
};
use windows::core::{BSTR, GUID, Interface, PCWSTR, implement};

// ============================================================
// バー側が渡す現在値
// ============================================================

/// 支援技術へ見せる項目 1 つ。
pub(crate) struct BarItem {
    /// 読み上げられる名前。
    pub name: String,
    /// `ROLE_SYSTEM_*`。
    pub role: u32,
    /// `STATE_SYSTEM_*` の組。[`item_state`] で組み立てる。
    pub state: u32,
    /// **バーのクライアント座標**での矩形。画面に出ていない項目（幅不足で落ちたボタン、
    /// 閉じたドロップダウンの中身、溢れて省略されたセグメント）は `None`。
    pub rect: Option<RECT>,
    /// 既定アクションの名前（「押す」「移動」など）。持たない項目は `None`。
    pub action: Option<String>,
}

/// バー 1 本の現在の中身。
pub(crate) struct BarSnapshot {
    /// コンテナ自身のロール（`ROLE_SYSTEM_TOOLBAR` など）。
    pub role: u32,
    /// コンテナ自身の**追加**状態。フォーカス・可視は [`container_state`] が共通で足すので、
    /// ここにはバー固有のもの（`STATE_SYSTEM_HASPOPUP` など）だけを入れる。
    pub extra_state: u32,
    /// 「このバーがキーボードフォーカスを持っているか」の判断をバー側が引き取るか。
    ///
    /// `None` なら Win32 のフォーカス（[`has_focus`] = `GetFocus() == hwnd`）に従う。帯は
    /// クリックでフォーカスを受け取るのでこれで足りる。
    ///
    /// `Some(_)` は **`WS_EX_NOACTIVATE` で Win32 のフォーカスを取らないまま入力を受ける**
    /// 自前ポップアップメニュー（#853）のためにある。そこでは `GetFocus()` が永久に一致せず、
    /// 項目側だけ `STATE_SYSTEM_FOCUSED` を主張してもコンテナの状態と [`accFocus`] が
    /// 食い違い、支援技術は通知を受けても現在項目を問い合わせ直せない。**フォーカスの権威を
    /// 1 か所に揃える**ための口。
    ///
    /// [`accFocus`]: IAccessible
    pub focus_authority: Option<bool>,
    /// 表示順の項目。child id はこの並びの添字 + 1。
    pub items: Vec<BarItem>,
}

impl BarSnapshot {
    /// このバーがキーボードフォーカスを持っているか。[`focus_authority`](Self::focus_authority)
    /// があればそれ、無ければ Win32 のフォーカス。
    fn bar_focused(&self, hwnd: HWND) -> bool {
        self.focus_authority.unwrap_or_else(|| has_focus(hwnd))
    }
}

/// バーごとの実装を挿す口。関数ポインタなので、公開するオブジェクトは状態を持たずに済む。
#[derive(Copy, Clone)]
pub(crate) struct BarAccess {
    /// 現在の中身を数え上げる。バーが既に無ければ `None`。
    pub snapshot: fn(HWND) -> Option<BarSnapshot>,
    /// 表示順 `index` の項目の既定アクションを実行する。成功したら `true`。
    pub invoke: fn(HWND, usize) -> bool,
    /// 表示順 `index` の項目へ、バーの中のキーボードフォーカス（選択位置）を移す。移せない項目
    /// なら `false`（`accSelect(TAKEFOCUS)` は `E_INVALIDARG` で応じる）。
    ///
    /// 項目単位のフォーカスを持たないバー（タブ・ドライブ・コマンドバー等）は `None` で、
    /// `TAKEFOCUS` はバーへフォーカスを移すところまで。項目単位の選択位置を持つバー
    /// （詳細ペインのタグチップ, #2612）は、これが無いと支援技術が別の項目へ `TAKEFOCUS` を
    /// 送って成功が返っても `accFocus` は元の項目のままになり、Enter／Delete も元の項目に効く。
    pub focus_item: Option<fn(HWND, usize) -> bool>,
}

// ============================================================
// 純粋ロジック（HWND を要らない部分。単体テストの対象）
// ============================================================

/// `IAccessible` のメソッドが受け取る `varChild` の指す先。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    /// バー自身（`CHILDID_SELF`）。
    Container,
    /// 表示順 `index` の項目。
    Item(usize),
}

/// child id を [`Target`] へ写す。負値は不正（`None`）。
pub(crate) fn target_of(child_id: i32) -> Option<Target> {
    match child_id {
        0 => Some(Target::Container),
        n if n > 0 => Some(Target::Item((n - 1) as usize)),
        _ => None,
    }
}

/// 表示順インデックスを child id へ写す（[`target_of`] の逆）。
pub(crate) fn child_id_of(index: usize) -> i32 {
    index as i32 + 1
}

/// 項目の状態ビットを組み立てる材料。
///
/// バーの各所から集めた値をここへ集約してから [`item_state`] へ渡す（純粋関数にして
/// テスト可能にするため）。
#[derive(Copy, Clone, Default, Debug)]
pub(crate) struct ItemStateInput {
    /// 選択できる項目か（タブ・ドライブ）。ボタンでは立てない。
    pub selectable: bool,
    /// 選択されているか。
    pub selected: bool,
    /// キーボードフォーカスを受け取り得る項目か。
    pub focusable: bool,
    /// バーの中でフォーカスされている項目か。
    pub focused: bool,
    /// バー自身がキーボードフォーカスを持っているか。
    pub bar_focused: bool,
    /// 実行できるか。false で `UNAVAILABLE`（グレーアウト）。
    pub available: bool,
    /// 押下中か。
    pub pressed: bool,
    /// 現在の配置で画面に出ているか（矩形を持つか）。
    pub on_screen: bool,
    /// バー自身が可視か。
    pub bar_visible: bool,
}

/// 項目の状態ビット。
///
/// `FOCUSED` は「バー自身がフォーカスを持ち、かつその項目がフォーカス項目」のときだけ立てる。
/// バーが非アクティブなのに項目が `FOCUSED` を主張すると、支援技術が実際のキーボードフォーカス
/// 位置を見失う（#802 の行と同じ規約）。
pub(crate) fn item_state(input: ItemStateInput) -> u32 {
    let mut state = 0u32;
    if input.focusable {
        state |= STATE_SYSTEM_FOCUSABLE.0;
    }
    if input.selectable {
        state |= STATE_SYSTEM_SELECTABLE;
    }
    if input.selected {
        state |= STATE_SYSTEM_SELECTED;
    }
    if input.focused && input.bar_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    if !input.available {
        state |= STATE_SYSTEM_UNAVAILABLE.0;
    }
    if input.pressed {
        state |= STATE_SYSTEM_PRESSED.0;
    }
    if !input.bar_visible {
        // バーごと隠れている（パンくずは編集モードで丸ごと非表示になる）。
        state |= STATE_SYSTEM_INVISIBLE.0;
    } else if !input.on_screen {
        // バーは見えているが、この項目だけが画面に出ていない。`INVISIBLE` とは意味が違い、
        // 「操作すれば辿り着ける（オーバーフローメニュー・ドロップダウンの中身）」を表す。
        state |= STATE_SYSTEM_OFFSCREEN.0;
    }
    state
}

/// コンテナ自身の状態ビット。バー固有の `extra` に共通分を足す。
pub(crate) fn container_state(extra: u32, bar_focused: bool, visible: bool) -> u32 {
    let mut state = extra | STATE_SYSTEM_FOCUSABLE.0;
    if bar_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    if !visible {
        state |= STATE_SYSTEM_INVISIBLE.0;
    }
    state
}

/// [`events_for`] が前回送出時の値として覚えるスナップショット。
///
/// これ自体は「何を変化とみなすか」の定義で、比較は [`BarSignature::events_since`] が担う。
#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
pub(crate) struct BarSignature {
    /// 項目の**並び**の版数。[`digest`] が「child id の指す先」を決める値の列から作る
    /// （名前、またはコマンドバーのようにコマンド id）。
    ///
    /// **件数ではなく並び**を見る。件数が同じでも並べ替え・別フォルダーへの移動・コマンドの
    /// 入れ替えで child id の指す先は変わり、件数比較だとそれを取りこぼす（#802 のレビュー
    /// 指摘と同じ）。バーの項目は高々 20 個なので、列のハッシュで十分に安い。
    pub structure: u64,
    /// 読み上げに影響する**状態**の版数。[`digest`] が可否の並びから作る。
    ///
    /// コマンドバーのボタンは選択に応じて可否が入れ替わる。名前も並びも変わらないので
    /// [`Self::structure`] では捉えられず、通知しないとクライアントが古い可否を保持したままに
    /// なる（「押せます」と言われて押しても何も起きない）。
    pub states: u64,
    /// 現在の項目数。可否が変わったときに、どの child id まで通知するかを決めるのに使う。
    pub item_count: usize,
    /// バーの中でフォーカスされている項目。
    pub focused: Option<usize>,
    /// 選択されている項目。
    pub selected: Option<usize>,
    /// バー自身がキーボードフォーカスを持っているか。
    pub bar_focused: bool,
}

/// 送出すべき WinEvent。
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct PendingEvents {
    /// 項目の並びが変わった＝child id の指す先が変わった（`EVENT_OBJECT_REORDER`）。
    pub reorder: bool,
    /// 項目の可否が変わった（`EVENT_OBJECT_STATECHANGE`）。値は**送出対象の項目数**で、
    /// child id 1..=count のそれぞれへ送る。
    ///
    /// どの項目が変わったかまでは持たない。[`BarSignature::states`] は並び全体の版数なので
    /// 特定できず、特定するにはビットマスクにして「項目は 64 個まで」という前提を作ることに
    /// なる。バーの項目は高々 20 個程度なので、変化時に全項目へ送るほうが前提を増やさずに済む。
    pub state_change: Option<usize>,
    /// 選択が移った（`EVENT_OBJECT_SELECTION`）。値は通知対象の child id。
    pub selection: Option<i32>,
    /// フォーカス項目が動いた、またはバーがフォーカスを得た（`EVENT_OBJECT_FOCUS`）。
    pub focus: Option<i32>,
}

/// 値の**並び**から版数を作る。順序が変われば値も変わる。
///
/// 名前列から [`BarSignature::structure`] を、可否の列から [`BarSignature::states`] を作るのに
/// 使う。件数も混ぜるので、空文字や `false` が増減しただけの並びも取りこぼさない。
pub(crate) fn digest<T: Hash>(values: impl Iterator<Item = T>) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut count = 0usize;
    for value in values {
        value.hash(&mut hasher);
        count += 1;
    }
    count.hash(&mut hasher);
    hasher.finish()
}

impl BarSignature {
    /// `prev` から `self` への変化に対して送るべきイベントを求める。
    ///
    /// フォーカス通知は「項目が動いたとき」だけでなく「バーがフォーカスを得たとき」も要る
    /// （フォーカスが他のコントロールから移ってきた場合、項目は同じままフォーカスだけ移る）。
    /// 逆にフォーカスを失ったときは送らない（フォーカス先のコントロールが自分で送る）。
    ///
    /// 選択は**フォーカスと独立**に送る。タブやドライブはキーボードフォーカスがバーに無くても
    /// 選択が動く（別ペインの操作でタブが切り替わる、ナビゲーションでドライブが追随する）。
    pub(crate) fn events_since(&self, prev: &BarSignature) -> PendingEvents {
        let reorder = self.structure != prev.structure;
        let state_change = (self.states != prev.states).then_some(self.item_count);
        let selection = (self.selected != prev.selected)
            .then(|| self.selected.map_or(CHILDID_SELF as i32, child_id_of));
        let gained_focus = self.bar_focused && !prev.bar_focused;
        let moved = self.focused != prev.focused;
        let focus = (self.bar_focused && (gained_focus || moved))
            .then(|| self.focused.map_or(CHILDID_SELF as i32, child_id_of));
        PendingEvents {
            reorder,
            state_change,
            selection,
            focus,
        }
    }
}

/// `accSelect` の `flagsSelect` を解釈した結果。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum SelectRequest {
    /// この項目を選ぶ（＝既定アクションの実行）。
    Take,
    /// バーへキーボードフォーカスを移すだけ。
    Focus,
}

/// `accSelect` のフラグを [`SelectRequest`] へ解釈する。扱えない組み合わせは `None`。
///
/// バーの項目は**単一選択**（タブ・ドライブ）かボタン（選択の概念なし）で、範囲選択も
/// 選択の積み上げも持たない。`ADDSELECTION` / `REMOVESELECTION` / `EXTENDSELECTION` を
/// 「近いもの」へ丸めると利用者の意図と違う操作になるため、素直に拒否する。
///
/// `TAKEFOCUS` は**バーへフォーカスを移す**。項目単位の選択位置を持つバーは、その前に
/// [`BarAccess::focus_item`] で選択位置を指定の項目へ移す。
pub(crate) fn resolve_select(flags: u32) -> Option<SelectRequest> {
    if flags & (SELFLAG_ADDSELECTION | SELFLAG_REMOVESELECTION | SELFLAG_EXTENDSELECTION) != 0 {
        return None;
    }
    if flags & SELFLAG_TAKESELECTION != 0 {
        return Some(SelectRequest::Take);
    }
    if flags & SELFLAG_TAKEFOCUS != 0 {
        return Some(SelectRequest::Focus);
    }
    // `SELFLAG_NONE`（何も要求しない）は操作にならない。
    None
}

// ============================================================
// HWND 依存のヘルパー
// ============================================================

/// `hwnd` がウィンドウクラス `class` か。
///
/// バーの外から受け取った `HWND` の `GWLP_USERDATA` を自分の状態として読む前に必ず使う。
/// 破棄済みの `HWND` は値が別のウィンドウへ再利用され得るため、クラスを確かめずに読むと
/// 別クラスが同じ場所に置いた状態を誤って解釈する（#802 のセルフレビュー指摘と同じ罠）。
pub(crate) fn is_class(hwnd: HWND, class: PCWSTR) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return false;
    }
    let expected = unsafe { class.as_wide() };
    expected == &buf[..len as usize]
}

/// このバーがキーボードフォーカスを持っているか。
pub(crate) fn has_focus(hwnd: HWND) -> bool {
    unsafe { GetFocus() == hwnd }
}

/// このバーが可視か。
pub(crate) fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

// ============================================================
// VARIANT ヘルパー
// ============================================================

/// `VT_I4` の `VARIANT` を作る。
fn variant_i4(value: i32) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    variant
}

/// `VT_EMPTY` の `VARIANT`（「該当なし」）。
fn variant_empty() -> VARIANT {
    VARIANT::default()
}

/// `varChild` から child id を取り出す。
///
/// 規約上は `VT_I4` だが、`VT_EMPTY` を「自身」の意味で送るクライアントがあるため受け付ける。
fn child_id_from(variant: &VARIANT) -> Option<i32> {
    unsafe {
        let inner = &*variant.Anonymous.Anonymous;
        match inner.vt {
            VT_I4 => Some(inner.Anonymous.lVal),
            VT_EMPTY => Some(CHILDID_SELF as i32),
            _ => None,
        }
    }
}

/// `varChild` を [`Target`] へ解決する。不正な型・負値は `E_INVALIDARG`。
fn target_from(variant: &VARIANT) -> windows::core::Result<Target> {
    child_id_from(variant)
        .and_then(target_of)
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

// ============================================================
// IAccessible 実装
// ============================================================

/// バー 1 本に対応する MSAA プロバイダー。
///
/// 状態は持たず HWND と関数ポインタだけを握る（モジュール冒頭「寿命」）。`WM_GETOBJECT` の
/// たびに新しく作られ、クライアントが手放した時点で解放される。
#[implement(IAccessible)]
struct BarAccessible {
    hwnd: HWND,
    access: BarAccess,
}

impl BarAccessible {
    /// 現在の中身を取る。バーが既に無ければ `E_FAIL`。
    fn snapshot(&self) -> windows::core::Result<BarSnapshot> {
        (self.access.snapshot)(self.hwnd).ok_or_else(|| windows::core::Error::from(E_FAIL))
    }
}

/// スナップショットから表示順 `index` の項目を取り出す。範囲外は `E_INVALIDARG`。
///
/// `#[implement]` が生成する `BarAccessible_Impl` は本体型を Deref で見せるだけで関連関数まで
/// 引き継がないため、インヘレントメソッドではなく自由関数にしてある。
fn item_at(snapshot: &BarSnapshot, index: usize) -> windows::core::Result<&BarItem> {
    snapshot
        .items
        .get(index)
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

// `IAccessible` は `IDispatch` を継承するため実装が要る。MSAA クライアントは `IAccessible` の
// vtable を直接叩き、後期バインド（`Invoke`）は使わないため、ここは規約どおり `E_NOTIMPL` を
// 返す（型情報を持たないことの表明）。
impl IDispatch_Impl for BarAccessible_Impl {
    fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }

    fn GetTypeInfo(&self, _itinfo: u32, _lcid: u32) -> windows::core::Result<ITypeInfo> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn GetIDsOfNames(
        &self,
        _riid: *const GUID,
        _rgsznames: *const PCWSTR,
        _cnames: u32,
        _lcid: u32,
        _rgdispid: *mut i32,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn Invoke(
        &self,
        _dispidmember: i32,
        _riid: *const GUID,
        _lcid: u32,
        _wflags: DISPATCH_FLAGS,
        _pdispparams: *const DISPPARAMS,
        _pvarresult: *mut VARIANT,
        _pexcepinfo: *mut EXCEPINFO,
        _puargerr: *mut u32,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }
}

impl IAccessible_Impl for BarAccessible_Impl {
    /// 親はウィンドウオブジェクト（`OBJID_WINDOW`）。標準実装をそのまま返す。
    fn accParent(&self) -> windows::core::Result<IDispatch> {
        unsafe {
            let mut ptr = std::ptr::null_mut();
            windows::Win32::UI::Accessibility::CreateStdAccessibleObject(
                self.hwnd,
                windows::Win32::UI::WindowsAndMessaging::OBJID_WINDOW.0,
                &IDispatch::IID,
                &mut ptr,
            )?;
            // 要求した IID がそのまま入って返る。成功時に null は来ない契約だが、
            // `from_raw` は null を渡すと未定義動作なので念のため弾く。
            if ptr.is_null() {
                return Err(windows::core::Error::from(E_FAIL));
            }
            Ok(IDispatch::from_raw(ptr))
        }
    }

    fn accChildCount(&self) -> windows::core::Result<i32> {
        Ok(self.snapshot()?.items.len() as i32)
    }

    /// 項目はすべて「単純要素」（自前の `IDispatch` を持たない child id）なので、規約どおり
    /// `S_FALSE` を返す。クライアントは親 + child id の組で項目を扱う。
    fn get_accChild(&self, _varchild: &VARIANT) -> windows::core::Result<IDispatch> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// コンテナはウィンドウテキスト（#802 で載せた i18n 名）、項目は [`BarItem::name`]。
    fn get_accName(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        match target_from(varchild)? {
            Target::Container => Ok(BSTR::from(window_text(self.hwnd))),
            Target::Item(index) => {
                let snapshot = self.snapshot()?;
                Ok(BSTR::from(item_at(&snapshot, index)?.name.as_str()))
            }
        }
    }

    /// 値は持たない（名前がすべて）。
    fn get_accValue(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// 補足説明は持たない。バーの項目は名前だけで用が足りる。
    fn get_accDescription(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    fn get_accRole(&self, varchild: &VARIANT) -> windows::core::Result<VARIANT> {
        let target = target_from(varchild)?;
        let snapshot = self.snapshot()?;
        Ok(variant_i4(match target {
            Target::Container => snapshot.role as i32,
            Target::Item(index) => item_at(&snapshot, index)?.role as i32,
        }))
    }

    fn get_accState(&self, varchild: &VARIANT) -> windows::core::Result<VARIANT> {
        let target = target_from(varchild)?;
        let snapshot = self.snapshot()?;
        Ok(variant_i4(match target {
            Target::Container => container_state(
                snapshot.extra_state,
                snapshot.bar_focused(self.hwnd),
                is_visible(self.hwnd),
            ) as i32,
            Target::Item(index) => item_at(&snapshot, index)?.state as i32,
        }))
    }

    fn get_accHelp(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    fn get_accHelpTopic(
        &self,
        _pszhelpfile: *mut BSTR,
        _varchild: &VARIANT,
    ) -> windows::core::Result<i32> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn get_accKeyboardShortcut(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// キーボードフォーカスのある項目。バー自身にフォーカスが無ければ「該当なし」。
    fn accFocus(&self) -> windows::core::Result<VARIANT> {
        let snapshot = self.snapshot()?;
        // フォーカスの権威は項目状態（`item_state` の `bar_focused`）と同じものを使う。
        // ここを `has_focus` に固定すると、`WS_EX_NOACTIVATE` のポップアップメニュー（#853）で
        // 項目だけ FOCUSED を主張して `accFocus` が空になる（`BarSnapshot::focus_authority`）。
        if !snapshot.bar_focused(self.hwnd) {
            return Ok(variant_empty());
        }
        Ok(focused_index(&snapshot).map_or_else(variant_empty, |i| variant_i4(child_id_of(i))))
    }

    /// 選択されている項目。バーの項目は単一選択なので `VT_I4` か `VT_EMPTY` にしかならない。
    fn accSelection(&self) -> windows::core::Result<VARIANT> {
        let snapshot = self.snapshot()?;
        Ok(selected_index(&snapshot).map_or_else(variant_empty, |i| variant_i4(child_id_of(i))))
    }

    /// 項目の既定アクション（「押す」「移動」など）。コンテナは持たない。
    fn get_accDefaultAction(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        let Target::Item(index) = target_from(varchild)? else {
            return Err(windows::core::Error::from(S_FALSE));
        };
        let snapshot = self.snapshot()?;
        item_at(&snapshot, index)?
            .action
            .as_deref()
            .map(BSTR::from)
            .ok_or_else(|| windows::core::Error::from(S_FALSE))
    }

    /// 支援技術からの選択操作。
    ///
    /// 選択できる項目（タブ・ドライブ）への `TAKESELECTION` は既定アクションと同じ意味なので
    /// そこへ流す。選択の概念を持たないボタンに対しては拒否する（「押した」ことにしてしまうと、
    /// 読み上げのために選択を辿るクライアントがコマンドを実行してしまう）。
    fn accSelect(&self, flagsselect: i32, varchild: &VARIANT) -> windows::core::Result<()> {
        let Target::Item(index) = target_from(varchild)? else {
            return Err(windows::core::Error::from(E_INVALIDARG));
        };
        let request = resolve_select(flagsselect as u32)
            .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
        match request {
            SelectRequest::Focus => {
                // 選択位置を先に移してからフォーカスを渡す。逆にすると `WM_SETFOCUS` の後の
                // 通知が元の項目を指してから、指定の項目へもう一度送ることになる。
                if let Some(focus_item) = self.access.focus_item
                    && !focus_item(self.hwnd, index)
                {
                    return Err(windows::core::Error::from(E_INVALIDARG));
                }
                unsafe {
                    let _ = SetFocus(Some(self.hwnd));
                }
                Ok(())
            }
            SelectRequest::Take => {
                let selectable = {
                    let snapshot = self.snapshot()?;
                    item_at(&snapshot, index)?.state & STATE_SYSTEM_SELECTABLE != 0
                };
                if !selectable {
                    return Err(windows::core::Error::from(E_INVALIDARG));
                }
                // スナップショットを手放してから実行する。実行は親へ同期送信し、親はこのバーを
                // 読み返す。
                if (self.access.invoke)(self.hwnd, index) {
                    Ok(())
                } else {
                    Err(windows::core::Error::from(E_FAIL))
                }
            }
        }
    }

    /// スクリーン座標での位置。コンテナはクライアント矩形、項目は [`BarItem::rect`]。
    ///
    /// 画面に出ていない項目は矩形を持たないため、バーのクライアント矩形を返す（`OFFSCREEN` を
    /// 立てたうえで「どこにあるか」を尋ねられたときの慣例。空矩形を返すと、クライアントに
    /// よっては画面左上に置かれたものとして扱われる）。
    fn accLocation(
        &self,
        pxleft: *mut i32,
        pytop: *mut i32,
        pcxwidth: *mut i32,
        pcyheight: *mut i32,
        varchild: &VARIANT,
    ) -> windows::core::Result<()> {
        let target = target_from(varchild)?;
        let mut client = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut client)? };
        let rect = match target {
            Target::Container => client,
            Target::Item(index) => {
                let snapshot = self.snapshot()?;
                item_at(&snapshot, index)?.rect.unwrap_or(client)
            }
        };
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut top_left);
            pxleft.write(top_left.x);
            pytop.write(top_left.y);
            pcxwidth.write(rect.right - rect.left);
            pcyheight.write(rect.bottom - rect.top);
        }
        Ok(())
    }

    /// 空間・論理ナビゲーション。項目は 1 次元の並びとして扱う。
    fn accNavigate(&self, navdir: i32, varstart: &VARIANT) -> windows::core::Result<VARIANT> {
        let start = target_from(varstart)?;
        let count = self.snapshot()?.items.len();
        let dir = navdir as u32;
        let next = match (start, dir) {
            (Target::Container, NAVDIR_FIRSTCHILD) if count > 0 => Some(0),
            (Target::Container, NAVDIR_LASTCHILD) if count > 0 => Some(count - 1),
            (Target::Item(i), NAVDIR_NEXT | NAVDIR_DOWN | NAVDIR_RIGHT) if i + 1 < count => {
                Some(i + 1)
            }
            (Target::Item(i), NAVDIR_PREVIOUS | NAVDIR_UP | NAVDIR_LEFT) if i > 0 => Some(i - 1),
            _ => None,
        };
        // 行き先が無いときは `VT_EMPTY` を S_OK で返す（クライアントは「これ以上無い」と読む）。
        Ok(next.map_or_else(variant_empty, |i| variant_i4(child_id_of(i))))
    }

    /// スクリーン座標のヒットテスト。項目の上なら child id、バー内の余白なら自身、外なら該当なし。
    fn accHitTest(&self, xleft: i32, ytop: i32) -> windows::core::Result<VARIANT> {
        let mut point = POINT { x: xleft, y: ytop };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut point);
            let mut rc = RECT::default();
            GetClientRect(self.hwnd, &mut rc)?;
            if !PtInRect(&rc, point).as_bool() {
                return Ok(variant_empty());
            }
        }
        let snapshot = self.snapshot()?;
        let hit = snapshot.items.iter().position(|item| {
            item.rect
                .is_some_and(|r| unsafe { PtInRect(&r, point).as_bool() })
        });
        Ok(hit.map_or_else(
            || variant_i4(CHILDID_SELF as i32),
            |i| variant_i4(child_id_of(i)),
        ))
    }

    /// 既定アクションの実行。
    fn accDoDefaultAction(&self, varchild: &VARIANT) -> windows::core::Result<()> {
        let Target::Item(index) = target_from(varchild)? else {
            return Err(windows::core::Error::from(S_FALSE));
        };
        // アクションを持たない項目（無効なボタン）は実行しない。
        let has_action = {
            let snapshot = self.snapshot()?;
            item_at(&snapshot, index)?.action.is_some()
        };
        if !has_action {
            return Err(windows::core::Error::from(S_FALSE));
        }
        // スナップショットを手放してから実行する（実行は親へ同期送信し、親はこのバーを読み返す）。
        if (self.access.invoke)(self.hwnd, index) {
            Ok(())
        } else {
            Err(windows::core::Error::from(E_FAIL))
        }
    }

    fn put_accName(&self, _varchild: &VARIANT, _szname: &BSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn put_accValue(&self, _varchild: &VARIANT, _szvalue: &BSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }
}

/// スナップショットのうち `FOCUSED` が立っている項目。
fn focused_index(snapshot: &BarSnapshot) -> Option<usize> {
    snapshot
        .items
        .iter()
        .position(|i| i.state & STATE_SYSTEM_FOCUSED != 0)
}

/// スナップショットのうち `SELECTED` が立っている項目。
fn selected_index(snapshot: &BarSnapshot) -> Option<usize> {
    snapshot
        .items
        .iter()
        .position(|i| i.state & STATE_SYSTEM_SELECTED != 0)
}

/// バーのアクセシブル名。#802 が `SetWindowTextW` で載せた i18n 名を読む。
fn window_text(hwnd: HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

// ============================================================
// バーからの入口
// ============================================================

/// `WM_GETOBJECT`（`OBJID_CLIENT`）への応答。クライアント以外の object id は呼び出し側で弾く。
pub(crate) fn on_get_object(hwnd: HWND, wparam: WPARAM, access: BarAccess) -> LRESULT {
    let accessible: IAccessible = BarAccessible { hwnd, access }.into();
    unsafe { LresultFromObject(&IAccessible::IID, wparam, &accessible) }
}

/// 現在の署名と前回値を比べ、送るべきイベントを求めて前回値を更新する。
///
/// 送出は [`emit`] が別に行う。**バーの状態を借用したまま送らない**ため 2 段に分けている
/// （WinEvent フックはインプロセスで同期的に走り得るので、その中でクライアントがバーを
/// 読み返すと借用が競合する）。
pub(crate) fn events_for(current: BarSignature, last: &mut BarSignature) -> PendingEvents {
    let events = current.events_since(last);
    *last = current;
    events
}

/// [`events_for`] が求めたイベントを送る。バーの状態を借用していない場所から呼ぶ。
pub(crate) fn emit(hwnd: HWND, events: PendingEvents) {
    let client = OBJID_CLIENT.0;
    unsafe {
        if events.reorder {
            NotifyWinEvent(EVENT_OBJECT_REORDER, hwnd, client, CHILDID_SELF as i32);
        }
        // 状態が変わったのは**子項目**なので、`CHILDID_SELF` ではなく child id ごとに送る。
        // コンテナを指して送ると、クライアントが読み直すのもコンテナ（`get_accState` に項目の
        // 可否は含まれない）で、既に子の状態をキャッシュしたスクリーンリーダーには古い
        // 「押せる／押せない」が残る。
        if let Some(count) = events.state_change {
            for index in 0..count {
                NotifyWinEvent(EVENT_OBJECT_STATECHANGE, hwnd, client, child_id_of(index));
            }
        }
        if let Some(child) = events.selection {
            NotifyWinEvent(EVENT_OBJECT_SELECTION, hwnd, client, child);
        }
        if let Some(child) = events.focus {
            NotifyWinEvent(EVENT_OBJECT_FOCUS, hwnd, client, child);
        }
    }
}

/// `WM_GETOBJECT` の `lparam` がクライアントオブジェクトへの問い合わせか。
///
/// ウィンドウ枠（`OBJID_WINDOW`）やキャレットは既定の標準オブジェクトに任せる。
pub(crate) fn is_client_object(lparam: LPARAM) -> bool {
    lparam.0 as i32 == OBJID_CLIENT.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 項目を持たない検査用スナップショット。
    fn snapshot(focus_authority: Option<bool>) -> BarSnapshot {
        BarSnapshot {
            role: 0,
            extra_state: 0,
            focus_authority,
            items: Vec::new(),
        }
    }

    #[test]
    fn focus_authority_overrides_the_win32_focus() {
        // `WS_EX_NOACTIVATE` のポップアップメニュー（#853）は Win32 のフォーカスを取らない。
        // `bar_focused` がここで `GetFocus()` を見に行ってしまうと、項目だけ FOCUSED を主張して
        // `accFocus` とコンテナ状態が永久に非 focused になる（＝支援技術が現在項目を
        // 問い合わせ直せない）。**指定があるときは HWND を見ない**ことを固定する。
        //
        // フォーカスを持たないスレッドから呼ぶので、`GetFocus()` は NULL を返す。`None` の側は
        // その NULL と突き合わせる素の経路なので、ここでは指定ありの 2 通りだけを見る。
        let stale = HWND(usize::MAX as *mut std::ffi::c_void);
        assert!(snapshot(Some(true)).bar_focused(stale));
        assert!(!snapshot(Some(false)).bar_focused(stale));
    }

    #[test]
    fn child_id_and_target_round_trip() {
        for index in [0usize, 1, 7, 41] {
            let id = child_id_of(index);
            assert_eq!(target_of(id), Some(Target::Item(index)), "child id {id}");
        }
    }

    #[test]
    fn child_id_zero_is_the_container_and_negatives_are_rejected() {
        assert_eq!(target_of(0), Some(Target::Container));
        assert_eq!(target_of(-1), None);
        assert_eq!(target_of(i32::MIN), None);
    }

    /// 既定の材料（可視・バーにフォーカスあり・画面に出ている・実行可能）。
    fn base_input() -> ItemStateInput {
        ItemStateInput {
            focusable: true,
            bar_focused: true,
            available: true,
            on_screen: true,
            bar_visible: true,
            ..Default::default()
        }
    }

    #[test]
    fn focused_item_is_not_focused_while_the_bar_is_inactive() {
        let active = item_state(ItemStateInput {
            focused: true,
            ..base_input()
        });
        assert_ne!(active & STATE_SYSTEM_FOCUSED, 0);
        // バーが非アクティブなら、フォーカス項目でも FOCUSED は立てない。
        let inactive = item_state(ItemStateInput {
            focused: true,
            bar_focused: false,
            ..base_input()
        });
        assert_eq!(inactive & STATE_SYSTEM_FOCUSED, 0);
    }

    #[test]
    fn disabled_items_report_unavailable() {
        let disabled = item_state(ItemStateInput {
            available: false,
            ..base_input()
        });
        assert_ne!(disabled & STATE_SYSTEM_UNAVAILABLE.0, 0);
        assert_eq!(item_state(base_input()) & STATE_SYSTEM_UNAVAILABLE.0, 0);
    }

    #[test]
    fn offscreen_and_invisible_are_distinct() {
        // 幅不足で落ちたボタン・閉じたドロップダウンの中身＝OFFSCREEN のみ
        // （「操作すれば辿り着ける」）。
        let dropped = item_state(ItemStateInput {
            on_screen: false,
            ..base_input()
        });
        assert_ne!(dropped & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_eq!(dropped & STATE_SYSTEM_INVISIBLE.0, 0);
        // バーごと非表示＝INVISIBLE のみ（OFFSCREEN は重ねない）。
        let hidden_bar = item_state(ItemStateInput {
            on_screen: false,
            bar_visible: false,
            ..base_input()
        });
        assert_ne!(hidden_bar & STATE_SYSTEM_INVISIBLE.0, 0);
        assert_eq!(hidden_bar & STATE_SYSTEM_OFFSCREEN.0, 0);
    }

    #[test]
    fn only_selectable_items_advertise_selection() {
        let button = item_state(base_input());
        assert_eq!(button & STATE_SYSTEM_SELECTABLE, 0);
        let tab = item_state(ItemStateInput {
            selectable: true,
            selected: true,
            ..base_input()
        });
        assert_ne!(tab & STATE_SYSTEM_SELECTABLE, 0);
        assert_ne!(tab & STATE_SYSTEM_SELECTED, 0);
    }

    #[test]
    fn container_reports_focus_and_visibility_on_top_of_the_bar_specific_bits() {
        let extra = windows::Win32::UI::Accessibility::STATE_SYSTEM_HASPOPUP;
        let focused = container_state(extra, true, true);
        assert_ne!(focused & extra, 0, "バー固有のビットは残る");
        assert_ne!(focused & STATE_SYSTEM_FOCUSED, 0);
        assert_ne!(focused & STATE_SYSTEM_FOCUSABLE.0, 0);
        assert_eq!(focused & STATE_SYSTEM_INVISIBLE.0, 0);

        let hidden = container_state(0, false, false);
        assert_eq!(hidden & STATE_SYSTEM_FOCUSED, 0);
        assert_ne!(hidden & STATE_SYSTEM_INVISIBLE.0, 0);
    }

    #[test]
    fn variant_round_trips_the_child_id() {
        // `VARIANT` の組み立てと読み取りは unsafe な共用体操作なので、両方向を突き合わせる。
        for id in [0i32, 1, 42, i32::MAX] {
            assert_eq!(child_id_from(&variant_i4(id)), Some(id), "child id {id}");
        }
        // 一部のクライアントは「自身」を VT_EMPTY で送る。
        assert_eq!(child_id_from(&variant_empty()), Some(CHILDID_SELF as i32));
    }

    #[test]
    fn digest_sees_order_not_just_count() {
        let a = digest(["切り取り", "コピー", "貼り付け"].into_iter());
        let same = digest(["切り取り", "コピー", "貼り付け"].into_iter());
        let reordered = digest(["コピー", "切り取り", "貼り付け"].into_iter());
        let renamed = digest(["切り取り", "コピー", "削除"].into_iter());
        assert_eq!(a, same);
        // 件数が同じでも並びが変われば版数は変わる（件数比較では取りこぼす）。
        assert_ne!(a, reordered);
        assert_ne!(a, renamed);
    }

    #[test]
    fn digest_distinguishes_empty_values_from_absence() {
        // 名前が空の項目が増えても、件数を混ぜているぶん版数が変わる。
        assert_ne!(digest(["", ""].into_iter()), digest([""].into_iter()));
        assert_ne!(digest::<&str>([].into_iter()), digest([""].into_iter()));
    }

    #[test]
    fn digest_tracks_which_item_changed_availability() {
        // 可否は項目ごとに別の版数になる。件数だけ数えていると「2 個が有効」のまま
        // 入れ替わった場合を取りこぼす。
        let a = digest([true, false, true].into_iter());
        assert_eq!(a, digest([true, false, true].into_iter()));
        assert_ne!(a, digest([false, true, true].into_iter()));
        assert_ne!(a, digest([true, true, true].into_iter()));
    }

    /// テスト用の署名。可否の版数は既定のまま（変化させたいテストが上書きする）。
    fn sig(
        structure: u64,
        focused: Option<usize>,
        selected: Option<usize>,
        bar_focused: bool,
    ) -> BarSignature {
        BarSignature {
            structure,
            states: 0,
            item_count: 3,
            focused,
            selected,
            bar_focused,
        }
    }

    #[test]
    fn no_change_emits_nothing() {
        let s = sig(100, Some(1), Some(2), true);
        assert_eq!(s.events_since(&s), PendingEvents::default());
    }

    #[test]
    fn moving_the_focused_item_emits_focus_for_that_item() {
        let prev = sig(100, Some(1), None, true);
        let next = sig(100, Some(2), None, true);
        let events = next.events_since(&prev);
        assert_eq!(events.focus, Some(child_id_of(2)));
        assert!(!events.reorder && events.selection.is_none());
    }

    #[test]
    fn gaining_focus_emits_even_when_the_item_did_not_move() {
        // 他のコントロールからフォーカスが移ってくると、項目は同じままフォーカスだけ動く。
        let prev = sig(100, Some(1), None, false);
        let next = sig(100, Some(1), None, true);
        assert_eq!(next.events_since(&prev).focus, Some(child_id_of(1)));
    }

    #[test]
    fn losing_focus_emits_nothing() {
        // フォーカス先のコントロールが自分で送るため、失った側は黙る。
        let prev = sig(100, Some(1), None, true);
        let next = sig(100, Some(1), None, false);
        assert_eq!(next.events_since(&prev).focus, None);
    }

    #[test]
    fn selection_is_reported_even_while_the_bar_is_not_focused() {
        // タブは別ペインの操作でも切り替わり、ドライブはナビゲーションに追随する。
        // フォーカスと連動させると、その変化が無音になる。
        let prev = sig(100, None, Some(0), false);
        let next = sig(100, None, Some(1), false);
        let events = next.events_since(&prev);
        assert_eq!(events.selection, Some(child_id_of(1)));
        assert_eq!(events.focus, None);
    }

    #[test]
    fn losing_the_selection_points_at_the_container() {
        let prev = sig(100, None, Some(0), false);
        let next = sig(100, None, None, false);
        assert_eq!(
            next.events_since(&prev).selection,
            Some(CHILDID_SELF as i32)
        );
    }

    #[test]
    fn structure_change_maps_to_reorder() {
        let prev = sig(100, Some(0), Some(0), true);
        let next = sig(101, Some(0), Some(0), true);
        let events = next.events_since(&prev);
        assert!(events.reorder);
        assert!(events.state_change.is_none());
        assert!(events.selection.is_none() && events.focus.is_none());
    }

    #[test]
    fn availability_change_maps_to_state_change_not_reorder() {
        // 可否が入れ替わっても名前も並びも変わらない。REORDER で伝えると「項目が並び替わった」
        // という別の意味になるため、専用のイベントで送る。
        let prev = sig(100, None, None, false);
        let next = BarSignature { states: 7, ..prev };
        let events = next.events_since(&prev);
        assert!(events.state_change.is_some());
        assert!(!events.reorder);
        assert!(events.selection.is_none() && events.focus.is_none());
    }

    #[test]
    fn state_change_carries_every_item_not_the_container() {
        // 状態が変わったのは子項目なので、通知先は child id 1..=count。コンテナ
        // （`CHILDID_SELF`）を指すと、クライアントが読み直すのもコンテナで、その
        // `get_accState` に項目の可否は入っていない＝古い可否がキャッシュに残る。
        let prev = BarSignature {
            item_count: 5,
            ..sig(100, None, None, false)
        };
        let next = BarSignature { states: 7, ..prev };
        assert_eq!(next.events_since(&prev).state_change, Some(5));
    }

    #[test]
    fn an_empty_bar_has_nothing_to_notify_about() {
        // 項目が 1 つも無いバーでは、可否の版数が動いても送り先が無い。
        let prev = BarSignature {
            item_count: 0,
            ..sig(100, None, None, false)
        };
        let next = BarSignature { states: 7, ..prev };
        assert_eq!(next.events_since(&prev).state_change, Some(0));
    }

    #[test]
    fn events_for_updates_the_stored_signature() {
        let mut last = BarSignature::default();
        let current = sig(1, Some(0), Some(0), true);
        assert!(events_for(current, &mut last).reorder);
        assert_eq!(last, current);
        // 2 回目は差分が無いので何も出ない（呼び過ぎても無害）。
        assert_eq!(events_for(current, &mut last), PendingEvents::default());
    }

    #[test]
    fn select_flags_map_to_one_operation() {
        assert_eq!(
            resolve_select(SELFLAG_TAKESELECTION),
            Some(SelectRequest::Take)
        );
        assert_eq!(
            resolve_select(SELFLAG_TAKEFOCUS),
            Some(SelectRequest::Focus)
        );
        // 選択とフォーカスを同時に要求されたら選択が優先（フォーカスは実行に伴って動く）。
        assert_eq!(
            resolve_select(SELFLAG_TAKESELECTION | SELFLAG_TAKEFOCUS),
            Some(SelectRequest::Take)
        );
    }

    #[test]
    fn multi_selection_flags_are_rejected_rather_than_rounded() {
        // バーの項目は単一選択。近いものへ丸めると利用者の意図と違う操作になる。
        assert!(resolve_select(SELFLAG_ADDSELECTION).is_none());
        assert!(resolve_select(SELFLAG_REMOVESELECTION).is_none());
        assert!(resolve_select(SELFLAG_EXTENDSELECTION).is_none());
        assert!(resolve_select(SELFLAG_TAKESELECTION | SELFLAG_ADDSELECTION).is_none());
        // SELFLAG_NONE（何も要求しない）は操作にならない。
        assert!(resolve_select(0).is_none());
    }
}
