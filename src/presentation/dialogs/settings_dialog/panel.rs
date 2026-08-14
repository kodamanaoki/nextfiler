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
