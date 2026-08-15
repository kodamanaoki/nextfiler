use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

use crate::domain::config::AppConfig;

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

    /// DPI 変更時にパネル内コントロールを再配置する。
    fn reposition(&self, _dpi: u32) {}

    /// DPI 変更で作り直したフォントを自パネルのコントロールへ適用する。
    fn apply_font(&self, _font: HFONT) {}

    /// WM_COMMAND を処理したら `true` を返す（未処理なら `false`）。
    /// ボタン等を持つパネル（登録フォルダー・ビューアー）でのみオーバーライドする。
    fn on_command(&self, _window: HWND, _id: i32) -> bool {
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
/// ツリー上の親ノード（「一般」「外観」「クラウド」）に対応する、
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
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetDlgItem, GetNextDlgGroupItem, GetNextDlgTabItem,
        WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use crate::presentation::dialogs::control_builder::ControlBuilder;
    use crate::presentation::dialogs::settings_dialog::layout::ID_PANEL_BASE;

    /// ダイアログ本体・巡回の起点・カテゴリパネルの入れ物を建てた検証用の窓。
    ///
    /// 本体が登録クラスでないのは実物と同じで、`IsDialogMessageW` が見るのはクラスではなく
    /// 子のスタイルなのでこれで足りる。
    pub struct PanelHost {
        host: HWND,
        start: HWND,
        container: HWND,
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

            Self {
                host,
                start,
                container,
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

        /// 入れ物に載っているコントロールを id で引く。
        pub fn control(&self, id: i32) -> HWND {
            unsafe { GetDlgItem(Some(self.container), id) }
                .unwrap_or_else(|_| panic!("id={id} のコントロールが入れ物に無い"))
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

        /// `IsDialogMessageW` が Tab の行き先を決めるのに使うのと同じ関数。
        pub fn next_tab_item(&self, from: HWND) -> HWND {
            unsafe { GetNextDlgTabItem(self.host, Some(from), false) }.expect("巡回先を取れない")
        }

        /// `IsDialogMessageW` が矢印キーの行き先を決めるのに使うのと同じ関数。
        pub fn next_group_item(&self, from: HWND) -> HWND {
            unsafe { GetNextDlgGroupItem(self.host, Some(from), false) }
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
