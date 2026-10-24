use super::WindowState;
use super::file_operation_controller::FileOperationController;
use super::popup_host;
use super::preview_advance_controller::{AdvanceLanding, AdvanceOrigin};
use super::tab::SelectionRestore;
use super::{
    DirWatcherController, MetadataSortController, NavigationController, RolesController,
    StatusUiController,
};
use super::{SlideshowController, StopReason};
use crate::application::item_model::{FileItemModel, ItemModel, SortRole, SortSpec};
use crate::application::visibility_filter::{VisibilityFilter, VisibilitySource};
use crate::domain::FileItem;
use crate::domain::config::ConfigStore;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::item_list_view::ViewPlaceholder;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, try_post_app_message,
};
use windows::Win32::Foundation::HWND;

/// 書庫の鍵を尋ねる前（区間 0）に確定させた材料（#1942）。
///
/// **失敗したエラーごと連れていく。** 入力を中断されたら「尋ねなかったとき」と同じ失敗の
/// 見せ方へ落とす必要があり、そこは `AppError` を要る（[`DirectoryListingController::report_listing_failure`]）。
pub struct ArchivePasswordRequest {
    /// 鍵を預ける先＝開こうとしている書庫の**同一性**
    /// （[`identity_of`](crate::application::archive_password::identity_of), #1972）。
    ///
    /// ネストなら内側の成分まで含む。根の物理書庫まで畳むと、内側の書庫の鍵が
    /// provider へ届かない。
    archive: crate::domain::archive_identity::ArchiveIdentity,
    /// ダイアログに出す書庫のファイル名。
    archive_name: String,
    /// 「尋ねた答えが違った」側の文言にするか。
    retry: bool,
    /// この失敗を出した列挙が、**鍵が預けられた時点で既に走っていた**か（#1961）。
    ///
    /// 走っていたなら、その列挙は預けられる前の鍵（多くは鍵なし）で走り切っている
    /// ——**尋ね直す必要はなく、今の預かりで開き直せばよい**。同じ書庫を先に尋ねた
    /// 別のペインが答えたぶんが、こちらの列挙に間に合わなかっただけである。
    ///
    /// **「今どんな鍵が預かられているか」では判断できない。** 列挙が実際にどの鍵で走ったかは
    /// UI から見えないので、答えの後に預かりを読むと「たった今預けられた鍵で失敗した」と
    /// 誤読する——そして正しい鍵を捨ててもう一度尋ねることになる（PR#1971 レビュー P1）。
    /// 判定材料は預かりの値ではなく、**鍵を預けた瞬間に走っていた列挙のジョブ**
    /// （[`ArchivePromptState::mark_stale`]）。
    predates_answer: bool,
    pane_idx: usize,
    /// 失敗した列挙を出したタブの**安定 ID**（#1942 レビュー P2）。
    ///
    /// 添字（`tab_idx`）は連れていけない。投函はキューの末尾に積まれるので、先に待っていた
    /// タブの切替・閉鎖が先に処理されうるし、モーダルループ中も `AppMessage` は配送される。
    /// 閉じられていれば添字は**別のタブを指すか範囲外**になり、アクティブが変わっていれば
    /// `navigate_to_path`（ペインのアクティブタブを動かす）が別のタブを書庫へ飛ばす。
    /// 開く直前と閉じた後に、この ID で引き直す。
    view_id: crate::application::roles_updater::ViewId,
    /// 鍵が入ったら開き直す先。
    requested_path: VirtualPath,
    /// 中断されたときに見せる失敗。
    error: AppError,
}

/// `view_id` で引き直したタブの居場所（#1942 レビュー P2）。
///
/// 「居るか」と「アクティブか」を分けるのは、鍵のプロンプトで扱いが違うため——アクティブ
/// でないなら尋ねられない（`navigate_to_path` が動かすのはアクティブタブ）が、失敗の表示は
/// そのタブへ出せる。
enum TabLookup {
    /// そのペインのアクティブタブとして健在。
    Active(usize),
    /// 健在だがアクティブではない。
    Inactive(usize),
    /// ペインごと、またはタブが閉じられた。
    Gone,
}

/// 列挙失敗の後処理で、表示中パスの自己消失判定（`handle_self_deletion`）を飛ばすか（#1376）。
///
/// 到達不能（`Unresolved` の包みは剥がして見る）で、かつ表示中パスがネットワーク越しのとき。
/// 判定の `GetFileAttributesW` が UI スレッドで到達不能共有へ掛かり、SMB の否定キャッシュが
/// 冷えていると約 21 秒止まる。
///
/// 判定が見るのは**表示中**のパスで、エラーは**移動先**のもの。表示中がローカルなら判定は
/// 速いので飛ばさない——消えたローカルフォルダーから到達不能な共有へ移ろうとしたとき、
/// 祖先へのフォールバックがその回だけ省かれないように。
fn skips_self_deletion_probe(e: &AppError, displayed_is_network: bool) -> bool {
    displayed_is_network && matches!(e.root_cause(), AppError::NetworkUnreachable { .. })
}

/// 列挙の失敗を**知らせるか**（#1961）。
///
/// 一覧のプレースホルダー（#897）はどちらでも立てる——「読み込み中」のまま固まらせない役目は
/// 失敗を抱えたタブすべてにある。選べるのはメッセージボックス／トーストの側だけで、
/// **同じ失敗を複数のペインが抱えているときに 1 件へ絞る**ために使う。
enum FailureNotice {
    /// 表示に加えて知らせる（既定）。
    Notify,
    /// 表示だけ。同じ失敗を先に知らせた相手が居るとき。
    PlaceholderOnly,
}

/// 同じ書庫について**尋ねるのは 1 回**にするための、鍵のプロンプトの進行状況（#1961）。
///
/// # 配送の直前に見るだけでは足りない
///
/// 失敗はペインごとに独立して届き、[`DirectoryListingController::begin_password_prompt`] が
/// ペインごとに 1 件ずつ投函する。起動時の固定フォルダーは左右とも同じ場所を開く（#1472）ので、
/// デュアルペインで暗号化書庫を指すと 2 件が**同時に積まれる**。そして 1 枚目のモーダルループは
/// 未消費のメッセージを `DispatchMessageW` で配送する（`DialogHelper::run_modal_loop`）ため、
/// **1 枚目が鍵を預ける前に 2 枚目が開く**。「開く前に預かり済みかを見る」だけでは取りこぼす。
///
/// そこで、尋ね始めた書庫をここに控え、開いている間に届いた同じ書庫の要求は**後続として積む**。
/// 答えが出たらまとめて捌く（鍵が入れば開き直し、中断なら失敗の表示）。
#[derive(Default)]
pub struct ArchivePromptState {
    /// 今開いているプロンプト（外側から内側の順）。同時に開くのは通常 1 つだが、別の書庫の
    /// 要求がモーダル中に配送されれば入れ子になりうるので、上書きせず積む。
    open: Vec<OpenArchivePrompt>,
    /// **プロンプトが決着した瞬間に走っていた列挙**と、その書庫・結末の組
    /// （PR#1971 レビュー P1）。
    ///
    /// その列挙は決着より前の鍵（多くは鍵なし）で走り切っているので、失敗して戻ってきても
    /// 同じ問いを立て直してはいけない。結末ごとの扱いは [`PromptOutcome`]。
    ///
    /// 判定材料をここに持つのは、**預かりの値からは判断できない**ため——列挙が実際にどの鍵で
    /// 走ったかは UI から見えず、答えの後に読むと「たった今預けた鍵で失敗した」と誤読して、
    /// その鍵を捨ててもう一度尋ねてしまう。
    ///
    /// 伸び続けない: 積むのはプロンプトが決着したときだけで、そのたびに**走り終わったぶんを
    /// 落とす**（[`Self::mark_settled`]）。上限はタブ数程度。
    settled: Vec<(
        crate::application::job_manager::JobId,
        crate::domain::archive_identity::ArchiveIdentity,
        PromptOutcome,
    )>,
}

/// 決着した鍵のプロンプトの結末（#1961 / PR#1971 レビュー P1）。
///
/// **どちらの結末でも、そのとき走っていた同じ書庫の列挙は決着済みとして扱う。** 決着を
/// 引き継がせないと、遅れて届いた失敗が同じ問いをもう一度立ててしまう。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptOutcome {
    /// 鍵が入力された。遅れて届いた失敗は、その鍵で開き直す。
    Answered,
    /// 中断された。遅れて届いた失敗は、**尋ね直さず表示だけ**にする——利用者は既に「要らない」
    /// と答えており、知らせるのも中断したその 1 回きりでよい。
    Declined,
}

/// 開いている鍵のプロンプト 1 つぶん（#1961）。
struct OpenArchivePrompt {
    /// 今尋ねている書庫。
    archive: crate::domain::archive_identity::ArchiveIdentity,
    /// 開いている間に届いた、同じ書庫の後続。
    waiting: Vec<ArchivePasswordRequest>,
}

impl ArchivePromptState {
    /// `archive` のプロンプトが開いていれば、`request` を後続として積む。
    ///
    /// 積んだなら `None`。積む先が無ければ **`request` をそのまま返す**（呼び出し元が続きへ
    /// 進めるよう、値を落とさない。`modal_pump::capture` と同じ形）。
    ///
    /// 照合は預かり所と**同じ比較器**で行う（[`same_archive_identity`]。根は Windows の規則で
    /// 大文字小文字を畳み、書庫の中の成分は区別する——ここだけ規則が違うと、鍵は別々に
    /// 預かられるのに尋ねるのは 1 回に畳まる（またはその逆）。
    ///
    /// [`same_archive_identity`]: crate::application::archive_password::same_archive_identity
    #[must_use]
    fn enqueue(&mut self, request: ArchivePasswordRequest) -> Option<ArchivePasswordRequest> {
        use crate::application::archive_password::same_archive_identity;

        match self
            .open
            .iter_mut()
            .find(|prompt| same_archive_identity(&prompt.archive, &request.archive))
        {
            Some(prompt) => {
                prompt.waiting.push(request);
                None
            }
            None => Some(request),
        }
    }

    /// `archive` を尋ね始めた印を付ける。
    fn begin(&mut self, archive: &crate::domain::archive_identity::ArchiveIdentity) {
        self.open.push(OpenArchivePrompt {
            archive: archive.clone(),
            waiting: Vec::new(),
        });
    }

    /// `archive` のプロンプトを閉じ、待っていた後続を返す。
    fn finish(
        &mut self,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
    ) -> Vec<ArchivePasswordRequest> {
        use crate::application::archive_password::same_archive_identity;

        let Some(at) = self
            .open
            .iter()
            .rposition(|prompt| same_archive_identity(&prompt.archive, archive))
        else {
            return Vec::new();
        };
        self.open.remove(at).waiting
    }

    /// `archive` のプロンプトが決着した——**そのとき走っていた列挙**（`in_flight`）へ結末を
    /// 引き継がせる（PR#1971 レビュー P1）。
    ///
    /// **鍵が入力された回だけでなく、中断された回にも呼ぶ。** 中断で呼び忘れると、遅れて
    /// 届いた失敗が同じ問いをもう一度立て、エラーの知らせも 2 回になる。
    ///
    /// 控えるのは決着の**直前**の顔ぶれで、開き直しで投入し直したジョブは含めない（あちらは
    /// 新しい鍵で走るので、失敗したなら本当に尋ね直すしかない）。
    ///
    /// 呼ばれるたびに、走り終わったぶん（`in_flight` に居ないもの）を落とす。ここでしか
    /// 増えないので、これだけで伸び続けない。
    fn mark_settled(
        &mut self,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
        in_flight: &[crate::application::job_manager::JobId],
        outcome: PromptOutcome,
    ) {
        use crate::application::archive_password::same_archive_identity;

        self.settled.retain(|(job, _, _)| in_flight.contains(job));
        for job in in_flight {
            let at = self
                .settled
                .iter()
                .position(|(j, a, _)| j == job && same_archive_identity(a, archive));
            match at {
                // 同じジョブ・同じ書庫の控えは**後の決着で上書きする**（中断のあとに尋ね直して
                // 答えた回など。古い結末を残すと、遅着分が既に覆った判断で動く）。
                Some(at) => self.settled[at].2 = outcome,
                None => self.settled.push((*job, archive.clone(), outcome)),
            }
        }
    }

    /// `job` の失敗が `archive` のプロンプトの決着より前から走っていたか（控えていれば
    /// 取り除いてその結末を返す）。
    ///
    /// **無限に回らないのはジョブの同一性による。** 開き直しは新しいジョブを投入するので、
    /// それがまた失敗しても控えには載っていない＝今度は尋ねる側へ落ちる。ここで取り除くのは
    /// 用済みを早く落とすため（残しても [`Self::mark_settled`] が次に掃除する）。
    fn take_settled(
        &mut self,
        job: crate::application::job_manager::JobId,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
    ) -> Option<PromptOutcome> {
        use crate::application::archive_password::same_archive_identity;

        let at = self
            .settled
            .iter()
            .position(|(j, a, _)| *j == job && same_archive_identity(a, archive))?;
        Some(self.settled.remove(at).2)
    }
}

/// 一覧モデルへ差す行装飾器（#887 の拡張点）一式。
///
/// 装飾器は `state` から取り出すが、モデルを組む時点では pane を可変借用している。まとめて
/// 先に取り出しておくための入れ物で、**装飾器を足すときはここだけを直せば
/// [`build_list_model`](DirectoryListingController::build_list_model) の全呼び出しに行き渡る**
/// （呼び出しごとに引数を足すと、増やすたびに 4 か所を直すことになり、片方を忘れると
/// 「あるフォルダーの開き方でだけ装飾が効かない」形で静かに壊れる）。
struct RowDecorators {
    /// 切り取り中の項目を薄表示にする（#872）。
    cut: crate::presentation::itemviews::clipboard::CutDecorator,
    /// 拡張子グループごとの文字色と、隠しファイルの淡色表示（#865）。偽装ファイル名の
    /// 警告色（#1372）も同じ装飾器が持つ——警告と拡張子色は同じ `text_color` を奪い合うため、
    /// 優先度をこの `Vec` の並び順ではなく装飾器の内側で解決している。更新日時の経過時間色
    /// （#1416）も同居するが、こちらは `modified_color` を触るので優先度の関係を持たない。
    file_colors: crate::presentation::itemviews::file_colors::FileColorDecorator,
    /// アイテム状態オーバーレイ（#479）。表示するフォルダーが決まらないと装飾器を作れないため、
    /// ここでは共有ハンドルだけ持ち、[`into_vec`](RowDecorators::into_vec) で組み立てる。
    overlay_badges: crate::presentation::itemviews::overlay_badges::OverlayBadgeState,
    /// ファイルタグ（#1317）。表示するロケーションから行の正規 URL を組むため、状態
    /// オーバーレイと同じく共有ハンドルだけ持つ。
    tags: crate::presentation::itemviews::tag_badges::TagState,
}

impl RowDecorators {
    /// pane を可変借用する前に、`state` から共有ハンドルを取り出す（いずれも `Arc` の clone）。
    fn collect(state: &WindowState) -> Self {
        Self {
            cut: state.ui.clipboard.decorator(),
            file_colors: state.ui.file_colors.decorator(),
            overlay_badges: state.ui.overlay_badges.clone(),
            tags: state.ui.tags.clone(),
        }
    }

    /// [`FileItemModel::set_decorators`] へ渡す形へ畳む。`path` はこのモデルが表示する
    /// フォルダーで、状態オーバーレイ（#479）が自分の走査結果を引くキーになる。
    ///
    /// 色分けを先、切り取り薄表示を後に置く。両者が触る `ItemRoles` のフィールドは
    /// `text_color` と `dimmed` で重ならない（隠しファイルと切り取りはどちらも `dimmed` を
    /// 立てるだけで、消し合わない）ため結果は順序に依らないが、「地の色 → その上の状態表現」
    /// という読み順に合わせておく。状態オーバーレイとタグは `overlays`（と `tags_text`）しか
    /// 触らないので、どこへ置いても他と干渉しない。
    ///
    /// **タグを状態オーバーレイより先に積む**。両者は別の隅を使うので重ならないが、renderer は
    /// 同じ隅のバッジを「先頭が最前面」で描く。タグ同士が重なったときに前へ出るのは定義順の
    /// 先頭であってほしいので、積む順も定義順に合わせておく。
    fn into_vec(
        self,
        path: &VirtualPath,
    ) -> Vec<std::sync::Arc<dyn crate::application::item_model::RowDecorator>> {
        vec![
            std::sync::Arc::new(self.file_colors),
            std::sync::Arc::new(self.cut),
            std::sync::Arc::new(self.tags.decorator(path.clone())),
            std::sync::Arc::new(self.overlay_badges.decorator(
                crate::presentation::itemviews::overlay_badges::dir_key(path),
            )),
        ]
    }
}

/// 列挙が確定した一覧 `items` と表示先 `path` から、ビュー内プレースホルダー（#897）の状態を決める。
///
/// 中身の有無は `..`（ParentDir）を除いて数える。ローカル FS の一覧は空フォルダーでも `..` を
/// 1 件含むため、`items.is_empty()` では「空フォルダー」を判定できない。
fn placeholder_for_listing(items: &[FileItem], path: &VirtualPath) -> ViewPlaceholder {
    let has_content = items
        .iter()
        .any(|item| item.file_type != crate::domain::file_system::FileType::ParentDir);
    placeholder_for_content(has_content, path)
}

/// 「列挙は確定した」前提で、中身の有無と表示先 `path` から状態を決める（#897）。
/// [`placeholder_for_listing`] と [`placeholder_for_displayed`] が空/検索の場合分けを共有する。
fn placeholder_for_content(has_content: bool, path: &VirtualPath) -> ViewPlaceholder {
    if has_content {
        ViewPlaceholder::None
    } else if path.search_base().is_some() {
        // 検索結果（`search://`）の 0 件は「空フォルダー」ではなく「ヒットなし」。
        ViewPlaceholder::NoSearchResults
    } else if matches!(path, VirtualPath::Shell(s) if s == crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME)
    {
        // シェルの「ネットワーク」の 0 件は「空フォルダー」ではなく「見つからない」（#1489）。
        ViewPlaceholder::NoNetworkHosts
    } else if path.is_wpd() && path.is_root_location() {
        // WPD のデバイスのルートの 0 件は、画面ロック中に挿した端末がストレージを見せない
        // 状態かもしれない（#2766）。「空です」と言わず、解除と F5 を案内する。
        // ストレージ配下（`/内部共有ストレージ/…`）は `is_root_location` が偽なので従来どおり。
        ViewPlaceholder::NoDeviceStorage
    } else {
        ViewPlaceholder::EmptyFolder
    }
}

/// タブのビューが**今表示している内容**に対する確定状態を求める（#897）。
///
/// 別の場所へ移ろうとして列挙が失敗したときに使う。navigator はコミットされず表示は元のまま
/// なので、立てた「読み込み中」をここで畳んで元の説明へ戻す。畳まないと、空フォルダーを
/// 表示中に移動が失敗すると「読み込み中…」が永久に残る。
///
/// 件数は `..` を除いて数える（ステータスバーと同じ O(1) の数え方）。フィルター中に 0 件なら
/// ビュー側が `EmptyFolder` よりフィルター由来のメッセージを優先するため、ここでは考慮不要。
pub(super) fn placeholder_for_displayed(
    tab: &crate::presentation::windows::window_state::tab::Tab,
) -> ViewPlaceholder {
    let Some(lv) = &tab.list_view else {
        return ViewPlaceholder::None;
    };
    let visible = lv.get_item_count().max(0) as usize;
    let has_parent = lv
        .item_at(0)
        .map(|item| item.file_type == crate::domain::file_system::FileType::ParentDir)
        .unwrap_or(false);
    let content = visible.saturating_sub(has_parent as usize);
    placeholder_for_content(content > 0, tab.navigator.get_current_path())
}

pub struct DirectoryListingController;

impl DirectoryListingController {
    /// 一覧 `items` と表示対象パス `path` からリストモデルを構築する。検索結果（`search://`）
    /// のときは「場所」列（#653）を有効にし、各項目が持つ所在（`FileItem::relative_dir`,
    /// #1303）を表示させる。それ以外は通常の一覧モデル。ビュー（`ItemListView`）は
    /// `set_model` 時に `ItemModel::has_location()` を見て場所列の有無を自動で切り替える。
    ///
    /// `saved_sort`（#478）はこのフォルダーの保存済みソート（フォルダー個別 → グローバル既定で
    /// 解決済み）。`Some` かつハードコード既定（Name 昇順）と異なるときだけモデル生成直後に
    /// [`set_sort`](ItemModel::set_sort) を適用する。`items` は列挙ワーカー／`sort_in_display_order`
    /// により Name 昇順（表示順）で来るため、Name 昇順・`None` のときは再ソート不要でそのまま使う。
    fn build_list_model(
        items: Vec<FileItem>,
        path: &VirtualPath,
        saved_sort: Option<SortSpec>,
        saved_group: Option<SortRole>,
        decorators: RowDecorators,
    ) -> Box<dyn ItemModel> {
        // 「場所」列を出すのは**実体を持たない合成ビュー**（検索結果 #482 / タグ集約 #1318）か
        // 否かだけで決まる（#1303）。基底が実体パスを持つか（＝ローカルか）は見ない——所在の
        // 値は列挙側が項目へ載せて来るので、クラウド基底でもそのまま出せる。
        //
        // 検索の所在は起点からの相対、タグ集約の所在は絶対だが、列としては同じ「どこにあるか」
        // で、表示側は載っている値を出すだけ（`file_item_roles`）。
        let mut model = FileItemModel::with_location(items, path.is_synthetic_view());
        if let Some(spec) = saved_sort {
            // presorted は Name 昇順表示順。既定（Name 昇順の単一キー）と一致するなら再ソート不要。
            if spec != SortSpec::default() {
                model.set_sort(spec);
            }
        }
        // #880: グループ表示の基準。ソートを適用した後に設定する（グループ化はソート済みの
        // 表示順を安定に再分配する後段の射影なので、順序が逆だと再ソートで作り直しになる）。
        if let Some(role) = saved_group {
            model.set_group_role(Some(role));
        }
        // 行の装飾（切り取りの薄表示 #872 / 拡張子別の色分け #865）。
        model.set_decorators(decorators.into_vec(path));
        Box::new(model)
    }

    /// `repo` から `path` の保存済みグループ基準を解決する純粋ヘルパ（#880）。
    /// [`Self::resolve_sort_from_repo`] と同じく、pane を可変借用中の経路から呼べるよう
    /// `state` を借用しない形にしてある。
    fn resolve_group_from_repo(repo: &dyn ConfigStore, path: &VirtualPath) -> Option<SortRole> {
        if path.search_base().is_some() {
            return None;
        }
        let config = repo.load();
        let role_str = config.resolved_group_role(&path.to_canonical_url())?;
        SortRole::from_config_str(&role_str)
    }

    /// このフォルダー `path` の保存済みソートを解決する（#478）。フォルダー個別 → グローバル既定の
    /// 順にフォールバックし、どちらにも無ければ（または `config_repository` 未設定なら）`None`。
    fn resolve_saved_sort(state: &WindowState, path: &VirtualPath) -> Option<SortSpec> {
        let repo = state.services.config_repository.as_ref()?;
        DirectoryListingController::resolve_sort_from_repo(repo.as_ref(), path)
    }

    /// `repo` から `path` の保存済みソートを解決する純粋ヘルパ（`state` を借用しないので、
    /// pane を可変借用中の経路（`apply_items_to_pane`）から `config_repository` の Arc clone
    /// 越しに呼べる）。
    fn resolve_sort_from_repo(repo: &dyn ConfigStore, path: &VirtualPath) -> Option<SortSpec> {
        let config = repo.load();
        let (role_str, descending, then) = config.resolved_sort(&path.to_canonical_url())?;
        SortRole::from_config_str(&role_str)
            .map(|role| SortSpec::from_config(role, descending, &then))
    }

    /// このフォルダー `path` の保存済み表示モード（詳細/グリッド）を解決する（#535）。フォルダー
    /// 個別 → グローバル既定の順にフォールバックし、どちらにも無ければ（または `config_repository`
    /// 未設定なら）`None`（呼び出し側でハードコード既定＝詳細表示）。検索結果（`search://`）は一時
    /// ビューのため保存対象外で、常に `None`（＝詳細）になる。
    pub(crate) fn resolve_saved_view_mode(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Option<crate::presentation::itemviews::item_list_view::ViewMode> {
        // 検索結果（`search://`）は一時ビューで保存対象外（`persist_view_mode_for_pane` も早期
        // return する）。ここで `resolved_view_mode` を呼ぶと `view_defaults.view_mode = "grid"` が
        // 設定されているときグローバル既定 Grid が返り、検索結果の「場所」列（#653）が消え、保存
        // されない一時ビューにサムネイル生成ゲートまで有効化されてしまう。常に既定=詳細へ。
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        let config = repo.load();
        let mode_str = config.resolved_view_mode(&path.to_canonical_url())?;
        crate::presentation::itemviews::item_list_view::ViewMode::from_config_str(&mode_str)
    }

    /// このフォルダー `path` の保存済みグループ表示の基準を解決する（#880）。フォルダー個別 →
    /// グローバル既定の順にフォールバックし、どちらにも無い（または保存文字列が未知＝
    /// [`GROUP_ROLE_NONE`](crate::domain::config::GROUP_ROLE_NONE)）なら `None`＝グループ化しない。
    /// 検索結果（`search://`）は一時ビューで保存対象外のため常に `None`
    /// （[`Self::resolve_saved_view_mode`] と同じ理由）。
    pub(crate) fn resolve_saved_group_role(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Option<SortRole> {
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        let role_str = repo.load().resolved_group_role(&path.to_canonical_url())?;
        SortRole::from_config_str(&role_str)
    }

    /// このフォルダー `path` の保存済みアイコンサイズ段を解決する（#883）。フォルダー個別 →
    /// グローバル既定の順にフォールバックし、どちらにも無ければ（または `config_repository`
    /// 未設定・保存文字列が未知なら）`None`（呼び出し側でハードコード既定＝中サイズ）。
    /// 検索結果（`search://`）は一時ビューで保存対象外のため常に `None`
    /// （[`Self::resolve_saved_view_mode`] と同じ理由）。
    pub(crate) fn resolve_saved_icon_size(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Option<crate::presentation::itemviews::item_list_view::IconSize> {
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        let size_str = repo.load().resolved_icon_size(&path.to_canonical_url())?;
        crate::presentation::itemviews::item_list_view::IconSize::from_config_str(&size_str)
    }

    /// 列挙フィルタ一式（#835 隠し属性 + #1457 常時非表示パターン）を `path` で解決する。
    /// ツリー・パンくずフライアウト・プレビュー送り・監視由来の差分がここを通る。タブの一時上書きは
    /// 見ない（一覧のペイン以外には無い）。
    pub(crate) fn resolve_visibility(state: &WindowState, path: &VirtualPath) -> VisibilityFilter {
        Self::visibility_source(state, None).resolve(path)
    }

    /// ペイン `pane_index` のアクティブタブを一覧するときの材料（タブの一時上書きを含む）を
    /// **まだ引かずに**集める（#2265）。一覧のナビゲーション（`request_navigation`）は確定パスが
    /// 列挙の直前まで決まらないので、これを要求へ載せてワーカー側で引く。メニューのチェック表示
    /// （`ViewSettingsController::current_show_hidden`）も同じ材料から引く。
    pub(crate) fn tab_visibility_source(
        state: &WindowState,
        pane_index: usize,
    ) -> VisibilitySource {
        let show_hidden_override = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.active_tab().show_hidden_override.clone());
        Self::visibility_source(state, show_hidden_override)
    }

    fn visibility_source(
        state: &WindowState,
        show_hidden_override: Option<(String, bool)>,
    ) -> VisibilitySource {
        VisibilitySource {
            config: state
                .services
                .config_repository
                .as_ref()
                .map(|repo| std::sync::Arc::new(repo.load())),
            show_hidden_override,
            hide: state.ui.global_hide.effective(),
        }
    }

    /// このフォルダー `path` の保存済み「表示する列（可視カラム）」を解決する（#836）。フォルダー
    /// 個別 → グローバル既定の順にフォールバックし、どちらにも無ければ（または `config_repository`
    /// 未設定なら）ハードコード既定＝既定表示の列（Name/Size/Type/Modified）。「状態」列（#1105）は
    /// トグル可能だが既定非表示なので、ここには入らずユーザーが選んだときだけ保存値から復元される。
    /// 保存文字列のうち未知の列名は読み飛ばす。結果が実質空（Name のみへ潰れる等）にならないよう、
    /// ビュー側 `set_visible_columns` が Name 必須・正準順へ再正規化する。検索結果の「場所」列
    /// （#653）は別軸のため含めない。
    pub(crate) fn resolve_saved_visible_columns(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Vec<crate::presentation::itemviews::columns::ColumnId> {
        use crate::presentation::itemviews::columns;
        // 既定＝レジストリの既定表示列（Name/Size/Type/Modified）を正準順で。
        let defaults = || columns::default_columns().collect::<Vec<_>>();
        let Some(repo) = state.services.config_repository.as_ref() else {
            return defaults();
        };
        let config = repo.load();
        match config.resolved_visible_columns(&path.to_canonical_url()) {
            Some(names) => {
                let cols: Vec<columns::ColumnId> = names
                    .iter()
                    .filter_map(|s| columns::column_by_config_str(s))
                    // 場所列（#653）は自動制御の別軸のため保存値にあっても無視する。
                    .filter(|c| *c != columns::LOCATION)
                    .collect();
                // 保存値が全て未知でひとつも残らなければ既定へ倒す。
                if cols.is_empty() { defaults() } else { cols }
            }
            None => defaults(),
        }
    }

    /// このフォルダー `path` の保存済み列幅（#834）を解決する。フォルダー個別 → グローバル既定の
    /// 順に列単位フォールバックし、どちらにも無ければ（または `config_repository` 未設定なら）`None`
    /// （呼び出し側でハードコード既定＝`build_metrics` の `COL_*_WIDTH`）。検索結果（`search://`）は
    /// 一時ビューで保存対象外のため常に `None`。値は列 config キー → 96dpi 論理 px。
    pub(crate) fn resolve_saved_column_widths(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Option<std::collections::BTreeMap<String, i32>> {
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        repo.load().resolved_column_widths(&path.to_canonical_url())
    }

    /// 確定した表示モードを、アクティブタブの現在フォルダーへ即保存する（#535・#478 と同じ即時保存
    /// 方針）。検索結果（`search://`）はフォルダーではなく毎検索でキーが変わるため保存しない。
    /// `config_repository` 未設定（テスト）なら no-op。`Tree` は写像を持たないため保存しない。
    pub(crate) fn persist_view_mode_for_pane(
        state: &WindowState,
        pane_index: usize,
        mode: crate::presentation::itemviews::item_list_view::ViewMode,
    ) {
        let Some(mode_str) = mode.as_config_str() else {
            return;
        };
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_view_mode(key, mode_str.to_string());
        let _ = repo.save(&config);
    }

    /// 確定したアイコンサイズ段を、アクティブタブの現在フォルダーへ即保存する（#883・#478/#535 と
    /// 同じ即時保存方針）。検索結果（`search://`）は毎検索でキーが変わるため保存しない。
    /// `config_repository` 未設定（テスト）なら no-op。
    pub(crate) fn persist_icon_size_for_pane(
        state: &WindowState,
        pane_index: usize,
        size: crate::presentation::itemviews::item_list_view::IconSize,
    ) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_icon_size(key, size.as_config_str().to_string());
        let _ = repo.save(&config);
    }

    /// 確定したグループ表示の基準を、アクティブタブの現在フォルダーへ即保存する（#880・#478/#535 と
    /// 同じ即時保存方針）。`None`（グループ化しない）も明示的に保存する（グローバル既定で
    /// グループ化しているとき、キーを消す実装だと解除が効かない）。検索結果（`search://`）は毎検索で
    /// キーが変わるため保存しない。`config_repository` 未設定（テスト）なら no-op。
    pub(crate) fn persist_group_role_for_pane(
        state: &WindowState,
        pane_index: usize,
        role: Option<SortRole>,
    ) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_group_role(key, role.map(|r| r.as_config_str().to_string()));
        let _ = repo.save(&config);
    }

    /// 確定した「隠しファイル表示」を、アクティブタブの現在フォルダーへ即保存する（#835・#478/#535 と
    /// 同じ即時保存方針）。検索結果（`search://`）は毎検索でキーが変わり config を肥大させるため保存
    /// しない。`config_repository` 未設定（テスト）なら no-op。
    pub(crate) fn persist_show_hidden_for_pane(state: &WindowState, pane_index: usize, show: bool) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_show_hidden(key, show);
        let _ = repo.save(&config);
    }

    /// 確定した「表示する列（可視カラム）」を、アクティブタブの現在フォルダーへ即保存する（#836・
    /// #478/#535/#835 と同じ即時保存方針）。検索結果（`search://`）は毎検索でキーが変わるため保存
    /// しない。`config_repository` 未設定（テスト）なら no-op。`columns` は基本列の集合で、安定
    /// 文字列（`ColumnId::as_str`）に写して保存する。
    pub(crate) fn persist_visible_columns_for_pane(
        state: &WindowState,
        pane_index: usize,
        columns: &[crate::presentation::itemviews::columns::ColumnId],
    ) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let names: Vec<String> = columns.iter().map(|c| c.as_str().to_string()).collect();
        let mut config = repo.load();
        config.set_folder_visible_columns(key, names);
        let _ = repo.save(&config);
    }

    /// 確定したソートを、アクティブタブの現在フォルダーへ即保存する（#478・クラッシュ耐性のため
    /// ピン留め等と同じ即時保存方針）。検索結果（`search://`）はフォルダーではなく毎検索でキーが
    /// 変わり config を肥大させるため保存しない。`config_repository` 未設定（テスト）なら no-op。
    pub(crate) fn persist_sort_for_pane(state: &WindowState, pane_index: usize, spec: SortSpec) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        // 検索結果は一時ビューのため永続化しない。
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        let (role, descending) = spec.primary();
        config.set_folder_sort(
            key,
            role.as_config_str().to_string(),
            descending,
            spec.secondary_config_strs(),
        );
        let _ = repo.save(&config);
    }

    /// 確定した列幅を、アクティブタブの現在フォルダーへ即保存する（#834・#478/#535/#835 と同じ即時
    /// 保存方針）。`widths` は列 config キー → 96dpi 論理 px。検索結果（`search://`）は毎検索でキーが
    /// 変わり config を肥大させるため保存しない。`config_repository` 未設定（テスト）なら no-op。
    /// `listview_notify_handler` が `ILVN_COLUMN_RESIZED` 受信時に呼ぶため `pub(crate)`。
    pub(crate) fn persist_column_widths_for_pane(
        state: &WindowState,
        pane_index: usize,
        widths: std::collections::BTreeMap<String, i32>,
    ) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_column_widths(key, widths);
        let _ = repo.save(&config);
    }

    /// 起動時（`WM_CREATE`）の初回表示を、指定ペインのアクティブタブへ同期で組み立てる（#1956）。
    ///
    /// ここだけ同期なのは、`WM_CREATE` の時点では完了通知の宛先（`notifier.set_hwnd`）がまだ
    /// 無く、Concurrent レーンへ投げた結果が `HWND=0` で破棄されるため。
    ///
    /// **列挙に失敗したら、空の一覧を「そのフォルダーの中身」として確定させてはいけない。**
    /// この経路は [`Tab::in_flight_listing`] を持たないので
    /// [`handle_list_dir_complete`](Self::handle_list_dir_complete) の `Err` 腕——暗号化書庫の
    /// パスワードプロンプト（#1397）・エラー通知・消失フォルダーの祖先フォールバック（#552）
    /// ——を通らず、握り潰すと**プロンプトもエラーも出ないまま 0 項目**になる。失敗は
    /// [`Tab::initial_listing_failed`] に持ち越し、HWND 確定後に
    /// [`NavigationController::retry_failed_initial_listings`] が通常の再列挙で開き直す。
    ///
    /// [`Tab::in_flight_listing`]: crate::presentation::windows::window_state::Tab::in_flight_listing
    /// [`Tab::initial_listing_failed`]:
    ///     crate::presentation::windows::window_state::Tab::initial_listing_failed
    /// [`NavigationController::retry_failed_initial_listings`]:
    ///     crate::presentation::windows::window_state::NavigationController::retry_failed_initial_listings
    ///
    /// **ネットワークパスは同期列挙を見送る**（#1376）。到達不能なサーバーへの列挙は OS が
    /// 約 21 秒ブロックし、ここは WM_CREATE の中（UI スレッド）なので、その間ウィンドウが出ない。
    /// 見送りは失敗と同じ印（`initial_listing_failed`）と「読み込み中」で表す——開き直しが
    /// 非同期レーンで到達性を確かめて列挙する（失敗ならトースト）ので、必要なのは「あとで
    /// 通常経路で開き直す」という同じ結末だから。この印の読み手は開き直しだけで、
    /// 「失敗」と「見送り」を区別して困る箇所は無い。
    pub fn apply_initial_listing(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let tab = pane.active_tab();
        // 初期同期表示は list_current_visible で未整列のため通常は presorted=false
        // （apply_items_to_pane 側で表示順ソート）。ただし固定配置の合成リスティング
        // （drives:// / cloud://, #656）は FS が既に意図した並びで返すため、
        // preserves_listing_order な FS のときは再ソートを抑止する（セッション復元でこれらを
        // 表示中だと初回フレームだけ並びが崩れるのを防ぐ）。
        let presorted = tab.navigator.get_current_fs().preserves_listing_order();
        // この経路は `StreamingSink` を通らないので、列挙フィルタ（#835 / #1457）を sink 経由で
        // ここに掛ける。掛けないと、復元先に `Thumbs.db` があれば起動直後だけ見えて最初の
        // 再列挙で消える。規則を sink に載せる（`list_current_visible`）のは、再帰する列挙
        // （検索・平坦化）の降下も同じ規則で絞るため（#2338）。
        let listed = if Self::defers_initial_listing(tab.navigator.get_current_path()) {
            None
        } else {
            let visibility = Self::resolve_visibility(state, tab.navigator.get_current_path());
            Some(tab.navigator.list_current_visible(visibility))
        };

        let items = match listed {
            Some(Ok(items)) => items,
            None => {
                log::info!(
                    "ネットワークパスなので起動時の同期列挙を見送る（HWND 確定後に開き直す）"
                );
                state.ui.pane_manager.panes[pane_index]
                    .active_tab_mut()
                    .initial_listing_failed = true;
                Vec::new()
            }
            Some(Err(e)) => {
                log::warn!("起動時の初回列挙に失敗（HWND 確定後に開き直す）: {e}");
                state.ui.pane_manager.panes[pane_index]
                    .active_tab_mut()
                    .initial_listing_failed = true;
                Vec::new()
            }
        };
        let failed = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .initial_listing_failed;
        // #1405: 失敗した起動（開き直しへ引き継ぐ）ではカーソル記憶を引かない——`items` は空で
        // 戻す位置が無く、開き直しの列挙（`NavKind::Replace`）が改めてここを通ることもない
        // （`handle_list_dir_complete` の記憶読み出しは `Replace` を除外している）。
        let remembered = if failed {
            None
        } else {
            let current_path = state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .navigator
                .get_current_path()
                .clone();
            NavigationController::remembered_selection(state, &current_path)
        };
        let _ = Self::apply_items_to_pane_with_memory(
            state, pane_index, items, None, presorted, remembered,
        );
        if failed {
            // 空の一覧を流したので [`apply_items_to_pane`](Self::apply_items_to_pane) が
            // 「このフォルダーは空です」を確定させている（`placeholder_for_listing`）。**それは
            // #1956 の症状そのもの**——開き直しが着地するまでの間、ウィンドウは失敗を空だと
            // 言い続ける。ローカルの権限エラーなら一瞬だが、復元先が NAS なら数十秒その顔で
            // 居座る。開き直しを投げることは確定しているので「読み込み中」へ差し替える。
            //
            // 開き直し（`NavKind::Replace`）自身はこれを立てない——`request_navigation` の
            // #897 の分岐は「別の場所へ移る」ときだけ「読み込み中」にする（同じ場所の再列挙で
            // 一覧が消えるのを避けるため）。だからここで立てるしかない。
            if let Some(lv) = &state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .list_view
            {
                lv.set_placeholder(ViewPlaceholder::Loading);
            }
        }
    }

    /// 起動時の同期列挙を見送るか（#1376）。疑似ルートでない物理パスのネットワーク越しのみ。
    fn defers_initial_listing(path: &VirtualPath) -> bool {
        match path {
            VirtualPath::Physical(p) => {
                !crate::domain::virtual_path::is_pseudo_root_path(p)
                    && crate::infrastructure::network_path::is_network_path(p)
            }
            _ => false,
        }
    }

    /// ナビゲーション成功時に取得済みの items を使って描画する。
    /// `refresh_pane` と異なり `list_current()` を呼ばないため二重取得を防ぐ。
    pub fn apply_items_to_active_pane(
        state: &mut WindowState,
        items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        DirectoryListingController::apply_items_to_pane(
            state,
            state.ui.pane_manager.active_pane_index(),
            items,
            target_name,
            false,
        )
    }

    /// 指定ペインに取得済みの items を描画する（再取得なし）。
    ///
    /// `presorted` が真なら items は既に [`sort_in_display_order`] 済みとして再整列を省く
    /// （#540 Phase 2b: 非同期列挙はワーカースレッドで整列済み）。偽なら従来どおりここで整列する
    /// （同期初期表示など、未整列の入力経路）。
    ///
    /// カーソル記憶（#1405）を戻す先は無い呼び出し（`remembered: None`）へのラッパー。本体は
    /// [`apply_items_to_pane_with_memory`](Self::apply_items_to_pane_with_memory)。
    pub fn apply_items_to_pane(
        state: &mut WindowState,
        pane_index: usize,
        items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
        presorted: bool,
    ) -> Result<(), windows::core::Error> {
        DirectoryListingController::apply_items_to_pane_with_memory(
            state,
            pane_index,
            items,
            target_name,
            presorted,
            None,
        )
    }

    /// [`apply_items_to_pane`](Self::apply_items_to_pane) の本体。`remembered` はカーソル記憶
    /// （#1405）から作った復帰ヒントで、`pending_selection`（越境の着地・再列挙のヒント）が
    /// 無いときの候補として使う。
    ///
    /// **`pending_selection` を優先する。** あちらは「この列挙を投入する前」の表示から採った
    /// ヒントで、同じフォルダーへ戻ってきた再列挙（refresh・複製したタブの初回列挙）に効く。
    /// `remembered` は「以前このフォルダーを訪れたときの記憶」で、別の場所から入ってきた列挙に
    /// しか渡らない——実際には両方が同時に埋まることは無いが、優先順はここで決めておく。
    pub fn apply_items_to_pane_with_memory(
        state: &mut WindowState,
        pane_index: usize,
        mut items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
        presorted: bool,
        remembered: Option<SelectionRestore>,
    ) -> Result<(), windows::core::Error> {
        // FileItemModel を表示順に正規化する（全モデル構築のチョークポイント）。ローカル列挙は
        // FindFirstFileW 順（混在）のため、`..` 先頭・ディレクトリ優先・名前順へ整列し、差分挿入の
        // 二分探索前提も満たす (#538)。非同期列挙はワーカー側で整列済み（`presorted`）なので、
        // ここでは省いて UI スレッドのブロックを避ける。
        if !presorted {
            crate::application::item_model::sort_in_display_order(&mut items);
        }
        // #478: 保存済みソートの解決には config_repository（＝state 不変借用）が要るが、直後に
        // pane を可変借用するため、Arc を先に clone して借用を切っておく（clone は refcount++ で安価）。
        let config_repo = state.services.config_repository.clone();
        // #887: 行装飾器（切り取り薄表示 #872 / 拡張子色 #865）も、pane を可変借用する前に
        // 取り出しておく。
        let decorators = RowDecorators::collect(state);
        // #1771: セクション見出しの一覧の行アイコンはタグの色表を読む。装飾器と同じく
        // pane を可変借用する前に写しを取る（`Arc` の clone で実体は 1 つ）。
        let tag_state = state.ui.tags.clone();
        // #1415: フォルダーサイズの永続キャッシュ。set_model 直後に復元へ使うため、
        // pane を可変借用する前に Arc を clone しておく（config_repo と同じ理由）。
        let folder_size_cache = state.services.folder_size_cache.clone();
        // #2327: 復元で当たった行。一覧を確定し終えたあとで背景の陳腐化確認へ渡す。
        let mut cached_size_hits = Vec::new();
        // モデルの差し替えとカーソルの復帰は**即時フィルターの再適用を挟んで**前後に分かれる
        // （#1407）。カーソルの復帰位置は「フィルター後の表示順」で決めなければならない——
        // ヒントの `index` はフィルター後の表示から採っているので、未フィルターのモデルへ当てると
        // カーソル項目が消えたときに別の行を指し、直後の再適用でその行が隠れれば**カーソルごと
        // 落ちる**。差し替え側で決めた方針をここへ持ち出して、フィルターのあとで当てる。
        let pending_cursor = if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            let tab = pane.active_tab_mut();
            // 新しいモデルで一覧を差し替えるので、進行中の背景ソートは陳腐化する（#540 経路B）。
            // 世代を進めて完了通知を破棄させ、in_flight_sort もクリアする（ジョブは結果破棄で十分）。
            tab.bump_sort_generation();
            tab.in_flight_sort = None;
            // メタデータ全件走査（#1385）も同じ理由で捨てる。結果の安定 ID は旧モデルのもので、
            // 新モデルでは別の項目を指す。
            MetadataSortController::cancel_slot(
                &mut tab.metadata_scan,
                state.services.job_manager.as_ref(),
            );
            // 走査を待つパターンマーク（#2578）は捨てない。同じフォルダーの再列挙なら列挙完了の
            // 走査で当たり、別の場所なら `ensure_metadata_scan` と適用が場所の照合で捨てる。
            // #1049: 選択復帰ヒントは 1 回だけ使う。ここへ来るまでにストリーミング初回バッチの
            // `set_model` が選択を先頭行へ潰しているため、**一覧から読み直してはいけない**
            // （潰れた 0 を「復帰先」と誤認して `..` にカーソルが戻る）。陳腐化したヒントは
            // `handle_list_dir_complete` の入口で既に捨てられている。
            //
            // #1405: `pending_selection` が無ければ、カーソル記憶から作った `remembered` を
            // 使う（呼び出し側の優先順は [`apply_items_to_pane_with_memory`] の doc を参照）。
            let restore = tab
                .pending_selection
                .take()
                .map(|p| p.restore)
                .or(remembered)
                .unwrap_or_default();
            if let Some(lv) = &tab.list_view {
                // 単一ソース化 (#625): 一覧の唯一の保持先はビューの FileItemModel。items は
                // 複製せずそのままモデルへ渡す（旧 current_items への二重保持・全件クローンを廃止）。
                let is_empty = items.is_empty();

                // 表示ロール（名前/サイズ/種別/日時/仮アイコン）の整形は ItemModel 層へ集約する
                // (#480)。列挙直後は仮アイコンで先に描画し、可視範囲のロール解決ジョブ
                // (`RoleResolveJob`) が完了したら `AppMessage::RoleResolved` 経由で実アイコンへ
                // 差し替える（#477）。検索結果（`search://`）なら「場所」列（#653）を有効化する。
                let current_path = tab.navigator.get_current_path().clone();
                // #478: このフォルダーの保存済みソートを解決して初期適用する（無ければ Name 昇順）。
                let saved_sort = config_repo.as_ref().and_then(|repo| {
                    DirectoryListingController::resolve_sort_from_repo(repo.as_ref(), &current_path)
                });
                // #880: グループ表示の基準も同じ経路で復元する。
                let saved_group = config_repo.as_ref().and_then(|repo| {
                    DirectoryListingController::resolve_group_from_repo(
                        repo.as_ref(),
                        &current_path,
                    )
                });
                // #897: 列挙が確定したので「読み込み中」を畳み、0 件なら理由を出す。items が
                // モデルへ move される前に判定する。
                lv.set_placeholder(placeholder_for_listing(&items, &current_path));
                lv.set_model(DirectoryListingController::build_list_model(
                    items,
                    &current_path,
                    saved_sort,
                    saved_group,
                    decorators,
                ));

                // #1415: 永続キャッシュに載っている値をフォルダー行へ復元する（stale 表示）。
                // `seed_roles_updater_for_pane`（後段）より前——並べ替えが起きても、その後の
                // ロール解決の再 seed が今の並びを見て投入される。
                if let Some(cache) = folder_size_cache.as_ref() {
                    cached_size_hits = super::FolderSizeController::apply_cached_sizes(
                        lv.as_ref(),
                        &current_path,
                        cache,
                    );
                }

                // マークとスクロール位置を戻す（#1407）。**カーソルをどこへ戻すかとは独立**に効かせる:
                // 呼び出し側が行き先を名指しする再列挙（監視バッファ溢れのリネーム追従 #546・
                // ファイル操作の完了）も同じフォルダーを開き直しているので、カーソル方針が
                // `Restore` かどうかでマークの生き死にが変わってはいけない。
                //
                // **フィルターの再適用より前**に置く: `set_filter` は「フィルターが無いものとした
                // 全選択」を安定 ID で控える（#642）ので、未フィルターのモデルへ先に戻しておけば、
                // 絞り込みで隠れる行のマークも控えに乗り、解除したときに戻ってくる。あとから戻すと
                // 見えている行のぶんしか復元できない。
                if !restore.checked_paths.is_empty() {
                    lv.set_checks_by_path(&restore.checked_paths);
                }
                if let Some(offset) = restore.scroll_offset {
                    lv.set_scroll_offset(offset);
                }

                // カーソルの行き先を決める（`restore` の実体パス・名前・位置はここで使い切る）。
                //
                // 越境の着地（#1408）が最優先。あちらは「隣のフォルダーへ送った」結果なので、
                // 行き先は端の**ファイル**で決まっており、名前でも位置でも表せない。
                let strategy = if let Some(pending) = tab.pending_advance_landing.take() {
                    match pending.landing {
                        AdvanceLanding::FirstFile => SelectionStrategy::FirstFile,
                        AdvanceLanding::LastFile => SelectionStrategy::LastFile,
                    }
                } else if let Some(target) = target_name {
                    if target.is_empty() {
                        SelectionStrategy::Index(0)
                    } else {
                        SelectionStrategy::Name(target.to_string())
                    }
                } else {
                    SelectionStrategy::Restore(restore)
                };

                // セクション見出しの一覧（クラウド #656 / タグ #1318）は SVG を行アイコンへ。
                DirectoryListingController::apply_section_listing_icons(tab, &tag_state);

                pane.update_active_tab_text();
                Some((strategy, is_empty))
            } else {
                None
            }
        } else {
            None
        };

        // モデル再構築後のフィルターモード処理（#644）。同一ディレクトリの refresh（ファイル操作
        // 完了・監視）なら未フィルターの新モデルへ照合語を再適用して維持し、別ディレクトリへの
        // ナビゲーションなら畳む。フィルターは現フォルダー内の transient な絞り込み（#642）。
        // アクティブペインに限らず呼ぶ——モードは始めたペインに結びついていて（#2216）、
        // どのペインの再構築が関係するかはコントローラー側が起点で決める。
        crate::presentation::windows::window_state::OmnibarController::on_model_rebuilt(
            state,
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            pane_index,
        );

        // カーソルの復帰は**フィルター再適用後の表示順**で決める（#1049 / #1407）。保存済みソート
        // （#478）は `build_list_model` がモデルへ適用するため、列挙側の items（Name 昇順）で
        // 決めると非既定ソートのフォルダーで別の行を選んでしまう（PR #1053 レビュー P2）。
        if let Some((strategy, is_empty)) = &pending_cursor
            && !*is_empty
            && let Some(lv) = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .and_then(|pane| pane.active_tab().list_view.as_ref())
        {
            let index_to_select = strategy.resolve_in_view(lv.as_ref());
            lv.set_selected_item(index_to_select);
            lv.ensure_visible(index_to_select);
        }

        if pane_index == state.ui.pane_manager.active_pane_index() {
            StatusUiController::update_ui_state(state);
            StatusUiController::update_status_bar(state);
        }

        // ホーム（`home://`, #681）かどうかでビューを入れ替える。ナビゲーション・refresh は
        // すべてここを通るので、遷移で表示が食い違わない唯一の同期点になる。
        super::HomeController::sync(
            state,
            state
                .ui
                .main_window
                .unwrap_or(windows::Win32::Foundation::HWND(std::ptr::null_mut())),
            pane_index,
        );

        // 可視範囲ロール解決（アイコン）に当タブの items を登録し、
        // 現在の viewport で先頭の解決ジョブを投入する。タブが非アクティブで
        // ListView が非表示でも、ViewportRange::default()（空）で set_items のみ行い、
        // 後でアクティブ化したタイミングで実際の可視範囲が `update_viewport` 経由で投入される。
        RolesController::seed_roles_updater_for_pane(state, pane_index);

        // 保存済みのソート指定がメタデータなら、列挙が確定したここで未走査分の全件走査を起こす
        // （#1385）。ストリーミングの途中バッチでは起こさない（#533）。
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        {
            MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        }

        // アイテム状態オーバーレイ（#479）を背景で集め直す。列挙が確定したここで起こすので、
        // ナビゲーション・F5・ファイル操作後の再列挙のいずれでも新しい状態になる
        // （ソートや絞り込みのようにモデルを組み直すだけの経路では走らせない——フォルダーの
        // 中身が変わっていないのに `git` を起こす理由が無い）。
        super::OverlayController::refresh_for_pane(state, pane_index);

        // #2327: `≈` で復元した行が今も正しいかを背景の直接 stat で確かめる（当たりが無ければ
        // 前の確認を止めるだけ）。
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        {
            super::FolderSizeController::begin_stale_check(
                state,
                pane_index,
                tab_index,
                cached_size_hits,
            );
        }

        // 一覧が入れ替わったのでプレビューを新しい一覧の対象へ合わせ直す（#1569）。選択の移動で
        // 飛ぶ `ILVN_COMMAND_TARGET_CHANGED` は表示 index の差分でしか飛ばず、`IDM_NAV_UP` の
        // ように移動前後で index が一致すると 1 度も飛ばない＝移動前のファイルのプレビューが残る。
        // 出すものが変わらなければ `update_for_selection` 側で弾かれるので、同じフォルダーの
        // 再列挙（F5 / ファイル監視）でジョブを投げ直すことはない。
        //
        // アクティブペインに限るのは、背景ペインの再列挙にプレビューを奪わせないため。
        if pane_index == state.ui.pane_manager.active_pane_index() {
            super::PreviewController::update_for_selection(state, pane_index);
        }

        Ok(())
    }

    /// セクション見出しの一覧（クラウド `cloud://` #656 / タグ `tag://` #1318）に、行アイコンの
    /// SVG を直接適用する。疑似パスはロール解決だと汎用フォルダーアイコンに落ちるため、ツリーと
    /// 同じ SVG を当てる（該当項目は `seed_roles_updater_for_pane` が解決対象から外す）。
    ///
    /// どの行にどの絵をどの色で当てるかは
    /// [`section_listing_icon`](crate::presentation::utils::section_listing_icon) が唯一の
    /// 決定点で、**ツリーの「タグ」節の子（`TreeController::tag_node_icon`）と同じ答えを見る**
    /// （#1771）。解決層の除外判定はその中の `section_listing_svg_id` を共有する。
    ///
    /// `tags` はタグの色表（#1771）。ペインを借用する前に呼び出し側が写しを取る。
    /// **テーマが変わったら呼び直しが要る**——ここで登録した iIcon は焼き付けた色のままで、
    /// 色表を組み直しても差し替わらない（`LayoutController::apply_theme_all` が通す）。
    pub(super) fn apply_section_listing_icons(
        tab: &crate::presentation::windows::window_state::tab::Tab,
        tags: &crate::presentation::itemviews::tag_badges::TagState,
    ) {
        let current = tab.navigator.get_current_path().clone();
        // 対象の一覧でなければ行を 1 つも見ない。ここは列挙のたびに走るので、通常のフォルダー
        // （10 万件ありうる）で全行を舐めさせない（#1266 のホットパス規律）。
        if !crate::presentation::utils::is_section_listing(&current) {
            return;
        }
        let Some(lv) = &tab.list_view else {
            return;
        };
        let mut targets: Vec<(usize, crate::presentation::utils::SectionListingIcon)> = Vec::new();
        lv.for_each_item(&mut |_i, stable_id, item| {
            if let Some(spec) = crate::presentation::utils::section_listing_icon(
                &current,
                &item.path.to_string_lossy(),
                tags,
            ) {
                targets.push((stable_id, spec));
            }
        });
        for (stable_id, spec) in targets {
            // 同一リソース・同一色はビュー内でキャッシュされ 1 回だけ登録される（成長しない）。
            let icon = lv.custom_icon_from_svg(spec.res_id, spec.tint);
            if icon >= 0 {
                // カスタム（SVG）アイコンにシェルのオーバーレイは付かない（#898）。
                lv.apply_resolved_icon(
                    stable_id,
                    crate::application::item_model::IconRef::plain(icon),
                );
            }
        }
    }

    /// 暗号化書庫を鍵なしで開けなかった列挙に対し、鍵を尋ねる**唯一の場所**（#1397）。
    ///
    /// 開き直しを起こしたなら `Ok(())`（呼び出し元はエラー表示へ進まない）。対象の書庫に
    /// たどり着けなかったときは `Err` で受け取ったエラーをそのまま返し、従来どおりの
    /// エラー表示へ落とす。
    /// 鍵を尋ねるべきなら、プロンプトを**投函して** `Ok(())`。尋ねないなら `Err(e)` で
    /// エラーをそのまま返す（呼び出し元が通常の失敗として処理する）。
    ///
    /// **ここでは開かない**（#1942）。呼び出し元（[`Self::handle_list_dir_complete`]）は
    /// `&mut WindowState` を握っており、プロンプトのモーダルループはその借用と重なる。
    /// 開くのは [`Self::open_archive_password`]。
    ///
    /// # 通る鍵か分かる前に預ける
    ///
    /// 展開側（`with_archive_password`）は**通った鍵しか預けない**が、こちらは預けてから
    /// 開き直すしかない——鍵を試す手段が「もう 1 度列挙する」ことそのものだからである。
    /// 打ち間違いが残らないのは、次の失敗が [`AppError::ArchivePasswordIncorrect`] で戻り、
    /// **尋ねる直前に預かりを捨てる**ため。捨てないと、間違えた鍵がその書庫に貼り付いて
    /// 一覧もプレビューも失敗し続ける。
    ///
    /// **捨てるのはここではなく [`Self::open_archive_password`]**（#1961）。ここで捨てると、
    /// 同じ書庫を先に尋ねた別ペインの正しい鍵まで消える——左右の再列挙が前後してずれた回に、
    /// 遅れて戻った側の失敗が「たった今預けられた鍵」を巻き添えにする。
    ///
    /// # ループしない
    ///
    /// 1 回の失敗につきプロンプトは 1 回で、開き直すのは利用者が入力を確定したときだけ。
    /// 間違え続ければ何度でも訊かれるが、毎回クリックを挟むので自動では回らない。
    ///
    /// # 失敗したタブがそのペインのアクティブでなければ何もしない
    ///
    /// 開き直しに使う [`NavigationController::navigate_to_path`] が動かすのは**そのペインの
    /// アクティブタブ**で、失敗した `tab_idx` を指定して投げ直す入口は無い（PR#1649 レビュー P2）。
    /// タブ A で暗号化書庫を開き、列挙中にタブ B へ切り替えると、A の失敗で出したプロンプトの
    /// 答えで **B が A の行き先へ飛ぶ**。鍵は預かるので、そのタブへ戻って開き直せば効く。
    fn begin_password_prompt(
        state: &mut WindowState,
        window: HWND,
        job_id: crate::application::job_manager::JobId,
        pane_idx: usize,
        tab_idx: usize,
        requested_path: &VirtualPath,
        error: AppError,
    ) -> Result<(), AppError> {
        let VirtualPath::Archive { archive_path, .. } = requested_path else {
            return Err(error);
        };
        // **鍵は書庫 1 つずつ違う**ので、キーは「根の物理書庫」ではなく開こうとしている書庫の
        // 同一性（#1972）。根で預けると、内側の書庫の鍵が provider へ届かないうえ、外側の鍵と
        // 内側の鍵が同じ書庫として畳まれ（#1961 の重複排除）、プロンプトに出る名前も最外殻に
        // なる。エンコーディング（#1502）が根で正しいのとは用途が違う。
        let Some(archive) = crate::application::archive_password::identity_of(archive_path) else {
            return Err(error);
        };

        // **この列挙は、同じ書庫のプロンプトが決着した時点で既に走っていたか**
        // （PR#1971 レビュー P1）。走っていたなら決着より前の鍵で走り切っているので、同じ問いを
        // 立て直してはいけない。判定に預かりの値を使わない理由は
        // [`ArchivePasswordRequest::predates_answer`] に書いたとおり。
        let predates_answer = match state.ui.archive_prompt.take_settled(job_id, &archive) {
            // 中断された直後。**尋ね直さず表示だけ**にする——利用者は既に「要らない」と答えて
            // おり、知らせるのも中断したその 1 回きりでよい。アクティブでないタブにも見せる
            // ので、下の「アクティブか」の判定より前に済ませる。
            Some(PromptOutcome::Declined) => {
                Self::report_listing_failure_with(
                    state,
                    window,
                    pane_idx,
                    tab_idx,
                    requested_path,
                    error,
                    FailureNotice::PlaceholderOnly,
                );
                return Ok(());
            }
            Some(PromptOutcome::Answered) => true,
            None => false,
        };

        if state.ui.pane_manager.panes[pane_idx].active_tab_index() != tab_idx {
            return Err(error);
        }

        // 「まだ尋ねていない」と「尋ねた答えが違った」で文言を変える。同じ文言のまま出し直すと、
        // 入力が届いていないのか間違っていたのかを区別できない。判定は呼び出し元と同じく
        // [`AppError::root_cause`] 越しに行う（#1802。片方だけ剥がすと文言が入れ替わる）。
        let retry = matches!(error.root_cause(), AppError::ArchivePasswordIncorrect(_));
        // 通らなかった鍵を捨てるのは配送側（尋ねる直前）で、ここでは捨てない——ここで捨てると、
        // **同じ書庫を先に尋ねた別ペインの正しい鍵まで消える**。左右の再列挙が前後してずれた回に
        // 起こり、消えたぶんは尋ね直しになるうえ、まだ開いていなかった側の開き直しも鍵を失う。

        let archive_name = archive.display_name();
        // 投函できなければ尋ねられない。**そのまま戻ってはいけない**——呼び出し元は「尋ねた」
        // と解して失敗の表示を飛ばすので、一覧が「読み込み中」のまま固まる（#897 が塞いだ形）。
        // 載せたエラーを返してもらい、尋ねなかったときと同じ経路へ落とす。
        let posted = try_post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::ArchivePassword {
                request: Box::new(ArchivePasswordRequest {
                    archive,
                    archive_name,
                    retry,
                    predates_answer,
                    pane_idx,
                    view_id: state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id,
                    requested_path: requested_path.clone(),
                    error,
                }),
            }),
        );
        if let Err(AppMessage::ShowModalDialog(ModalDialogKind::ArchivePassword { request })) =
            posted
        {
            return Err(request.error);
        }
        Ok(())
    }

    /// 書庫の鍵を尋ね、入力されたら開き直す（[`ModalDialogKind::ArchivePassword`] の配送先,
    /// #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——ダイアログサービスを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、鍵を預けて開き直す。**中断されたら、尋ねなかったときと
    ///    同じ失敗の見せ方へ落とす**（`error` を連れてきているのはこのため。プレースホルダーを
    ///    立てずに戻ると「読み込み中」のまま固まる, #897）。
    ///
    /// [`ModalDialogKind::ArchivePassword`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::ArchivePassword
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub(crate) unsafe fn open_archive_password(window: HWND, request: ArchivePasswordRequest) {
        use crate::presentation::windows::window_state::NavigationController;

        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        // **同じ書庫を今尋ねている最中なら、その答えを待つ**（#1961）。デュアルペインで左右とも
        // 同じ暗号化書庫を開くと 2 件が同時に積まれ、1 枚目のモーダルループが 2 件目をその場で
        // 配送する——ここで待たせないと、同じ書庫の同じ鍵を 2 回入力させることになる。
        //
        // **どのタブへ見せるかの判断より先に**待たせる。答えが出るまでにタブは動きうるし、
        // 動いていたときの見せ方（`settle_waiting`）は答えが出てからでないと決められない。
        let Some(request) = state.ui.archive_prompt.enqueue(request) else {
            return;
        };

        // 投函してから配送されるまでの間にタブが動きうる（#1942 レビュー P2）。**尋ねてよいのは
        // 失敗した当のタブが今もそのペインのアクティブであるときだけ**——`navigate_to_path` が
        // 動かすのはペインのアクティブタブなので、切り替わっていれば別のタブを書庫へ飛ばす。
        // 尋ねられないなら、尋ねなかったときと同じ失敗の見せ方へ落とす。
        match Self::active_tab_by_view_id(state, request.pane_idx, request.view_id) {
            TabLookup::Active(_) => {}
            TabLookup::Inactive(tab_idx) => {
                Self::report_listing_failure(
                    state,
                    window,
                    request.pane_idx,
                    tab_idx,
                    &request.requested_path,
                    request.error,
                );
                return;
            }
            // タブごと閉じられた。見せる相手が居ないので黙って畳む（鍵も預からない
            // ——利用者はまだ 1 文字も入力していない）。
            TabLookup::Gone => return,
        }

        // **鍵が預けられた時点で既に走っていた列挙の失敗なら、尋ねずに開き直す**（#1961）。
        // それは同じ書庫を先に尋ねた別ペインが答えたぶんに間に合わなかっただけで、尋ね直すのは
        // 同じ鍵を 2 回入力させることに他ならない。展開側（`JobArchivePassword::password`）の
        // 「覚えている鍵があるあいだは尋ねない」と同じ規律を、一覧の側にも通す。
        //
        // 判定に**預かりの値を使わない**理由は [`ArchivePasswordRequest::predates_answer`] に
        // 書いたとおり（PR#1971 レビュー P1）。印は 1 度使うと消えるので、開き直した先がまた
        // 失敗すれば——そちらは新しい鍵で走ったジョブなので——今度は尋ねる側へ落ちる。
        if request.predates_answer
            && state
                .services
                .archive_password
                .password_for_identity(&request.archive)
                .is_some()
        {
            let ArchivePasswordRequest {
                pane_idx,
                requested_path,
                ..
            } = request;
            NavigationController::navigate_to_path_as_fallback(
                state,
                window,
                pane_idx,
                requested_path,
                None,
            );
            return;
        }

        let ArchivePasswordRequest {
            archive,
            archive_name,
            retry,
            pane_idx,
            view_id,
            requested_path,
            error,
            ..
        } = request;
        // **通らなかった鍵は捨ててから尋ねる**（#1397 の規律。捨てる場所を投函時からここへ移した
        // のは #1961）。捨てないと、間違えた鍵がその書庫に貼り付いて一覧もプレビューも失敗し
        // 続ける。ここへ来た `retry` の要求は**預けられた後に走った列挙**の失敗なので（前から
        // 走っていたぶんは上で開き直している）、今の預かりがその通らなかった鍵そのものである。
        if retry {
            state.services.archive_password.set(&archive, None);
        }
        // ここから先は**開く**。控えるのは開く直前で、上の早期 return には印を残さない
        // （残すと、尋ねていないプロンプトを後続が待ち続ける）。
        state.ui.archive_prompt.begin(&archive);
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        // h_font に null を渡すとダイアログ側が既定フォント（Body 14px）を作る。
        let prompt = if retry {
            crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Retry
        } else {
            crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
        };
        let password = dialog_service.show_archive_password_dialog(
            window,
            &archive_name,
            prompt,
            windows::Win32::Graphics::Gdi::HFONT(std::ptr::null_mut()),
        );

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        // 開いている間に届いた同じ書庫の後続を引き取る（#1961）。**取り出しはここ 1 か所**で、
        // 以下のどの結末でも同じ答えを配る。
        let waiting = state.ui.archive_prompt.finish(&archive);
        // モーダルループも `AppMessage` を配送するので、ここでも引き直す。
        let lookup = Self::active_tab_by_view_id(state, pane_idx, view_id);
        let Some(password) = password else {
            if let TabLookup::Active(tab_idx) | TabLookup::Inactive(tab_idx) = lookup {
                Self::report_listing_failure(
                    state,
                    window,
                    pane_idx,
                    tab_idx,
                    &requested_path,
                    error,
                );
            }
            for follower in waiting {
                Self::settle_waiting(state, window, follower, false);
            }
            // **中断も決着である**（PR#1971 レビュー P1）。まだ走っている同じ書庫の列挙へ
            // 引き継がせないと、遅れて届いた失敗が同じ問いをもう一度立て、知らせも 2 回になる。
            Self::mark_settled_for(state, &archive, PromptOutcome::Declined);
            return;
        };
        // **鍵は預ける。** 開き直せなくても、そのタブへ戻ったときや他の入口（プレビュー・
        // 内容検索）でそのまま効く（`begin_password_prompt` の「通る鍵か分かる前に預ける」）。
        state
            .services
            .archive_password
            .set(&archive, Some(password));
        // **預けた瞬間に走っていた列挙を控える**（PR#1971 レビュー P1）。それらは預けられる前の
        // 鍵で走り切っているので、遅れて失敗が届いても尋ね直さない。控えるのは開き直しを投入
        // する**前**——投入し直したジョブは新しい鍵で走るので、失敗したなら本当に尋ねるしかない。
        Self::mark_settled_for(state, &archive, PromptOutcome::Answered);
        if matches!(lookup, TabLookup::Active(_)) {
            NavigationController::navigate_to_path_as_fallback(
                state,
                window,
                pane_idx,
                requested_path,
                None,
            );
        }
        for follower in waiting {
            Self::settle_waiting(state, window, follower, true);
        }
    }

    /// 明示コマンド（#2177）が `archive` の鍵を尋ね始める印を付ける。
    ///
    /// 列挙の失敗から来るプロンプト（[`Self::open_archive_password`]）と**同じ台帳**
    /// （`ArchivePromptState`）に載せるのは、開いている間に同じ書庫の列挙が失敗して届いても
    /// 2 枚目を開かず後続として積ませるため（#1961 と同じ形）。閉じるのは
    /// [`Self::settle_explicit_prompt`] で、**必ず対で呼ぶ**——開いたままにすると、その書庫の
    /// 失敗が永久に後続へ積まれて誰にも配られない。
    pub(crate) fn begin_explicit_prompt(
        state: &mut WindowState,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
    ) {
        state.ui.archive_prompt.begin(archive);
    }

    /// 明示コマンド（#2177）の鍵の入力が決着した——列挙の失敗から来るプロンプトと**同じ
    /// 後始末**をする。
    ///
    /// 1. 台帳を閉じて、開いている間に届いた同じ書庫の後続を引き取る。
    /// 2. **決着した瞬間に走っていた列挙**へ結末を引き継がせる（[`Self::mark_settled_for`]）。
    ///    鍵が入ったなら、その列挙は預けられる前の鍵で走り切っているだけなので、失敗が届いても
    ///    尋ね直さず今の預かりで開き直す。中断なら尋ね直さず表示だけにする。
    /// 3. 後続を答えのとおりに捌く（[`Self::settle_waiting`]）。
    ///
    /// 呼ぶ順は**鍵を預けた後**（`answered` のとき）。先に呼ぶと、後続の開き直しが鍵なしで走る。
    pub(crate) fn settle_explicit_prompt(
        state: &mut WindowState,
        window: HWND,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
        answered: bool,
    ) {
        let waiting = state.ui.archive_prompt.finish(archive);
        let outcome = if answered {
            PromptOutcome::Answered
        } else {
            PromptOutcome::Declined
        };
        Self::mark_settled_for(state, archive, outcome);
        for follower in waiting {
            Self::settle_waiting(state, window, follower, answered);
        }
    }

    /// `archive` のプロンプトの決着を、**今まだ走っている列挙**へ引き継がせる
    /// （PR#1971 レビュー P1）。
    ///
    /// 呼ぶのは決着した 2 か所（鍵が入力された／中断された）だけ。**どちらも呼ぶ**——中断側で
    /// 呼び忘れると、遅れて届いた失敗が同じ問いをもう一度立てる。明示コマンド（#2177）の決着は
    /// [`Self::settle_explicit_prompt`] 経由でここへ来る。
    fn mark_settled_for(
        state: &mut WindowState,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
        outcome: PromptOutcome,
    ) {
        let in_flight: Vec<crate::application::job_manager::JobId> = state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|pane| pane.tabs.iter())
            .filter_map(|tab| tab.in_flight_listing)
            .collect();
        state
            .ui
            .archive_prompt
            .mark_settled(archive, &in_flight, outcome);
    }

    /// 答えの出たプロンプトを待っていた後続 1 件を捌く（#1961）。
    ///
    /// 見せ方は尋ねた 1 件と揃える——鍵が入ったなら開き直し、中断されたなら
    /// [`Self::report_listing_failure`] と同じ失敗の表示へ落とす。タブの引き直しも同じで、
    /// アクティブでなければ開き直さない（`navigate_to_path` が動かすのはアクティブタブ）。
    ///
    /// # 知らせるのは尋ねた 1 件だけ
    ///
    /// 後続は**一覧のプレースホルダーだけ**を立てる。同じ書庫の同じ失敗なのでメッセージ
    /// ボックスがペインの数だけ出る意味は無く、実測でも 2 枚出ていた（#1961）。
    fn settle_waiting(
        state: &mut WindowState,
        window: HWND,
        request: ArchivePasswordRequest,
        answered: bool,
    ) {
        use crate::presentation::windows::window_state::NavigationController;

        let ArchivePasswordRequest {
            pane_idx,
            view_id,
            requested_path,
            error,
            ..
        } = request;
        let tab_idx = match Self::active_tab_by_view_id(state, pane_idx, view_id) {
            TabLookup::Active(tab_idx) => {
                if answered {
                    NavigationController::navigate_to_path_as_fallback(
                        state,
                        window,
                        pane_idx,
                        requested_path,
                        None,
                    );
                    return;
                }
                tab_idx
            }
            TabLookup::Inactive(tab_idx) => tab_idx,
            // タブごと閉じられた。見せる相手が居ない。
            TabLookup::Gone => return,
        };
        Self::report_listing_failure_with(
            state,
            window,
            pane_idx,
            tab_idx,
            &requested_path,
            error,
            FailureNotice::PlaceholderOnly,
        );
    }

    /// `view_id` のタブを引き直す（#1942 レビュー P2）。
    ///
    /// モーダルを跨いだ後の添字は信用できない——タブが閉じられていれば**別のタブを指すか
    /// 範囲外**になる。ID で引き直したうえで、そのペインのアクティブかどうかまで返す。
    fn active_tab_by_view_id(
        state: &WindowState,
        pane_idx: usize,
        view_id: crate::application::roles_updater::ViewId,
    ) -> TabLookup {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_idx) else {
            return TabLookup::Gone;
        };
        let Some(tab_idx) = pane.tabs.iter().position(|tab| tab.view_id == view_id) else {
            return TabLookup::Gone;
        };
        if pane.active_tab_index() == tab_idx {
            TabLookup::Active(tab_idx)
        } else {
            TabLookup::Inactive(tab_idx)
        }
    }

    /// 列挙の失敗を画面へ出す（#552 / #897 / #1310）。
    ///
    /// [`Self::handle_list_dir_complete`] の失敗分岐そのもの。書庫の鍵を尋ねて中断されたときも
    /// ここへ落とす（[`Self::open_archive_password`]）ので、**尋ねた場合と尋ねなかった場合で
    /// 見え方が変わらない**。
    fn report_listing_failure(
        state: &mut WindowState,
        window: HWND,
        pane_idx: usize,
        tab_idx: usize,
        requested_path: &VirtualPath,
        e: AppError,
    ) {
        Self::report_listing_failure_with(
            state,
            window,
            pane_idx,
            tab_idx,
            requested_path,
            e,
            FailureNotice::Notify,
        );
    }

    /// [`Self::report_listing_failure`] の本体。知らせるかどうかだけを呼び出し元に選ばせる
    /// （#1961。同じ失敗を複数のペインが抱えているとき、知らせるのは 1 件だけにする）。
    fn report_listing_failure_with(
        state: &mut WindowState,
        window: HWND,
        pane_idx: usize,
        tab_idx: usize,
        requested_path: &VirtualPath,
        e: AppError,
        notice: FailureNotice,
    ) {
        // 列挙失敗が「表示中ローカルフォルダー自身の消失」由来なら、エラーダイアログを
        // 出さず最寄りの祖先へフォールバックする (#552)。BackSpace で削除済み親へ移動
        // しようとしたケース等。それ以外（権限・ネットワーク等で表示元は健在）は従来
        // どおりエラー表示する。
        // ただし到達不能の失敗では呼ばない（#1376）。これは UI スレッドで表示中パスに
        // `GetFileAttributesW` を掛けるので、プローブで速く失敗させても SMB の否定キャッシュは
        // 冷えたままで、ここで初回約 21 秒 UI が止まる。到達不能は「消えた」の根拠にもならない。
        let displayed_is_network = state
            .ui
            .pane_manager
            .panes
            .get(pane_idx)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
            })
            .is_some_and(|p| crate::infrastructure::network_path::is_network_path(p));
        if !skips_self_deletion_probe(&e, displayed_is_network)
            && DirWatcherController::handle_self_deletion(state, window, pane_idx)
        {
            return;
        }
        // #897: 「読み込み中」のまま固まらないよう、失敗の事実と要因をビューへ渡す。
        // ただし出すのは**失敗した列挙がそのタブの表示中パスのものだったとき**だけ
        // （新規タブで開いた直後・表示中フォルダーの再列挙が失敗した場合）。別の場所へ
        // 移ろうとして失敗したケースでは navigator をコミットしないので表示中の一覧は
        // 健在で、そこへエラーを重ねると「見えているフォルダーが壊れた」と誤解させる。
        // 実害のある取り違えなので、パス一致を条件にする。同定は config 層と同じ
        // canonical URL で行う（`VirtualPath` の直接比較はドライブ相対表記などで
        // 取りこぼす, #958）。
        // ここは失敗分岐の合流点で、**モーダルを跨いだ後にも呼ばれる**（#1942 の鍵のプロンプト）。
        // 呼び出し元は `view_id` で引き直した添字を渡すが、範囲外を添字して落ちる形は残さない
        // ——見せる相手が居ないなら畳む。
        if state
            .ui
            .pane_manager
            .panes
            .get(pane_idx)
            .and_then(|pane| pane.tabs.get(tab_idx))
            .is_none()
        {
            return;
        }
        let displays_failed_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
            .navigator
            .get_current_path()
            .to_canonical_url()
            == requested_path.to_canonical_url();

        // 監視を持たない FS（クラウド・接続型）で、表示中フォルダー自身の列挙が
        // 「確かに無い」で失敗したとき (#1310)。上のローカル経路と同じく祖先へ移るが、
        // 祖先探索がサービスへの往復になるため判定ごと背景へ出す（その場で畳める
        // `handle_self_deletion` には乗らない）。通信断・認証切れは `Unknown` に倒れて
        // ここへ来ないので、従来どおりエラーになる。
        //
        // **エラー通知を伏せるのは確認を起こせたときだけ。** 起こせなかった（既に確認中・
        // ルート表示など）のに黙ると、失敗が何処にも出ないまま「読み込み中」で固まる。
        let probing_self_deletion = displays_failed_path
            && crate::presentation::utils::presence_from_app_error(&e).is_missing()
            && DirWatcherController::begin_existence_probe(state, window, pane_idx);

        let tab = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
        let placeholder = if displays_failed_path {
            // 解決済みの文字列ではなくキーと引数を渡す（#1652）。プレースホルダーは
            // 再描画のたびに読まれるので、ここで解決すると言語切り替えに追随しない。
            ViewPlaceholder::Error {
                key: e.message_key(),
                args: e.message_args(),
            }
        } else {
            // 移動失敗。表示は元のフォルダーのままなので、その確定状態へ戻す。
            placeholder_for_displayed(tab)
        };
        if let Some(lv) = &tab.list_view {
            lv.set_placeholder(placeholder);
        }
        // 自己削除の確認中でも**プレースホルダーは立てたまま**にする（伏せるのは通知だけ）。
        // 「読み込み中」に差し替えると、確認が健在・判定不能に転んだとき——例えば列挙は
        // 404 でも直後の `get_item` が通ってしまった場合——回転し続けて終わる。祖先へ移れば
        // その列挙が畳むので、出るのは一瞬。
        if probing_self_deletion {
            return;
        }
        // 同じ失敗を先に知らせた相手が居るなら、ここは表示だけで終える（#1961）。
        if matches!(notice, FailureNotice::PlaceholderOnly) {
            return;
        }
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, &e);
    }

    /// `AppMessage::ListDirComplete` を受けて、対象タブに列挙結果を反映する。
    ///
    /// `Tab.in_flight_listing == Some(job_id)` のタブを全ペイン/タブから特定し、
    /// 一致が無ければ古い結果として破棄する (タブ削除済み・別ジョブで上書き・キャンセル後通知)。
    /// 成功時のみ Navigator の状態をコミットし、active tab なら ListView を再描画する。
    pub fn handle_list_dir_complete(
        state: &mut WindowState,
        window: HWND,
        completion: crate::application::job_manager::ListDirCompletion,
    ) {
        let crate::application::job_manager::ListDirCompletion {
            job_id,
            path: requested_path,
            result,
            ..
        } = completion;

        // 全 pane/tab を走査し、in_flight_listing == Some(job_id) のタブを特定する。
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.in_flight_listing == Some(job_id))
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };

        // ストリーミング初回バッチで navigator を既に確定済みか (#557)。`streaming_listing`
        // はアクティブ可視タブで初回バッチを描画したときのみ立つため、これが立っていれば
        // `begin_navigation` も実行済み。クリア前に捕捉する。
        let early_committed =
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing == Some(job_id);

        // in_flight をクリアしてから結果処理へ進む。逐次表示の追跡もここで終える
        // （成功時は apply_items_to_pane が全件で最終モデルを作り直す, #533）。
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].in_flight_listing = None;
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing = None;
        // タブのスピナー（#679）を止める。成否・キャンセルに関わらず列挙はここで終わる。
        state.ui.pane_manager.panes[pane_idx].sync_tab_loading();

        // #1049: 選択復帰ヒントはこのジョブに紐づいたものだけが有効。別ジョブのもの（refresh を
        // 投入した直後に別フォルダーへ遷移した等）はここで捨て、`apply_items_to_pane` が
        // 遷移先で誤って復帰させないようにする。
        {
            let tab = &mut state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
            if !matches!(&tab.pending_selection, Some(p) if p.job == job_id) {
                tab.pending_selection = None;
            }
            // 越境の着地点（#1408）も同じ規則で捨てる。投げたナビゲーションが失敗すると
            // `apply_items_to_pane` へ到達しないまま着地点だけが残り、**そのタブの次の列挙**が
            // それを食ってカーソルが端のファイルへ飛ぶ。横取り（旧フォルダーの監視由来の
            // 再列挙が先に確定する）も同じ照合で防げる。
            if !matches!(&tab.pending_advance_landing, Some(p) if p.job == job_id) {
                tab.pending_advance_landing = None;
            }
            // ドライブ記憶（#1350）の退避印も同じ規則で捨てる。別ジョブの完了（このタブへ
            // 先に別の遷移が投入された等）が紐づいたジョブでなければ陳腐化として捨てる。
            if !matches!(&tab.pending_drive_fallback, Some(p) if p.job == job_id) {
                tab.pending_drive_fallback = None;
            }
        }

        // 列挙が**成功しなかった**（失敗・取消・鍵の問い合わせ）なら、越境の着地点（#1408）は
        // ここで消費して落とす。成功時は `apply_items_to_pane` が食うが、失敗時は誰も食わず
        // 残る——残ると `SlideshowController::advance_in_progress` がこの印を見続け、走行中の
        // 表示のまま全 tick を永久に捨てる（PR#2077 レビュー P2）。スライドショーの越境なら
        // 走行そのものも止める（エラーは下の `report_listing_failure` が出すので無言。次の tick
        // に任せると同じ隣へ同じ失敗を繰り返す）。この時点で残っている着地点は上の照合を通った
        // ＝このジョブのものだけ。
        // 止めるのは**その着地を投げた走行**だけ（`stop_run`）。利用者が止めて始め直した後に
        // 前の走行の列挙が失敗して届くことがあり、走行を照合せずに止めると今の走行が巻き添えになる。
        if result.is_err()
            && let Some(landing) = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .pending_advance_landing
                .take()
            && let AdvanceOrigin::Slideshow(run) = landing.origin
        {
            SlideshowController::stop_run(state, run, StopReason::Silent);
        }

        let prepared = match result {
            Ok(p) => p,
            Err(AppError::OperationCancelled) => {
                // ドライブ記憶（#1350）の退避印は、取消では使わずただ捨てる（次のジョブへ
                // 引き継がない。上の照合ブロックは別ジョブしか落とさないため、このジョブの
                // ぶんはここで明示的に落とす）。
                state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].pending_drive_fallback = None;
                return;
            }
            Err(e) => {
                // ドライブ記憶（#1350）: 記憶先が**確かに無い**（`PathNotFound`）なら、記憶を
                // 消してルートへ退避する。パスワードプロンプト（#1397）より前に判定する。
                //
                // 退避するのは「確かに無い」ときだけ。切断された NAS・一時的な権限エラー等で
                // 退避すると、ルートの列挙でもう一度タイムアウトを待たせたうえ（最悪 47 秒×2）、
                // 一時的な断で記憶まで失う。それらは印を捨てて下の通常のエラー通知へ進み、
                // 記憶は残す。
                //
                // ただし `PermissionDenied` は**記憶だけ消す**（退避はせず通常のエラー通知）。
                // ACL の変更で恒久的に入れなくなった記憶先を残すと、ドライブバー・巡回・カード
                // からの入場が毎回そこで失敗し、別ドライブからは抜け出す手段が無い。消しても
                // 失うのは「次の入場がルートになる」だけで、入れない場所を覚え続けるより軽い。
                if let Some(fallback) = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                    .pending_drive_fallback
                    .take()
                    && fallback.job == job_id
                {
                    let missing =
                        crate::presentation::utils::presence_from_app_error(&e).is_missing();
                    let denied = matches!(e.root_cause(), AppError::PermissionDenied(_));
                    // 消すのは記録が**まだこの入場で使った値のとき**だけ。列挙の最中に別のタブが
                    // 同じドライブの別の場所へ移って記録を更新していれば、それは新しい有効な
                    // 記録なので残す（比較と消去は `forget_drive_dir_if` のロック内で行う）。
                    if missing || denied {
                        state
                            .services
                            .history_manager
                            .forget_drive_dir_if(fallback.drive, &fallback.remembered);
                    }
                    let tab = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
                    let active_tab_idx = state.ui.pane_manager.panes[pane_idx].active_tab_index();
                    // `navigate_to_path_as_fallback` はアクティブタブにしか効かない
                    // （`prepare_set_path` を呼ぶのは `pane.active_tab_mut()`）。隠れたタブでの
                    // 失敗はここへ倒せないので、下の通常のエラー通知へ進む。
                    //
                    // ロック中（#1395）も退避しない。列挙中にロックされたタブはまだ元の場所に
                    // 居る（記憶先はコミット前）ので、ロックを越えて動かす理由が無い——
                    // `navigate_to_path_as_fallback` はロックを見ない。
                    if missing && tab_idx == active_tab_idx && !tab.attrs.locked {
                        use crate::presentation::windows::window_state::NavigationController;
                        NavigationController::navigate_to_path_as_fallback(
                            state,
                            window,
                            pane_idx,
                            fallback.root,
                            Some(String::new()),
                        );
                        return;
                    }
                }
                // 暗号化書庫を鍵なし（または違う鍵）で開こうとした（#1397）。**ここは利用者が
                // 開こうとした結果が届く唯一の合流点**なので、プロンプトを出して開き直す。
                // provider 側で尋ねないのはこの経路があるからで、あちらで尋ねるとプレビューや
                // 内容検索の走査からもモーダルが飛び出す。
                //
                // 判定は [`AppError::root_cause`] 越しに行う（#1802）。前回終了時に開いていた
                // 書庫内のタブは、FS を解決できないまま復元されうる——ネストした内側書庫は外側の
                // 鍵が要るので `resolve` の時点で `ArchivePasswordRequired` になり、それが埋め草
                // （`UnresolvedFileSystem`）に包まれて届く。包んだまま照合すると**鍵を尋ねずに
                // エラーで終わる**。
                //
                // プロンプトは**投函**する（#1942）。ここは `&mut WindowState` を握った文脈で、
                // モーダルループを回すとその借用と再入が重なる。中断された場合に見えるものが
                // 変わらないよう、`e` は投函へ載せて配送先から下の
                // [`Self::report_listing_failure`] へ戻す。
                let e = if matches!(
                    e.root_cause(),
                    AppError::ArchivePasswordRequired(_) | AppError::ArchivePasswordIncorrect(_)
                ) {
                    match Self::begin_password_prompt(
                        state,
                        window,
                        job_id,
                        pane_idx,
                        tab_idx,
                        &requested_path,
                        e,
                    ) {
                        Ok(()) => return,
                        Err(e) => e,
                    }
                } else {
                    e
                };
                // 継続的パス同期（#1432）の追従が「反対側に対応するフォルダーが無い」で失敗した
                // なら、エラーとしては知らせない（元の側の移動のたびに出る）。表示は元の場所へ
                // 戻し、同期は保ったまま、追従しなかったことだけをトーストで伝える。権限・通信断
                // など「無い」以外の失敗は、利用者が直す必要があるので従来どおり知らせる。
                //
                // ペイン間コマンド（同期・交換・もう一方で開く）の遷移が失敗したなら、辿り着かな
                // かった場所を基準にしないよう、両ペインの実際の場所で基準点を取り直す（知らせ方は
                // 通常の失敗のまま）。
                use crate::presentation::windows::window_state::tab::NavSyncJobOrigin;
                let mark = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                    .nav_sync_job
                    .take_if(|mark| mark.job == job_id)
                    .map(|mark| mark.origin);
                if mark == Some(NavSyncJobOrigin::PaneCommand) {
                    use crate::presentation::windows::window_state::NavigationController;
                    NavigationController::rebase_nav_sync_to_current(state);
                }
                if mark == Some(NavSyncJobOrigin::Follow)
                    && crate::presentation::utils::presence_from_app_error(&e).is_missing()
                {
                    Self::report_listing_failure_with(
                        state,
                        window,
                        pane_idx,
                        tab_idx,
                        &requested_path,
                        e,
                        FailureNotice::PlaceholderOnly,
                    );
                    if let Some(toast) = &mut state.ui.toast_manager {
                        toast.show(
                            crate::presentation::components::toast_notification::ToastOptions::warning(
                                crate::fl!("toast-nav-sync-missing"),
                            ),
                        );
                    }
                    return;
                }
                Self::report_listing_failure(state, window, pane_idx, tab_idx, &requested_path, e);
                return;
            }
        };

        // 状態コミット (current_fs / current_path / history) と成功時後処理。
        let target_name = prepared.target_name.clone();
        let kind = prepared.kind;
        // 背景タブの初回列挙の印（`Tab::deferred_settle`, #2054）は**列挙が成功したここ**で落とす。
        // 要求を組めた時点（`refresh_listing_request`）で落とすと、`list_directory` 自体の失敗
        // （NAS 障害・権限エラー）で上の `Err` 腕へ抜けた後の再列挙が `Replace` になり、
        // `Push | Settle` に限った履歴登録を永久に通らない（PR#2058 レビュー P2）。種別は問わない
        // ——このタブが一度でも列挙を確定したなら「まだ一度も列挙していない」ではない。
        // 落とす前に控えておく: 遅延初回（タブ復元・タブセット・背景タブを初めて表示した）の
        // 完了はドライブ記憶（#1350）に数えない（下の記録を参照）。
        let deferred_first_listing =
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].deferred_settle;
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].deferred_settle = false;
        // ワーカーが整列してからここへ届くまでの間に、設定ダイアログで自然順（#1357）が
        // 切り替わっていることがある。`None`（固定配置の合成リスティング）は元から名前順では
        // ないので触らない。
        let stale_sort_mode = prepared.sorted_natural.is_some_and(|sorted_with| {
            sorted_with != crate::application::name_sort::natural_sort_enabled()
        });
        let mut items = if early_committed {
            // ストリーミング初回バッチで `begin_navigation` 済み。navigator 状態は確定パスで
            // 確定済みのため再コミットせず（履歴の二重 push を避ける, #557）、最終ソート用の
            // 全件 items だけ取り出す。
            prepared.items
        } else {
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .commit_navigation(prepared)
        };
        // 旧モードで整列された items をそのままモデルへ渡すと、並びは旧モード・照合キーは新モード
        // という食い違ったモデルになり、差分挿入の二分探索の前提（`order` が現在の比較関数で
        // 整列済み）が崩れる。**タブの可視/不可視で分岐する前に**ここで並べ替え直す
        // （非アクティブタブは `apply_items_to_pane` を通らず `build_list_model` へ直行し、
        // かつ `build_list_model` は保存済みソートが既定 Name 昇順なら再ソートしない）。
        if stale_sort_mode {
            crate::application::item_model::sort_in_display_order(&mut items);
        }
        let items = items;

        // 訪れた場所の登録（アドレス履歴・ジャンプリスト・SharePoint）は**タブの可視に関係なく**
        // ここで行う（PR#2058 レビュー）。下の隠れたタブの分岐より前に置くのが要点——Settle を
        // 投入した背景タブから完了前に別タブへ切り替えると完了は隠れたタブへ届き、その分岐で
        // return する。印（`deferred_settle`）は上で落ちているので、そこで登録しないと二度と
        // 登録されない。
        Self::register_visited_location(state, pane_idx, tab_idx, kind);

        // 継続的パス同期（#1432）。場所が確定したここが全ナビゲーションの完了の合流点なので、
        // 反対ペインの追従はここから起こす（起点にするかの判定は呼び先）。早期確定
        // （`early_committed`）の時点では起こさない——その後に列挙が失敗すると、元の側は
        // 進んだまま反対側だけが動いた食い違いが残る。
        {
            use crate::presentation::windows::window_state::NavigationController;
            NavigationController::follow_nav_sync(state, window, pane_idx, tab_idx, job_id, kind);
        }

        // ドライブ記憶（#1350）。成功したのでこのジョブの退避印はもう使わない
        // （記憶先へたどり着けたので `root` へ戻す必要が無い）。
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].pending_drive_fallback = None;
        // 記録は**設定がオフでも行う**——安価で、後で設定をオンへ戻したときにすぐ使える。
        // 同一パスの再列挙（`Replace`）では記録しない: 記憶したいのは「そのドライブへ入って
        // 辿り着いた場所」であって、既にそこに居続けているだけの再列挙で上書きし続ける意味が
        // 無い。タブの切り替え（`refresh_pane` の再列挙）もこれに当たるので、切り替えて眺めた
        // だけのタブは「最後に訪れた」に数えない。背景タブを**初めて**表示したときの遅延初回
        // （`deferred_settle` の `Settle`）も同じく切り替えて眺めただけなので数えない——数えると
        // 同じタブで初回の切り替えだけが記憶を上書きする非対称になる。
        if kind != crate::application::navigator::NavKind::Replace && !deferred_first_listing {
            use crate::presentation::windows::window_state::NavigationController;
            let current_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .get_current_path();
            if let Some(c) = NavigationController::drive_memory_key(current_path) {
                let recorded = current_path.address_bar_path();
                let _ = state.services.history_manager.record_drive_dir(c, recorded);
            }
        }

        let active_tab_idx = state.ui.pane_manager.panes[pane_idx].active_tab_index();
        let is_active_tab_in_pane = tab_idx == active_tab_idx;
        let is_active_pane = state.ui.pane_manager.active_pane_index() == pane_idx;

        // #1405: 別の場所へ着いた列挙（`target_name` も越境の着地点も無い）なら、その場所に
        // 記憶したカーソル位置を引く。**起動時に復元した背景タブを初めて表示したとき
        // （`deferred_first_listing` の `Settle`）も対象に含める**——`kind != Replace` は
        // `Settle` も通すので、ここで特別扱いする必要は無い。着地点（#1408）が有るときは
        // 行き先がファイルの端で決まっているので記憶を見ない。
        //
        // **空の `target_name`（`Some("")`）は「名指しなし」として記憶を引く。** 一覧でフォルダーを
        // 開く（Enter / ダブルクリック）・`\` でルートへ・クラウドの項目を開く経路は、「先頭を
        // 選ぶ」という既存の規約で `Some(String::new())` を渡す。これを「名指しあり」と数えると、
        // 最もよく使う入り方で記憶が一度も効かない（実機検証で判明）。名前を名指しした
        // `target_name`（「上へ」の元フォルダー名など）は従来どおり記憶より優先する。
        let unnamed_target = target_name.as_deref().is_none_or(str::is_empty);
        let remembered = if kind != crate::application::navigator::NavKind::Replace
            && unnamed_target
            && state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .pending_advance_landing
                .is_none()
        {
            use crate::presentation::windows::window_state::NavigationController;
            let current_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .get_current_path()
                .clone();
            NavigationController::remembered_selection(state, &current_path)
        } else {
            None
        };

        if !is_active_tab_in_pane {
            // #1049: 復帰させる UI が無い（隠れたタブ）ので、ヒントは使わず捨てる。残すと、
            // 後でこのタブへ切り替えて再列挙したときに古い位置へカーソルが飛ぶ。
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].pending_selection = None;
            // **越境の着地点（#1408）は逆に、隠れたタブでも使う。** `pending_selection` を捨てる
            // のはあれが「後で戻ったときの復帰ヒント」で、隠れている間に別の再列挙が挟まると
            // 古い位置を指すからである。着地点は**このナビゲーション自身の行き先**なので、
            // ここで捨てるとカーソルが既定（多くは `..`）のまま残り、タブへ戻った利用者は隣の
            // フォルダーの先頭ファイルではなく親ディレクトリ項目を見ることになる。しかも
            // `handle_list_dir_complete` の入口が次の列挙で job 不一致として捨てるので、
            // **二度と着地しない**。
            let landing = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .pending_advance_landing
                .take()
                .filter(|pending| pending.job == job_id)
                .map(|pending| pending.landing);
            // 非アクティブタブ: 隠れた ListView のモデルだけ更新する（単一ソース化 #625）。
            // items はワーカー側（list_for_request）で整列済みのため再整列は不要（#540 Phase 2b）。
            // index アクセスの整合と差分挿入前提（表示順ソート済み）はそのまま保たれる (#538)。
            // #478: 保存済みソートを解決してから tab を借用する（両方 state 不変借用で共存可）。
            let current_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .get_current_path()
                .clone();
            let saved_sort = DirectoryListingController::resolve_saved_sort(state, &current_path);
            let saved_group =
                DirectoryListingController::resolve_saved_group_role(state, &current_path);
            let decorators = RowDecorators::collect(state);
            // #1771: 行アイコンの色表。隠れたタブでも当てておく——切り替えて戻るときに
            // 再列挙は走らないので、ここで当てないと素の値札のまま残る。
            let tag_state = state.ui.tags.clone();
            // #1415: 永続キャッシュ。隠れたタブでも set_model 直後に復元しておく（アクティブ側と
            // 同じ理由）。
            let folder_size_cache = state.services.folder_size_cache.clone();
            // #2327: 隠れたタブでも背景の陳腐化確認を起こす（アクティブ側と同じ）。
            let mut cached_size_hits = Vec::new();
            // 隠れたタブのモデルも差し替わるので、飛行中のメタデータ走査（#1385）を捨てる。
            MetadataSortController::cancel_for_tab(state, pane_idx, tab_idx);
            let tab = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
            if let Some(lv) = &tab.list_view {
                // 検索結果（`search://`）なら「場所」列（#653）を有効化する。commit_navigation 済みで
                // navigator は確定パスを指す。
                // #897: 非アクティブタブでも状態を揃えておく（後でこのタブへ切り替えたとき、
                // 空フォルダーが説明無しの空白に見えないように）。
                lv.set_placeholder(placeholder_for_listing(&items, &current_path));
                let model = DirectoryListingController::build_list_model(
                    items,
                    &current_path,
                    saved_sort,
                    saved_group,
                    decorators,
                );
                lv.set_model(model);
                // #1415: 永続キャッシュに載っている値をフォルダー行へ復元する（stale 表示）。
                if let Some(cache) = folder_size_cache.as_ref() {
                    cached_size_hits = super::FolderSizeController::apply_cached_sizes(
                        lv.as_ref(),
                        &current_path,
                        cache,
                    );
                }
                // 越境の着地点を隠れたタブのモデルへも反映する（#1408）。`set_model` が選択を
                // 潰した**後**に置く。
                if let Some(landing) = landing {
                    let strategy = match landing {
                        AdvanceLanding::FirstFile => SelectionStrategy::FirstFile,
                        AdvanceLanding::LastFile => SelectionStrategy::LastFile,
                    };
                    let index = strategy.resolve_in_view(lv.as_ref());
                    lv.set_selected_item(index);
                    lv.ensure_visible(index);
                } else if let Some(remembered) = &remembered {
                    // #1405: 着地点が無いときに限りカーソル記憶を当てる。`set_model` の後、
                    // 着地点と同じ位置（スクロール位置はカーソルより先に戻す、#1407 と同じ順序）。
                    if let Some(offset) = remembered.scroll_offset {
                        lv.set_scroll_offset(offset);
                    }
                    let strategy = SelectionStrategy::Restore(remembered.clone());
                    let index = strategy.resolve_in_view(lv.as_ref());
                    lv.set_selected_item(index);
                    lv.ensure_visible(index);
                }
                // セクション見出しの一覧（クラウド #656 / タグ #1318）は SVG を行アイコンへ。
                DirectoryListingController::apply_section_listing_icons(tab, &tag_state);
            }
            super::FolderSizeController::begin_stale_check(
                state,
                pane_idx,
                tab_idx,
                cached_size_hits,
            );
            // 隠れたタブでも、保存済みのソート指定がメタデータなら未走査分を読んでおく（#1385）。
            MetadataSortController::ensure_metadata_scan(state, pane_idx, tab_idx);
            return;
        }

        // 描画 + UI 状態更新。items はワーカー側（list_for_request）で整列済み、モードが陳腐化して
        // いれば直前でここが並べ替え直しているので、いずれにせよ `presorted`。`remembered`
        // （#1405）は `pending_selection` が無いときだけ効く
        // （[`apply_items_to_pane_with_memory`] の優先順）。
        let _ = DirectoryListingController::apply_items_to_pane_with_memory(
            state,
            pane_idx,
            items,
            // 記憶が引けたときは空の `target_name`（先頭を選ぶ）を渡さない——渡すと
            // `SelectionStrategy::Index(0)` が記憶より先に勝つ。
            if remembered.is_some() {
                None
            } else {
                target_name.as_deref()
            },
            true,
            remembered,
        );

        use crate::application::navigator::NavKind;

        // active pane なら全 Panel へ URL 変更を通知する。差分判定により、パスが変わった
        // (Push/Back/Forward) ときのみツリー同期等が走り、同パス再列挙 (Replace) では
        // スキップされる（旧 `kind != Replace` ガードと等価）。
        if is_active_pane {
            PanelHost::url_changed(state, window);
        }
        // ナビ完了したペイン（アクティブタブ）の表示フォルダーへ監視を張り替える (#536)。
        // 2ペイン時は非アクティブ側のナビでも各々のフォルダーを監視する。同一パス再列挙
        // (Replace) では `reattach_watcher` 側で no-op になる。
        DirWatcherController::reattach_watcher(state, window, pane_idx);
        // 列挙中（in-flight）は `apply_fs_events` が差分適用を見送りイベントを watcher バッファに
        // 残している。完了後の権威的モデルに対して保留分を反映する (#533 / PR #556 再レビュー P2)。
        // 同一フォルダー refresh ではスキャン後に起きた変更（列挙済み項目の削除等）の取りこぼしを
        // 防ぐ。別フォルダー遷移では直前の `reattach_watcher` が watcher ごと差し替えており、
        // 旧フォルダーのイベントは既に破棄済みで、ここでは新 watcher の空イベントを drain するだけ。
        DirWatcherController::apply_fs_events(state, window, pane_idx);
        // 監視を持たない FS（クラウド・接続型）の再列挙 (Replace) が終わったら、表示中フォルダー
        // 自身がまだ在るかを背景で確かめる (#1310)。ファイル操作の完了時（`refresh_ui_after_op`）と
        // F5 がここを通る。
        //
        // **再列挙の成功は「フォルダーが健在」の証明にならない。** Google Drive の列挙は
        // `'{id}' in parents` というクエリなので、消えた親 ID でも 200 + 空リストが返り、削除済みの
        // フォルダーが「空のフォルダー」として居座る。判定には項目自身のメタデータ取得が要る。
        //
        // 起こすのを列挙完了後にしているのは、`in_flight_listing` が下りてからでないと
        // `apply_fallback` の in-flight ガード（PR #555 P1）に弾かれるため。通常のナビゲーション
        // (Push/Back/Forward) では起こさないので、往復が増えるのは再列挙のときだけ。
        if kind == NavKind::Replace {
            DirWatcherController::begin_existence_probe(state, window, pane_idx);
        }
        // パスが移動した (Push/Back/Forward) ときのみフォーカスを調整する。
        //
        // `Settle`（新規タブ #2013・背景タブの初回列挙 #2054）は含めない。どちらもフォーカスは
        // 開いた時点／活性化した時点で決まっている——特に背景タブの活性化には
        // `TabFocus::KeepUnlessHidden`（#1712 の合流・#1498 のドラッグ滞留）が通り、「アドレス欄や
        // ツリーに手を置いたまま」を守っている。ここで一覧へ寄せると列挙完了の瞬間にそれが
        // 壊れる。`Replace` と同じく、タブ切替の各経路が「完了時にも focus を置かない」前提で
        // 組まれている（`tab_ops::close_tabs` / `PaneLifecycleController::close_tab`）。
        if is_active_pane
            && matches!(
                kind,
                NavKind::Push | NavKind::Back | NavKind::Forward | NavKind::Jump(_)
            )
        {
            // ツリー操作由来のナビゲーション（直前にツリーがフォーカスを持っていた）では、
            // フォーカスをツリーに残してカーソル上下移動を継続できるようにする。それ以外
            // （リストのダブルクリック・アドレスバー・Back/Forward 等）は従来どおりリストへ。
            let keep_tree_focus = state.ui.layout_state.last_focused_pane
                == crate::presentation::windows::window_state::FocusedPane::TreeView
                && state.ui.layout_state.show_tree_view
                && state.ui.tree_view_state.view.is_some();
            if keep_tree_focus {
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.set_focus();
                }
            } else {
                // 遷移先が `home://` なら一覧は隠れている。行き先の判断は
                // `focus_content_view` に委ねる（隠れたビューへフォーカスしない, #681）。
                super::LayoutController::focus_content_view(state, pane_idx);
            }
        }

        // 一覧が落ち着いた**最後**に、新規作成物（#884）のその場編集を始める。ここより前だと
        // 直後の `apply_fs_events`（作成イベントの遅延適用）が差分でモデルを触って編集を畳む。
        FileOperationController::try_begin_pending_inline_rename(state, pane_idx);
    }

    /// 列挙が確定した場所を「訪れた場所」として登録する——アドレスバーの履歴プルダウン・
    /// タスクバーのジャンプリスト（#799）・SharePoint の登録フォルダー。
    ///
    /// 登録するのは `Push`（新規ナビ）と `Settle`（新規タブ・背景タブの初回列挙, #2013 / #2054）
    /// だけ。Back/Forward は既に履歴上にあり、Replace は同パスの再列挙。
    ///
    /// **タブが隠れていても登録する**（PR#2058 レビュー）。登録先はどれもウィンドウ全体の状態で、
    /// どのタブが見えているかとは無関係。列挙の完了前にタブを切り替えるとジョブは生き残って
    /// 完了が隠れたタブへ届くので、可視のタブだけ登録すると「切り替えるのが早かった場所」が
    /// 履歴から抜ける。**パスは `tabs[tab_idx]` から採る**——`active_tab()` だと隠れたタブの完了で
    /// 別のタブの場所を登録する。
    fn register_visited_location(
        state: &mut WindowState,
        pane_idx: usize,
        tab_idx: usize,
        kind: crate::application::navigator::NavKind,
    ) {
        use crate::application::navigator::NavKind;
        use crate::presentation::windows::window_state::tree_controller::TreeController;

        if !matches!(kind, NavKind::Push | NavKind::Settle) {
            return;
        }
        let (canonical, display, current_path) = {
            let nav = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].navigator;
            let p = nav.get_current_path();
            // 履歴表示名: ホーム/セクション（#656）は固定ローカライズ名を使う。
            (
                p.to_canonical_url(),
                crate::presentation::utils::display_path(p),
                p.clone(),
            )
        };
        let _ = state
            .services
            .history_manager
            .add_history(canonical.clone());
        if let Some(ab) = &state.ui.ui_components.address_bar {
            ab.add_history_display(&display, &canonical);
        }
        // タスクバーのジャンプリスト「最近」へ反映する（#799）。履歴の先頭が変わらない
        // 移動では中で差分判定に落ちるので、ここで毎回呼んでよい。
        crate::presentation::windows::window_state::JumpListController::refresh(state);
        // SharePoint ナビ成功時: 登録フォルダーへ追加して永続化・ツリー site 追加。
        if let VirtualPath::SharePoint { url } = &current_path {
            let url_str = url.clone();
            let already = state
                .services
                .registered_folder_manager
                .get()
                .iter()
                .any(|f| f.path == url_str);
            if !already {
                state
                    .services
                    .registered_folder_manager
                    .add(url_str.clone());
                if let Some(repo) = &state.services.config_repository {
                    let mut config = repo.load();
                    config.registered_folders =
                        Some(state.services.registered_folder_manager.to_vec());
                    let _ = repo.save(&config);
                }
                TreeController::add_sharepoint_site_to_tree(state, &url_str);
                crate::presentation::windows::window_state::FolderBarController::notify_changed();
            }
        }
    }

    /// `AppMessage::ListDirPartial` を受けて、列挙スキャン途中のバッチを逐次表示する (#533)。
    ///
    /// `job_id` で対象タブを照合し（complete と同一ロジック）、そのタブが**アクティブ可視タブ**
    /// のときのみ描画する（非可視タブは完了時に一括反映）。初回バッチでモデルを到着順の新規
    /// モデルへ差し替え（旧フォルダー表示をクリア）、以降は末尾へ append する。確定（最終ソート・
    /// 履歴・監視・フォーカス）は `handle_list_dir_complete` 側で行う。
    pub fn handle_list_dir_partial(
        state: &mut WindowState,
        partial: crate::application::job_manager::ListDirPartial,
    ) {
        let crate::application::job_manager::ListDirPartial {
            job_id, items, nav, ..
        } = partial;

        // in_flight_listing == job_id のタブを特定。古い/キャンセル済みは破棄。
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.in_flight_listing == Some(job_id))
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };

        // アクティブ可視タブのみ逐次描画する（背景タブは完了時にモデルへ一括反映）。
        if tab_idx != state.ui.pane_manager.panes[pane_idx].active_tab_index() {
            return;
        }

        let is_first =
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing != Some(job_id);

        // #478/#535/#836: 初回バッチで新規モデルを作る前に、確定先フォルダーの保存済みソート・表示
        // モード・可視カラム・列幅を解決する（pane を可変借用する前に state 不変借用で済ませる）。確定
        // パスは nav（NavCommit）優先、refresh 系（nav=None）は現在パス。後続バッチは append のみで
        // モデルを作らないため不要。表示モード・可視カラム・列幅を初回バッチで適用しないと、設定の異なる
        // フォルダー間の移動で列挙完了（apply_items_to_pane→seed）まで旧フォルダーの構成のまま表示される
        // （#535/#836 レビュー）。クラウドや大量項目では全列挙完了まで旧構成が長く残るため初回で揃える。
        let (saved_sort, saved_group, target_mode, target_columns, saved_widths) = if is_first {
            let path_for_sort = match nav.as_ref() {
                Some(commit) => commit.path.clone(),
                None => state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                    .navigator
                    .get_current_path()
                    .clone(),
            };
            let sort = DirectoryListingController::resolve_saved_sort(state, &path_for_sort);
            // #880: グループ基準も初回バッチから適用する。完了時まで待つと、列挙中だけ
            // グループ無しで並び、完了の瞬間に全行が組み替わって見える。
            let group = DirectoryListingController::resolve_saved_group_role(state, &path_for_sort);
            // 保存が無ければ既定＝詳細（List）。search:// は resolve 側で常に None＝詳細。
            let mode = DirectoryListingController::resolve_saved_view_mode(state, &path_for_sort)
                .unwrap_or(crate::presentation::itemviews::item_list_view::ViewMode::List);
            // 保存が無ければ既定＝全列（#836）。
            let columns =
                DirectoryListingController::resolve_saved_visible_columns(state, &path_for_sort);
            // #834: 保存済み列幅も初回バッチで適用し、列挙完了を待たず正しい列幅で描画を始める。
            let widths =
                DirectoryListingController::resolve_saved_column_widths(state, &path_for_sort);
            (sort, group, Some(mode), Some(columns), widths)
        } else {
            (None, None, None, None, None)
        };

        // #887: 行装飾器（切り取り薄表示 #872 / 拡張子色 #865）を、pane を可変借用する前に
        // 取り出しておく。
        let decorators = RowDecorators::collect(state);
        let pane = &mut state.ui.pane_manager.panes[pane_idx];
        let tab = &mut pane.tabs[tab_idx];
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };

        // #1049: 初回バッチの `set_model` は選択を先頭行へ潰す。復帰したい行がこのバッチに既に
        // 含まれていれば、その場で取り戻してカーソルの往復を見せない。ここは到着順の部分列挙
        // なので **index による復帰は別のアイテムを指す**（使わない）。パス/名前がまだ現れて
        // いなければ沈黙し、完了時（`apply_items_to_pane`）の最終モデルで確定させる。
        let restore = if is_first {
            tab.pending_selection
                .as_ref()
                .filter(|p| p.job == job_id)
                .map(|p| p.restore.clone())
        } else {
            None
        };

        // 後続バッチで追記された行が並び始める表示位置（#1121）。初回バッチは `None`。
        let mut appended_from: Option<usize> = None;
        // 初回バッチで確定した可視列が要求する解決ロール（#1105 / #1373）。`lv` の借用を手放した後に
        // `roles_updater` のゲートへ反映するため、ここで控える。後続バッチは `None`（不変）。
        let mut column_roles: Option<Vec<crate::application::roles_updater::RoleKind>> = None;

        if is_first {
            // 初回バッチ: 旧フォルダー表示をクリアし、到着順の新規モデルで描画を開始する
            // （単一ソース化 #625: 一覧の保持先はモデルのみ）。検索結果（`search://`）なら「場所」列
            // （#653）を有効化する。確定パスは begin_navigation 前のため NavCommit から引く（navigator
            // はまだ遷移元を指す, #557）。nav が無い refresh 系は現在パスへフォールバックする。
            let model = match nav.as_ref() {
                Some(commit) => DirectoryListingController::build_list_model(
                    items,
                    &commit.path,
                    saved_sort,
                    saved_group,
                    decorators,
                ),
                None => DirectoryListingController::build_list_model(
                    items,
                    tab.navigator.get_current_path(),
                    saved_sort,
                    saved_group,
                    decorators,
                ),
            };
            // #897: 初回バッチが着いた時点で「読み込み中」を畳む（Issue の「初回バッチ未着の
            // 期間に限定」）。ここではまだ列挙途中なので「空です」とは言い切らず沈黙し、
            // 0 件の確定は完了時（`apply_items_to_pane`）に任せる。
            lv.set_placeholder(ViewPlaceholder::None);
            // 初回バッチのモデルへ差し替わるので、旧モデル向けのメタデータ走査（#1385）を捨てる。
            // 後続バッチでは走査を起こさない（#533: 列挙の途中のモデルへ値を当てない）。
            MetadataSortController::cancel_slot(
                &mut tab.metadata_scan,
                state.services.job_manager.as_ref(),
            );
            // 走査を待つパターンマーク（#2578）は捨てない。同じフォルダーの再列挙なら列挙完了の
            // 走査で当たり、別の場所なら `ensure_metadata_scan` と適用が場所の照合で捨てる。
            lv.set_model(model);
            // #535: 確定先フォルダーの保存済み表示モードを初回バッチで適用する（詳細⇄グリッド）。
            // これで列挙完了を待たず正しい幾何で描画が始まる。gate は下でこのモードに合わせる。
            if let Some(mode) = target_mode {
                lv.set_view_mode(mode);
            }
            // #836: 確定先フォルダーの保存済み可視カラムを初回バッチで適用する（詳細モードのみ列構成へ
            // 反映）。これで設定の異なるフォルダーへ移っても、列挙完了を待たず正しい列構成で描画が始まる。
            if let Some(columns) = target_columns {
                lv.set_visible_columns(Some(columns));
            }
            // #1105 / #1373: 確定した表示モードと可視カラムから解決ゲートに置くロールを決める。
            // 正規化後の実効集合をビューから読む（保存値は Name 必須化・既定フォールバック前）。
            if let Some(mode) = target_mode {
                column_roles = Some(
                    crate::presentation::windows::window_state::roles_controller::column_roles_wanted(
                        mode,
                        &lv.visible_columns(),
                    ),
                );
            }
            // #834: 保存済み列幅を初回バッチで適用する（可視カラム確定後・set_view_mode 後・List のみ
            // 効果）。None は空マップ扱いで全列ハードコード既定へ戻す。
            lv.apply_saved_column_widths(
                saved_widths
                    .as_ref()
                    .unwrap_or(&std::collections::BTreeMap::new()),
            );
            // 表示モード・列構成が確定してから選択を戻す（`ensure_visible` の行高が確定する）。
            // 探索はモデル反映後の表示順で行う（保存済みソートは初回バッチにも適用される）。
            //
            // `ensure_visible` は親へ可視範囲変化を通知しない（#1116）ので、スクロール後に現れた行
            // への投入は下のロール解決 seed（#1121）が担う。seed はここより後で `viewport_range()`
            // を読むため、ここで明示的に呼ぶ必要はない。
            if let Some(index) = restore
                .as_ref()
                .and_then(|r| find_row(lv.as_ref(), r.path.as_deref(), r.name.as_deref()))
            {
                lv.set_selected_item(index);
                lv.ensure_visible(index);
            }
            tab.streaming_listing = Some(job_id);
            // 初回バッチ到着 = 列挙成功確定とみなし、navigator 状態（current_path / FS /
            // 履歴）を遷移先へ確定する (#557)。これで列挙完了を待たずに新規作成・貼り付け等の
            // 「現在ディレクトリ基準」操作が表示中フォルダーを対象にする。確定パスは列挙前に
            // 正規化済みのため、完了時の commit_navigation と同一値になり二重 push しない。
            if let Some(commit) = nav {
                tab.navigator.begin_navigation(commit);
            }
        } else {
            // 後続バッチ: 末尾へ追記する（モデルのみ, #625）。追記分をロール解決層へ登録するため、
            // 追記前の件数＝新しい行が並び始める表示位置を控える（#1121）。
            appended_from = Some(lv.get_item_count().max(0) as usize);
            lv.append_streaming_batch(items);
        }

        // ストリーミングでモデルが差し替わった/増えたので世代を進める（#540 経路B P1）。これにより
        // partial 列挙中に開始した async ソートが完了時に陳腐化検出され、snapshot 後に到着した
        // バッチを欠いた order の誤適用（後続行の脱落）を防ぐ。初回バッチは旧フォルダーの in-flight
        // sort も破棄する。
        tab.bump_sort_generation();
        if is_first {
            tab.in_flight_sort = None;
        }

        // #535: 初回バッチで適用した表示モードに合わせてサムネイル生成ゲートを更新する（tab の
        // 可変借用を手放した後に roles_updater を可変借用する）。Grid のフォルダーだけ ON。これで
        // 旧フォルダーの gate が残って詳細フォルダーへ不要なサムネイル投入が続くのを防ぐ。
        if let Some(mode) = target_mode {
            let view_id = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id;
            let want_thumbnails =
                mode == crate::presentation::itemviews::item_list_view::ViewMode::Grid;
            state
                .ui
                .roles_updater
                .set_thumbnails_enabled(view_id, want_thumbnails);
        }
        // #1105 / #1373: 同様に可視列の解決ゲートも初回バッチで更新する。これを欠くと、旧フォルダーの
        // gate が列挙完了（`apply_items_to_pane`→seed）まで残り、対象列を出していないフォルダー
        // でも可視アイテムごとにシェルのプロパティストアを開き続ける（逆向きなら、列を出している
        // フォルダーで列挙完了まで空セルのままになる）。
        if let Some(roles) = column_roles {
            let view_id = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id;
            state.ui.roles_updater.set_column_roles(view_id, roles);
        }

        // #1121: ロール解決層を今表示しているモデルへ揃える。初回バッチはモデルを新フォルダーへ
        // 差し替えたので **seed し直す**（`set_items` が遷移元フォルダーの in-flight ジョブを
        // キャンセルし `resolved` をクリアする）。これを欠くと、列挙完了までのあいだ可視範囲が
        // 変わるたびに遷移元の items へ解決ジョブが走り、`view_id` はタブ固有で不変なので安定 ID が
        // 一致する新モデルの無関係な行へ旧フォルダーのアイコンが載る（かつ旧フォルダーで解決済み
        // だった安定 ID は「解決済み」と見なされ、遷移先では仮アイコンのまま残る）。後続バッチは
        // 追記分だけ登録する。サムネイルゲートを更新した**後**に投入することで、初回バッチで
        // 確定した表示モードに応じた種別（Icon のみ / Icon+Thumbnail）が投入される。
        if is_first {
            RolesController::seed_role_items_for_pane(state, pane_idx);
        } else if let Some(from) = appended_from {
            RolesController::append_role_items_for_pane(state, pane_idx, from);
        }

        if is_first {
            // ストリーミング初回バッチは apply_items_to_pane を経ないため、一時モードの処理を
            // ここでも明示的に通す（#644）。起点の一覧が別ディレクトリへ移ったなら畳んでアドレス
            // バーを新パスへ同期し、同一ディレクトリの refresh なら照合語を再適用する。どのペインの
            // 再構築かはコントローラーが起点で決める（#2216）ので、背景ペインでも呼ぶ。
            crate::presentation::windows::window_state::OmnibarController::on_model_rebuilt(
                state,
                windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                pane_idx,
            );
        }
        if pane_idx == state.ui.pane_manager.active_pane_index() {
            if is_first {
                // 早期確定したアドレスバー表示を遷移先へ同期する（入力中でも force=true で確実に
                // 更新, #557。背景ペインでは active 表示を乱さない）。一時モードが残っていれば
                // `allows_path_refresh` が照合語の上書きを止める。
                StatusUiController::refresh_address_drive_bar(state, true);
                // 初回バッチで一覧は遷移先のものへ差し替わっている。プレビューもここで追随させる
                // （#1569）。完了時（`apply_items_to_pane`）だけに任せると、列挙の長いフォルダー
                // では**その間ずっと遷移元のファイル**が本文と詳細ごと残る。最終的な選択の復帰で
                // 対象が変わればそこで出し直され、変わらなければ弾かれる。
                super::PreviewController::update_for_selection(state, pane_idx);
            }
            StatusUiController::update_status_bar(state);
        }
    }
}

#[derive(Debug)]
enum SelectionStrategy {
    Name(String),
    Index(i32),
    /// 越境の着地（#1408）: 表示順で**最初のファイル**行。
    FirstFile,
    /// 越境の着地（#1408）: 表示順で**最後のファイル**行。
    LastFile,
    /// 再列挙前の表示から採ったヒントでカーソルを戻す（#1049）。
    Restore(SelectionRestore),
}

impl SelectionStrategy {
    /// 選択する行を、**モデル反映後の表示順**で決める。
    ///
    /// 判定材料をビューから引くのが要点。保存済みソート（#478）は `build_list_model` がモデルへ
    /// 適用するので、列挙側の `items`（Name 昇順）で index を決めると、Size/日時順や降順の
    /// フォルダーでは別の行を指してしまう（PR #1053 レビュー P2）。
    fn resolve_in_view(
        &self,
        lv: &dyn crate::presentation::components::specs::ListViewOperation,
    ) -> i32 {
        let count = lv.get_item_count();
        if count <= 0 {
            return 0;
        }
        let len = count as usize;
        match self {
            SelectionStrategy::Name(name) => {
                find_row(lv, None, Some(name)).unwrap_or(0) // Default to 0 if not found
            }
            SelectionStrategy::Index(idx) => clamp_index(*idx, len),
            // 越境の着地（#1408）。**行の端ではなくファイルの端**を探す——`Index(0)` に倒すと
            // `..` にカーソルが乗り、隣のフォルダーへ送ったのにプレビューがフォルダー情報に
            // なる。ファイルが 1 つも無いフォルダーへ着いたときだけ 0 へ落ちる（そこは
            // `..` かフォルダー行で、送りをもう一度押せば次の隣へ進む）。
            SelectionStrategy::FirstFile | SelectionStrategy::LastFile => {
                let want_last = matches!(self, SelectionStrategy::LastFile);
                let mut found: Option<i32> = None;
                lv.for_each_item(&mut |index, _stable_id, item| {
                    if item.file_type.is_dir() {
                        return;
                    }
                    if found.is_none() || want_last {
                        found = Some(index as i32);
                    }
                });
                found.unwrap_or(0)
            }
            // 実体パスが第一候補、次に名前（#1049）。パスで引ければ、検索結果（`search://`）に
            // 別フォルダー由来の同名ファイルが並んでいても取り違えない。名前は**リネーム後**の
            // 追従に要る（改名で旧パスは消えるため）。どちらも見つからなければ位置へ落ちる:
            // 削除で消えた場合、その index は繰り上がった**次の行**を指し、末尾が消えていれば
            // 直前の行へクランプされる（Explorer 準拠。差分適用経路 `apply_diff` と同じ操作感）。
            SelectionStrategy::Restore(restore) => {
                find_row(lv, restore.path.as_deref(), restore.name.as_deref())
                    .unwrap_or_else(|| restore.index.map_or(0, |idx| clamp_index(idx, len)))
            }
        }
    }
}

/// 表示順の一覧から `path`（優先）または `name` に一致する行を 1 パスで探す。
///
/// 一覧は巨大になり得るので、パス用と名前用で 2 回走査しない。`path` が一致した行が見つかれば
/// それを返し、無ければ最初に `name` が一致した行を返す。
fn find_row(
    lv: &dyn crate::presentation::components::specs::ListViewOperation,
    path: Option<&std::path::Path>,
    name: Option<&str>,
) -> Option<i32> {
    if path.is_none() && name.is_none() {
        return None;
    }
    let mut by_path: Option<i32> = None;
    let mut by_name: Option<i32> = None;
    lv.for_each_item(&mut |index, _stable_id, item| {
        if by_path.is_none() && path.is_some_and(|p| item.path == p) {
            by_path = Some(index as i32);
        }
        if by_name.is_none() && name.is_some_and(|n| item.name == n) {
            by_name = Some(index as i32);
        }
    });
    by_path.or(by_name)
}

/// `index` を `[0, len - 1]` へ収める。`len == 0` は 0 を返す。
///
/// 上限を `len as i32 - 1` と素直に書くと `len == 0` で `clamp(0, -1)` になり **panic する**
/// （`min > max`）。呼び出し元の [`SelectionStrategy::determine_index`] は空一覧を先に弾いて
/// いるので現状は到達しないが、上限計算をここで飽和させて前提に依存しないようにする。
fn clamp_index(index: i32, len: usize) -> i32 {
    index.clamp(0, len.saturating_sub(1) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::{JobId, ListDirCompletion, ListDirPartial};
    use crate::application::navigator::{NavKind, PreparedListing};
    use crate::presentation::windows::window_state::pane_test_support::{
        FixedConfigStore, ViewportHandle, attach_mock_list_view, attach_mock_list_view_observed,
        attach_mock_list_view_with_viewport, attach_mock_list_view_with_viewport_and_stable_base,
        create_test_state, create_test_state_with_fs, enable_role_resolve_jobs,
        icon_role_submitted, mk_item, nav_commit, seed_list_with_viewport,
        sync_status_role_submitted,
    };
    use crate::presentation::windows::window_state::tab::PendingAdvanceLanding;
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use windows::Win32::Foundation::HWND;

    /// ネットワークパスの Physical だけが起動時の同期列挙を見送られる。
    #[test]
    fn startup_defers_network_listing() {
        let d = |s: &str| {
            DirectoryListingController::defers_initial_listing(&VirtualPath::Physical(
                PathBuf::from(s),
            ))
        };
        assert!(d(r"\\srv\share"));
        assert!(d(r"\\srv\share\sub"));
        assert!(!d(r"C:\x"));
        assert!(!d("drives://"));
        assert!(!d("cloud://"));
    }

    #[test]
    fn unreachable_skips_self_deletion_probe() {
        let unreachable = AppError::NetworkUnreachable { server: "s".into() };
        assert!(skips_self_deletion_probe(&unreachable, true));
        assert!(skips_self_deletion_probe(
            &AppError::Unresolved(Arc::new(AppError::NetworkUnreachable {
                server: "s".into()
            })),
            true
        ));
        assert!(!skips_self_deletion_probe(
            &AppError::Io(std::io::Error::other("x")),
            true
        ));
        // 表示中がローカルなら判定は速いので飛ばさない（消えたローカルからの移動失敗で
        // 祖先へのフォールバックを落とさない）。
        assert!(!skips_self_deletion_probe(&unreachable, false));
    }

    /// `..`（ParentDir）のみの一覧を作る（ローカル FS の空フォルダー相当）。
    fn parent_dir_item() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            crate::domain::file_system::FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    fn folder_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// 越境の着地（#1408）で `landing` を預けた状態の一覧を作り、カーソルが落ちた行を返す。
    ///
    /// `target_name` も渡せる——**着地は名前指定より優先する**という順序を、片方だけ渡す
    /// テストでは固定できないため。
    fn land_with_target(
        landing: AdvanceLanding,
        items: Vec<FileItem>,
        target_name: Option<&str>,
    ) -> (Option<i32>, Option<AdvanceLanding>) {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_advance_landing = Some(PendingAdvanceLanding {
            job: JobId::from_raw(1),
            landing,
            origin: AdvanceOrigin::User,
        });
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, target_name, true)
            .expect("apply_items_to_pane should succeed");
        let focused = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index());
        let left_over = state.ui.pane_manager.panes[0]
            .active_tab()
            .pending_advance_landing
            .map(|p| p.landing);
        (focused, left_over)
    }

    fn land_with(landing: AdvanceLanding, items: Vec<FileItem>) -> Option<i32> {
        land_with_target(landing, items, None).0
    }

    /// 隣のフォルダーへ進んだ着地は、**最初のファイル**であって最初の行ではない（#1408）。
    ///
    /// `SelectionStrategy::Index(0)` に倒すと `..` にカーソルが乗り、送ったのにプレビューが
    /// フォルダー情報になる。先頭にフォルダーが並ぶ（`..` → ディレクトリ → ファイルの表示順）
    /// のは普通なので、飛ばす対象は `..` だけではない。
    #[test]
    fn landing_on_the_first_file_skips_the_parent_entry_and_folders() {
        let landed = land_with(
            AdvanceLanding::FirstFile,
            vec![
                parent_dir_item(),     // 0: ..
                folder_item("sub"),    // 1: フォルダー
                mk_item("first.txt"),  // 2: 最初のファイル
                mk_item("second.txt"), // 3
            ],
        );
        assert_eq!(landed, Some(2));
    }

    /// 前のフォルダーへ戻った着地は**最後のファイル**。末尾に並ぶ行がファイルとは限らない。
    #[test]
    fn landing_on_the_last_file_takes_the_last_file_not_the_last_row() {
        let landed = land_with(
            AdvanceLanding::LastFile,
            vec![parent_dir_item(), mk_item("first.txt"), mk_item("last.txt")],
        );
        assert_eq!(landed, Some(2));
    }

    /// 着地は `target_name` より**優先する**（#1408）。
    ///
    /// 分岐の順を入れ替える変異を、片方だけ渡すテストは捕まえない。越境のナビゲーションは
    /// `target_name: None` で投げるので実運用で両方が立つことはないが、順序を決めているのは
    /// この分岐なので、その決めを固定しておく。
    #[test]
    fn the_landing_wins_over_the_target_name() {
        let (focused, _) = land_with_target(
            AdvanceLanding::FirstFile,
            vec![
                parent_dir_item(),
                mk_item("first.txt"),
                mk_item("named.txt"),
            ],
            Some("named.txt"),
        );
        assert_eq!(focused, Some(1), "名前指定ではなく最初のファイルへ着くこと");
    }

    /// 着地は**1 回だけ**使い切る（#1408）。
    ///
    /// `take()` を `as_ref().copied()` にする変異は、消費後も残った着地を次の列挙が食う
    /// （置き去り）ことを意味するが、着地そのものを見るテストでは緑のまま通る。
    #[test]
    fn the_landing_is_consumed_once() {
        let (_, left_over) = land_with_target(
            AdvanceLanding::FirstFile,
            vec![parent_dir_item(), mk_item("first.txt")],
            None,
        );
        assert_eq!(left_over, None, "使った着地を残さないこと");
    }

    /// 越境の着地点は**それを載せた列挙ジョブのものだけ**が有効（#1408。#1049 の
    /// `pending_selection` と同じ規則）。
    ///
    /// job で結ばないと 2 通り壊れる。投げたナビゲーションが失敗して `apply_items_to_pane` へ
    /// 届かなかった着地点がタブに残り、**そのタブの次の列挙**が食ってカーソルが端のファイルへ
    /// 飛ぶ（置き去り）。逆に、着地より先に旧フォルダーの監視由来の再列挙が確定すると、そちらが
    /// 着地点を横取りする。どちらも「別のジョブの完了で捨てる」で塞がる。
    #[test]
    fn a_landing_is_dropped_when_another_listing_completes_first() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let window = HWND(std::ptr::null_mut());

        // 越境が job 5 の列挙へ着地点を預けた。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_advance_landing = Some(PendingAdvanceLanding {
            job: JobId::from_raw(5),
            landing: AdvanceLanding::FirstFile,
            origin: AdvanceOrigin::User,
        });

        // ところが別の列挙（job 6）が先に確定する。
        let other = JobId::from_raw(6);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(other);
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: other,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
                result: Err(AppError::OperationCancelled),
            },
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_none(),
            "別の列挙の完了で着地点を捨てること"
        );
    }

    /// 逆に、**自分が載せたジョブの完了なら着地点は生き残って使われる**（上の破棄が広すぎない
    /// こと）。
    ///
    /// 生き残ったことは**カーソルが着地点の行に落ちたか**で見る。以前はキャンセル終了で
    /// 「消費されずに残る」形で見ていたが、失敗／取消の完了は着地点を落とすようになった
    /// （PR#2077 レビュー P2。残すとスライドショーの `advance_in_progress` が永久に待つ）ので、
    /// 成功の完了で「食われて効いた」を見る形へ改めた。照合を広げて自分のジョブの着地点まで
    /// 捨てる実装だと、カーソルは既定の先頭行（`..`）に留まる。
    #[test]
    fn a_landing_survives_the_completion_of_its_own_listing() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let mine = JobId::from_raw(5);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_advance_landing = Some(PendingAdvanceLanding {
            job: mine,
            landing: AdvanceLanding::FirstFile,
            origin: AdvanceOrigin::User,
        });
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(mine);

        let dest = VirtualPath::from_physical(PathBuf::from("C:\\mine"));
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: mine,
                pane_index: 0,
                path: dest.clone(),
                result: Ok(PreparedListing {
                    path: dest,
                    fs,
                    items: vec![
                        parent_dir_item(),
                        folder_item("sub"),
                        mk_item("first.txt"),
                        mk_item("second.txt"),
                    ],
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            selected(&state),
            Some(2),
            "自分の列挙の完了では着地点を捨てず、最初のファイルへ着地すること"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_none(),
            "使った着地点を残さないこと"
        );
    }

    /// ファイルが 1 つも無いフォルダーへ着いたときだけ先頭へ落ちる（そこから送りを押せば
    /// 次の隣へ進む）。**panic せず、範囲外の index も返さない**。
    #[test]
    fn landing_in_a_folder_without_files_falls_back_to_the_first_row() {
        let landed = land_with(
            AdvanceLanding::FirstFile,
            vec![parent_dir_item(), folder_item("only-a-folder")],
        );
        assert_eq!(landed, Some(0));
    }

    /// シェルの「ネットワーク」の 0 件は、空フォルダーではなく探索の案内になる（#1489）。
    #[test]
    fn placeholder_for_listing_of_empty_network_explains_discovery() {
        let network =
            VirtualPath::Shell(crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME.to_string());
        assert_eq!(
            placeholder_for_listing(&[], &network),
            ViewPlaceholder::NoNetworkHosts
        );
        assert_eq!(
            placeholder_for_listing(&[folder_item("NAS")], &network),
            ViewPlaceholder::None
        );
        // 他のシェルフォルダー（ごみ箱）の 0 件は従来どおり空フォルダー。
        let recycle =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        assert_eq!(
            placeholder_for_listing(&[], &recycle),
            ViewPlaceholder::EmptyFolder
        );
    }

    /// WPD のデバイスのルートの 0 件は案内になり、ストレージ配下の空フォルダーは「空です」のまま（#2766）。
    #[test]
    fn placeholder_for_listing_of_empty_device_root_explains_lock() {
        let root = VirtualPath::Wpd {
            device: "A208SH".to_string(),
            path: "/".to_string(),
        };
        assert_eq!(
            placeholder_for_listing(&[], &root),
            ViewPlaceholder::NoDeviceStorage
        );
        assert_eq!(
            placeholder_for_listing(&[folder_item("内部共有ストレージ")], &root),
            ViewPlaceholder::None
        );
        let nested = VirtualPath::Wpd {
            device: "A208SH".to_string(),
            path: "/内部共有ストレージ/DCIM".to_string(),
        };
        assert_eq!(
            placeholder_for_listing(&[], &nested),
            ViewPlaceholder::EmptyFolder
        );
    }

    /// 空フォルダーの判定は `..` を数えない。`items.is_empty()` で判定すると、`..` を 1 件
    /// 含むローカル FS の空フォルダーが「空でない」と誤判定される。
    #[test]
    fn placeholder_for_listing_ignores_parent_dir() {
        let folder = VirtualPath::from_physical(PathBuf::from("C:\\empty"));
        assert_eq!(
            placeholder_for_listing(&[], &folder),
            ViewPlaceholder::EmptyFolder
        );
        assert_eq!(
            placeholder_for_listing(&[parent_dir_item()], &folder),
            ViewPlaceholder::EmptyFolder
        );
        assert_eq!(
            placeholder_for_listing(&[parent_dir_item(), mk_item("a.txt")], &folder),
            ViewPlaceholder::None
        );
    }

    /// 検索結果（`search://`）の 0 件は「空フォルダー」ではなく「ヒットなし」。
    #[test]
    fn placeholder_for_listing_distinguishes_search() {
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        assert!(
            search.search_base().is_some(),
            "search:// を構築できていること"
        );
        assert_eq!(
            placeholder_for_listing(&[], &search),
            ViewPlaceholder::NoSearchResults
        );
        // ヒットがあれば通常どおり沈黙する。
        assert_eq!(
            placeholder_for_listing(&[mk_item("report.txt")], &search),
            ViewPlaceholder::None
        );
    }

    /// 「場所」列（#653）は**クラウド基底の検索でも出る**（#1303）。
    ///
    /// 以前は検索起点の実体パス（`as_physical_path()`）を必要としたため、クラウド基底では
    /// 列ごと消えていた。所在は項目が持って来るので、列を出すか否かは「検索結果か」だけで決まる。
    #[test]
    fn location_column_is_enabled_for_cloud_search_bases_too() {
        let state = create_test_state();
        let cases = [
            "search://file:///C:/pics?q=report",
            "search://gdrive://root/workid:work?q=report",
            "search://https://www.dropbox.com/home/Work?q=report",
        ];
        for url in cases {
            let path = VirtualPath::from_string(url);
            assert!(
                path.search_base().is_some(),
                "search:// を構築できていること: {url}"
            );
            let model = DirectoryListingController::build_list_model(
                vec![mk_item("report.txt")],
                &path,
                None,
                None,
                RowDecorators::collect(&state),
            );
            assert!(model.has_location(), "場所列が有効になるべき: {url}");
        }
        // 通常のフォルダー一覧では出ない（＝検索結果限定の自動軸のまま）。
        let folder = VirtualPath::from_physical(PathBuf::from(r"C:\pics"));
        let model = DirectoryListingController::build_list_model(
            vec![mk_item("report.txt")],
            &folder,
            None,
            None,
            RowDecorators::collect(&state),
        );
        assert!(!model.has_location());
    }

    /// 列挙完了で 0 件だったら、ビューへ「このフォルダーは空です」を出すよう伝わること。
    #[test]
    fn apply_items_to_pane_reports_empty_folder() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item()],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::EmptyFolder);
    }

    /// 項目があれば、直前に立っていた状態（読み込み中等）が確実に畳まれること。
    #[test]
    fn apply_items_to_pane_clears_placeholder_when_items_arrive() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::None);
    }

    /// ストリーミング初回バッチの到着で「読み込み中」が畳まれること（#533 の「初回バッチ未着」
    /// 期間に限定する、という #897 の条件）。列挙途中なので「空です」とは言わない。
    #[test]
    fn handle_list_dir_partial_clears_loading_on_first_batch() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let fs = state.services.file_system.clone();

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }

        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt")],
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::None);
    }

    /// 起動時の初回同期列挙が失敗したら、印を残して HWND 確定後の開き直しへ引き継ぐ（#1956）。
    ///
    /// 現在地が「鍵が要って解決できなかった書庫」＝埋め草 FS の状態を作る。以前はこの経路が
    /// `unwrap_or_default()` でエラーを空リストへ潰しており、`in_flight_listing` も立たないため
    /// パスワードプロンプトにもエラー通知にも**一度も届かなかった**。
    #[test]
    fn apply_initial_listing_marks_the_tab_when_the_listing_fails() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(
                crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem::new(
                    AppError::ArchivePasswordRequired("secret.7z".to_string()),
                ),
            ));

        DirectoryListingController::apply_initial_listing(&mut state, 0);

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .initial_listing_failed,
            "失敗した初回列挙は印を残し、空の一覧を中身として確定させてはいけない"
        );
        // #1956 の軸は「利用者に何が見えているか」。印だけ見ていると、開き直しが着地するまで
        // 「このフォルダーは空です」を掲げ続ける状態を誰も検査しないままになる。
        assert_eq!(
            *placeholder.lock().unwrap(),
            ViewPlaceholder::Loading,
            "開き直しを待つ間は「空です」ではなく「読み込み中」"
        );
    }

    /// 起動時の同期列挙も列挙フィルタ（常時非表示パターン #1457）を通る。
    ///
    /// この経路は `StreamingSink` を通らないので、ここで落とさないと復元先の `Thumbs.db` が
    /// 起動直後だけ見える。
    #[test]
    fn apply_initial_listing_applies_the_global_hide_patterns() {
        use crate::domain::config::{AppConfig, FilterConfig};
        let fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]));
        fs.set_directory_listing(
            PathBuf::from("C:\\"),
            vec![mk_item("keep.txt"), mk_item("Thumbs.db")],
        );
        let mut state = create_test_state_with_fs(fs);
        state.ui.global_hide =
            crate::presentation::windows::window_state::GlobalHideState::new(&AppConfig {
                filter: Some(FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: Some(vec!["thumbs.db".to_string()]),
                    held_scopes_operations: None,
                }),
                ..Default::default()
            });
        let (items, _placeholder) = attach_mock_list_view_observed(&mut state);

        DirectoryListingController::apply_initial_listing(&mut state, 0);

        let names: Vec<String> = items
            .lock()
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert!(names.contains(&"keep.txt".to_string()), "{names:?}");
        assert!(
            !names.contains(&"Thumbs.db".to_string()),
            "起動時の同期列挙でも常時非表示パターンが効く: {names:?}"
        );
    }

    /// 列挙できた起動では印が立たない＝HWND 確定後の開き直しが走らない（#1956）。
    #[test]
    fn apply_initial_listing_leaves_the_tab_unmarked_on_success() {
        let mut state =
            create_test_state_with_fs(Arc::new(crate::tests::mocks::MockFileSystem::new(vec![
                "C:\\",
            ])));
        let (items, placeholder) = attach_mock_list_view_observed(&mut state);

        DirectoryListingController::apply_initial_listing(&mut state, 0);

        assert!(
            !state.ui.pane_manager.panes[0]
                .active_tab()
                .initial_listing_failed
        );
        // `MockFileSystem` は列挙できたフォルダーへ `dummy.txt` を 1 件返す。
        assert!(
            items.lock().unwrap().iter().any(|i| i.name == "dummy.txt"),
            "成功した初回列挙はそのまま描画される"
        );
        assert_eq!(
            *placeholder.lock().unwrap(),
            ViewPlaceholder::None,
            "成功した起動に「読み込み中」を残さない"
        );
    }

    /// 越境の着地（#1408）を預けた列挙が**失敗**したら、着地点は落ち、スライドショー（#2015）の
    /// 越境なら走行も止まること。
    ///
    /// **`handle_list_dir_complete` の `result.is_err()` の分岐を外すと落ちる**——着地点が
    /// 残り、`advance_in_progress` がそれを見続けて走行中の表示のまま全 tick を捨て続ける
    /// （PR#2077 レビュー P2）。取消（`OperationCancelled`）も同じ経路なので後半で見る。
    #[test]
    fn a_failed_landing_listing_drops_the_marker_and_ends_the_slideshow() {
        use crate::presentation::windows::window_state::SlideshowRun;

        for err in [
            AppError::PermissionDenied("C:\\dest".to_string()),
            AppError::OperationCancelled,
        ] {
            let mut state = create_test_state();
            attach_mock_list_view(&mut state);
            let window = HWND(std::ptr::null_mut());
            let job = JobId::from_raw(9);
            let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
            let run = crate::presentation::windows::window_state::SlideshowRunId(1);
            state.ui.layout_state.slideshow = Some(SlideshowRun {
                id: run,
                view_id,
                interval_ms: 1000,
            });
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.in_flight_listing = Some(job);
                tab.pending_advance_landing = Some(PendingAdvanceLanding {
                    job,
                    landing: AdvanceLanding::FirstFile,
                    origin: AdvanceOrigin::Slideshow(run),
                });
            }

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: VirtualPath::from_physical(PathBuf::from("C:\\dest")),
                    result: Err(err),
                },
            );

            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .pending_advance_landing
                    .is_none(),
                "失敗した列挙の着地点は残らないこと"
            );
            assert!(
                state.ui.layout_state.slideshow.is_none(),
                "スライドショーの越境が着地できなかったら走行を止めること"
            );
        }
    }

    /// **前の走行**が投げた着地の列挙が失敗しても、始め直した**今の走行**は止めないこと
    /// （着地点だけ落ちる）。
    ///
    /// 形は「A を開始 → 越境の列挙中に A を停止（着地点は残る）→ B を開始 → A の列挙が失敗して
    /// 届く」。**`handle_list_dir_complete` の停止を `stop_run` でなく `stop` にすると落ちる**
    /// （PR#2077 レビュー P2 の 3 回目）。
    #[test]
    fn a_failed_landing_of_a_previous_run_does_not_end_the_current_run() {
        use crate::presentation::windows::window_state::SlideshowController;

        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![mk_item("only.txt")],
            Some("only.txt"),
            true,
        )
        .expect("apply should succeed");

        // A を開始し、A の tick が越境してナビゲーションを投げた（着地待ち）状況を作る。
        SlideshowController::toggle(&mut state);
        let run_a = state
            .ui
            .layout_state
            .slideshow
            .as_ref()
            .expect("A が走る")
            .id;
        let job = JobId::from_raw(11);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.pending_advance_landing = Some(PendingAdvanceLanding {
                job,
                landing: AdvanceLanding::FirstFile,
                origin: AdvanceOrigin::Slideshow(run_a),
            });
        }
        // 利用者が A を止め（着地待ちは仕様どおり残る）、すぐ B を始める。
        SlideshowController::toggle(&mut state);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_some(),
            "前提: 着地待ちは停止で消えない"
        );
        SlideshowController::toggle(&mut state);
        let run_b = state
            .ui
            .layout_state
            .slideshow
            .as_ref()
            .expect("B が走る")
            .id;
        assert_ne!(run_a, run_b);

        // A の列挙が失敗して届く。
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\dest")),
                result: Err(AppError::OperationCancelled),
            },
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_none(),
            "A の着地点は落ちること"
        );
        assert_eq!(
            state.ui.layout_state.slideshow.as_ref().map(|run| run.id),
            Some(run_b),
            "A の失敗で B を止めないこと"
        );
    }

    /// 利用者の越境（`User`）の着地が失敗しても、走行中のスライドショーは巻き込まないこと
    /// （着地点だけ落ちる）。
    #[test]
    fn a_failed_manual_landing_does_not_end_a_running_slideshow() {
        use crate::presentation::windows::window_state::SlideshowRun;

        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let job = JobId::from_raw(10);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.layout_state.slideshow = Some(SlideshowRun {
            id: crate::presentation::windows::window_state::SlideshowRunId(1),
            view_id,
            interval_ms: 1000,
        });
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.pending_advance_landing = Some(PendingAdvanceLanding {
                job,
                landing: AdvanceLanding::LastFile,
                origin: AdvanceOrigin::User,
            });
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\dest")),
                result: Err(AppError::OperationCancelled),
            },
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_none()
        );
        assert!(
            state.ui.layout_state.slideshow.is_some(),
            "手動の越境の失敗でスライドショーは止めないこと"
        );
    }

    /// 表示中フォルダー自身の再列挙が失敗したら、要因つきのエラー状態がビューへ渡ること。
    /// ナビゲーション自体は従来どおりコミットされない。
    #[test]
    fn handle_list_dir_complete_reports_error_cause_for_displayed_path() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }
        // 失敗した列挙が「今表示しているフォルダー」のものである状況を作る。
        let displayed = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: displayed.clone(),
                result: Err(AppError::PermissionDenied("C:\\".to_string())),
            },
        );

        // 要因つきのエラー状態になっている（文言は i18n 未初期化ならキー、初期化済みなら訳文
        // だが、いずれにせよ空でない要因が載る）。
        match &*placeholder.lock().unwrap() {
            ViewPlaceholder::Error { key, args } => assert!(
                !key.is_empty() && !args.is_empty(),
                "エラー要因が空だと「読み込み中」との区別が付かない"
            ),
            other => panic!("expected Error placeholder, got {other:?}"),
        }
        // 失敗時はナビゲーションをコミットしない（従来どおり）。
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .navigator
                .get_current_path(),
            &displayed
        );
    }

    /// **別の場所へ移ろうとして**失敗したときは、表示中フォルダーへエラーを重ねない。
    /// navigator はコミットされず一覧は元のまま健在なので、そこへエラーを出すと
    /// 「見えているフォルダーが壊れた」と誤解させる。同時に「読み込み中」は必ず畳む
    /// （残すと空フォルダー表示中の移動失敗で「読み込み中…」が消えなくなる）。
    #[test]
    fn handle_list_dir_complete_restores_displayed_state_when_navigation_fails() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let window = HWND(std::ptr::null_mut());

        // 表示中フォルダーは「`..` のみ＝空」。ここから別の場所へ移ろうとして失敗する。
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item()],
            None,
            true,
        )
        .expect("apply should succeed");
        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::EmptyFolder);

        let job = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }

        let elsewhere = VirtualPath::from_physical(PathBuf::from("C:\\denied"));
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: elsewhere.clone(),
                result: Err(AppError::PermissionDenied("C:\\denied".to_string())),
            },
        );

        // エラーではなく、表示中フォルダーの確定状態（空フォルダー）へ戻っている。
        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::EmptyFolder);
    }

    /// キャンセル（新ナビが旧ジョブを潰した）の完了通知でプレースホルダーを触らないこと。
    /// ここで畳むと、後続ナビが立てた「読み込み中」を遅延到着した旧通知が消してしまう。
    #[test]
    fn handle_list_dir_complete_leaves_placeholder_on_cancel() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\x")),
                result: Err(AppError::OperationCancelled),
            },
        );

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::Loading);
    }

    // ─── 監視を持たない FS の自己削除フォールバック配線（#1310） ────────────────
    //
    // 判定と祖先探索そのものは `dir_watcher_controller` 側で固定している。ここで見るのは
    // **列挙の完了がその確認へ繋がっているか**（#708 の教訓: 実装のテストと配線のテストは別物）。
    // 起こす条件を間違えると、実機では何も起きないか、逆にナビゲーションのたびにクラウドへ
    // 余計な往復が増える。

    /// 削除される側のフォルダー（`Google Drive/Folder1/Folder3`）。
    const FOLDER3: &[(&str, &str)] = &[
        ("root", "Google Drive"),
        ("id1", "Folder1"),
        ("id3", "Folder3"),
    ];

    /// 再列挙 (Replace) が**成功**しても、表示中フォルダー自身の健在を確かめること。
    ///
    /// Google Drive の列挙は `'{id}' in parents` というクエリなので、**消えた親 ID でも
    /// 200 + 空リスト**が返る。列挙の成否だけを見ていると、削除済みフォルダーが「空のフォルダー」
    /// として居座る（Issue #1310 の実機症状そのもの）。
    #[test]
    fn an_unwatched_pane_checks_itself_after_a_successful_refresh() {
        use crate::presentation::windows::window_state::pane_test_support::{
            gd_path, next_probe, probing_fs, show_gdrive_folder,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_mock_list_view(&mut state);
        let (probe, rx, _gate) = probing_fs(&["id3"]);
        let fs: Arc<dyn crate::domain::FileSystem> = probe;
        show_gdrive_folder(&mut state, FOLDER3, fs.clone());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: gd_path(FOLDER3),
                result: Ok(PreparedListing {
                    path: gd_path(FOLDER3),
                    fs,
                    items: vec![],
                    kind: NavKind::Replace,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            next_probe(&rx).path,
            PathBuf::from("id3"),
            "空の一覧が返っただけでは健在の証明にならないので、項目自身を確かめる"
        );
    }

    /// 通常のナビゲーション (Push) では確かめない。移った先は今まさに列挙できた場所なので、
    /// 1 往復増やす理由がない（クラウドは往復がそのまま API クォータになる）。
    #[test]
    fn an_unwatched_pane_does_not_check_itself_on_ordinary_navigation() {
        use crate::presentation::windows::window_state::pane_test_support::{
            existence_probe_in_flight, gd_path, probing_fs, show_gdrive_folder,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_mock_list_view(&mut state);
        // ゲートを握ってワーカーを止めておく。「確認が起きていない」はチャネルの空振りでは
        // 見られない（まだ届いていないだけかもしれない）ので、引換券で見る。
        let (probe, _rx, gate) = probing_fs(&["id3"]);
        let held = gate.lock().unwrap();
        let fs: Arc<dyn crate::domain::FileSystem> = probe;
        show_gdrive_folder(&mut state, FOLDER3, fs.clone());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: gd_path(FOLDER3),
                result: Ok(PreparedListing {
                    path: gd_path(FOLDER3),
                    fs,
                    items: vec![],
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert!(
            !existence_probe_in_flight(&state, 0),
            "移動のたびに往復を増やさない"
        );
        drop(held);
    }

    // ── 暗号化書庫を開けなかったときの再試行（#1397）─────────────────────

    /// `C:\secret.7z` の中を指す `archive://` パス。
    fn encrypted_archive_path() -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\secret.7z"))),
            internal_path: PathBuf::new(),
        }
    }

    /// 列挙が失敗したとき、`(尋ねられた内容, 預かっている鍵, 出されたエラー文言)` を返す。
    ///
    /// エラーは**件数ではなく文言**で見る。尋ね直しに成功すると同じ場所へ開き直すが、テスト用の
    /// 状態は provider を 1 つも持たない（`pane_test_support` の `Vec::new()`）ため、その
    /// 開き直しが別のエラーを出す。件数で見るとそれを数えてしまい、**尋ね直したのに落ちた**と
    /// 読めてしまう。見たいのは「元の失敗をそのまま報告していないこと」なので、そこを直接見る。
    fn complete_with(
        error: AppError,
        stored: Option<&str>,
    ) -> (
        Vec<(
            String,
            crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
        )>,
        Option<String>,
        Vec<String>,
    ) {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        if let Some(stored) = stored {
            state.services.archive_password.set(
                &crate::domain::archive_identity::ArchiveIdentity::physical(PathBuf::from(
                    r"C:\secret.7z",
                )),
                Some(stored.to_string()),
            );
        }

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // 鍵のプロンプトは投函されるので、配送まで回す（#1942）。
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(error),
                },
            )
        });

        let asked = dialogs.archive_password_calls.lock().unwrap().clone();
        let stored = state
            .services
            .archive_password
            .password_for(Path::new(r"C:\secret.7z"));
        let errors = dialogs
            .error_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, message)| message.clone())
            .collect();
        (asked, stored, errors)
    }

    /// **鍵が要る書庫を開こうとして失敗したら、尋ねて開き直す。**
    ///
    /// ここは利用者が開こうとした結果が届く唯一の合流点。エラーを出して終わると、
    /// ヘッダーを暗号化した 7z は**開く手段がまったく無くなる**。
    #[test]
    fn a_password_protected_archive_prompts_instead_of_alerting() {
        let original = AppError::ArchivePasswordRequired("secret.7z".to_string());
        let reported = crate::presentation::error_notification::ErrorPresenter::localize(&original);
        let (asked, stored, errors) = complete_with(original, None);

        assert_eq!(
            asked,
            vec![(
                "secret.7z".to_string(),
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
            )],
            "書庫名つき・初回として尋ねられていない"
        );
        assert_eq!(
            stored,
            Some("hunter2".to_string()),
            "入力された鍵が預かられていない（開き直しても同じ失敗になる）"
        );
        assert!(
            !errors.contains(&reported),
            "尋ね直せたのに元の失敗をそのまま報告している: {errors:?}"
        );
    }

    /// **間違っていた場合は、預かりを捨ててから「再入力」として尋ねる。**
    ///
    /// 捨てないと、間違えた鍵がその書庫に貼り付いたまま一覧もプレビューも失敗し続ける。
    #[test]
    fn an_incorrect_password_is_dropped_before_asking_again() {
        let original = AppError::ArchivePasswordIncorrect("secret.7z".to_string());
        let reported = crate::presentation::error_notification::ErrorPresenter::localize(&original);
        let (asked, stored, errors) = complete_with(original, Some("wrong"));

        assert_eq!(
            asked,
            vec![(
                "secret.7z".to_string(),
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Retry
            )],
            "「再入力」として尋ねられていない"
        );
        assert_eq!(
            stored,
            Some("hunter2".to_string()),
            "間違えた鍵が残っている（次の一覧も同じ鍵で失敗し続ける）"
        );
        assert!(
            !errors.contains(&reported),
            "尋ね直せたのに元の失敗をそのまま報告している: {errors:?}"
        );
    }

    /// **解決できないまま復元されたタブから届いた失敗でも尋ねる**（#1802）。
    ///
    /// 前回終了時に書庫の中を開いていたタブは、FS を解決できないまま復元されうる——ネストした
    /// 内側書庫は外側の鍵が要るので `resolve` の時点で `ArchivePasswordRequired` になり、それが
    /// 埋め草（`UnresolvedFileSystem`）に包まれて届く。**包みはバリアントで振り分ける判定を
    /// 素通りさせる**ので、剥がさずに照合すると鍵を尋ねずにエラーで終わる。
    ///
    /// 「再入力」の出し分けも同じ包み越しで決まることを、鍵違いの側で一緒に固定する（片方だけ
    /// 剥がすと文言が入れ替わる）。
    #[test]
    fn a_wrapped_password_failure_still_prompts() {
        for (inner, expect_retry, stored_before) in [
            (
                AppError::ArchivePasswordRequired("secret.7z".to_string()),
                false,
                None,
            ),
            (
                AppError::ArchivePasswordIncorrect("secret.7z".to_string()),
                true,
                Some("wrong"),
            ),
        ] {
            let wrapped = AppError::Unresolved(Arc::new(inner));
            let (asked, stored, _) = complete_with(wrapped, stored_before);
            let expect_prompt = if expect_retry {
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Retry
            } else {
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
            };

            assert_eq!(
                asked,
                vec![("secret.7z".to_string(), expect_prompt)],
                "包まれた失敗で尋ねられていない（または初回/再入力の出し分けが逆）"
            );
            assert_eq!(
                stored,
                Some("hunter2".to_string()),
                "入力された鍵が預かられていない"
            );
        }
    }

    /// **失敗したタブがアクティブでなければ尋ねない**（PR#1649 レビュー P2）。
    ///
    /// 開き直しに使う `navigate_to_path` が動かすのは**そのペインのアクティブタブ**なので、
    /// タブ A の列挙中に B へ切り替えていると、A の失敗で出したプロンプトの答えで **B が
    /// A の行き先へ飛ぶ**。尋ねずに従来のエラーへ落とし、そのタブへ戻ってから開き直させる。
    #[test]
    fn a_background_tab_failure_never_prompts() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        // タブ A（index 0）で列挙中に、タブ B（index 1）へ切り替える。
        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0].tabs[0].in_flight_listing = Some(job);
        let added = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\other")));
        state.ui.pane_manager.panes[0].set_active_tab_index(added);
        assert_ne!(added, 0, "タブが増えていない（この検査が空回りする）");

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: encrypted_archive_path(),
                result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
            },
        );

        assert!(
            dialogs.archive_password_calls.lock().unwrap().is_empty(),
            "非アクティブタブの失敗でプロンプトが出ている（答えが別タブを動かす）"
        );
        assert!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z"))
                .is_none()
        );
    }

    /// **ネストした書庫は、根の物理書庫ではなく自分自身の名前で尋ね、自分自身へ預ける**
    /// （#1972）。
    ///
    /// 根まで畳むと 3 つ同時に壊れる——(1) 預けた鍵が provider の引き当てに現れず、確定する
    /// たびに同じプロンプトが出続ける (2) 外側の鍵と内側の鍵が同じ書庫として畳まれる
    /// （#1961 の重複排除）(3) `inner.7z` の鍵を訊きながら `outer.zip` と表示する。
    #[test]
    fn a_nested_archive_asks_and_stores_for_the_inner_archive() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        // `C:\outer.zip` の中の `inner.7z` のルート。
        let nested = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_archive(
                PathBuf::from(r"C:\outer.zip"),
                PathBuf::from("inner.7z"),
            )),
            internal_path: PathBuf::new(),
        };

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: nested.clone(),
                    result: Err(AppError::ArchivePasswordRequired("inner.7z".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().clone(),
            vec![(
                "inner.7z".to_string(),
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
            )],
            "訊いている書庫の名前が最外殻になっている"
        );
        let inner_identity =
            crate::application::archive_password::identity_of(&nested).expect("内側の書庫の同一性");
        assert_eq!(
            state
                .services
                .archive_password
                .password_for_identity(&inner_identity),
            Some("hunter2".to_string()),
            "内側の書庫の鍵が、その書庫の同一性へ預けられていない"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\outer.zip")),
            None,
            "内側の書庫の鍵が最外殻の書庫の鍵として預けられている"
        );
        // **平坦化したパスでは引けない**（PR#1976 レビュー P1 の 2 件目）。物理の根と書庫の
        // 中の成分では比較規則が違うので、1 本に繋いだ綴りは別物として扱う。
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\outer.zip\inner.7z")),
            None,
            "平坦化したパスが内側の書庫の鍵を引き当てている"
        );
    }

    /// 鍵のプロンプトを開く材料を、失敗したタブの `view_id` 付きで組む。
    fn password_request(
        state: &WindowState,
        pane_idx: usize,
        tab_idx: usize,
    ) -> ArchivePasswordRequest {
        ArchivePasswordRequest {
            archive: crate::domain::archive_identity::ArchiveIdentity::physical(PathBuf::from(
                r"C:\secret.7z",
            )),
            archive_name: "secret.7z".to_string(),
            retry: false,
            predates_answer: false,
            pane_idx,
            view_id: state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id,
            requested_path: encrypted_archive_path(),
            error: AppError::ArchivePasswordRequired("secret.7z".to_string()),
        }
    }

    /// **投函してから配送されるまでにタブが閉じられていたら、尋ねずに畳む**（#1942 レビュー P2）。
    ///
    /// 投函はキューの末尾に積まれるので、先に待っていたタブ閉鎖が先に処理されうる。控えた
    /// 添字をそのまま使うと**別のタブを指すか範囲外**になり、失敗表示の側で落ちる。
    #[test]
    fn a_closed_tab_drops_the_password_prompt() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        // 失敗したのは 2 枚目のタブ。要求を組んでから閉じる（＝配送までに閉じられた形）。
        let tab_idx = state.ui.pane_manager.panes[0].add_tab(encrypted_archive_path());
        let request = password_request(&state, 0, tab_idx);
        assert!(state.ui.pane_manager.panes[0].remove_tab(tab_idx));

        with_modal_pump(&mut state, |_, window| unsafe {
            DirectoryListingController::open_archive_password(window, request)
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            0,
            "閉じられたタブのために鍵を尋ねてはいけない"
        );
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "見せる相手が居ないのにエラーを出している"
        );
        assert!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z"))
                .is_none(),
            "尋ねていないのに鍵を預かっている"
        );
    }

    /// **アクティブでないタブには尋ねず、失敗の表示へ落とす**（#1942 レビュー P2）。
    ///
    /// 開き直しに使う `navigate_to_path` が動かすのは**ペインのアクティブタブ**なので、
    /// 切り替わったあとに尋ねると、答えた鍵で別のタブが書庫へ飛ぶ。
    #[test]
    fn a_backgrounded_tab_gets_the_failure_instead_of_the_prompt() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        // 失敗したのは 2 枚目。要求を組んだあとで 1 枚目へ切り替える。
        let tab_idx = state.ui.pane_manager.panes[0].add_tab(encrypted_archive_path());
        let request = password_request(&state, 0, tab_idx);
        state.ui.pane_manager.panes[0].switch_tab(0);

        with_modal_pump(&mut state, |_, window| unsafe {
            DirectoryListingController::open_archive_password(window, request)
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            0,
            "アクティブでないタブのために鍵を尋ねてはいけない"
        );
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            1,
            "尋ねないなら、尋ねなかったときと同じ失敗の見せ方へ落とすこと"
        );
    }

    /// **中断したら従来どおりエラーを出す。** 黙って戻ると「読み込み中」のまま何も起きない。
    #[test]
    fn cancelling_the_prompt_falls_back_to_the_normal_error() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(None);

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        assert_eq!(dialogs.archive_password_calls.lock().unwrap().len(), 1);
        assert!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z"))
                .is_none(),
            "中断したのに鍵が預かられている"
        );
        let reported: Vec<String> = dialogs
            .error_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, message)| message.clone())
            .collect();
        assert!(
            reported.contains(
                &crate::presentation::error_notification::ErrorPresenter::localize(
                    &AppError::ArchivePasswordRequired("secret.7z".to_string())
                )
            ),
            "中断したら従来どおり失敗を知らせるべき: {reported:?}"
        );
    }

    /// 左右のペインが同じ暗号化書庫で失敗した状態（#1961 の到達条件）。
    ///
    /// 起動時の固定フォルダーは左右とも同じ場所を開く（#1472）ので、そこが暗号化書庫だと
    /// **同じ書庫の失敗がペインごとに独立して届く**。両ペインにビューを差し込むのは、
    /// 逆ペインが何を見せられたかまで見るため。
    fn dual_pane_password_state() -> (
        WindowState,
        Arc<crate::tests::mocks::MockDialogService>,
        Arc<std::sync::Mutex<ViewPlaceholder>>,
    ) {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view_observed_on, create_test_state_observing_dialogs,
            push_second_pane,
        };

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        push_second_pane(&mut state);
        attach_mock_list_view(&mut state);
        let (_, other_placeholder) = attach_mock_list_view_observed_on(&mut state, 1);
        (state, dialogs, other_placeholder)
    }

    /// 鍵のプロンプトを**投函**する（配送は呼び出し側の `with_modal_pump` / 表示中フック）。
    fn post_password_prompt(window: HWND, request: ArchivePasswordRequest) {
        let posted = crate::presentation::windows::main_window::app_message::try_post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::ArchivePassword {
                request: Box::new(request),
            }),
        );
        assert!(posted.is_ok(), "足場が投函を捕まえていない");
    }

    /// **同じ書庫について尋ねるのは 1 回**（#1961）。
    ///
    /// 2 件は同時に積まれており、1 枚目のモーダルループが 2 件目をその場で配送する。つまり
    /// 「開く前に預かり済みかを見る」だけでは取りこぼす——1 枚目はまだ鍵を預けていない。
    /// ここは表示中フックでその形（開いている最中に 2 件目が届く）を作って固定する。
    #[test]
    fn the_same_archive_is_asked_about_once_across_panes() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        // 1 枚目が開いている最中に、溜まっている投函を配送する（製品のモーダルループと同じ）。
        dialogs.set_archive_password_on_show(crate::tests::modal_pump::deliver_pending);

        with_modal_pump(&mut state, |state, window| {
            // 右ペインぶんを先に積んでおく（＝左を開いている最中に届く）。
            let other = password_request(state, 1, 0);
            post_password_prompt(window, other);
            let mine = password_request(state, 0, 0);
            unsafe { DirectoryListingController::open_archive_password(window, mine) };
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "同じ書庫の同じ鍵を 2 回入力させている"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z")),
            Some("hunter2".to_string()),
            "入力された鍵が預かられていない"
        );
        // **待っていたペインも開き直している。** このテスト状態は書庫 provider を 1 つも持たない
        // （`pane_test_support` の `Vec::new()`）ので、開き直しは左右どちらでも失敗し、その失敗が
        // 1 件ずつ報告される。後続を黙って捨てるとここは 1 件にしかならず、製品では逆ペインが
        // 「読み込み中」のまま固まる（#897 が塞いだ形）。
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            2,
            "待っていたペインが開き直されていない"
        );
    }

    /// **中断したら、待っていたペインにも失敗を見せる。ただし知らせるのは 1 回**（#1961）。
    ///
    /// 見せないと逆ペインが「読み込み中」のまま固まる（#897 が塞いだ形）。かといって
    /// ペインごとに知らせると、同じ書庫の同じ失敗でメッセージボックスが 2 枚出る。
    #[test]
    fn cancelling_the_shared_prompt_shows_both_panes_but_notifies_once() {
        let (mut state, dialogs, other_placeholder) = dual_pane_password_state();
        dialogs.push_archive_password_result(None);
        dialogs.set_archive_password_on_show(crate::tests::modal_pump::deliver_pending);
        // 逆ペインが**その書庫を表示しようとしている**形にする（起動時の固定フォルダーと同じ
        // ——失敗したパスと表示中パスが一致してはじめてエラーの表示へ差し替わる, #897）。
        show_archive_in_pane(&mut state, 1);

        with_modal_pump(&mut state, |state, window| {
            let other = password_request(state, 1, 0);
            post_password_prompt(window, other);
            let mine = password_request(state, 0, 0);
            unsafe { DirectoryListingController::open_archive_password(window, mine) };
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "中断したのに 2 回尋ねている"
        );
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            1,
            "同じ書庫の同じ失敗をペインの数だけ知らせている"
        );
        assert!(
            matches!(
                &*other_placeholder.lock().unwrap(),
                ViewPlaceholder::Error { .. }
            ),
            "待っていたペインが「読み込み中」のまま置き去りになっている"
        );
    }

    /// **答えに間に合わなかった列挙の失敗は、尋ねずに開き直す**（#1961 / PR#1971 レビュー P1）。
    ///
    /// 逆ペインの列挙は左と同時に走り出しているので、鍵なしのまま走り切る。その失敗の配送だけが
    /// 入力確定の後になった回でも、尋ね直せば同じ鍵を 2 回入力させることになる。
    ///
    /// **入口から通す**（`handle_list_dir_complete` → 投函 → 配送）。配送だけを叩くと、
    /// 「鍵を預けた瞬間に走っていたか」を判定する材料がどこで作られるかを見ないまま緑になる。
    #[test]
    fn a_listing_that_missed_the_answer_reopens_without_asking() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        // 右ペインの列挙は左と同時に走り出しており、答えの時点でもまだ走っている。
        let left = JobId::from_raw(1);
        let right = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(left);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .in_flight_listing = Some(right);

        // 左が先に失敗 → プロンプト → `hunter2` を確定。
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: left,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });
        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "前提: 左で 1 回だけ尋ねられている"
        );

        // 右の失敗はここで戻る（鍵なしで走り切ったぶん）。
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: right,
                    pane_index: 1,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "答えに間に合わなかった列挙のために、同じ鍵をもう一度尋ねている"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z")),
            Some("hunter2".to_string()),
            "遅れて戻った失敗が、正しい鍵を巻き添えで消している"
        );
    }

    /// **中断も決着である**（#1961 / PR#1971 レビュー P1）。
    ///
    /// 中断した時点でまだ走っている同じ書庫の列挙は、中断より前の鍵で走り切っている。その失敗が
    /// 遅れて届いたときに同じ問いを立て直すと、利用者は一度「要らない」と答えたのにもう一度
    /// 訊かれ、断ればエラーの知らせも 2 回出る（#1961 の症状そのもの）。**尋ね直さず表示だけ**へ
    /// 落とす。
    ///
    /// モーダル中に届いた後続（`waiting` へ積まれる側）とは**別の経路**なので、そちらを見る
    /// `cancelling_the_shared_prompt_shows_both_panes_but_notifies_once` では固定できない。
    #[test]
    fn a_listing_that_missed_the_cancellation_is_shown_without_asking_again() {
        let (mut state, dialogs, other_placeholder) = dual_pane_password_state();
        dialogs.push_archive_password_result(None);
        // 逆ペインも**その書庫を表示しようとしている**形（失敗した列挙が表示中パスのもので
        // ないと、エラーの表示へ差し替わらない, #897）。
        show_archive_in_pane(&mut state, 1);

        let left = JobId::from_raw(1);
        let right = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(left);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .in_flight_listing = Some(right);

        // 左が失敗 → プロンプト → 中断。右のジョブはまだ走っている。
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: left,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });
        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "前提: 左で 1 回だけ尋ねて中断した"
        );
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            1,
            "前提: 中断の知らせは 1 回"
        );

        // 右の失敗が遅れて届く。
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: right,
                    pane_index: 1,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "中断した後なのに、遅れて届いた失敗が同じ書庫の鍵をもう一度尋ねている"
        );
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            1,
            "同じ書庫の同じ失敗を 2 回知らせている"
        );
        assert!(
            matches!(
                &*other_placeholder.lock().unwrap(),
                ViewPlaceholder::Error { .. }
            ),
            "遅れて届いたペインが「読み込み中」のまま置き去りになっている"
        );
    }

    /// **開き直した先がまた「鍵が要る」で戻ったら、今度は尋ねる**（#1961）。
    ///
    /// ここが無条件の使い回しになると、鍵を預かったまま `ArchivePasswordRequired` が戻り続ける
    /// 形——空の鍵は正当な預かり値だが provider へ渡せば「鍵が要る」で戻る——で列挙と開き直しが
    /// **無限に回る**。止まるのはジョブの同一性による: 控えてあるのは鍵を預けた瞬間に走っていた
    /// ジョブだけで、開き直しが投入する新しいジョブは載っていない。
    ///
    /// **入口から通す**（`handle_list_dir_complete`）。印を直に立てて配送だけを叩くと、
    /// 何が印を消しているのかを一度も通らないまま緑になる。
    #[test]
    fn the_reopen_that_fails_again_is_asked_about() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        // 1 枚目（左）と、開き直しが失敗したあとの 2 枚目（右）で 2 回ぶん。
        dialogs.push_archive_password_result(Some(String::new()));
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        let left = JobId::from_raw(1);
        let right = JobId::from_raw(2);
        let reopened = JobId::from_raw(3);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(left);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .in_flight_listing = Some(right);

        // 左が失敗 → プロンプト → 空の鍵を確定（預かるが、provider は「鍵が要る」で戻す鍵）。
        // 右のジョブが控えられる。
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: left,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        // 右の失敗（控えてあるぶん）→ 尋ねずに開き直す。
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: right,
                    pane_index: 1,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });
        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "前提: 控えてあるぶんは尋ねずに開き直している"
        );

        // その開き直しのジョブがまた「鍵が要る」で戻る。**ここは尋ねなければ止まらない。**
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .in_flight_listing = Some(reopened);
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: reopened,
                    pane_index: 1,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            2,
            "開き直しの失敗まで使い回している（尋ねる機会が来ないまま回り続ける）"
        );
    }

    /// **鍵違いで尋ね直すときは、通らなかった鍵を捨ててから尋ねる**（#1397 の規律）。
    ///
    /// 捨てないと、間違えた鍵がその書庫に貼り付いて一覧もプレビューも失敗し続ける。捨てる場所を
    /// 投函時から尋ねる直前へ移した（#1961）ので、ここで固定する。
    #[test]
    fn the_rejected_password_is_dropped_just_before_asking_again() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        // 中断して終わる（答えると預かりが上書きされて、捨てたかどうかが見えない）。
        dialogs.push_archive_password_result(None);
        state.services.archive_password.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(PathBuf::from(
                r"C:\secret.7z",
            )),
            Some("wrong".to_string()),
        );

        with_modal_pump(&mut state, |state, window| {
            let mut request = password_request(state, 0, 0);
            request.retry = true;
            unsafe { DirectoryListingController::open_archive_password(window, request) };
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "前提: 尋ねている"
        );
        assert!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z"))
                .is_none(),
            "通らなかった鍵が預かりに残っている"
        );
    }

    /// **投函の時点では捨てない**（#1961）。
    ///
    /// 捨ててしまうと、同じ書庫を先に尋ねた別ペインの**正しい鍵**まで消える——左右の再列挙が
    /// 前後してずれた回に、遅れて戻った側の失敗が巻き添えにする。消えれば尋ね直しになるうえ、
    /// まだ開き直していなかった側も鍵を失って失敗する。
    #[test]
    fn a_late_retry_failure_keeps_the_password_another_pane_just_stored() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        // 先に別ペインが答えた鍵が預かられている状態。
        state.services.archive_password.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(PathBuf::from(
                r"C:\secret.7z",
            )),
            Some("right".to_string()),
        );

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // 遅れて戻った「鍵違い」の失敗。**投函だけ**を見るので配送は回さない。
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: encrypted_archive_path(),
                result: Err(AppError::ArchivePasswordIncorrect("secret.7z".to_string())),
            },
        );

        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z")),
            Some("right".to_string()),
            "先に答えられた鍵が、遅れて戻った失敗に巻き添えで消されている"
        );
        assert!(
            dialogs.archive_password_calls.lock().unwrap().is_empty(),
            "前提: ここは投函だけで、まだ尋ねていない"
        );
    }

    /// **書庫の同一性は預かり所と同じ比較器で見る**（#958 / #1961）。
    ///
    /// `PathBuf` の `==` に戻すと綴り違いで別物になり、同じ書庫なのに 2 回尋ねる。
    #[test]
    fn the_same_archive_spelled_differently_still_waits_for_the_open_prompt() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        dialogs.set_archive_password_on_show(crate::tests::modal_pump::deliver_pending);

        with_modal_pump(&mut state, |state, window| {
            let mut other = password_request(state, 1, 0);
            other.archive = crate::domain::archive_identity::ArchiveIdentity::physical(
                PathBuf::from(r"c:\SECRET.7z"),
            );
            post_password_prompt(window, other);
            let mine = password_request(state, 0, 0);
            unsafe { DirectoryListingController::open_archive_password(window, mine) };
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "綴りが違うだけの同じ書庫を別物として扱っている"
        );
    }

    /// **対照: 別の書庫は別に尋ねる。** 畳みすぎると、2 つ目の書庫が鍵を尋ねられないまま
    /// 開けなくなる。
    #[test]
    fn a_different_archive_still_gets_its_own_prompt() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        dialogs.push_archive_password_result(Some("swordfish".to_string()));
        dialogs.set_archive_password_on_show(crate::tests::modal_pump::deliver_pending);

        with_modal_pump(&mut state, |state, window| {
            let mut other = password_request(state, 1, 0);
            other.archive = crate::domain::archive_identity::ArchiveIdentity::physical(
                PathBuf::from(r"C:\another.7z"),
            );
            other.archive_name = "another.7z".to_string();
            post_password_prompt(window, other);
            let mine = password_request(state, 0, 0);
            unsafe { DirectoryListingController::open_archive_password(window, mine) };
        });

        let asked: Vec<String> = dialogs
            .archive_password_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        assert_eq!(
            asked,
            vec!["secret.7z".to_string(), "another.7z".to_string()],
            "別の書庫まで畳んでいる（鍵を尋ねられないまま開けなくなる）"
        );
    }

    /// `pane_idx` のアクティブタブが暗号化書庫を**表示しようとしている**状態にする。
    ///
    /// 失敗の表示（#897）は「失敗した列挙が表示中パスのものだったとき」だけ差し替わるので、
    /// ここを揃えないとプレースホルダーの検査が空回りする。
    fn show_archive_in_pane(state: &mut WindowState, pane_idx: usize) {
        state.ui.pane_manager.panes[pane_idx]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(encrypted_archive_path());
    }

    /// **対照: 書庫でない場所の失敗では尋ねない。** 述語が広すぎると、ローカルフォルダーの
    /// 権限エラーにまでパスワード入力が出る。
    #[test]
    fn a_non_archive_failure_never_prompts() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from(r"C:\denied")),
                result: Err(AppError::PermissionDenied(r"C:\denied".to_string())),
            },
        );

        assert!(
            dialogs.archive_password_calls.lock().unwrap().is_empty(),
            "書庫でない失敗でパスワードを尋ねている"
        );
    }

    /// 表示中のクラウドフォルダーの列挙が「確かに無い」で失敗したら、**エラーを出さずに**
    /// 祖先へ移る確認を起こす。Graph / Dropbox / Box / WebDAV / SFTP / FTP は削除済み
    /// フォルダーの列挙が 404 相当で失敗するため、現状はここでモーダルが出ていた。
    #[test]
    fn a_missing_cloud_folder_falls_back_instead_of_alerting() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state_observing_dialogs, gd_path, next_probe, probing_fs,
            show_gdrive_folder,
        };

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        enable_role_resolve_jobs(&mut state);
        attach_mock_list_view(&mut state);
        let (probe, rx, _gate) = probing_fs(&["id3"]);
        show_gdrive_folder(&mut state, FOLDER3, probe);

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: gd_path(FOLDER3),
                result: Err(AppError::PathNotFound("id3".to_string())),
            },
        );

        assert_eq!(next_probe(&rx).path, PathBuf::from("id3"));
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "自分が消えただけならエラーは出さず祖先へ移る"
        );
    }

    /// 対照: **判定不能**（認証切れ・通信断）では従来どおりエラーを出し、確認も起こさない。
    /// ここを一緒に伏せると、トークンが切れただけで「無反応のまま何も起きない」ことになる。
    #[test]
    fn an_auth_failure_on_a_cloud_folder_still_alerts() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state_observing_dialogs, existence_probe_in_flight, gd_path, probing_fs,
            show_gdrive_folder,
        };

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        enable_role_resolve_jobs(&mut state);
        attach_mock_list_view(&mut state);
        let (probe, _rx, gate) = probing_fs(&["id3"]);
        let held = gate.lock().unwrap();
        show_gdrive_folder(&mut state, FOLDER3, probe);

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // 通知は `AppMessage::NotifyUser` の投函になった（#1957）ので、配送まで回して観測する。
        crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
            DirectoryListingController::handle_list_dir_complete(
                s,
                w,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: gd_path(FOLDER3),
                    result: Err(AppError::Unauthorized),
                },
            );
        });

        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "判定不能は失敗として知らせる"
        );
        assert!(
            !existence_probe_in_flight(&state, 0),
            "判定不能では表示中フォルダーから動かさない"
        );
        drop(held);
    }

    /// 一覧のナビゲーションが要求へ載せる材料（#2265）は、設定とアクティブタブの一時上書きの
    /// **両方**を運ぶ。落ちる条件: 上書きを落とす（検索結果の「隠しファイルを表示」トグルが
    /// 再列挙で効かなくなる）／設定を落とす（フォルダー別の設定が一覧に効かなくなる）。
    #[test]
    fn tab_visibility_source_carries_config_and_tab_override() {
        let mut state = create_test_state();
        let folder = VirtualPath::from_physical(PathBuf::from(r"C:\pics"));
        let mut config = crate::domain::config::AppConfig::default();
        config.set_folder_show_hidden(folder.to_canonical_url(), true);
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));

        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        let pane = &mut state.ui.pane_manager.panes[0];
        let idx = pane.add_tab(search.clone());
        pane.set_active_tab_index(idx);
        pane.active_tab_mut().show_hidden_override = Some((search.to_canonical_url(), true));

        let source = DirectoryListingController::tab_visibility_source(&state, 0);
        assert!(
            source.resolve(&search).show_hidden,
            "アクティブタブの一時上書きが材料に載っていない"
        );
        assert!(
            source.resolve(&folder).show_hidden,
            "フォルダー別の設定が材料に載っていない"
        );
    }

    #[test]
    fn resolve_saved_view_mode_skips_search_even_with_global_default_grid() {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let mut state = create_test_state();
        // グローバル既定を Grid にする（#535 レビュー: search:// にこれを適用してはならない）。
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                view_mode: Some("grid".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));

        // 通常フォルダーはグローバル既定 Grid を受ける。
        let folder = VirtualPath::from_physical(PathBuf::from("C:\\pics"));
        assert_eq!(
            DirectoryListingController::resolve_saved_view_mode(&state, &folder),
            Some(ViewMode::Grid)
        );
        // search:// は一時ビューのため既定 Grid を適用せず常に None（＝詳細・場所列/ゲートを乱さない）。
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        assert!(
            search.search_base().is_some(),
            "search:// を構築できていること"
        );
        assert_eq!(
            DirectoryListingController::resolve_saved_view_mode(&state, &search),
            None
        );
    }

    /// 保存済み可視カラムに「状態」列を持つフォルダーへ移ると、**ストリーミング初回バッチの
    /// 時点で**同期状態の解決ゲートが立つ（#1105）。
    ///
    /// 列挙完了（`apply_items_to_pane`→`seed_roles_updater_for_pane`）まで待つと、その間ずっと
    /// 空セルのままになる。サムネイルゲート（#535）を初回バッチで更新しているのと同じ理由。
    #[test]
    fn handle_list_dir_partial_enables_sync_status_gate_for_a_folder_with_the_status_column() {
        let mut state = create_test_state();
        let target = VirtualPath::from_physical(PathBuf::from("C:\\target"));
        let mut config = crate::domain::config::AppConfig::default();
        config.set_folder_visible_columns(
            target.to_canonical_url(),
            vec!["name".into(), "status".into()],
        );
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        attach_mock_list_view_with_viewport(&mut state, 5);
        enable_role_resolve_jobs(&mut state);
        let fs = state.services.file_system.clone();

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt"), mk_item("b.txt")],
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );

        assert!(
            sync_status_role_submitted(&state, 0),
            "初回バッチの時点で「状態」列の解決が投入されること"
        );
    }

    /// 逆向き: 「状態」列を持たないフォルダーへ移ると、初回バッチの時点でゲートが下りる（#1105）。
    /// 旧フォルダーのゲートが残ると、列が無いのに可視アイテムごとのシェル I/O が走り続ける。
    #[test]
    fn handle_list_dir_partial_disables_sync_status_gate_for_a_folder_without_the_status_column() {
        let mut state = create_test_state();
        attach_mock_list_view_with_viewport(&mut state, 5);
        enable_role_resolve_jobs(&mut state);
        let fs = state.services.file_system.clone();
        // 遷移元フォルダーでゲートが立っていた状態を作る。
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.roles_updater.set_column_roles(
            view_id,
            vec![crate::application::roles_updater::RoleKind::SyncStatus],
        );

        // 保存設定なし＝既定表示（「状態」列は含まない）のフォルダーへ移る。
        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt"), mk_item("b.txt")],
                nav: Some(nav_commit("C:\\plain", fs, NavKind::Push)),
            },
        );

        assert!(
            icon_role_submitted(&state, 0),
            "アイコン解決は従来どおり投入される（ゲート判定の前提確認）"
        );
        assert!(
            !sync_status_role_submitted(&state, 0),
            "列が無いフォルダーでは初回バッチの時点で投入しない"
        );
    }

    /// job_id が一致する初回バッチは navigator を早期確定し（`begin_navigation`）、
    /// `streaming_listing` を立ててモデルを差し替える。照合の識別能（＝正常経路）を示す。
    #[test]
    fn handle_list_dir_partial_first_batch_early_commits() {
        let mut state = create_test_state();
        let model_items = attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt"), mk_item("b.txt")],
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // 初回バッチ到着で navigator が遷移先へ早期確定している (#557)。
        assert_eq!(
            tab.navigator.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\target")
        );
        // streaming 追跡が当該 job で立つ。
        assert_eq!(tab.streaming_listing, Some(job));
        // モデルがバッチ内容へ差し替わっている。
        let names: Vec<_> = model_items
            .lock()
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(names, vec!["a.txt".to_string(), "b.txt".to_string()]);
    }

    /// 旧 job のバッチが新ナビゲーション開始後に遅延到着しても破棄され、navigator も
    /// モデルも汚染されないこと（split-brain 回帰の中核）。
    #[test]
    fn handle_list_dir_partial_discards_stale_job() {
        let mut state = create_test_state();
        let model_items = attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();

        // 現在は新ジョブ job_new を待っている状態（旧ジョブ job_old は差し替え済み）。
        let job_old = JobId::from_raw(1);
        let job_new = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job_new);

        let path_before = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        // 旧ジョブ job_old のバッチが遅れて到着する。
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job_old,
                pane_index: 0,
                items: vec![mk_item("stale.txt")],
                nav: Some(nav_commit("C:\\stale", fs, NavKind::Push)),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // navigator は旧パスへ早期確定していない（現在パス不変）。
        assert_eq!(tab.navigator.get_current_path(), &path_before);
        // streaming 追跡は立たない（旧ジョブは破棄された）。
        assert_eq!(tab.streaming_listing, None);
        // in_flight は新ジョブのまま。
        assert_eq!(tab.in_flight_listing, Some(job_new));
        // モデルへ stale 項目が入っていない。
        assert!(model_items.lock().unwrap().is_empty());
    }

    /// 旧 job の完了通知が遅延到着しても破棄され、navigator が旧結果へコミットされないこと。
    #[test]
    fn handle_list_dir_complete_discards_stale_job() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job_old = JobId::from_raw(1);
        let job_new = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job_new);

        let path_before = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        // 旧ジョブ job_old の完了結果（遷移先 C:\stale）が遅れて到着する。
        let stale_path = VirtualPath::from_physical(PathBuf::from("C:\\stale"));
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job_old,
                pane_index: 0,
                path: stale_path.clone(),
                result: Ok(PreparedListing {
                    path: stale_path,
                    fs,
                    items: vec![mk_item("stale.txt")],
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // 旧結果は破棄され、navigator は現在パスのまま・in_flight も新ジョブのまま。
        assert_eq!(tab.navigator.get_current_path(), &path_before);
        assert_eq!(tab.in_flight_listing, Some(job_new));
    }

    /// 新規タブの初回列挙（`NavKind::Settle`）もアドレス履歴へ登録すること（#2013）。
    ///
    /// 登録判定を `Push` だけに絞ったままだと、新規タブで開いた場所がアドレスバーの
    /// 履歴プルダウンに一度も載らない。
    #[test]
    fn handle_list_dir_complete_registers_a_settled_tab_in_the_address_history() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        let settled_path = VirtualPath::from_physical(PathBuf::from("C:\\settled"));
        let canonical = settled_path.to_canonical_url();

        assert!(
            !state
                .services
                .history_manager
                .get_history()
                .unwrap()
                .contains(&canonical),
            "登録前から含まれていると、この完了で登録されたと確かめられない"
        );

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: settled_path.clone(),
                result: Ok(PreparedListing {
                    path: settled_path,
                    fs,
                    items: vec![],
                    kind: NavKind::Settle,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert!(
            state
                .services
                .history_manager
                .get_history()
                .unwrap()
                .contains(&canonical),
            "Settle（新規タブの初回列挙）もアドレス履歴へ登録されること"
        );
    }

    /// 隠れたタブへ届いた `Settle` の完了もアドレス履歴へ登録する（PR#2058 レビュー）。
    ///
    /// 背景タブを活性化して Settle を投入し、完了前に別タブへ切り替えるとジョブは生き残り、
    /// 完了は隠れたタブへ届く。可視のタブだけ登録すると、印は落ちているのにその場所が履歴に
    /// 載らず、再活性化しても `Replace` で二度と登録されない。登録するのは**そのタブの**場所で、
    /// 見えているタブの場所ではない。
    #[test]
    fn handle_list_dir_complete_registers_a_settled_listing_that_lands_on_a_hidden_tab() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let hidden_path = VirtualPath::from_physical(PathBuf::from("C:\\hidden"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(hidden_path.clone());
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            hidden,
            "前提: 足したタブは隠れている"
        );
        let job = JobId::from_raw(1);
        {
            let tab = &mut state.ui.pane_manager.panes[0].tabs[hidden];
            tab.in_flight_listing = Some(job);
            tab.deferred_settle = true;
        }
        let visible_canonical = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .to_canonical_url();

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: hidden_path.clone(),
                result: Ok(PreparedListing {
                    path: hidden_path.clone(),
                    fs,
                    items: vec![],
                    kind: NavKind::Settle,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let history = state.services.history_manager.get_history().unwrap();
        assert!(
            history.contains(&hidden_path.to_canonical_url()),
            "隠れたタブへ届いた Settle の完了も、そのタブの場所を履歴へ載せる"
        );
        assert!(
            !history.contains(&visible_canonical),
            "登録するのは完了したタブの場所であって、見えているタブの場所ではない"
        );
        assert!(
            !state.ui.pane_manager.panes[0].tabs[hidden].deferred_settle,
            "登録まで済んだので印は落ちる"
        );
    }

    /// 背景タブの印 `deferred_settle`（#2054）は列挙が**成功したとき**に落とし、失敗では残す
    /// （PR#2058 レビュー P2）。失敗で落とすと、NAS 障害の後の F5 が `Replace` になって
    /// その場所が履歴に載らないまま終わる。
    #[test]
    fn handle_list_dir_complete_drops_the_deferred_settle_mark_only_on_success() {
        fn mark_after(result: Result<(), AppError>) -> bool {
            let mut state = create_test_state();
            let fs = state.services.file_system.clone();
            let window = HWND(std::ptr::null_mut());

            let job = JobId::from_raw(1);
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.deferred_settle = true;
            let path = VirtualPath::from_physical(PathBuf::from("C:\\bg"));

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: path.clone(),
                    result: result.map(|()| PreparedListing {
                        path,
                        fs,
                        items: vec![],
                        kind: NavKind::Settle,
                        target_name: None,
                        sorted_natural: Some(true),
                    }),
                },
            );
            state.ui.pane_manager.panes[0].active_tab().deferred_settle
        }

        assert!(
            mark_after(Err(AppError::PermissionDenied("C:\\bg".to_string()))),
            "失敗では印を残す（次の再列挙が履歴登録の再試行になる）"
        );
        assert!(
            !mark_after(Ok(())),
            "成功したら印を落とす（以後の F5 は Replace）"
        );
    }

    /// `Settle` の完了ではフォーカスを動かさない（#2054）。対照として `Push` は動かす。
    ///
    /// 背景タブの活性化は `TabFocus::KeepUnlessHidden`（#1712 の合流・#1498 のドラッグ滞留）で
    /// 「アドレス欄やツリーに手を置いたまま」を守っている。初回列挙が `Settle` になったことで
    /// `kind != Replace` の条件がそれを列挙完了の瞬間に一覧へ引き寄せてしまうので、
    /// フォーカス調整は場所が動いた `Push | Back | Forward` に限る。
    #[test]
    fn handle_list_dir_complete_leaves_focus_alone_for_a_settled_listing() {
        fn set_focus_calls_after(kind: NavKind) -> usize {
            let mut state = create_test_state();
            let fs = state.services.file_system.clone();
            let window = HWND(std::ptr::null_mut());

            let lv = crate::tests::mocks::MockListView::new();
            let calls = lv.calls.clone();
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let path = VirtualPath::from_physical(PathBuf::from("C:\\landed"));

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: path.clone(),
                    result: Ok(PreparedListing {
                        path,
                        fs,
                        items: vec![],
                        kind,
                        target_name: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            let calls = calls.lock().unwrap();
            calls.iter().filter(|c| *c == "set_focus").count()
        }

        assert_eq!(
            set_focus_calls_after(NavKind::Push),
            1,
            "対照: 場所が動いた Push は完了時に一覧へフォーカスを寄せる"
        );
        assert_eq!(
            set_focus_calls_after(NavKind::Settle),
            0,
            "Settle は開いた時点／活性化時点のフォーカス（KeepUnlessHidden）を上書きしない"
        );
    }

    // ─── ドライブ記憶（#1350） ────────────────────────────────────────────

    /// 通常のナビゲーション（`Push`）が確定したら、そのタブの現在パスのドライブへ記録すること。
    #[test]
    fn ok_completion_records_drive_dir() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        let path = VirtualPath::from_physical(PathBuf::from("C:\\foo"));

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: vec![],
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            state.services.history_manager.drive_dir('C'),
            Some("C:\\foo".to_string())
        );
    }

    /// 隠れたタブへ届いた完了でも、そのタブの場所のドライブへ記録すること
    /// （[`register_visited_location`] が可視・不可視を問わないのと同じ規約）。
    #[test]
    fn ok_completion_records_drive_dir_for_hidden_tab() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let hidden_path = VirtualPath::from_physical(PathBuf::from("C:\\hidden"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(hidden_path.clone());
        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0].tabs[hidden].in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: hidden_path.clone(),
                result: Ok(PreparedListing {
                    path: hidden_path,
                    fs,
                    items: vec![],
                    kind: NavKind::Settle,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            state.services.history_manager.drive_dir('C'),
            Some("C:\\hidden".to_string())
        );
    }

    /// 背景タブの遅延初回（タブ復元・タブセット・背景で開いたタブを初めて表示した
    /// `deferred_settle` の `Settle`）は記録しない。切り替えて眺めただけで、同じタブの 2 回目
    /// 以降の切り替え（`Replace`）と扱いを揃える。
    #[test]
    fn deferred_first_listing_does_not_record_drive_dir() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());
        state
            .services
            .history_manager
            .record_drive_dir('C', r"C:\Work".to_string())
            .unwrap();

        let path = VirtualPath::from_physical(PathBuf::from(r"C:\Old"));
        let job = JobId::from_raw(1);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.deferred_settle = true;
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: vec![],
                    kind: NavKind::Settle,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            state.services.history_manager.drive_dir('C'),
            Some(r"C:\Work".to_string()),
            "遅延初回は記憶を上書きしない"
        );
    }

    /// 同一パスの再列挙（`Replace`）では記録しない。既に記録済みの値を再列挙のたびに
    /// なぞるだけで、意味のある更新が無い。
    #[test]
    fn replace_completion_does_not_record() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        let path = VirtualPath::from_physical(PathBuf::from("C:\\"));

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: vec![],
                    kind: NavKind::Replace,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(state.services.history_manager.drive_dir('C'), None);
    }

    /// 印つきジョブが `PathNotFound` で失敗したら記憶を消し、アクティブタブをルートへ退避させる
    /// （エラー通知は出ない）。退避先は投入された列挙要求のパスで確かめる——「何かが投入された」
    /// だけでは、記憶先へもう一度向かう退行を見逃す。
    #[test]
    fn failed_drive_memory_listing_falls_back_to_root() {
        let mut state = create_test_state();
        let requested = crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(&mut state);
        let window = HWND(std::ptr::null_mut());

        state
            .services
            .history_manager
            .record_drive_dir('C', "C:\\gone".to_string())
            .unwrap();

        let job = JobId::from_raw(1);
        let root = VirtualPath::from_physical(PathBuf::from("C:\\"));
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.pending_drive_fallback = Some(
                crate::presentation::windows::window_state::tab::PendingDriveFallback {
                    job,
                    root: root.clone(),
                    drive: 'C',
                    remembered: "C:\\gone".to_string(),
                },
            );
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\gone")),
                result: Err(AppError::PathNotFound("C:\\gone".to_string())),
            },
        );

        assert_eq!(
            state.services.history_manager.drive_dir('C'),
            None,
            "壊れた記憶は消える"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "ルートへの退避ナビゲーションが投入される（エラー表示に落ちない）"
        );
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("退避の列挙が投入されるべき");
        assert_eq!(path, root, "退避先はドライブのルート");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_drive_fallback
                .is_none(),
            "印は消費済み"
        );
    }

    /// 退避印の付いた記憶先（`L:\share`）の列挙を `err` で失敗させ、(記憶の残り, 退避の
    /// 列挙が投入されたか) を返す。`hidden` なら印の付いたタブを隠れたタブにし、`locked` なら
    /// そのタブをロック（#1395）しておく。`memory_now` は失敗が届いた時点の記録の値で、
    /// `L:\share` 以外なら列挙の最中に別のタブが記録を更新した状況になる。
    fn fail_marked_drive_listing(
        err: AppError,
        hidden: bool,
        locked: bool,
        memory_now: &str,
    ) -> (Option<String>, bool) {
        let mut state = create_test_state();
        let _rx = crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(&mut state);
        let window = HWND(std::ptr::null_mut());
        state
            .services
            .history_manager
            .record_drive_dir('L', memory_now.to_string())
            .unwrap();
        let tab_idx = if hidden {
            state.ui.pane_manager.panes[0]
                .add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\")))
        } else {
            state.ui.pane_manager.panes[0].active_tab_index()
        };
        let job = JobId::from_raw(1);
        {
            let tab = &mut state.ui.pane_manager.panes[0].tabs[tab_idx];
            tab.in_flight_listing = Some(job);
            tab.attrs.locked = locked;
            tab.pending_drive_fallback = Some(
                crate::presentation::windows::window_state::tab::PendingDriveFallback {
                    job,
                    root: VirtualPath::from_physical(PathBuf::from(r"L:\")),
                    drive: 'L',
                    remembered: r"L:\share".to_string(),
                },
            );
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from(r"L:\share")),
                result: Err(err),
            },
        );

        let tab = &state.ui.pane_manager.panes[0].tabs[tab_idx];
        assert!(tab.pending_drive_fallback.is_none(), "印は消費される");
        (
            state.services.history_manager.drive_dir('L'),
            tab.in_flight_listing.is_some(),
        )
    }

    /// 退避の条件の表。退避（ルートへの再列挙）は「確かに無い・アクティブ・ロックされていない」
    /// ときだけ。記憶を消すのは「確かに無い」と「権限が無い」（恒久的に入れない記憶先に
    /// 閉じ込められないため）。通信断など確かに無いと言えない失敗では、ルートの列挙でもう一度
    /// タイムアウトを待たせないよう退避せず、一時的な断で記憶も失わない。
    ///
    /// 消すのは記録が**まだ試した値のとき**だけ。列挙の最中に別のタブが同じドライブで記録を
    /// 更新していれば（「別タブが更新済み」）、それは新しい有効な記録なので残す（PR#2287 P2）。
    #[test]
    fn failed_drive_memory_listing_falls_back_only_when_missing_active_and_unlocked() {
        let not_found = || AppError::PathNotFound(r"L:\share".to_string());
        let tried = r"L:\share";
        let cases = [
            (
                "通信断",
                AppError::Io(std::io::Error::other("network name is no longer available")),
                false,
                false,
                tried,
                Some(r"L:\share".to_string()),
                false,
            ),
            (
                "権限なし",
                AppError::PermissionDenied(r"L:\share".to_string()),
                false,
                false,
                tried,
                None,
                false,
            ),
            ("隠れたタブ", not_found(), true, false, tried, None, false),
            ("ロック中", not_found(), false, true, tried, None, false),
            ("確かに無い", not_found(), false, false, tried, None, true),
            (
                "別タブが更新済み",
                not_found(),
                false,
                false,
                r"L:\new",
                Some(r"L:\new".to_string()),
                true,
            ),
        ];
        for (label, err, hidden, locked, memory_now, memory, fell_back) in cases {
            let (actual_memory, actual_fell_back) =
                fail_marked_drive_listing(err, hidden, locked, memory_now);
            assert_eq!(actual_memory, memory, "{label}: 記憶");
            assert_eq!(actual_fell_back, fell_back, "{label}: ルートへの退避");
        }
    }

    /// 印の無い失敗は退避せず、従来どおりエラー通知の経路（列挙を再投入しない）に進む。
    #[test]
    fn failed_listing_without_marker_reports_as_before() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // 失敗した列挙が**表示中パス自身**のものでないと `report_listing_failure` は
        // エラー表示に倒れない（別の場所へ移ろうとして失敗しただけなら、表示中の一覧は
        // 健在なので重ねない）。既定のタブは `C:\` を表示中なのでそこ宛の失敗にする。
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                result: Err(AppError::PermissionDenied("C:\\".to_string())),
            },
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "退避しないので新しい列挙は投入されない"
        );
        match &*placeholder.lock().unwrap() {
            ViewPlaceholder::Error { .. } => {}
            other => panic!("expected Error placeholder, got {other:?}"),
        }
    }

    // ─── 選択復帰（#1049） ────────────────────────────────────────────────

    use crate::presentation::windows::window_state::tab::PendingSelection;

    /// アクティブタブの現在の選択行。
    fn selected(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_selected_item_index())
    }

    /// ヒントを `job` に紐づけてアクティブタブへ据える。
    fn set_hint(state: &mut WindowState, job: JobId, name: Option<&str>, index: Option<i32>) {
        set_hint_restore(
            state,
            job,
            SelectionRestore {
                path: None,
                name: name.map(str::to_string),
                index,
                ..Default::default()
            },
        );
    }

    fn set_hint_restore(state: &mut WindowState, job: JobId, restore: SelectionRestore) {
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_selection = Some(PendingSelection { job, restore });
    }

    /// `items` をモデルとして持つ観測可能なビューを作る。復帰先の同定は**モデル反映後の表示順**で
    /// 行うため、判定は素の `Vec` ではなくモデル越しに確かめる。
    fn lv_with(items: Vec<FileItem>) -> crate::tests::mocks::MockListView {
        let lv = crate::tests::mocks::MockListView::new();
        crate::presentation::components::specs::ListViewOperation::set_model(
            &lv,
            Box::new(FileItemModel::new(items)),
        );
        lv
    }

    fn restore_of(path: Option<&str>, name: Option<&str>, index: Option<i32>) -> SelectionRestore {
        SelectionRestore {
            path: path.map(PathBuf::from),
            name: name.map(str::to_string),
            index,
            ..Default::default()
        }
    }

    /// 名前は index より優先される。並び順が変わっても同じアイテムへ戻る（リネーム後の追従の核）。
    #[test]
    fn restore_prefers_name_over_index() {
        let lv = lv_with(vec![mk_item("a.txt"), mk_item("m.txt"), mk_item("z.txt")]);
        // 位置は改名前のもの（先頭）で、名前の側と食い違っている。
        let strategy = SelectionStrategy::Restore(restore_of(None, Some("z.txt"), Some(0)));
        assert_eq!(strategy.resolve_in_view(&lv), 2);
    }

    /// 同名行が複数あるとき（`search://` の再帰検索結果）は、**実体パス**で同定する。名前だけで
    /// 引くと最初の一致へ飛び、2 件目を選んでいたカーソルが 1 件目へ移ってしまう
    /// （PR #1053 レビュー P2）。
    #[test]
    fn restore_disambiguates_same_name_rows_by_path() {
        let mut first = mk_item("report.txt");
        first.path = PathBuf::from("C:\\docs\\2025\\report.txt");
        let mut second = mk_item("report.txt");
        second.path = PathBuf::from("C:\\docs\\2026\\report.txt");
        let lv = lv_with(vec![first, second]);

        let strategy = SelectionStrategy::Restore(restore_of(
            Some("C:\\docs\\2026\\report.txt"),
            Some("report.txt"),
            Some(1),
        ));
        assert_eq!(
            strategy.resolve_in_view(&lv),
            1,
            "2 件目（パスが一致する行）に留まること"
        );
    }

    /// パスが消えていても名前で引ければ追従する（リネーム。改名で旧パスは消える）。
    #[test]
    fn restore_falls_back_to_name_when_path_is_gone() {
        let lv = lv_with(vec![parent_dir_item(), mk_item("a.txt"), mk_item("z.txt")]);
        // `b.txt` を `z.txt` へ改名した直後: 旧パスは消え、ヒントの名前は改名後のもの。
        let strategy =
            SelectionStrategy::Restore(restore_of(Some("C:\\b.txt"), Some("z.txt"), Some(1)));
        assert_eq!(strategy.resolve_in_view(&lv), 2);
    }

    /// パスも名前も消えていたら位置へ落ちる。削除された行の index は繰り上がった**次の行**を
    /// 指すので、Explorer と同じ「次の行が選ばれる」になる。
    #[test]
    fn restore_falls_back_to_next_row_when_row_is_gone() {
        // 削除前は [a, b, c]。`b.txt`（index 1）を削除した後の一覧。
        let lv = lv_with(vec![mk_item("a.txt"), mk_item("c.txt")]);
        let strategy =
            SelectionStrategy::Restore(restore_of(Some("C:\\b.txt"), Some("b.txt"), Some(1)));
        assert_eq!(
            strategy.resolve_in_view(&lv),
            1,
            "繰り上がった次の行 (c.txt) が選ばれること"
        );
    }

    /// 末尾の行を削除したら直前の行へクランプする。旧実装は範囲外 index を 0 に落としていたため、
    /// 末尾削除で先頭（`..`）まで飛んでいた。
    #[test]
    fn restore_clamps_to_last_row_when_tail_is_gone() {
        let lv = lv_with(vec![parent_dir_item(), mk_item("a.txt")]);
        let strategy = SelectionStrategy::Restore(restore_of(None, Some("b.txt"), Some(2)));
        assert_eq!(strategy.resolve_in_view(&lv), 1);
    }

    /// ヒントが空（初期表示など）なら従来どおり先頭。
    #[test]
    fn restore_defaults_to_first_row_without_hint() {
        let lv = lv_with(vec![parent_dir_item(), mk_item("a.txt")]);
        assert_eq!(
            SelectionStrategy::Restore(SelectionRestore::default()).resolve_in_view(&lv),
            0
        );
    }

    /// #1049 の核: ストリーミング初回バッチの `set_model` が選択を先頭行へ潰しても、最終的な
    /// カーソルは復帰ヒントの名前の行に落ち着くこと。
    ///
    /// 投入前に採ったヒントを使う実装でなければ通らない。完了時に一覧から選択を読み直す実装
    /// （旧 `Restore(lv.get_selected_item_index())`）では、初回バッチで 0 に潰れた値を「元の位置」
    /// と誤認して `..` にカーソルが戻る。
    #[test]
    fn selection_survives_streaming_set_model() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());
        let job = JobId::from_raw(7);

        // `b.txt` にカーソルを置いた状態から refresh を投入した、という状況を作る。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        set_hint(&mut state, job, Some("b.txt"), Some(2));

        // 初回バッチ（到着順・部分列挙）。`set_model` がここで選択を先頭へ潰す。
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("c.txt"), mk_item("b.txt")],
                nav: None,
            },
        );
        // 潰れたまま放置せず、バッチ内に居る `b.txt`（到着順で index 1）へ戻している。
        assert_eq!(
            selected(&state),
            Some(1),
            "初回バッチで潰れた選択をその場で取り戻すこと"
        );

        // 列挙完了。最終モデルは表示順に整列済み: [.., b.txt, c.txt]。
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                result: Ok(PreparedListing {
                    path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                    fs,
                    items: vec![parent_dir_item(), mk_item("b.txt"), mk_item("c.txt")],
                    kind: NavKind::Replace,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(selected(&state), Some(1), "`b.txt` の行に留まること");
        // ヒントは 1 回で使い切る。
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_selection
                .is_none()
        );
    }

    /// リネーム後は並び順が変わる。改名後の名前で引き直せていれば、行が移動しても追従する。
    #[test]
    fn restore_follows_renamed_row_across_reorder() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let job = JobId::from_raw(8);

        // `b.txt`（改名前は index 1）を `z.txt` へ改名した直後の再列挙。
        set_hint(&mut state, job, Some("z.txt"), Some(1));

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt"), mk_item("z.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(
            selected(&state),
            Some(2),
            "改名後の名前の行へ移っていること"
        );
    }

    /// **非既定ソートのフォルダーでも正しい行へ戻す**（PR #1053 レビュー P2）。
    ///
    /// `apply_items_to_pane` に来る items は列挙側の Name 昇順だが、`build_list_model` は保存済み
    /// ソート（#478）をモデルへ適用して表示順を変える。復帰先を items の側で決めると、Size 昇順の
    /// ような並びでは別の行を選んでしまう。
    #[test]
    fn restore_uses_display_order_under_non_default_sort() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        // このフォルダーは「サイズ昇順」で表示する設定。
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                sort_role: Some("size".to_string()),
                sort_descending: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));

        // Name 昇順（列挙順）: a(100), b(1), c(50) / サイズ昇順（表示順）: b, c, a
        let sized = |name: &str, size: u64| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\{name}")),
                crate::domain::file_system::FileType::File,
                size,
                None,
                0,
            )
        };
        let items = vec![sized("a.txt", 100), sized("b.txt", 1), sized("c.txt", 50)];
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            restore_of(Some("C:\\b.txt"), Some("b.txt"), Some(1)),
        );

        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("apply should succeed");

        // 表示順では `b.txt` は先頭。items 側の index（1）で決めると `c.txt` を選んでしまう。
        assert_eq!(
            selected(&state),
            Some(0),
            "サイズ昇順の表示で `b.txt` の行（先頭）が選ばれること"
        );
    }

    /// 保存済みのグループ基準がメタデータのフォルダーは、ソートが名前でも**列挙完了**で全件走査が出る（#2570）。
    ///
    /// 落ちる条件: 列挙完了の経路がグループ基準を見ない（ソートだけで判定すると、保存済みの
    /// グループ化で開いても全件が「値なし」のまま固まる）。
    #[test]
    fn listing_with_saved_metadata_group_submits_scan() {
        use crate::presentation::windows::window_state::pane_test_support::{
            ScanProbe, attach_scan_probe, wait_until_jobs_idle,
        };

        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let probe = ScanProbe::new(&[], false);
        attach_scan_probe(&mut state, &probe);
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                group_role: Some("artist".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());
        let job = JobId::from_raw(22);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                result: Ok(PreparedListing {
                    path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                    fs,
                    items: vec![parent_dir_item(), mk_item("b.txt"), mk_item("c.txt")],
                    kind: NavKind::Replace,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(
            tab.list_view
                .as_ref()
                .is_some_and(|lv| !lv.current_sort().has_metadata_role()),
            "前提: ソートはメタデータではない"
        );
        assert!(
            tab.metadata_scan.is_some(),
            "列挙完了でグループ化用の走査が出る"
        );
        wait_until_jobs_idle(&state);
        let mut asked = probe.asked();
        asked.sort();
        assert_eq!(asked, vec!["b.txt", "c.txt"], "`..` は読まない");
    }

    /// 保存済みのソート指定がメタデータのフォルダーは、**列挙完了**で未走査分の全件走査が投入される。
    /// ストリーミングの途中バッチ（到着順の部分列挙）では投入しない（#1385 / #533）。
    ///
    /// 落ちる条件: 列挙完了の経路が `ensure_metadata_scan` を呼ばない（保存済みソートで開いても
    /// 値が揃わず並ばない）／途中バッチでも呼ぶ（列挙の途中のモデルへ走査し、次のバッチで捨てる）。
    #[test]
    fn saved_metadata_sort_scans_on_listing_completion() {
        use crate::presentation::windows::window_state::pane_test_support::{
            ScanProbe, attach_scan_probe, wait_until_jobs_idle,
        };

        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let probe = ScanProbe::new(&[], false);
        attach_scan_probe(&mut state, &probe);
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                sort_role: Some("title".to_string()),
                sort_descending: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());
        let job = JobId::from_raw(21);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // 初回バッチ: 保存済みソート（メタデータ）のモデルができるが、走査は起こさない。
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("c.txt"), mk_item("b.txt")],
                nav: None,
            },
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .is_some_and(|lv| lv.current_sort().has_metadata_role()),
            "前提: 途中バッチのモデルは保存済みのメタデータソート"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().metadata_scan,
            None,
            "ストリーミングの途中では走査しない"
        );

        // 列挙完了。
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                result: Ok(PreparedListing {
                    path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                    fs,
                    items: vec![parent_dir_item(), mk_item("b.txt"), mk_item("c.txt")],
                    kind: NavKind::Replace,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .metadata_scan
                .is_some(),
            "列挙完了で未走査分の全件走査が投入される"
        );
        wait_until_jobs_idle(&state);
        let mut asked = probe.asked();
        asked.sort();
        assert_eq!(asked, vec!["b.txt", "c.txt"], "`..` は読まない");
    }

    /// config の `group_role` にメタデータのロール（`artist` 等）が書かれていれば、そのロールで
    /// グループ化する（#2570）。落ちる条件: 解決関数がメタデータのロールを `None` へ落とす。
    #[test]
    fn a_metadata_group_role_in_config_resolves_to_that_role() {
        let mk = |role: &str| {
            FixedConfigStore(crate::domain::config::AppConfig {
                view_defaults: Some(crate::domain::config::ViewProperties {
                    group_role: Some(role.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        let path = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        assert_eq!(
            DirectoryListingController::resolve_group_from_repo(&mk("artist"), &path),
            Some(SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist
            ))
        );
        assert_eq!(
            DirectoryListingController::resolve_group_from_repo(&mk("type"), &path),
            Some(SortRole::Type)
        );
        let mut state = create_test_state();
        state.services.config_repository = Some(Arc::new(mk("artist")));
        assert_eq!(
            DirectoryListingController::resolve_saved_group_role(&state, &path),
            Some(SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist
            ))
        );
    }

    /// 保存済みの副キー（#1462 `sort_then`）は、開き直しで作るモデルへ副キーごと戻る。主キーが
    /// 既定（名前昇順）でも副キーがあれば既定の並びではないので、適用を省いてはいけない。
    #[test]
    fn saved_secondary_sort_keys_are_restored_into_the_model() {
        let state = create_test_state();
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                sort_role: Some("name".to_string()),
                sort_descending: Some(false),
                sort_then: Some(vec!["size:desc".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let path = VirtualPath::from_physical(PathBuf::from(r"C:\work"));

        let saved =
            DirectoryListingController::resolve_sort_from_repo(&FixedConfigStore(config), &path);
        let model = DirectoryListingController::build_list_model(
            vec![mk_item("a.txt"), mk_item("b.txt")],
            &path,
            saved,
            None,
            RowDecorators::collect(&state),
        );

        let expected = SortSpec::single(SortRole::Name, false).toggled_secondary(SortRole::Size);
        let expected = expected.toggled_secondary(SortRole::Size);
        assert_eq!(saved, Some(expected), "設定から副キーまで解決すること");
        assert_eq!(
            model.sort_spec(),
            expected,
            "モデルへ副キーまで適用すること"
        );
    }

    // ---- 更新をまたぐマークとスクロール位置の維持 (#1407) --------------------------
    //
    // フル再列挙は `set_model` でモデルごと差し替わり、そこでチェック集合もスクロール位置も
    // 落ちる。復帰ヒント（#1049）へ相乗りして戻す。

    /// アクティブタブのチェック中の行の実体パス（表示順）。
    fn checked_paths(state: &WindowState) -> Vec<PathBuf> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.checked_paths())
            .unwrap_or_default()
    }

    /// `mk_item` が作る行のパス（`C:\<名前>`）でマークを組んだヒント。
    fn restore_with_marks(marks: &[&str], index: Option<i32>) -> SelectionRestore {
        SelectionRestore {
            index,
            checked_paths: marks
                .iter()
                .map(|n| PathBuf::from(format!("C:\\{n}")))
                .collect(),
            ..Default::default()
        }
    }

    /// 同一フォルダーの再列挙ではマークが残る。**残存項目のぶんだけ**戻り、消えた項目のマークは
    /// 名前が見つからず落ちる。
    #[test]
    fn marks_survive_a_same_folder_refresh() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        // 再列挙の前は [a, b, c] をマークしていて、`b.txt` は外部で消えた。
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            restore_with_marks(&["a.txt", "b.txt", "c.txt"], Some(1)),
        );

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt"), mk_item("c.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(
            checked_paths(&state),
            vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")],
            "残っている項目のマークは保つ／消えた項目のマークは落とす"
        );
    }

    /// 検索結果の再列挙で、**別の場所の同名ファイルへマークが広がらない**（PR#1648 レビュー P2）。
    ///
    /// `search://` は複数フォルダーを平坦化するので同名の行が並ぶ。持ち越しのキーを名前にすると、
    /// 片方だけマークして F5 しただけで両方がチェックされ、その後の削除・移動が意図より多くの
    /// ファイルへ向く。純粋部（`checks_restore_does_not_spread_to_same_named_rows_elsewhere`）と
    /// 対にして、ヒントの往復まで含めた経路でも固定する。
    #[test]
    fn marks_do_not_spread_to_same_named_rows_on_a_search_refresh() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);

        let at = |dir: &str| {
            let mut item = mk_item("report.txt");
            item.path = PathBuf::from(format!("C:\\docs\\{dir}\\report.txt"));
            item
        };
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            SelectionRestore {
                index: Some(2),
                checked_paths: [PathBuf::from("C:\\docs\\2026\\report.txt")]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), at("2025"), at("2026")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(
            checked_paths(&state),
            vec![PathBuf::from("C:\\docs\\2026\\report.txt")],
            "マークしたのは 2026 の 1 件だけ。2025 側へ広げてはいけない"
        );
    }

    /// 呼び出し側が行き先を名指しする再列挙でもマークは残る（#1407）。
    ///
    /// 監視バッファ溢れのリネーム追従（#546）とファイル操作の完了は `target_name` を載せて
    /// `refresh_pane` を呼ぶので、カーソル方針は `Restore` ではなく `Name` になる。**マークの
    /// 復元をカーソル方針にぶら下げるとこの経路だけ落ちる**——同じフォルダーを開き直している
    /// ことに変わりはないので、両者は独立に効かなければならない。
    #[test]
    fn marks_survive_a_refresh_that_names_its_cursor_target() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            restore_with_marks(&["a.txt"], Some(1)),
        );

        // `b.txt` → `z.txt` のリネームを追った再列挙（行き先は名指し）。
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt"), mk_item("z.txt")],
            Some("z.txt"),
            true,
        )
        .expect("apply should succeed");

        assert_eq!(selected(&state), Some(2), "カーソルは名指しされた行へ");
        assert_eq!(
            checked_paths(&state),
            vec![PathBuf::from("C:\\a.txt")],
            "マークはカーソル方針に関わらず残ること"
        );
    }

    /// **ヒントを持たない再列挙（別フォルダーへの遷移）ではマークを持ち越さない。**
    ///
    /// 持ち越しの採取は `navigate_refresh`（同一フォルダー）だけが行うので、遷移では
    /// `pending_selection` が無く、`set_model` が落としたチェックはそのまま。ここが崩れると、
    /// 遷移先の同名ファイルへユーザーが付けていないマークが載る（ファイル操作の対象がずれる）。
    #[test]
    fn marks_are_not_carried_without_a_hint() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        // 遷移前にマークが付いていた状態を作る（ヒントは据えない＝ Push/Back/Forward 相当）。
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt")],
            None,
            true,
        )
        .expect("apply should succeed");
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("差し込んだビュー")
            .toggle_selection(1);
        assert_eq!(checked_paths(&state), vec![PathBuf::from("C:\\a.txt")]);

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert!(
            checked_paths(&state).is_empty(),
            "ヒントの無い再列挙ではマークを戻さないこと"
        );
    }

    /// スクロール位置も戻す。戻さないと、カーソル行は正しくても `ensure_visible` が
    /// **offset 0 からの最小スクロール**になり、カーソル行が画面の端へ貼り付く。
    #[test]
    fn scroll_position_survives_a_same_folder_refresh() {
        let mut state = create_test_state();
        // 5 行だけ見える窓。カーソルは 12 行目で、窓は 10..15（カーソルは窓の中ほど）。
        let viewport = attach_mock_list_view_with_viewport(&mut state, 5);
        *viewport.lock().unwrap() = Some((10, 15));

        let items: Vec<FileItem> = std::iter::once(parent_dir_item())
            .chain((1..20).map(|i| mk_item(&format!("f{i:02}.txt"))))
            .collect();
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            SelectionRestore {
                name: Some("f12.txt".to_string()),
                index: Some(12),
                scroll_offset: Some(10),
                ..Default::default()
            },
        );

        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("apply should succeed");

        assert_eq!(selected(&state), Some(12), "カーソルは同じファイルの行");
        assert_eq!(
            *viewport.lock().unwrap(),
            Some((10, 15)),
            "窓も再列挙の前と同じ位置に留まること（戻さないと 8..13＝カーソルが下端）"
        );
    }

    /// 即時フィルター（#642）が掛かっているときの**順序の契約**（#1407）。
    ///
    /// - マークとスクロールの復元は**フィルターの再適用より前**。`set_filter` は「フィルターが
    ///   無いものとした全選択」を安定 ID で控えるので、先に戻しておけば絞り込みで隠れる行の
    ///   マークも控えに乗る。あとから戻すと見えている行のぶんしか復元できない。
    /// - カーソルの復帰は**フィルターの再適用より後**。ヒントの `index` はフィルター後の表示から
    ///   採っているので、未フィルターのモデルへ当てるとカーソル項目が消えたときに別の行を指し、
    ///   直後の再適用でその行が隠れればカーソルごと落ちる。
    ///
    /// 順序そのものを見るのは、モックの `set_filter` が**行を隠さない**（フラグを立てるだけ）
    /// ため。結果の index を見る形にすると、実ビューでは食い違う 2 つの index 空間がモック越しに
    /// 一致してしまい、順序を入れ替えても緑のままになる。
    #[test]
    fn filter_is_reapplied_between_the_marks_and_the_cursor() {
        use crate::presentation::windows::window_state::OmnibarController;
        use crate::tests::mocks::{MockAddressBar, MockListView};

        let mut state = create_test_state();
        let lv = MockListView::new();
        let calls = lv.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        // 現在のフォルダーで即時フィルターを掛けている状態にする（照合語は `a`）。
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
        OmnibarController::activate(&mut state, HWND(std::ptr::null_mut()));
        crate::presentation::components::specs::AddressBarOperation::set_path(&address_bar, "a");

        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            SelectionRestore {
                name: Some("a1.txt".to_string()),
                index: Some(1),
                checked_paths: [PathBuf::from("C:\\a1.txt")].into_iter().collect(),
                scroll_offset: Some(0),
                ..Default::default()
            },
        );

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a1.txt"), mk_item("b1.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        let calls = calls.lock().unwrap();
        let at = |needle: &str| {
            calls
                .iter()
                .position(|c| c.starts_with(needle))
                .unwrap_or_else(|| panic!("`{needle}` が呼ばれていない: {calls:?}"))
        };
        assert!(
            at("set_model") < at("set_checks_by_path"),
            "マークの復元はモデル差し替えの後: {calls:?}"
        );
        assert!(
            at("set_checks_by_path") < at("set_filter"),
            "マークの復元はフィルター再適用より前: {calls:?}"
        );
        assert!(
            at("set_filter") < at("set_selected_item"),
            "カーソルの復帰はフィルター再適用より後: {calls:?}"
        );
    }

    /// 越境の着地点（#1408）は**非アクティブタブでも**反映する。
    ///
    /// 非アクティブタブは `apply_items_to_pane` を通らないので、着地点を消費する経路がそこに
    /// しか無いと、隣のフォルダーへ移った直後にタブを切り替えた利用者はカーソルが `..` に
    /// 乗ったままのタブへ戻ることになる（しかも次の列挙で job 不一致として捨てられ、二度と
    /// 着地しない）。`pending_selection` を隠れたタブで捨てるのとは**逆の扱い**である。
    #[test]
    fn a_hidden_tab_still_lands_on_the_first_file_after_crossing() {
        use crate::presentation::windows::window_state::tab::PendingAdvanceLanding;
        use crate::tests::mocks::ui_mock::MockListView;

        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let dest = VirtualPath::from_physical(PathBuf::from("C:\\dest"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(dest.clone());
        assert_ne!(
            hidden,
            state.ui.pane_manager.panes[0].active_tab_index(),
            "2 枚目のタブは非アクティブである前提"
        );
        let mock = MockListView::new();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        let job = JobId::from_raw(7);
        state.ui.pane_manager.panes[0].tabs[hidden].in_flight_listing = Some(job);
        state.ui.pane_manager.panes[0].tabs[hidden].pending_advance_landing =
            Some(PendingAdvanceLanding {
                job,
                landing: AdvanceLanding::FirstFile,
                origin: AdvanceOrigin::User,
            });

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: dest.clone(),
                result: Ok(PreparedListing {
                    path: dest,
                    fs,
                    items: vec![
                        parent_dir_item(),
                        folder_item("sub"),
                        mk_item("first.txt"),
                        mk_item("second.txt"),
                    ],
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let focused = state.ui.pane_manager.panes[0].tabs[hidden]
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index());
        assert_eq!(
            focused,
            Some(2),
            "隠れたタブでも最初の**ファイル**（`..` でもフォルダーでもない行）へ着地すること"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[hidden]
                .pending_advance_landing
                .is_none(),
            "使った着地点を残さないこと"
        );
    }

    /// 列挙中に自然順（#1357）が切り替わったら、**非アクティブタブでも**並べ替え直す。
    ///
    /// 非アクティブタブは `apply_items_to_pane` を通らず `build_list_model` へ直行し、
    /// `build_list_model` は保存済みソートが既定（Name 昇順）なら再ソートしない。ここで
    /// 並べ替えないと「並びは旧モード・照合キーは新モード」のモデルになり、表示が誤るだけで
    /// なく後続の差分挿入が依存する整列済み前提（`order` が現在の比較関数で整列済み）も崩れる。
    #[test]
    fn hidden_tab_resorts_when_the_natural_sort_mode_changed_mid_listing() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        // 受け取り時点は自然順 ON。ワーカーは OFF で整列した、という食い違いを作る。
        let _guard = NaturalSortGuard::set(true);
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        // 2 枚目のタブ（非アクティブ）へモックを差す。
        let dest = VirtualPath::from_physical(PathBuf::from("C:\\dest"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(dest.clone());
        assert_ne!(
            hidden,
            state.ui.pane_manager.panes[0].active_tab_index(),
            "2 枚目のタブは非アクティブである前提"
        );
        let mock = MockListView::new();
        let model_items = mock.model_items.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        let job = JobId::from_raw(7);
        state.ui.pane_manager.panes[0].tabs[hidden].in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: dest.clone(),
                result: Ok(PreparedListing {
                    path: dest,
                    fs,
                    // 自然順 OFF（素の辞書順）で整列された並び。
                    items: vec![
                        parent_dir_item(),
                        mk_item("img1.png"),
                        mk_item("img10.png"),
                        mk_item("img2.png"),
                    ],
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: Some(false),
                }),
            },
        );

        let names: Vec<String> = model_items
            .lock()
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(
            names,
            vec!["..", "img1.png", "img2.png", "img10.png"],
            "受け取り時点のモード（自然順 ON）で並べ替え直す"
        );
    }

    /// 別ジョブのヒントは完了通知の入口で捨てる。refresh を投入した直後に別フォルダーへ
    /// 移った場合、遷移先で「元フォルダーの位置」へカーソルを飛ばしてはならない。
    #[test]
    fn stale_hint_is_discarded_on_completion() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job_refresh = JobId::from_raw(1);
        let job_nav = JobId::from_raw(2);
        // refresh のヒントが残ったまま、別フォルダーへの遷移ジョブを待っている状態。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job_nav);
        set_hint(&mut state, job_refresh, Some("b.txt"), Some(2));

        let dest = VirtualPath::from_physical(PathBuf::from("C:\\dest"));
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job_nav,
                pane_index: 0,
                path: dest.clone(),
                result: Ok(PreparedListing {
                    path: dest,
                    fs,
                    items: vec![parent_dir_item(), mk_item("b.txt"), mk_item("x.txt")],
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        // 遷移先では先頭から。同名の `b.txt` があっても、そこへ飛ばない。
        assert_eq!(selected(&state), Some(0));
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_selection
                .is_none()
        );
    }

    // ─── ストリーミング列挙中のロール解決（#1121） ───────────────────────────

    /// 遷移元フォルダーの一覧を `rows` 行だけ見える状態で表示し、ロール解決を seed 済みにする。
    /// 続けて `job` の初回バッチを流すテストの共通前提。返り値は可視範囲の窓の観測ハンドル。
    fn seeded_previous_folder(state: &mut WindowState, rows: usize) -> ViewportHandle {
        let items: Vec<FileItem> = (0..50)
            .map(|i| mk_item(&format!("old_{i:02}.txt")))
            .collect();
        seed_list_with_viewport(state, items, rows)
    }

    /// 遷移先の初回バッチ（`items` 件）を流す。
    fn stream_first_batch(state: &mut WindowState, job: JobId, items: Vec<FileItem>) {
        let fs = state.services.file_system.clone();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        DirectoryListingController::handle_list_dir_partial(
            state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items,
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );
    }

    /// #1121 の核（前半）: 初回バッチで `set_model` した時点でロール解決層も seed し直し、
    /// **遷移元フォルダーの in-flight ジョブを取り消す**こと。
    ///
    /// 残したままだと、`view_id` はタブ固有で不変なので旧フォルダーの解決結果が届いたときに
    /// `mark_resolved` が true を返し、安定 ID の一致する新モデルの無関係な行へ
    /// `apply_resolved_icon` が走る（新モデルに存在しない行の投入も生き続ける）。
    #[test]
    fn streaming_first_batch_cancels_roles_of_the_previous_folder() {
        let mut state = create_test_state();
        let _viewport = seeded_previous_folder(&mut state, 5);
        assert!(
            icon_role_submitted(&state, 10),
            "遷移元で可視範囲＋バッファ（0..15）が投入済みである前提"
        );

        // 遷移先の初回バッチは 3 件だけ。
        stream_first_batch(
            &mut state,
            JobId::from_raw(7),
            (0..3).map(|i| mk_item(&format!("new_{i}.txt"))).collect(),
        );

        // 新モデルに存在しない安定 ID の投入は 1 つも残っていない。
        for stale in 3..15 {
            assert!(
                !icon_role_submitted(&state, stale),
                "遷移元フォルダーの in-flight（安定 ID {stale}）が残っている"
            );
        }
        // 新しい行には投入されている。
        for fresh in 0..3 {
            assert!(
                icon_role_submitted(&state, fresh),
                "初回バッチの行（安定 ID {fresh}）へ投入されていない"
            );
        }
    }

    /// #1121 の核（後半）: 初回バッチで遷移元の `resolved` もクリアすること。
    ///
    /// 残ると、遷移先の同じ安定 ID は「もう解決済み」と見なされて投入が抑止され、列挙完了時の
    /// 再 seed までずっと仮アイコンのまま固定される（誤アイコンと対になるもう半分の実害）。
    #[test]
    fn streaming_first_batch_clears_resolved_of_the_previous_folder() {
        let mut state = create_test_state();
        let _viewport = seeded_previous_folder(&mut state, 5);

        // 遷移元で安定 ID 1 の解決が完了した状態を作る（in-flight → resolved）。
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = crate::presentation::windows::window_state::pane_test_support::in_flight_job(
            &state,
            1,
            crate::application::roles_updater::RoleKind::Icon,
        );
        RolesController::handle_role_resolved(
            &mut state,
            crate::application::job_manager::RoleResolvedPayload {
                job_id,
                view_id,
                index: 1,
                kind: crate::application::roles_updater::RoleKind::Icon,
                value: crate::application::roles_updater::RoleValue::Icon(
                    crate::application::item_model::IconRef::plain(42),
                ),
            },
        );
        assert!(
            !icon_role_submitted(&state, 1),
            "解決済みは in-flight から外れている前提"
        );

        stream_first_batch(
            &mut state,
            JobId::from_raw(7),
            (0..3).map(|i| mk_item(&format!("new_{i}.txt"))).collect(),
        );

        assert!(
            icon_role_submitted(&state, 1),
            "遷移元で解決済みだった安定 ID が遷移先で再投入されていない（resolved が残っている）"
        );
    }

    /// 後続バッチで追記された行も解決層へ登録し、可視範囲に入っていれば投入すること（#1121）。
    ///
    /// 追記分を登録しないと `roles_updater` の items は初回バッチのままで、`padded_range` が
    /// items 件数でクランプされるため、末尾側の行はどれだけスクロールしても投入されない。
    #[test]
    fn streaming_appended_rows_get_roles_submitted() {
        let mut state = create_test_state();
        let viewport = attach_mock_list_view_with_viewport(&mut state, 5);
        enable_role_resolve_jobs(&mut state);
        let job = JobId::from_raw(3);

        // 初回バッチ 5 件。
        stream_first_batch(
            &mut state,
            job,
            (0..5).map(|i| mk_item(&format!("a{i:02}.txt"))).collect(),
        );
        // 後続バッチ 20 件（nav は初回のみ載る）。
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: (5..25).map(|i| mk_item(&format!("a{i:02}.txt"))).collect(),
                nav: None,
            },
        );

        // 窓は先頭 5 行のままなので、追記直後に投入されるのは可視範囲＋バッファ（0..15）。
        assert!(
            icon_role_submitted(&state, 14),
            "後続バッチの行が解決層へ登録されていない"
        );
        assert!(
            !icon_role_submitted(&state, 24),
            "バッファ外はまだ投入しない"
        );

        // 末尾までスクロールすれば、そこも投入される（追記分が items に居ることの裏付け）。
        *viewport.lock().unwrap() = Some((20, 25));
        RolesController::update_roles_viewport_for_active_tab(&mut state, 0);
        assert!(
            icon_role_submitted(&state, 24),
            "スクロールで現れた追記分の行へ投入されていない"
        );
    }

    /// 追記分の登録は**安定 ID** をキーにすること（#1121）。表示 index で代用すると、保存済み
    /// ソート適用後や `append_items` 後（実モデルの安定 ID ＝ source index は表示 index と一致
    /// しない）に、解決結果が別の行へ適用される（#548 が避けた誤適用）。
    #[test]
    fn streaming_appended_rows_are_keyed_by_stable_id() {
        let mut state = create_test_state();
        // 安定 ID を表示 index + 1000 にして、両者の取り違えが観測できるようにする。
        let _viewport = attach_mock_list_view_with_viewport_and_stable_base(&mut state, 5, 1000);
        enable_role_resolve_jobs(&mut state);
        let job = JobId::from_raw(4);

        stream_first_batch(
            &mut state,
            job,
            (0..5).map(|i| mk_item(&format!("a{i:02}.txt"))).collect(),
        );
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: (5..25).map(|i| mk_item(&format!("a{i:02}.txt"))).collect(),
                nav: None,
            },
        );

        // 可視範囲＋バッファ（表示 0..15）の追記行は安定 ID 1000..1015 で登録される。
        assert!(
            icon_role_submitted(&state, 1014),
            "追記分が安定 ID で登録されていない"
        );
        assert!(
            !icon_role_submitted(&state, 14),
            "安定 ID の代わりに表示 index をキーにしている"
        );
    }

    /// 初回バッチの選択復帰（#1049）が起こすプログラム的スクロールの先にも投入されること。
    ///
    /// #1116 では「ストリーミング中の `roles_updater` は遷移元を指している」ため、ここでの投入を
    /// **意図的に避けていた**（`docs/dev/specs/ui/listview.md` の例外）。#1121 で初回バッチが seed し直す
    /// ようになり、その例外が不要になったことの回帰テスト。
    #[test]
    fn streaming_first_batch_submits_roles_after_selection_scroll() {
        let mut state = create_test_state();
        let viewport = attach_mock_list_view_with_viewport(&mut state, 5);
        enable_role_resolve_jobs(&mut state);
        let job = JobId::from_raw(9);

        // 復帰したい行は初回バッチの末尾（到着順 29 番目）。`ensure_visible` で窓が末尾へ動く。
        set_hint(&mut state, job, Some("a29.txt"), None);
        stream_first_batch(
            &mut state,
            job,
            (0..30).map(|i| mk_item(&format!("a{i}.txt"))).collect(),
        );

        assert_eq!(
            *viewport.lock().unwrap(),
            Some((25, 30)),
            "選択復帰のスクロールで窓が末尾へ動いていること"
        );
        assert!(
            icon_role_submitted(&state, 29),
            "スクロール後に現れた復帰先の行へ投入されていない"
        );
    }

    /// カーソル記憶（#1405）を読み出す側の振る舞い。
    mod cursor_memory {
        use super::*;
        use crate::domain::config::{AppConfig, NavigationConfig, SavedCursorPosition};

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        /// 記憶した名前の項目を返す `SelectionRestore`。
        fn remember(state: &WindowState, path: &VirtualPath, name: &str, index: Option<i32>) {
            state.services.history_manager.record_cursor(
                path.to_canonical_url(),
                SavedCursorPosition {
                    name: name.to_string(),
                    index,
                    scroll_offset: None,
                },
            );
        }

        fn focused_name(state: &WindowState) -> String {
            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("list_view should be attached");
            let index = lv
                .get_focused_item_index()
                .expect("a selection should be resolved");
            lv.item_at(index as usize)
                .expect("focused index should resolve to an item")
                .name
        }

        /// 別の場所から入ってきた列挙（Push/Back 相当）は、記憶した名前の行へカーソルを戻す。
        ///
        /// **既定ソート・先頭一致では通らない配置にしてある。** アイテムは既定（名前昇順）で
        /// `a.txt` が先頭になるため、記憶が効かず index 0（`a.txt`）へ落ちる変異はこのテストで
        /// 落ちる。
        #[test]
        fn back_restores_the_remembered_cursor() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\dest");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Push,
                        target_name: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(focused_name(&state), "b.txt");
        }

        /// 記憶した項目が消えていれば、記憶した index へクランプする（既存の `Restore` の
        /// フォールバックがそのまま効く）。
        #[test]
        fn missing_item_falls_back_to_remembered_index() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\dest");
            remember(&state, &dest, "ghost.txt", Some(2));
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt"), mk_item("c.txt")],
                        kind: NavKind::Push,
                        target_name: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(
                focused_name(&state),
                "c.txt",
                "記憶した名前が見つからないので index 2 へクランプされるべき"
            );
        }

        /// `target_name`（越境先の明示指定など）は記憶より優先する。
        #[test]
        fn go_up_target_name_wins_over_memory() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\dest");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Push,
                        target_name: Some("a.txt".to_string()),
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(
                focused_name(&state),
                "a.txt",
                "target_name が指定されていれば記憶より優先する"
            );
        }

        /// 空の `target_name`（一覧でフォルダーを開く経路が渡す「先頭を選ぶ」）は名指しでは
        /// ないので、記憶が勝つ。記憶が無ければ従来どおり先頭。
        ///
        /// 落ちる条件: 空の `target_name` を「名指しあり」と数えて記憶を引かない（実機検証で
        /// 判明した退行。最もよく使う入り方＝一覧からの Enter / ダブルクリックで記憶が一度も
        /// 効かなかった）、または記憶を引いても `Index(0)` が先に勝つ。
        #[test]
        fn empty_target_name_yields_to_memory() {
            for (remembered, expected) in [(true, "b.txt"), (false, "a.txt")] {
                let mut state = create_test_state();
                attach_mock_list_view_observed(&mut state);
                let dest = physical("C:\\dest");
                if remembered {
                    remember(&state, &dest, "b.txt", None);
                }
                let job = JobId::from_raw(1);
                state.ui.pane_manager.panes[0]
                    .active_tab_mut()
                    .in_flight_listing = Some(job);
                let fs = state.services.file_system.clone();

                DirectoryListingController::handle_list_dir_complete(
                    &mut state,
                    HWND(std::ptr::null_mut()),
                    ListDirCompletion {
                        job_id: job,
                        pane_index: 0,
                        path: dest.clone(),
                        result: Ok(PreparedListing {
                            path: dest,
                            fs,
                            items: vec![mk_item("a.txt"), mk_item("b.txt")],
                            kind: NavKind::Push,
                            target_name: Some(String::new()),
                            sorted_natural: Some(true),
                        }),
                    },
                );

                assert_eq!(
                    focused_name(&state),
                    expected,
                    "記憶あり={remembered}: 空の target_name は記憶に譲り、無ければ先頭"
                );
            }
        }

        /// 同一パスの再列挙（`Replace`）は記憶を見ない（`pending_selection` の対象外）。
        #[test]
        fn replace_ignores_memory() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Replace,
                        target_name: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(
                focused_name(&state),
                "a.txt",
                "Replace は記憶を見ないので既定（先頭行）へ落ちるべき"
            );
        }

        /// 設定 `remember_cursor_positions` がオフなら記憶を無視する。
        #[test]
        fn disabled_setting_ignores_memory() {
            let mut state = create_test_state();
            state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
                navigation: Some(NavigationConfig {
                    blank_double_click_go_up: None,
                    remember_drive_dirs: None,
                    double_click: None,
                    remember_cursor_positions: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            })));
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\dest");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Push,
                        target_name: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(
                focused_name(&state),
                "a.txt",
                "設定オフなら記憶を無視して既定（先頭行）へ落ちるべき"
            );
        }

        /// 隠れたタブへ届いた完了（背景タブの初回列挙・切替前の完了）にも記憶を適用する。
        #[test]
        fn hidden_tab_completion_applies_memory() {
            let mut state = create_test_state();
            let dest = physical("C:\\hidden");
            remember(&state, &dest, "b.txt", None);
            let hidden = state.ui.pane_manager.panes[0].add_tab(dest.clone());
            assert_ne!(
                state.ui.pane_manager.panes[0].active_tab_index(),
                hidden,
                "前提: 足したタブは隠れている"
            );
            let lv = crate::tests::mocks::MockListView::new();
            state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(lv));
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0].tabs[hidden].in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Push,
                        target_name: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            let lv = state.ui.pane_manager.panes[0].tabs[hidden]
                .list_view
                .as_ref()
                .expect("hidden tab keeps its list_view");
            let index = lv
                .get_focused_item_index()
                .expect("hidden tab should resolve a selection too");
            assert_eq!(
                lv.item_at(index as usize)
                    .expect("index should resolve")
                    .name,
                "b.txt",
                "隠れたタブでも記憶したカーソルを適用するべき"
            );
        }

        /// 起動時の同期初回列挙（`apply_initial_listing`）も記憶したカーソルへ復帰する。
        #[test]
        fn apply_initial_listing_restores_remembered_cursor() {
            let fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]));
            fs.set_directory_listing(
                PathBuf::from("C:\\"),
                vec![mk_item("a.txt"), mk_item("b.txt")],
            );
            let mut state = create_test_state_with_fs(fs);
            let current = state.ui.pane_manager.panes[0].get_current_path().clone();
            remember(&state, &current, "b.txt", None);
            attach_mock_list_view_observed(&mut state);

            DirectoryListingController::apply_initial_listing(&mut state, 0);

            assert_eq!(focused_name(&state), "b.txt");
        }
    }
}
