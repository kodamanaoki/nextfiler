use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_CHILD, WS_EX_CONTROLPARENT, WS_GROUP, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

use super::dialog_helper::scale_to_dpi;

/// 選択して使う LISTBOX のスタイル（`LBS_NOSEL` の読ませるだけの一覧とは別）。
///
/// **値を手で書かない。** `LBS_NOTIFY` が無い LISTBOX は選択が変わっても `LBN_SELCHANGE` を
/// 親へ送らず、`WM_COMMAND` は「フォーカスが入った／外れた」（`LBN_SETFOCUS` /
/// `LBN_KILLFOCUS`）しか届かない。#1946 の時点では 7 か所すべてが
/// `WINDOW_STYLE(0x0100) // LBS_NOTIFY` と書いていたが、`LBS_NOTIFY` は `0x0001` で、
/// `0x0100` は `LBS_NOINTEGRALHEIGHT` だった——**選択の通知は 1 つも出ていなかった**。
/// それでも「行を選ぶと編集欄に載る」が動いて見えたのは、フォーカスが一覧へ入るときの
/// `LBN_SETFOCUS` を id だけの分岐が拾っていたからで、**それ自体が #1946 の「編集中の欄が
/// 選択行の値へ戻る」症状の実体**だった。id だけで分岐していると、通知が 1 つも来ていない
/// ことに気付けない。
///
/// `LBS_NOINTEGRALHEIGHT` は**残す**。落とすと Win32 が高さを行数の倍数へ丸めるので、
/// `LIST_H` を前提に組んである各ダイアログのレイアウト定数とずれる。
pub const LIST_BOX_SELECTABLE: WINDOW_STYLE =
    WINDOW_STYLE(LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32);

/// Tab 巡回に入るべきコントロールのクラス名（小文字）。
///
/// `IsDialogMessageW`（`DialogHelper::run_modal_loop`）の巡回は `GetNextDlgTabItem` が拾う
/// もの＝ `WS_TABSTOP` を持つコントロールだけを対象にする。ここに載るクラスは
/// [`ControlBuilder::build`] が `WS_TABSTOP` を自動で付けるので、**付け忘れが起こらない**。
/// 巡回へ入れたくないものは [`ControlBuilder::no_tab_stop`] で理由つきに外す（#1682）。
const TAB_STOP_CLASSES: [&str; 8] = [
    "button",
    "edit",
    "combobox",
    "listbox",
    "syslistview32",   // WC_LISTVIEWW
    "systreeview32",   // WC_TREEVIEWW
    "msctls_updown32", // UPDOWN_CLASS
    "msctls_hotkey32", // HOTKEY_CLASSW（#1441 のグローバルホットキー欄）
];

/// 対話コントロールを Tab 巡回から外す理由。
///
/// 外すこと自体は正しい場合があるが、**黙って外れる**のが #1665 / #1682 の事故だった。
/// 理由を型で選ばせて、意図と付け忘れを読み分けられるようにする。
///
/// ラジオ群の 2 番目以降はここではなく [`GroupMember::Radio`] で宣言する——Tab から外れるのは
/// 「前の群に属する」ことの結果なので、宣言を 2 か所に割らない（#1625）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoTabStop {
    /// 選択できないリスト（`LBS_NOSEL` 等）。読ませるだけで操作対象ではない。
    ReadOnlyList,
    /// バディ（`UDS_AUTOBUDDY`）に従うスピナー。入力欄側が巡回に入っていれば足りる。
    BuddySpinner,
    /// 読ませるだけの読み取り専用テキスト（長い見出しをスクロールで読ませる複数行 EDIT）。
    /// 操作対象ではなく、複数行 EDIT がフォーカスを持つと Enter / Esc を既定ボタンへ流さずに
    /// 食いうるので巡回に入れない（スクロールはマウスで、全文は MSAA でも読める）。
    ReadOnlyText,
}

/// 直前のコントロールが始めた群に属することの宣言（＝ `WS_GROUP` を付けない）。
///
/// 矢印キーの巡回（`GetNextDlgGroupItem`）は「`WS_GROUP` を持つコントロールから次に
/// `WS_GROUP` を持つコントロールまで」を 1 つの群として扱う。[`ControlBuilder::build`] は
/// 既定で `WS_GROUP` を付ける（＝ 1 コントロール 1 群で、矢印キーはフォーカスを動かさない）
/// ので、**続けたいときだけ**ここで理由を選ぶ。
///
/// 既定を「閉じる」にしてあるのは #1697 の事故がどれも**閉じ忘れ**だったから——境界が無いと
/// 群はコンテナを越えて伸び、設定パネルの末尾から下矢印で OK / キャンセル / カテゴリツリーへ
/// 抜けていた。`GetNextDlgGroupItem` は Tab の `GetNextDlgTabItem` と違って `WS_TABSTOP` を
/// 見ないので、ラベルや説明文（STATIC）も群の一員になる点も効いている。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupMember {
    /// ラジオ群の 2 番目以降。Win32 の作法では群の先頭だけが `WS_GROUP | WS_TABSTOP` を持ち、
    /// 群の中は矢印キーで移るので、**`WS_TABSTOP` も落ちる**（全員に付けると Tab がラジオの
    /// 数だけ止まる）。
    Radio,
    /// ボタン帯の 2 個目以降（OK の隣のキャンセルなど）。矢印キーで隣のボタンへ移れる
    /// Win32 の作法を残すためのもので、Tab では 1 つずつ止まる（`WS_TABSTOP` は付いたまま）。
    Button,
}

impl GroupMember {
    /// この群の一員が Tab 巡回にも入るか。
    fn keeps_tab_stop(self) -> bool {
        matches!(self, GroupMember::Button)
    }
}

/// DPI スケーリングを自動適用する Win32 コントロール生成ビルダー。
///
/// 座標・サイズは 96 DPI 基準の値を `rect()` で渡す（`build()` 内で自動スケール）。
/// すでにスケール済みの値は `rect_raw()` で渡す。
///
/// `WS_TABSTOP` は [`style`](Self::style) では渡さない。クラスから自動で決まり
/// （[`TAB_STOP_CLASSES`]）、外すときだけ [`no_tab_stop`](Self::no_tab_stop) を書く。
/// `WS_GROUP` も同じで、既定で付き、続けるときだけ
/// [`group_member`](Self::group_member) を書く。
pub struct ControlBuilder {
    parent: HWND,
    dpi: u32,
    ex_style: WINDOW_EX_STYLE,
    class_name: PCWSTR,
    text_wide: Vec<u16>,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: bool,
    id: Option<i32>,
    no_tab_stop: Option<NoTabStop>,
    group_member: Option<GroupMember>,
}

impl ControlBuilder {
    pub fn new(parent: HWND, dpi: u32) -> Self {
        Self {
            parent,
            dpi,
            ex_style: WINDOW_EX_STYLE::default(),
            class_name: windows::core::w!("STATIC"),
            text_wide: vec![0u16],
            style: WS_CHILD | WS_VISIBLE,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            scale: true,
            id: None,
            no_tab_stop: None,
            group_member: None,
        }
    }

    pub fn class(mut self, class: PCWSTR) -> Self {
        self.class_name = class;
        self
    }

    pub fn text(mut self, text: &str) -> Self {
        self.text_wide = text.encode_utf16().chain(std::iter::once(0)).collect();
        self
    }

    pub fn style(mut self, style: WINDOW_STYLE) -> Self {
        self.style = style;
        self
    }

    pub fn ex_style(mut self, ex_style: WINDOW_EX_STYLE) -> Self {
        self.ex_style = ex_style;
        self
    }

    /// 96 DPI 基準の座標・サイズを指定する（`build()` 内で DPI スケールを適用）
    pub fn rect(mut self, x: i32, y: i32, w: i32, h: i32) -> Self {
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        self.scale = true;
        self
    }

    /// すでにスケール済みの座標・サイズを指定する（DPI スケールを適用しない）
    pub fn rect_raw(mut self, x: i32, y: i32, w: i32, h: i32) -> Self {
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        self.scale = false;
        self
    }

    pub fn id(mut self, id: i32) -> Self {
        self.id = Some(id);
        self
    }

    /// このコントロールを Tab 巡回から外す（既定では [`TAB_STOP_CLASSES`] に載るクラスへ
    /// `WS_TABSTOP` が付く）。理由を選ぶことで、意図的な離脱と付け忘れを読み分けられる。
    pub fn no_tab_stop(mut self, reason: NoTabStop) -> Self {
        self.no_tab_stop = Some(reason);
        self
    }

    /// このコントロールを**直前のコントロールが始めた群に足す**（既定では 1 コントロールが
    /// 1 つの群になり、矢印キーはフォーカスを動かさない）。
    ///
    /// 理由を選ぶことで、群を続ける意図と閉じ忘れを読み分けられる。[`GroupMember::Radio`] は
    /// `WS_TABSTOP` も落とすので、ラジオ群の 2 番目以降に
    /// [`no_tab_stop`](Self::no_tab_stop) を併記する必要はない。
    pub fn group_member(mut self, reason: GroupMember) -> Self {
        self.group_member = Some(reason);
        self
    }

    /// 子コントロールを載せる入れ物として作る（`WS_EX_CONTROLPARENT`）。
    ///
    /// `IsDialogMessageW` は非ダイアログ窓では `GetNextDlgTabItem` で巡回するが、この拡張
    /// スタイルを持たない子の**さらに子**へは降りない。宣言し忘れると、載せたコントロールは
    /// `WS_TABSTOP` を持っていても巡回の候補に入らない——**付け忘れではなく到達経路の問題**
    /// なので、外し方（[`no_tab_stop`](Self::no_tab_stop)）とは別に入れ物側で 1 回宣言する
    /// （#1681）。
    ///
    /// 入れ物自身は巡回に入らない（既定クラスの STATIC に `WS_TABSTOP` は付かない）。
    pub fn hosts_controls(mut self) -> Self {
        self.ex_style |= WS_EX_CONTROLPARENT;
        self
    }

    /// クラス名が Tab 巡回の対象か。Win32 のクラス名は大文字小文字を区別しないので揃えて比べる。
    ///
    /// `PCWSTR` はクラス**アトム**（上位ワードが 0 の整数）も表せる。文字列として読むと
    /// アドレス 0x0000xxxx を辿ってしまうので、その形は先に弾く。`.class()` へはクラス名しか
    /// 渡さない決まりで（`tests/dialog_tabstop_test.rs` が縛る）、ここは最後の安全網。
    fn takes_tab_stop(class: PCWSTR) -> bool {
        if (class.0 as usize) >> 16 == 0 {
            return false;
        }
        let Ok(name) = (unsafe { class.to_string() }) else {
            return false;
        };
        TAB_STOP_CLASSES.contains(&name.to_ascii_lowercase().as_str())
    }

    pub fn build(self) -> anyhow::Result<HWND> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;

        // 群は既定で閉じる。続けるものだけが `group_member` を宣言している（#1697）。
        let mut style = self.style;
        if self.group_member.is_none() {
            style |= WS_GROUP;
        }
        let takes_tab_stop = self.no_tab_stop.is_none()
            && self.group_member.is_none_or(GroupMember::keeps_tab_stop)
            && Self::takes_tab_stop(self.class_name);
        if takes_tab_stop {
            style |= WS_TABSTOP;
        }

        let (x, y, w, h) = if self.scale {
            let s = |v| scale_to_dpi(v, self.dpi);
            (s(self.x), s(self.y), s(self.w), s(self.h))
        } else {
            (self.x, self.y, self.w, self.h)
        };

        let id_hmenu = self.id.map(|id| HMENU(id as isize as *mut _));

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            CreateWindowExW(
                self.ex_style,
                self.class_name,
                PCWSTR(self.text_wide.as_ptr()),
                style,
                x,
                y,
                w,
                h,
                Some(self.parent),
                id_hmenu,
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Controls::{UPDOWN_CLASS, WC_LISTVIEWW, WC_TREEVIEWW};
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GWL_STYLE, GetWindowLongPtrW, WS_CLIPCHILDREN, WS_POPUP,
    };
    use windows::core::w;

    /// 検証用の親窓。`dialog_helper` のテストと同じく、登録クラスではないただの窓で足りる。
    fn host() -> HWND {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                300,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない")
    }

    fn style_of(hwnd: HWND) -> u32 {
        unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
    }

    fn has_tab_stop(hwnd: HWND) -> bool {
        style_of(hwnd) & WS_TABSTOP.0 != 0
    }

    fn build_on(host: HWND, class: PCWSTR) -> HWND {
        ControlBuilder::new(host, 96)
            .class(class)
            .rect(0, 0, 80, 24)
            .build()
            .expect("コントロールを作れない")
    }

    fn class_name(class: PCWSTR) -> String {
        unsafe { class.to_string() }.unwrap_or_default()
    }

    /// 呼び出し側が `WS_TABSTOP` を書かなくても、対話コントロールなら巡回に入る。
    /// #1665 / #1682 の欠落はどれも「書き忘れ」だったので、既定側を正解にして起こらなくする。
    #[test]
    fn interactive_classes_get_a_tab_stop_without_being_asked() {
        let host = host();

        for class in [
            w!("BUTTON"),
            w!("EDIT"),
            w!("COMBOBOX"),
            w!("LISTBOX"),
            WC_LISTVIEWW,
            WC_TREEVIEWW,
            UPDOWN_CLASS,
        ] {
            let hwnd = build_on(host, class);
            assert!(
                has_tab_stop(hwnd),
                "{} に WS_TABSTOP が付かない（Tab 巡回から外れる）",
                class_name(class)
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 表示専用のクラスには付けない。付けると Tab がラベルやプログレスバーで止まる。
    #[test]
    fn display_only_classes_stay_out_of_the_cycle() {
        let host = host();

        for class in [w!("STATIC"), w!("msctls_progress32")] {
            let hwnd = build_on(host, class);
            assert!(
                !has_tab_stop(hwnd),
                "{} に WS_TABSTOP が付いてしまう",
                class_name(class)
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// クラスアトムを渡されても、文字列として読みに行かない（読むと 0x0000xxxx を辿る）。
    #[test]
    fn a_class_atom_is_not_read_as_a_string() {
        // 実在の窓は作らない。判定関数だけを直接叩く。
        assert!(
            !ControlBuilder::takes_tab_stop(PCWSTR(0xC017 as *const u16)),
            "アトム値を文字列として読もうとしている"
        );
    }

    /// `.class()` を書かない既定は STATIC（ラベル）。既定で巡回に入られては困る。
    #[test]
    fn the_default_class_is_a_label_and_stays_out_of_the_cycle() {
        let host = host();
        let hwnd = ControlBuilder::new(host, 96)
            .text("ラベル")
            .rect(0, 0, 80, 24)
            .build()
            .expect("ラベルを作れない");

        assert!(!has_tab_stop(hwnd), "既定クラスに WS_TABSTOP が付いている");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 意図的な離脱。理由の値そのものは挙動を変えない（読み手のための区別）ので、
    /// どれを選んでも巡回から外れることを確かめる。
    #[test]
    fn no_tab_stop_removes_an_interactive_control_from_the_cycle() {
        let host = host();

        for reason in [
            NoTabStop::ReadOnlyList,
            NoTabStop::BuddySpinner,
            NoTabStop::ReadOnlyText,
        ] {
            let hwnd = ControlBuilder::new(host, 96)
                .class(w!("BUTTON"))
                .no_tab_stop(reason)
                .rect(0, 0, 80, 24)
                .build()
                .expect("コントロールを作れない");
            assert!(!has_tab_stop(hwnd), "{reason:?} で外れていない");
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 入れ物に載せた子へ、ダイアログ本体から `GetNextDlgTabItem` が届くか。
    ///
    /// 測るのは**スタイルビットではなく到達可能性**。#1681 の子は `WS_TABSTOP` を持っていた
    /// のに巡回へ入らなかったので、ビットを見るだけの検査では素通りする。
    fn child_of_container_is_reachable(declare: bool) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetNextDlgTabItem;

        let host = host();
        // 巡回の起点。入れ物より前に作る（Z オーダー＝巡回順）。
        let start = build_on(host, w!("EDIT"));

        let mut container = ControlBuilder::new(host, 96).rect(0, 0, 300, 200);
        if declare {
            container = container.hosts_controls();
        }
        let container = container.build().expect("入れ物を作れない");
        let child = build_on(container, w!("BUTTON"));

        let next =
            unsafe { GetNextDlgTabItem(host, Some(start), false) }.expect("巡回先を取れない");

        unsafe {
            let _ = DestroyWindow(host);
        }
        next == child
    }

    /// #1681 の再現。入れ物が名乗らないと、載せたコントロールは巡回から丸ごと落ちる。
    #[test]
    fn a_container_that_does_not_declare_itself_hides_its_children() {
        assert!(
            !child_of_container_is_reachable(false),
            "宣言なしで孫へ届いてしまう（この前提が崩れたら hosts_controls は不要になる）"
        );
    }

    /// `hosts_controls()` を書けば、入れ物の中のコントロールが巡回に入る。
    #[test]
    fn a_container_that_declares_itself_exposes_its_children() {
        assert!(
            child_of_container_is_reachable(true),
            "hosts_controls() を付けても孫へ届かない"
        );
    }

    /// 自動付与は `.style()` で渡したビットを消さない。
    #[test]
    fn the_style_passed_by_the_caller_survives() {
        use windows::Win32::UI::WindowsAndMessaging::BS_AUTORADIOBUTTON;

        let host = host();
        let hwnd = ControlBuilder::new(host, 96)
            .class(w!("BUTTON"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32))
            .rect(0, 0, 80, 24)
            .build()
            .expect("ラジオを作れない");

        let style = style_of(hwnd);
        assert_ne!(
            style & BS_AUTORADIOBUTTON as u32,
            0,
            "BS_AUTORADIOBUTTON が落ちた"
        );
        assert_ne!(style & WS_TABSTOP.0, 0, "WS_TABSTOP が付かない");
        assert_ne!(style & WS_GROUP.0, 0, "WS_GROUP が付かない");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    fn has_group(hwnd: HWND) -> bool {
        style_of(hwnd) & WS_GROUP.0 != 0
    }

    /// 呼び出し側が何も書かなければ群は閉じる。#1697 の欠落はどれも**閉じ忘れ**だったので、
    /// 既定側を正解にして起こらなくする（表示専用のクラスも群の一員になるので同じ扱い）。
    #[test]
    fn every_control_closes_its_group_without_being_asked() {
        let host = host();

        for class in [w!("BUTTON"), w!("EDIT"), w!("COMBOBOX"), w!("STATIC")] {
            let hwnd = build_on(host, class);
            assert!(
                has_group(hwnd),
                "{} に WS_GROUP が付かない（前の群がここまで伸びる）",
                class_name(class)
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 群を続ける宣言。ラジオは Tab からも外れ、ボタン帯は Tab に残る——**同じ 1 つの宣言から
    /// 両方が決まる**ので、ラジオ群の 2 番目以降で `no_tab_stop` を書き忘れる形が無い。
    #[test]
    fn a_group_member_continues_the_previous_group() {
        let host = host();

        for (reason, keeps_tab) in [(GroupMember::Radio, false), (GroupMember::Button, true)] {
            let hwnd = ControlBuilder::new(host, 96)
                .class(w!("BUTTON"))
                .group_member(reason)
                .rect(0, 0, 80, 24)
                .build()
                .expect("コントロールを作れない");
            assert!(!has_group(hwnd), "{reason:?} で群が閉じている");
            assert_eq!(
                has_tab_stop(hwnd),
                keeps_tab,
                "{reason:?} の Tab 巡回への入り方が違う"
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 矢印キーの行き先を実物の `HWND` で測る。スタイルビットを見るだけでは、群がどこまで
    /// 伸びているかは分からない（#1697 の実測では OK 側だけに `WS_GROUP` を付けても
    /// 群は閉じなかった）。
    #[test]
    fn the_arrow_key_cycle_stays_inside_the_group() {
        use windows::Win32::UI::WindowsAndMessaging::GetNextDlgGroupItem;

        let host = host();
        let next = |from: HWND| {
            unsafe { GetNextDlgGroupItem(host, Some(from), false) }.expect("群内の移動先を取れない")
        };

        // ラジオ 3 個の群と、その後ろに続く独立したチェックボックス。
        let first = build_on(host, w!("BUTTON"));
        let second = ControlBuilder::new(host, 96)
            .class(w!("BUTTON"))
            .group_member(GroupMember::Radio)
            .rect(0, 0, 80, 24)
            .build()
            .expect("ラジオを作れない");
        let third = ControlBuilder::new(host, 96)
            .class(w!("BUTTON"))
            .group_member(GroupMember::Radio)
            .rect(0, 0, 80, 24)
            .build()
            .expect("ラジオを作れない");
        let outside = build_on(host, w!("BUTTON"));

        assert_eq!(next(first), second, "群の中を進まない");
        assert_eq!(next(third), first, "群の末尾から先頭へ折り返さない");
        assert_eq!(next(outside), outside, "群を閉じたコントロールから外れる");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }
}
