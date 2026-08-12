use crate::application::job_manager::JobId;
use crate::application::preview::{PreviewTarget, TextEncoding};
use crate::presentation::windows::window_state::FocusedPane;

pub struct LayoutState {
    pub pane_splitter_pos: f32,
    pub is_dragging_pane_splitter: bool,
    pub tree_splitter_pos: f32,
    pub is_dragging_tree_splitter: bool,
    pub show_tree_view: bool,
    pub last_focused_pane: FocusedPane,
    /// ヘッダー帯へ Mica を延長できているか（#822）。`apply_window_frame_attributes` が
    /// システムバックドロップの受理可否から決め、親 WM_PAINT の帯スキップと子 renderer の
    /// グラス描画切替に使う。非対応 OS では false のまま＝従来の不透明帯。
    pub header_mica_active: bool,
    /// プレビューペイン（#795）の表示状態。既定 OFF。`IDM_VIEW_PREVIEW` でトグルする。
    /// 非永続（#796 で幅/ON-OFF を WindowConfig へ永続化する器へ移す）。
    pub preview_visible: bool,
    /// プレビューペインの幅（96 DPI 論理ピクセル）。レイアウト時に DPI スケールして使う。
    pub preview_width_px: i32,
    /// プレビューペイン左端 splitter をドラッグ中か（#796）。ツリー/ペイン splitter と同型。
    pub is_dragging_preview_splitter: bool,
    /// プレビュー要求の世代（#795）。選択変更のたびに増やし、遅延到着した結果を破棄する。
    pub preview_generation: PreviewTarget,
    /// 現在投入中のプレビュー生成ジョブ（#795）。選択変更時に `request_cancel` するために保持する。
    pub preview_in_flight: Option<JobId>,
    /// いま表示しているテキストプレビューの生バイト列と切り詰めフラグ（#1361）。
    ///
    /// 文字コードを指定し直したときに**ファイルを読み直さずに**復号し直すために持つ。
    /// テキスト以外を表示している / 何も表示していないあいだは `None` で、これが
    /// 「文字コードを指定できる状態か」の判定そのものになる。
    pub preview_text_source: Option<PreviewTextSource>,
    /// 利用者が手で指定した文字コード（#1361）。`None` は自動判別。
    ///
    /// **表示対象が変わるたびに解除する**（`PreviewController::show_file`）。指定は
    /// 「いま化けているこのファイルを読み直す」ための救済であって、以後のすべてのファイルへ
    /// 効かせる設定ではない（Issue #1361 の「表示中のみ有効・永続化しない」）。
    pub preview_encoding_override: Option<TextEncoding>,
    /// 直前にプレビューへ出した対象（#1569）。`PreviewController::update_for_selection` が
    /// 「同じものを出し直さない」判定に使う。
    pub preview_shown: Option<PreviewShown>,
}

/// プレビューへ出している対象の同一性（#1569）。
///
/// **どの一覧を見ているか（`folder_url`）を必ず併せて持つ。** 項目の `path` は FS によって
/// 接続情報を含まない（SFTP/FTP はリモート絶対パスそのもの）ので、パス・サイズ・更新日時だけを
/// 鍵にすると**別ホストの同名同サイズのファイル**が同一と判定され、前の接続先の内容が残る
/// （対象／FS／パス形は一組で決める。#1545 と同じ型）。
///
/// **持つのは描画に効く値だけ**にしてある。プレビューの追随は `ILVN_COMMAND_TARGET_CHANGED`
/// のほかにフォルダー移動の確定点（`DirectoryListingController`）からも走るため、同じものを
/// 出し直さない判定がここに要る。判定を「選択が変わったか」ではなく「**出すものが変わったか**」
/// で行うので、再列挙（F5 / ファイル監視）でプレビューが作り直されて「読み込み中」が挟まったり、
/// 文字コードの手動指定（#1361）が解除されたりしない。
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PreviewShown {
    /// 2 件以上の選択 → ダイジェスト。描画に効くのは件数と合計サイズだけ。
    Multi { count: usize, total_size: u64 },
    /// 単一ファイル → 内容＋詳細。中身が変われば出し直せるよう、サイズ・更新日時・属性まで含む
    /// （詳細ストリップに出る値でもある）。
    File {
        folder_url: String,
        path: std::path::PathBuf,
        name: String,
        size: u64,
        modified: Option<std::time::SystemTime>,
        attributes: u32,
    },
    /// フォーカス中のフォルダー → フォルダー情報（名前＋種類＋更新日時）。
    Folder {
        folder_url: String,
        path: std::path::PathBuf,
        name: String,
        modified: Option<std::time::SystemTime>,
    },
    /// 対象なし → 現在フォルダーの情報（名前＋種類＋項目数）。
    ///
    /// `VirtualPath` は `PartialEq` を持たない（かつ `PathBuf` 比較はドライブルートで取り違える
    /// #958）ので、同一性は正規化 URL で持つ。
    CurrentFolder { url: String, item_count: usize },
}

/// 再デコード用に保持するテキストプレビューの素材（#1361）。
#[derive(Clone)]
pub struct PreviewTextSource {
    /// 読み取った先頭プレフィックス（高々 `TEXT_PREVIEW_LIMIT_BYTES`）。
    pub raw: std::sync::Arc<[u8]>,
    /// 上限で切り詰めたか。復号の終端処理と「…（以下省略）」の表示に効く。
    pub truncated: bool,
    /// いま実際に使っているエンコーディング（自動判別の結果、または手動指定の値）。
    pub encoding: TextEncoding,
    /// 自動判別が出した結論。手動指定中でも「自動に戻すと何になるか」を示せるように残す。
    pub detected: TextEncoding,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            pane_splitter_pos: 0.5,
            is_dragging_pane_splitter: false,
            tree_splitter_pos: 0.2,
            is_dragging_tree_splitter: false,
            show_tree_view: false,
            last_focused_pane: FocusedPane::ListView,
            header_mica_active: false,
            preview_visible: false,
            // 96 DPI 論理ピクセルでの既定幅（Explorer のプレビュー相当）。
            preview_width_px: 320,
            is_dragging_preview_splitter: false,
            preview_generation: PreviewTarget(0),
            preview_in_flight: None,
            preview_text_source: None,
            preview_encoding_override: None,
            preview_shown: None,
        }
    }
}
