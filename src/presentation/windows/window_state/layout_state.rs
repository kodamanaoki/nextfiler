use crate::application::job_manager::JobId;
use crate::application::preview::{PreviewTarget, TextEncoding};
use crate::presentation::windows::window_state::FocusedPane;

pub struct LayoutState {
    /// 2 ペインの分割比（コンテンツ幅に対する比率）。`window.splitter_pos` へ永続化する。
    pub pane_splitter_pos: f32,
    pub is_dragging_pane_splitter: bool,
    /// ツリービューの幅（作業幅に対する比率）。`window.tree_splitter_pos` へ永続化する（#1420）。
    pub tree_splitter_pos: f32,
    pub is_dragging_tree_splitter: bool,
    pub show_tree_view: bool,
    /// ツールバー（コマンドバー #677）の表示状態（#1505）。既定 ON。`IDM_VIEW_TOOLBAR` で
    /// トグルし、`window.show_toolbar` へ永続化する。
    ///
    /// **アドレスバー行は畳まない。** 隠すのはヘッダー帯の下段（コマンドバー行）だけで、
    /// 帯の高さは `layout::header_band_height(dpi, show_toolbar, show_folder_bar)` が一手に決める。
    pub show_toolbar: bool,
    /// フォルダーバー（登録フォルダー常設バー #1431）の表示状態。既定 OFF。`IDM_VIEW_FOLDER_BAR`
    /// でトグルし、`window.show_folder_bar` へ永続化する。帯の高さは
    /// `layout::header_band_height(dpi, show_toolbar, show_folder_bar)` が決める。
    pub show_folder_bar: bool,
    /// ステータスバーの表示状態（#1505）。既定 ON。`IDM_VIEW_STATUS_BAR` でトグルし、
    /// `window.show_status_bar` へ永続化する。
    ///
    /// クラウド接続アイコン（#680）はステータスバーのオーナードローパートなので一緒に隠れる。
    /// インクリメンタルサーチの打鍵中クエリ（`status-search`）もここにしか出ないため、
    /// 隠すあいだは見えない（仕様。`docs/dev/specs/ui/status_bar.md`）。
    pub show_status_bar: bool,
    pub last_focused_pane: FocusedPane,
    /// ヘッダー帯へ Mica を延長できているか（#822）。`apply_window_frame_attributes` が
    /// システムバックドロップの受理可否から決め、親 WM_PAINT の帯クリアと子 renderer の
    /// グラス描画切替に使う。非対応 OS では false のまま＝従来の不透明帯。
    pub header_mica_active: bool,
    /// ペインの一覧面（タブ帯の下、ツリー・プレビューを除く）全体の矩形。メインウィンドウの
    /// クライアント座標で、`MainWindowLayout::layout` が配置のたびに書く。
    ///
    /// タブを一覧の右端へ運んで 2 ペイン化する（#1497）ときの落とし先の判定と目印の範囲に使う。
    /// 配置と同じ数から引かないと、目印と実際に現れるペインの一覧がずれる。
    pub pane_content_rect: windows::Win32::Foundation::RECT,
    /// プレビューペイン（#795）の表示状態。既定 OFF。`IDM_VIEW_PREVIEW` でトグルする。
    /// 非永続（#796 で幅/ON-OFF を WindowConfig へ永続化する器へ移す）。
    pub preview_visible: bool,
    /// プレビューペインの幅（96 DPI 論理ピクセル）。レイアウト時に DPI スケールして使う。
    pub preview_width_px: i32,
    /// サイドペインが映しているタブ（#1507）。表示/非表示（`preview_visible`）とは独立で、
    /// 閉じても保つ。永続化は `WindowConfig::side_pane_tab`。
    pub side_pane_tab: crate::domain::config::SidePaneTab,
    /// サイドペインを主窓から切り離したフローティングの別窓で出すか（#1443）。表示/非表示
    /// （`preview_visible`）とは独立で、閉じても保つ——次に `F3` で開くと同じ器で開く。
    /// 別窓は `ui_components.preview_window`、出ているのは `preview_visible` かつこれが真のとき。
    pub preview_floating: bool,
    /// 別窓を常に最前面（`WS_EX_TOPMOST`）にするか（#1443）。既定 ON。
    pub preview_window_topmost: bool,
    /// 別窓の最後の位置（スクリーン座標・物理ピクセルの窓矩形, #1443）。閉じるたびに控え、
    /// 次に開くとき・config へ保存するときに使う。`None` は主窓の中央へ既定の大きさで開く。
    pub preview_window_bounds: Option<windows::Win32::Foundation::RECT>,
    /// 別窓のキャプションに出す対象名（#1443）。右ドックの間も更新し続け、別窓を開いた
    /// ときにそのまま載せる（器を替えても内容は作り直さないので、ここで覚えておかないと
    /// 次に選択が動くまでキャプションが空になる）。
    pub preview_window_title: String,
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
    /// 詳細タブ（#1507）のメタデータ読み取りの世代。投入・取り消しのたびに進め、遅延到着した結果を
    /// 破棄する。プレビューの世代（`preview_generation`）とは独立（詳細タブはプレビューを作らない）。
    pub info_generation: PreviewTarget,
    /// 現在投入中のメタデータ読み取りジョブ（#1507）。取り消すために保持する。
    pub info_in_flight: Option<JobId>,
    /// 投入済み（結果待ち）の対象。完了結果にキーを結び付けるのと、同じ対象を再投入しないために使う。
    pub info_pending: Option<InfoKey>,
    /// 読み取り済みのメタデータ。`ItemMetadata` が空でも「読み終えた」を表す（空を持たないと
    /// 値の無い項目は描き直しのたびに再投入される）。
    pub info_metadata: Option<(InfoKey, crate::domain::item_metadata::ItemMetadata)>,
    /// 詳細タブとして直近にホストへ渡した内容（#1507）。ホストの窓は描画の外から読めないので、
    /// 「何を渡したか」の観測点を兼ねる（タグの付け外しが詳細へ届いたかをテストで読む）。
    /// 詳細タブを離れたら `None`。
    pub info_view: Option<crate::presentation::components::preview_host::InfoView>,
    /// 詳細タブが直近に組んだものの同一性（#1507）。`show_info` は同じ同一性なら何もしない——
    /// 2 件以上マーク中にカーソルを動かすたびに、全マーク行の走査とタグ照合を回さないため。
    /// 組み直したい経路（タグの付け外し・メタデータの到着・ロケールとテーマの変更・タブの切替・
    /// ペインを閉じる）は `None` に落としてから呼ぶ。
    pub info_shown: Option<InfoShown>,
    /// プレビュー送り（#1408）・スライドショー（#2015）が着地した行の実体パス（#2430）。
    ///
    /// 2 件以上マークしているとプレビューはダイジェストを出すが、送りはマークを残したまま
    /// カーソルだけを動かすので、そのままでは「送ったのに変わらない」。カーソルがこの行に
    /// 居るあいだはダイジェストより送り先を優先する。送りの後に遅れて届く
    /// `ILVN_COMMAND_TARGET_CHANGED`（次の `WM_PAINT` の出口で飛ぶ）でも消えないよう、
    /// 1 回限りの引数ではなく状態として持つ。カーソルが別の行へ動いたら
    /// `PreviewController::update_for_selection` が落とす。
    ///
    /// **送り元のビュー（タブの `view_id`）も一緒に持つ。** 印はウィンドウ共通なので、パスだけだと
    /// 同じフォルダーを開いた逆ペイン・別タブへフォーカスを移したとき、送っていない側の
    /// ダイジェストまで消える。
    pub preview_advanced_to: Option<(
        crate::application::roles_updater::ViewId,
        std::path::PathBuf,
    )>,
    /// いま映しているファイルの生成要求（#2002）。「本文をすべて読み込む」で**同じ要求を
    /// 全文の上限で投げ直す**ために持つ。
    ///
    /// 選択から組み直さないのは、全文を読み込むまでの間に一覧の選択が動いていても
    /// 「いま映しているファイル」を読むためである（プレビューは選択と非同期に更新される）。
    /// テキスト以外を映しているあいだも持つ（種別で分けても使い道が無く、判定が 1 つ増える）。
    pub preview_request: Option<crate::application::preview::PreviewRequest>,
    /// 除外パターン（#1471）に当たって**投げずに預けた**生成要求。
    ///
    /// 「読み込む」（`IDM_PREVIEW_LOAD_EXCLUDED`）が同じ要求をそのまま投げるために持つ。
    /// 選択から組み直さない理由は [`preview_request`](Self::preview_request) と同じ。
    /// 表示対象が変われば `forget_text_source` が一緒に捨てる。
    pub preview_deferred: Option<crate::application::preview::PreviewRequest>,
    /// プレビューの自動読み込みの除外（#1471）。起動時と設定変更時に組み直す。
    pub preview_exclusion: crate::application::preview_exclusion::PreviewExclusion,
    /// 「隣のフォルダーへ続ける」（#1408）で親フォルダーを列挙している最中の控え。
    ///
    /// 越境は 2 段の非同期になる: 親を列挙する（ここで待つ）→ 隣のフォルダーを選んでナビゲート
    /// する（着地は [`crate::presentation::windows::window_state::AdvanceLanding`] がタブ側で
    /// 持つ）。待っている間にタブやペインを切り替えられるので、`job_id` だけでなく**どのタブの
    /// 送りだったか**（`view_id`）も控えて、届いた結果を受理してよいか決める（#825 の
    /// `BreadcrumbFlyoutPending` と同じ理由）。
    pub preview_advance: Option<PendingAdvance>,
    /// 走行中のスライドショー（#2015）。`None` が停止。
    pub slideshow: Option<super::SlideshowRun>,
    /// これまでに始めたスライドショーの数。次の走行の識別子（`SlideshowRunId`）の元。
    pub slideshow_runs: u64,
    /// 全文読み込み（#2002）の結果が届いたら適用し直す文字コード指定。
    ///
    /// `handle_preview_ready` は届いた結果で [`Self::preview_encoding_override`] を無条件に
    /// 捨てる（新しいファイルの表示に前のファイルの指定を引きずらないため）。全文読み込みは
    /// **同じファイルの読み直し**なので、そのまま通すと Shift_JIS を選んだ直後に全文を読んだ
    /// だけで自動判別へ戻ってしまう。ここに預けて、届いた側で戻す。
    pub preview_pending_encoding: Option<TextEncoding>,
}

/// 「隣のフォルダーへ続ける」（#1408）で親フォルダーの列挙を待っている要求。
///
/// 起点のフォルダー名を持つのは、親の一覧の**どこから**次/前を探すかがそれで決まるため。
/// 親のパスではなく名前なのは、探すのが親の一覧の中の位置だから（同じ理由で `..` は見ない）。
pub struct PendingAdvance {
    /// 投入した親フォルダーの列挙ジョブ。届いた完了がこれと違えば、より新しい要求が
    /// 待っているので捨てる。
    pub job_id: JobId,
    /// 送りを起こしたタブ。列挙を待つ間にタブ／ペインを切り替えられるので、着いたときに
    /// **別のタブを動かしてしまわない**ための照合キー（#825 と同じ）。
    pub view_id: crate::application::roles_updater::ViewId,
    /// どちら向きの送りだったか。隣を選ぶ向きと、着いた先での着地点の両方を決める。
    pub dir: super::AdvanceDirection,
    /// 誰が起こした送りか（#2015）。スライドショーの tick が起こした越境は、スライドショーを
    /// 止めた時点で**まだ待っている列挙ごと**捨てる（[`SlideshowController::stop`]）。捨てないと、
    /// 親の列挙中に利用者が止めたのに、届いた結果が「停止しました」の後で隣のフォルダーへ連れて
    /// 行く。利用者が手で起こした越境はスライドショーの停止と無関係なので残す。
    ///
    /// [`SlideshowController::stop`]: super::SlideshowController::stop
    pub origin: super::AdvanceOrigin,
    /// 列挙を投げた親フォルダー。**照合キーであり、行き先を組む基点でもある。**
    ///
    /// `view_id` はタブごとに 1 度採番されるだけで**移動しても変わらない**ので、「同じタブか」
    /// までしか言えない。待っている間に同じタブで別の場所へ移られると、`view_id` だけの照合は
    /// 通ってしまい、**古い親の一覧から選んだ隣**へタブが飛ぶ。着いたときの現在地の親がこれと
    /// 一致することまで見る。
    ///
    /// 行き先を組むときも現在地から親を取り直さずこれを使う。取り直すと、上と同じズレが
    /// 「新しい親のセグメント鎖に古い隣の id を継ぐ」形（ID ベースのクラウド）で出る。
    pub parent: crate::domain::virtual_path::VirtualPath,
    /// 送りを起こした時点で居たフォルダーの名前。親の一覧でこの行を見つけ、その次/前の
    /// フォルダーを選ぶ。
    pub from_folder_name: String,
    /// 送りを起こした時点でプレビューが映していたものの世代（[`PreviewTarget`]）。
    ///
    /// **場所の照合だけでは足りない。** 同じフォルダーに居たまま利用者が別のファイルを選ぶと、
    /// タブもフォルダーも変わらないので照合が通り、遅れて返った結果が隣のフォルダーへ連れて
    /// 行く。SMB / クラウドのように待ちが長いほど「送りをやめて別のものを見よう」と操作した
    /// 直後に引き剥がされる。世代は `update_for_selection` が**出すものが変わったときだけ**
    /// 進めるので、同じファイルを選び直しただけでは変わらない。
    pub generation: PreviewTarget,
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

/// 詳細タブ（#1507）のメタデータが「どの一覧の・どの項目のものか」の同一性。
///
/// 一覧の同一性（現在フォルダーの正規化 URL）を含める——項目の `path` だけでは、接続情報を持たない FS
/// （SFTP/FTP のリモート絶対パス）で別ホストの同名項目と衝突する。更新日時とサイズに加えて `path`
/// も含めるのは、リネームが更新日時を保つため（#1385）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoKey {
    pub folder_url: String,
    pub path: std::path::PathBuf,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
}

/// 詳細タブが「いま何を出しているか」の同一性（#1507）。比較キーを作る段階で行を走査しない
/// （マークの集合は世代 `check_epoch` で見る）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoShown {
    /// 映しているペイン。
    pub pane: usize,
    /// そのペインのアクティブタブの一覧。
    pub view_id: crate::application::roles_updater::ViewId,
    /// 現在フォルダーの正規化 URL（接続情報を持たない FS の同名項目を取り違えない。`InfoKey` と同じ理由）。
    pub folder_url: String,
    pub shape: InfoShape,
}

/// [`InfoShown`] の「出しているもの」の形。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InfoShape {
    /// 対象なし／`..`: 現在のフォルダー。
    Folder,
    /// カーソル行 1 件。マークの世代も含める（マーク 1 件がカーソル行と別かでタグの対象が変わる）。
    Item {
        path: std::path::PathBuf,
        size: u64,
        modified: Option<std::time::SystemTime>,
        /// 属性・作成日時も詳細に出す値。属性の変更（`A`）は更新日時を動かさないので鍵に要る。
        attributes: u32,
        created: Option<std::time::SystemTime>,
        mark_epoch: u64,
    },
    /// マーク 2 件以上。集合の世代で見る（カーソルの移動では変わらない）。
    Multi { mark_epoch: u64 },
}

/// 再デコード用に保持するテキストプレビューの素材（#1361）。
#[derive(Clone)]
pub struct PreviewTextSource {
    /// 読み取った先頭プレフィックス（高々 `PreviewRequest::text_limit`——通常は
    /// `TEXT_PREVIEW_LIMIT_BYTES` の 256KiB、全文読み込み（#2002）のあとは最大 8MiB）。
    /// 文字コードの再指定はこれを丸ごと復号し直すので、全文を読んだ後はその費用も 32 倍になる。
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
            // 起動時のツリー幅（#1420 以前は `initialization.rs` にも 0.25 がべた書きされていて
            // ここの 0.2 と食い違っていた）。config 未設定時の落とし先はこの 1 箇所だけにする。
            tree_splitter_pos: 0.25,
            is_dragging_tree_splitter: false,
            show_tree_view: false,
            // バーは既定で出す（#1505）。`WindowConfig::default` も true で、config から
            // 復元するときの落とし先はそちらに一本化してある。
            show_toolbar: true,
            show_folder_bar: false,
            show_status_bar: true,
            last_focused_pane: FocusedPane::ListView,
            header_mica_active: false,
            pane_content_rect: windows::Win32::Foundation::RECT::default(),
            preview_visible: false,
            // 96 DPI 論理ピクセルでの既定幅（Explorer のプレビュー相当）。
            preview_width_px: 320,
            side_pane_tab: crate::domain::config::SidePaneTab::Preview,
            preview_floating: false,
            preview_window_topmost: true,
            preview_window_bounds: None,
            preview_window_title: String::new(),
            is_dragging_preview_splitter: false,
            preview_generation: PreviewTarget(0),
            preview_in_flight: None,
            preview_text_source: None,
            preview_encoding_override: None,
            preview_shown: None,
            info_generation: PreviewTarget(0),
            info_in_flight: None,
            info_pending: None,
            info_metadata: None,
            info_view: None,
            info_shown: None,
            preview_advanced_to: None,
            preview_request: None,
            preview_deferred: None,
            preview_exclusion: Default::default(),
            preview_pending_encoding: None,
            preview_advance: None,
            slideshow: None,
            slideshow_runs: 0,
        }
    }
}

/// config から読み出した splitter の分割比を、**ドラッグで作れるのと同じ範囲**へ丸める（#1420）。
///
/// - 未設定（`None`）は `default` をそのまま使う。
/// - 非有限値（`NaN` / `±inf`）も `default` へ落とす。`f32::clamp` は `NaN` をそのまま返し、
///   比率が `NaN` のままだと幅の計算が `0` へ潰れてツリーが消えるため、ここで止める。
/// - それ以外は `min..=max` へクランプする。config.toml は手で編集できるので、
///   `tree_splitter_pos = 5.0` のような値でも一覧が消えない状態にしておく。
pub fn sanitize_splitter_pos(saved: Option<f32>, default: f32, min: f32, max: f32) -> f32 {
    match saved {
        Some(v) if v.is_finite() => v.clamp(min, max),
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::constants::layout;

    /// ツリー幅の復元がドラッグと同じ範囲へ収まる（#1420）。
    ///
    /// 範囲を `main_window_layout` のドラッグ側とこの復元側で別々に持つと、片方だけ動かした
    /// ときに「手で config を書けばドラッグでは作れない比率にできる」状態ができるため、
    /// 同じ定数を見ていることをここで押さえる。
    #[test]
    fn tree_splitter_pos_is_restored_within_the_drag_range() {
        let d = LayoutState::default().tree_splitter_pos;
        let call = |saved| {
            sanitize_splitter_pos(
                saved,
                d,
                layout::TREE_SPLITTER_MIN,
                layout::TREE_SPLITTER_MAX,
            )
        };

        assert_eq!(call(None), d, "未設定は既定へ");
        assert_eq!(call(Some(0.4)), 0.4, "範囲内はそのまま");
        assert_eq!(
            call(Some(layout::TREE_SPLITTER_MIN)),
            layout::TREE_SPLITTER_MIN,
            "下限ちょうどは通す"
        );
        assert_eq!(
            call(Some(layout::TREE_SPLITTER_MAX)),
            layout::TREE_SPLITTER_MAX,
            "上限ちょうどは通す"
        );
        assert_eq!(
            call(Some(5.0)),
            layout::TREE_SPLITTER_MAX,
            "手で書いた過大値は上限へ丸める（一覧が消えない）"
        );
        assert_eq!(
            call(Some(-1.0)),
            layout::TREE_SPLITTER_MIN,
            "負値は下限へ丸める"
        );
    }

    /// 非有限値は既定へ落とす。`f32::clamp` は `NaN` をそのまま返すため、クランプだけでは
    /// 素通りして幅の計算が 0 へ潰れる（`NaN as i32` は 0）。
    #[test]
    fn non_finite_splitter_pos_falls_back_to_the_default() {
        let d = 0.25;
        let call = |saved| sanitize_splitter_pos(saved, d, 0.1, 0.5);

        assert_eq!(call(Some(f32::NAN)), d, "NaN は既定へ");
        assert_eq!(call(Some(f32::INFINITY)), d, "+inf は既定へ");
        assert_eq!(call(Some(f32::NEG_INFINITY)), d, "-inf は既定へ");
    }

    /// ペイン分割比も同じ器を通す（#1420）。ツリーとは範囲が違う（0.1〜0.9）ことを押さえる。
    #[test]
    fn pane_splitter_pos_uses_its_own_range() {
        let d = LayoutState::default().pane_splitter_pos;
        let call = |saved| {
            sanitize_splitter_pos(
                saved,
                d,
                layout::PANE_SPLITTER_MIN,
                layout::PANE_SPLITTER_MAX,
            )
        };

        assert_eq!(call(None), 0.5, "未設定は 0.5");
        assert_eq!(
            call(Some(0.8)),
            0.8,
            "ツリーの上限 0.5 を超えてもペインでは通る"
        );
        assert_eq!(call(Some(5.0)), layout::PANE_SPLITTER_MAX, "過大値は上限へ");
    }
}
