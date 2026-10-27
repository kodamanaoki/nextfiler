use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::domain::config::AppConfig;

/// パネルがダイアログ本体へ「このカテゴリ（`wParam` = [`CATEGORIES`](super::category::CATEGORIES)
/// の index）を開いてほしい」と頼むメッセージ（#2809）。
///
/// 「設定一覧」が読み取り専用のキーから専用パネルへ飛ぶのに使う。パネルはダイアログのツリーや
/// 他パネルを持たないので、選択の切り替えはダイアログ本体が受けて行う。`on_command` の最中に
/// 切り替えるとパネル自身の表示を畳むことになるため、**送らず投函する**（`PostMessageW`）。
pub const WM_SETTINGS_OPEN_CATEGORY: u32 = WM_APP + 1;

/// 設定ダイアログの 1 カテゴリ（右ペインのパネル）を表す共通インターフェース。
///
/// 各パネルは自身のコントロール HWND を内部に保持し、値の読み書き・再配置・
/// フォント適用・コマンド処理を自己完結で行う。`settings_dialog.rs` は
/// `Vec<Box<dyn SettingsPanel>>` を保持し、OK 押下・DPI 変更・コマンドを
/// すべてこの trait 越しにイテレートするだけでよい（個々の HWND を平坦に
/// 抱えたり、パネルごとに手続き的な read/write を書き並べる必要がない）。
pub trait SettingsPanel {
    /// コンテナパネルの HWND。ツリー選択時の show/hide 切替に使う。
    fn container(&self) -> HWND;

    /// OK 押下時にコントロールの値を `config` へ書き出す（DPAPI 保存を含む）。
    /// 値を持たない親/グルーピングパネルは何もしない。
    ///
    /// **他パネルと同じ config セクションを触る場合は clone-modify-write する。**
    /// 例: `let mut gd = config.google_drive.clone().unwrap_or_default(); gd.client_id = …;`。
    /// セクションごと差し替える（`config.google_drive = Some(GoogleDriveConfig { … })`）と、
    /// 同じセクションの別フィールドを書く他パネル（Google Drive の `client_id` とクラウド全般の
    /// `enabled`、テーマの `mode` とフォントの `font_family`）の結果を潰し、**どちらが勝つかが
    /// 走査順＝[`CATEGORIES`](super::category::CATEGORIES) の並び順に依存する**。この規約がある
    /// おかげでカテゴリの並べ替えが保存結果を変えない。
    fn write_to_config(&self, _config: &mut AppConfig) {}

    /// OK の保存より前に、まだ確定していない入力を確定する（#2809）。受け付けられない入力が
    /// あれば理由をパネルに出して `false` を返し、ダイアログ本体は**保存せず閉じずに**その
    /// パネルへ移る。
    ///
    /// [`write_to_config`](Self::write_to_config) は失敗を返せないので、そこで弾くと理由は
    /// ログにしか残らず、利用者には保存されたように見えたまま入力が消える。既定は何もしない。
    fn commit_pending(&self) -> bool {
        true
    }

    /// DPI 変更時にパネル内コントロールを再配置する。
    fn reposition(&self, _dpi: u32) {}

    /// DPI 変更で作り直したフォントを自パネルのコントロールへ適用する。
    fn apply_font(&self, _font: HFONT) {}

    /// WM_COMMAND を処理したら `true` を返す（未処理なら `false`）。
    /// ボタン等を持つパネル（登録フォルダー・ビューアー）でのみオーバーライドする。
    ///
    /// `code` は通知コード（`wParam` の HIWORD）。パネル内の `WM_COMMAND` は
    /// [`forwards_commands`](Self::forwards_commands) のサブクラスが `wparam` ごと本体へ
    /// 転送するため、ここまで元の通知コードが届く。**一覧・コンボ・入力欄の id を拾う腕は
    /// 必ずこれで絞ること**——絞らないと `LBN_SETFOCUS` / `LBN_KILLFOCUS` のような、
    /// 選択変更以外の理由で飛ぶ通知でも同じ腕が走る（#1946）。
    ///
    /// **絞るのは腕の中身であって腕そのものではない。** 通知コードが合わないときに
    /// `false`（未処理）を返すと、その id が後続パネルの `on_command` へ流れてしまい、
    /// パネル間で id が重なったときに別パネルを誤って起こす。id が自分のものなら
    /// `true` を返し、副作用の側を `code` で門番する。
    fn on_command(&self, _window: HWND, _id: i32, _code: u32) -> bool {
        false
    }

    /// パネル内の ListView から転送された `LVN_ITEMCHANGED` を処理したら `true`（#1409）。
    ///
    /// 転送するのはこの 1 通知だけ（[`forwards_commands`](Self::forwards_commands) のサブクラスが
    /// 本体へ送り、そのうえでコンテナの既定処理にも渡す）。`WM_NOTIFY` を丸ごと横取りすると、
    /// 戻り値に意味のある通知（ヘッダーの `NM_CUSTOMDRAW` など）が既定処理へ届かなくなる。
    /// `id` は通知元コントロールの id。
    fn on_list_item_changed(&self, _window: HWND, _id: i32) -> bool {
        false
    }

    /// このパネルのコンテナをサブクラス化し、パネル内の `WM_COMMAND` をダイアログ本体へ
    /// 転送する必要があるか。
    ///
    /// 子ボタンの `WM_COMMAND` はコンテナ止まりで、転送しないと
    /// [`on_command`](Self::on_command) まで届かない（＝ボタンを押しても無反応）。
    /// **[`on_command`](Self::on_command) をオーバーライドするパネルは必ずこれも `true` に
    /// する。** 両者を同じ `impl` ブロックへ並べるのは、転送対象を `settings_dialog.rs` 側の
    /// index リストで持つと、パネルを足すたびに離れた 2 か所を直す必要があり、片方を忘れると
    /// 「ボタンはあるが押しても何も起きない」形で静かに壊れるため。
    ///
    /// 既定が `false` なのは、`EDIT` の `EN_CHANGE` などボタン以外の通知まで本体へ流すと、
    /// パネル間で id が重なったときに別パネルの `on_command` を誤って起こしうるから。
    fn forwards_commands(&self) -> bool {
        false
    }
}

/// コントロールを持たない親/グルーピング用の空パネル。
///
/// ツリー上のグループ（「全般」「表示」「ネットワーク」など、ルート直下のノード）に対応する、
/// show/hide の受け皿となるだけのコンテナ。
pub struct EmptyPanel {
    container: HWND,
}

impl EmptyPanel {
    pub fn new(container: HWND) -> Self {
        Self { container }
    }
}

impl SettingsPanel for EmptyPanel {
    fn container(&self) -> HWND {
        self.container
    }
}

#[cfg(test)]
pub mod test_support {
    //! パネルのキーボード到達性を**実物の HWND** で測るための足場（#1681）。
    //!
    //! 入れ物は production と同じ [`DialogState::create_panel_container`] で作る。テスト側で
    //! `ControlBuilder` を組み直すと、そこだけ正しく作られてしまい「実装から
    //! `hosts_controls()` を落としても緑」になる（#1667 で踏んだ、門番をモックが肩代わりする形）。

    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::HFONT;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetDlgItem, GetNextDlgGroupItem, GetNextDlgTabItem,
        WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use crate::presentation::constants::id;
    use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
    use crate::presentation::dialogs::dialog_helper::DialogHelper;
    use crate::presentation::dialogs::settings_dialog::layout::ID_PANEL_BASE;

    /// ダイアログ本体・巡回の起点・カテゴリパネルの入れ物・ボタン帯を建てた検証用の窓。
    ///
    /// 本体が登録クラスでないのは実物と同じで、`IsDialogMessageW` が見るのはクラスではなく
    /// 子のスタイルなのでこれで足りる。
    ///
    /// ボタン帯まで建てるのは、**パネルの外側が矢印キーの行き先になりうる**から（#1697）。
    /// 入れ物の中だけを建てると、群がコンテナを越えて伸びていても「行き先が無い」ので
    /// 気付けない。実物と同じ `create_ok_cancel_buttons` を呼ぶ。
    pub struct PanelHost {
        host: HWND,
        start: HWND,
        container: HWND,
        ok: HWND,
        cancel: HWND,
    }

    impl PanelHost {
        /// 表示中のカテゴリ相当。
        pub fn visible() -> Self {
            Self::build(true)
        }

        /// 選択されていないカテゴリ相当（入れ物が不可視）。
        pub fn hidden() -> Self {
            Self::build(false)
        }

        fn build(visible: bool) -> Self {
            let host = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR::null(),
                    WS_POPUP | WS_CLIPCHILDREN,
                    0,
                    0,
                    600,
                    500,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("検証用ウィンドウを作れない");

            // 巡回の起点。入れ物より前に作る（Z オーダーが巡回順）。実物ではカテゴリツリーが
            // この位置に来る。
            let start = ControlBuilder::new(host, 96)
                .class(w!("EDIT"))
                .rect(0, 0, 80, 24)
                .build()
                .expect("起点のコントロールを作れない");

            let container = super::super::DialogState::create_panel_container(
                host,
                96,
                ID_PANEL_BASE,
                (100, 0, 480, 460),
                visible,
            )
            .expect("パネルの入れ物を作れない");

            // 実物と同じ順序（ツリー → パネルの入れ物 → ボタン帯）で建てる。Z オーダーが
            // 巡回順なので、ボタン帯を先に作ると測る形が実物と変わる。
            DialogHelper::create_ok_cancel_buttons(host, 0, 470, 120, 470, HFONT::default(), 96)
                .expect("OK / キャンセルを作れない");
            let button = |ctrl_id: i32| {
                unsafe { GetDlgItem(Some(host), ctrl_id) }.expect("ボタンが見つからない")
            };

            Self {
                host,
                start,
                container,
                ok: button(id::ID_OK),
                cancel: button(id::ID_CANCEL),
            }
        }

        /// パネル生成関数へ渡す親。
        pub fn container(&self) -> HWND {
            self.container
        }

        /// 巡回の起点（実物のカテゴリツリーに相当）。
        pub fn start(&self) -> HWND {
            self.start
        }

        /// ボタン帯。パネルの群がここまで伸びていないかを測るのに使う。
        pub fn ok(&self) -> HWND {
            self.ok
        }

        pub fn cancel(&self) -> HWND {
            self.cancel
        }

        /// 入れ物に載っているコントロールを id で引く。
        pub fn control(&self, id: i32) -> HWND {
            unsafe { GetDlgItem(Some(self.container), id) }
                .unwrap_or_else(|_| panic!("id={id} のコントロールが入れ物に無い"))
        }

        /// 入れ物に載っているコントロールを作られた順（＝ Z オーダー＝巡回順）に並べる。
        pub fn controls(&self) -> Vec<HWND> {
            use windows::Win32::UI::WindowsAndMessaging::{GW_CHILD, GW_HWNDNEXT, GetWindow};

            let mut out = Vec::new();
            let mut cur = unsafe { GetWindow(self.container, GW_CHILD) };
            while let Ok(hwnd) = cur {
                out.push(hwnd);
                cur = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
            }
            out
        }

        /// そのウィンドウが入れ物の中にあるか（矢印キーの行き先がパネルの外へ出ていないか）。
        pub fn is_inside_panel(&self, hwnd: HWND) -> bool {
            use windows::Win32::UI::WindowsAndMessaging::GetParent;

            unsafe { GetParent(hwnd) }.is_ok_and(|parent| parent == self.container)
        }

        /// 入れ物へコントロールを 1 つ足す（パネルを作らずに到達性だけ測るとき用）。
        pub fn add_control(&self, class: PCWSTR, id: i32) -> HWND {
            ControlBuilder::new(self.container, 96)
                .class(class)
                .rect(0, 0, 80, 24)
                .id(id)
                .build()
                .expect("コントロールを作れない")
        }

        /// 直前のコントロールと同じ群に属するものを足す（ラジオ群の 2 番目以降）。
        pub fn add_group_member(&self, class: PCWSTR, id: i32) -> HWND {
            ControlBuilder::new(self.container, 96)
                .class(class)
                .group_member(GroupMember::Radio)
                .rect(0, 0, 80, 24)
                .id(id)
                .build()
                .expect("コントロールを作れない")
        }

        /// `IsDialogMessageW` が Tab の行き先を決めるのに使うのと同じ関数。
        pub fn next_tab_item(&self, from: HWND) -> HWND {
            unsafe { GetNextDlgTabItem(self.host, Some(from), false) }.expect("巡回先を取れない")
        }

        /// `IsDialogMessageW` が矢印キー（→ / ↓）の行き先を決めるのに使うのと同じ関数。
        pub fn next_group_item(&self, from: HWND) -> HWND {
            unsafe { GetNextDlgGroupItem(self.host, Some(from), false) }
                .expect("群内の移動先を取れない")
        }

        /// 同じく ← / ↑ の行き先。**両方向を測る**——群の境界は片側だけ壊れうる
        /// （先頭の閉じ忘れは上方向にだけ現れ、走査が子リストの端を回り込む。#1681）。
        pub fn previous_group_item(&self, from: HWND) -> HWND {
            unsafe { GetNextDlgGroupItem(self.host, Some(from), true) }
                .expect("群内の移動先を取れない")
        }
    }

    impl Drop for PanelHost {
        fn drop(&mut self) {
            // 子ごと破棄する。assert で落ちても窓が残らないように Drop に置く。
            unsafe {
                let _ = DestroyWindow(self.host);
            }
        }
    }
}
