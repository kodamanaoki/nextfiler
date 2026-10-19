use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::itemviews::shell_context_menu::ShellContextMenu;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};
use crate::presentation::windows::window_state::{
    ArchiveEncodingController, ArchivePasswordController, DriveMountController,
    FileOperationController, WindowState,
};
use crate::presentation::windows::window_state::{
    MacroTarget, MenuTarget, NavigationController, PaneLifecycleController, StatusUiController,
    TreeController, UserCommandController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};

use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, GetCursorPos};

fn is_cloud_root_vpath(vpath: &VirtualPath) -> bool {
    match vpath {
        VirtualPath::Physical(p) => {
            let s = p.to_string_lossy();
            s == "sharepoint-root://" || s == "onedrive-root://"
        }
        VirtualPath::GoogleDrive { segments } => segments.len() == 1,
        _ => false,
    }
}

/// コンテキストメニューの「パスのコピー」サブメニュー（#863 / #1413）を組み立てる。
///
/// 上段はフルパス / 名前 / フォルダーパスの 3 項目（何を出すか）、区切りを挟んだ下段は
/// フルパスの書式違い 5 項目（どう綴るか、#1413）。書式違いは**メニューバーの「編集」には
/// 載せておらず**、掲載はこことコマンドパレット / `[keybindings]` だけになる。
///
/// `icon_style` は親メニューと同じものを渡し
/// （ハイコントラストなら `None` = アイコンなし, #1110）、アイコンの所有権は `add_submenu`
/// 時に親へ移る。`HMENU` の確保に失敗したときは `None`（呼び出し側はサブメニューごと省く）。
fn copy_path_submenu(
    icon_style: Option<crate::presentation::components::menu_builder::MenuIconStyle>,
) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
    use crate::infrastructure::i18n::tr;
    use crate::presentation::command_registry;
    use crate::presentation::components::menu::MenuNode;
    use crate::presentation::components::menu_builder::MenuBuilder;

    let mut builder = MenuBuilder::new_popup().ok()?.with_icon_style(icon_style);
    for node in menu::COPY_PATH_SUBMENU {
        builder = match node {
            // ラベルもグリフもレジストリから引く（メニューバーの組み立て
            // `menu::create_menu` と同じ引き方）。ここへ書き写すと、レジストリ側の
            // グリフを替えてもこのサブメニューだけ古いままになる。
            MenuNode::Item(id) => match command_registry::by_id(*id) {
                Some(command) => {
                    let label = command.menu_key.map(tr).unwrap_or_default();
                    match command.glyph {
                        Some(glyph) => builder.add_icon_item(*id, &label, glyph),
                        None => builder.add_item(*id, &label),
                    }
                }
                None => builder,
            },
            MenuNode::Separator => builder.add_separator(),
        };
    }
    Some(builder)
}

/// コンテキストメニューの「新規作成」サブメニュー（#884）を組み立てる。
///
/// 中身は「フォルダー」「空のファイル」＋シェルのテンプレート（`ShellNew`, `.docx` / `.zip` …）。
/// テンプレートは実体をローカルへ直接書くため、カレントがローカルの物理フォルダーでないときは
/// 並べない（`local_ok` が false）。
///
/// `writable` はカレントへ書けるか（#1328）。偽（アーカイブ等の読み取り専用 FS）なら
/// フォルダー / 空ファイルを淡色にする——このメニューは `apply_menu_enable` を通らないため、
/// メニューバーと同じ判定をここで自前に適用する。テンプレートは `local_ok` に畳まれていて、
/// 読み取り専用の場所は必ずローカル物理フォルダーでないので合わせて消える。
///
/// id は [`shell_new::templates`](crate::infrastructure::shell_new::templates) の並び順から
/// `SHELLNEW_CMD_FIRST + index` で振る。**実行側も同じ関数を index で引く**ので、対応表を
/// どこかへ控える必要はない（あの一覧はプロセス内で不変な `OnceLock` キャッシュ）。帯
/// （256 枠）に収まらない分は載せない。
///
/// `HMENU` の確保に失敗したときは `None`（呼び出し側はフラットな「新規作成」項目へ戻す）。
fn new_item_submenu(
    icon_style: Option<crate::presentation::components::menu_builder::MenuIconStyle>,
    local_ok: bool,
    writable: bool,
) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
    use crate::presentation::components::menu_builder::MenuBuilder;
    use crate::presentation::glyph_icon::glyph;

    let folder_label = crate::fl!("menu-new-folder-item");
    let file_label = crate::fl!("menu-new-file-item");
    let mut builder = MenuBuilder::new_popup().ok()?.with_icon_style(icon_style);
    builder = if writable {
        builder
            .add_icon_item(menu::IDM_DIR_NEW, &folder_label, glyph::NEW_FOLDER)
            .add_item(menu::IDM_FILE_NEW, &file_label)
    } else {
        builder
            .add_disabled_item(menu::IDM_DIR_NEW, &folder_label)
            .add_disabled_item(menu::IDM_FILE_NEW, &file_label)
    };

    if local_ok {
        let templates = crate::infrastructure::shell_new::templates();
        let shown = templates.len().min(menu::SHELLNEW_CMD_CAPACITY);
        if shown > 0 {
            builder = builder.add_separator();
            for (index, t) in templates[..shown].iter().enumerate() {
                builder = builder.add_item(menu::SHELLNEW_CMD_FIRST + index, &t.display_name);
            }
        }
        // ファイル一括作成（#2678）。同じテンプレート一覧から種類を選ぶので、テンプレートの
        // 並びの後ろに置く（テンプレートが 0 件でも空ファイルを一括で作れる）。
        builder = builder
            .add_separator()
            .add_item(menu::IDM_FILE_BULK_CREATE, &crate::fl!("menu-bulk-create"));
    }
    Some(builder)
}

/// コンテキストメニューの「タグ」サブメニュー（#1317）を組み立てる。
///
/// 登録済みタグを並べ、**選択の全部に付いているタグだけ**チェックを立てる（押した結果と
/// 見えている状態を一致させる規則は `TagController` の doc を参照）。末尾に管理ダイアログと
/// 自動付与ルールの入口を置くので、タグが 0 件でもサブメニューは意味を持つ。
///
/// id は [`TagController::tags`] の並び順から `TAG_CMD_FIRST + index` で振る。**実行側も同じ
/// 関数を index で引く**ので、対応表をどこかへ控える必要はない（#884 / #867 と同じ作法）。
/// 帯（1024 枠）に収まらない分は載せず、件数を無効項目で示す（#2251）。
///
/// `HMENU` の確保に失敗したときは `None`（呼び出し側はサブメニューごと省く）。
fn tags_submenu(
    state: &WindowState,
    icon_style: Option<crate::presentation::components::menu_builder::MenuIconStyle>,
) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
    use crate::presentation::components::menu_builder::MenuBuilder;
    use crate::presentation::windows::window_state::TagController;

    let builder = MenuBuilder::new_popup().ok()?.with_icon_style(icon_style);
    // 選択項目のキーは**ここで 1 回だけ**求める。タグごとに求め直すと選択数 × タグ数の
    // 導出になり、大きなフォルダーで全選択して右クリックすると体感で止まる。
    let targets = TagController::selected_targets(state);
    // タグ項目（0 件・帯から溢れた分の表示を含む）はクイック付与ポップアップと同じ関数で
    // 積む（#1455 / #2251）。
    let builder = TagController::add_tag_items(builder, state, &targets);
    // 「新しい一時タグにまとめる」/「すべてのタグを外す」の可否はクイック付与ポップアップと
    // 同じ判定を通す（#1769 / #1410）。
    let builder = TagController::add_temporary_item(builder.add_separator(), &targets);
    let builder = TagController::add_clear_item(builder, state, &targets);
    Some(
        builder
            .add_item(menu::IDM_TAGS_MANAGE, &crate::fl!("menu-tags-manage"))
            .add_item(menu::IDM_TAGS_RULES, &crate::fl!("menu-tags-rules"))
            .add_item(menu::IDM_TAGS_SWEEP, &crate::fl!("menu-tags-sweep")),
    )
}

/// 一覧の右クリックメニューが選択の確定まで持ち越す値（`PopupRequest` の `data`）。
struct ListMenuData {
    /// 並べたユーザーコマンド（#1440）。
    entries: crate::presentation::windows::window_state::MenuEntries,
    /// 「ドライブ文字としてマウント」サブメニュー（#1414）を並べたときだけ、マウント対象の
    /// フォルダーと**並べた空き文字**。帯の id は文字そのものを写すので、開いた後に空きが
    /// 変わっても取り違えず、運んだ一覧に無い文字は何もしない。
    mount: Option<(std::path::PathBuf, Vec<char>)>,
}

pub struct MainWindowActions;

/// 右クリックが起きた場所（#1725）。
///
/// 判定は `WindowState` を借りて行うが、メニューを開くのは借用を閉じた後——ポップアップは
/// モーダルループで、その間に `wnd_proc` が同じ `WindowState` を借り直すため。
enum ContextMenuSite {
    /// 詳細表示の列ヘッダー帯（#836）。「表示する列」メニューを出す。
    ///
    /// **マウス由来からしか出ない**（[`context_menu_on_header`]）ので、点は確定している。
    Header { pane_index: usize, point: POINT },
    /// 一覧の中身（項目の上・余白のどちらも）。
    ///
    /// 点ではなく出どころを運ぶ（#1753）。対象の行を決めるヒットテストと、メニューを開く
    /// スクリーン座標は**キーボード由来では別物**になるため——前者は押した場所が無いので
    /// フォーカス行へ落とし、後者は `(-1, -1)` に開くわけにいかないのでカーソルへ落とす。
    List {
        pane_index: usize,
        origin: ContextMenuOrigin,
    },
    /// タブバー（#1734）。押したタブを対象にしたメニューを出す。
    ///
    /// **ペインもタブもアクティブにしない。** メニューが対象（ペイン番号と表示 index）を
    /// 明示で運ぶので、開くために状態を動かす必要がない——一覧が右クリックでペインを
    /// 活性化するのは、あちらのメニューの項目が「アクティブペイン」を見て動くためである。
    TabBar {
        pane_index: usize,
        origin: ContextMenuOrigin,
    },
}

/// `WM_CONTEXTMENU` の出どころ（#1742）。
///
/// マウス由来なら `lparam` が押した点（スクリーン座標）を運ぶ。キーボード由来
/// （`Shift+F10`。[`key_event_filter`](crate::presentation::key_event_filter) が未割当の
/// `WM_SYSKEYDOWN` を既定処理へ委ね、`DefWindowProc` が生む）は `(-1, -1)` で、**押した場所が
/// 無い**。この 2 つを混ぜると、ヒットテストで対象を決めた途端にキーボードからメニューを
/// 開けなくなる（カーソルがどこにあるかは打鍵と無関係）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ContextMenuOrigin {
    /// マウス由来。押した点のスクリーン座標。
    Mouse(i32, i32),
    /// キーボード由来。押した場所が無いので、対象は選択・位置はカーソルへ落とす。
    Keyboard,
}

impl ContextMenuOrigin {
    /// `WM_CONTEXTMENU` の `lparam` を読み分ける。キーボード由来は両ワードが `-1`。
    fn from_lparam(lparam: LPARAM) -> Self {
        let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        if x == -1 && y == -1 {
            Self::Keyboard
        } else {
            Self::Mouse(x, y)
        }
    }

    /// メニューを開くスクリーン座標。キーボード由来は現在のカーソル位置へ落とす
    /// （`(-1, -1)` に開くわけにいかない）。
    ///
    /// # Safety
    ///
    /// `GetCursorPos` を呼ぶため unsafe。UI スレッドから呼ぶこと。
    unsafe fn popup_point(self) -> POINT {
        match self {
            Self::Mouse(x, y) => POINT { x, y },
            Self::Keyboard => {
                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                pt
            }
        }
    }
}

/// 右クリックメニューが対象にする行 / ノード（#1742 ツリー・#1753 一覧）。`None` は「対象が
/// 無い」——ツリーはメニューごと出さず、一覧は余白向け（新規作成・貼り付け）メニューを出す。
///
/// **マウス由来は押した点のヒットテストだけで決める。** 現在の対象（ツリーの選択ノード・
/// 一覧のフォーカス行）では代用できない——右クリックはヒットテストが当たったときしか選択を
/// 動かさないので、余白を右クリックしても現在の対象は動かない。ツリーでは「離れた場所の
/// 選択ノード」向けのメニューが開いて #1735 のユーザーコマンドが**押していないフォルダーを
/// 対象に外部プロセスを起動し**、一覧では常に項目向けメニューになって「新規作成」へ辿り
/// 着けなくなる（#884。どちらも実機で確認済み）。
///
/// **キーボード由来だけは現在の対象へ落とす。** 打鍵とカーソル位置は無関係なので、ここを
/// ヒットテストに揃えると「カーソルがたまたま余白にある間は `Shift+F10` が効かない」という
/// 別の穴が開く。逆にヒットテスト側へ実カーソルを持ち込むと、**打鍵したときにマウスが
/// どこにあったか**でメニューの種類が決まる（#1753 で一覧がこの状態だった）。
///
/// ツリーと一覧で**同じ 1 か所**にしてあるのは、規則が同型で、割ると片方だけ直る余地が
/// 残るため。場所ごとの理由（余白で何を出すか）は呼び出し側が持つ。
fn context_menu_target(
    origin: ContextMenuOrigin,
    target_at_point: &dyn Fn(i32, i32) -> Option<usize>,
    current_target: &dyn Fn() -> Option<usize>,
) -> Option<usize> {
    match origin {
        ContextMenuOrigin::Mouse(x, y) => target_at_point(x, y),
        ContextMenuOrigin::Keyboard => current_target(),
    }
}

/// 一覧の右クリックが列ヘッダー帯の上かどうか（#836 / #1753）。
///
/// **キーボード由来では判定しない。** 押した場所が無いので帯の内外という問いが成り立たず、
/// 実カーソルで代用すると「マウスがヘッダーの上にある間は `Shift+F10` が列メニューを出す」
/// ——一覧を操作しているのに一覧のメニューが開けない状態になる（#1753）。
fn context_menu_on_header(
    origin: ContextMenuOrigin,
    point_in_header: &dyn Fn(i32, i32) -> bool,
) -> bool {
    match origin {
        ContextMenuOrigin::Mouse(x, y) => point_in_header(x, y),
        ContextMenuOrigin::Keyboard => false,
    }
}

/// タブの右クリックメニューが 1 項目にぶら下げる動き（#1734）。
///
/// **`WM_COMMAND` へ流さずここで落とし先を決める。** `WM_COMMAND` は id しか運べず、
/// [`tab_ops`](crate::presentation::keyboard::tab_ops) の既存の入口はどれも「アクティブタブ」を
/// 基準に取る。押したタブがアクティブとは限らないので、流した瞬間に**利用者が指していない
/// タブの隣**が閉じる（#1440 のユーザーコマンドで塞いだのと同じ形）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabMenuEffect {
    /// そのペインで新しいタブを開く。**押したタブに依らない**唯一の項目。
    NewTab,
    /// 押したタブと同じ場所を新しいタブで開く。
    Duplicate,
    /// 押したタブを閉じる。帯の中クリックと同じ経路（最後の 1 枚ならペインごと畳む）。
    Close,
    /// 押したタブのロックをトグルする（#1395）。チェック項目——現在のチェック状態は
    /// [`is_checked`](Self::is_checked) が押したタブの `attrs.locked` から引く。
    ToggleLock,
    /// 押したタブを基準に、範囲でまとめて閉じる。
    CloseRange(crate::presentation::keyboard::tab_ops::CloseRange),
    /// 直近に閉じたタブをそのペインへ開き直す（#1343）。「新しいタブ」と同じく**押したタブに
    /// 依らない**ので余白のメニューにも並ぶ。
    ReopenClosed,
    /// 今の両ペインのタブ構成をタブセットとして保存する（#1396）。**押したタブに依らない**
    /// ので余白のメニューにも並ぶ——保存する対象は窓全体のタブ構成であって、押した 1 枚では
    /// ない。
    SaveTabSet,
    /// 保存したタブセットを選んで開く（**置き換え**、#1396）。「保存」と同じく押したタブに
    /// 依らない。
    OpenTabSet,
    /// 押したタブをもう一方のペインへ移動／複製する（[`tab_ops::transfer_tab`]、#1417）。
    ///
    /// [`tab_ops::transfer_tab`]: crate::presentation::keyboard::tab_ops::transfer_tab
    Transfer(crate::presentation::keyboard::tab_ops::TransferMode),
    /// 押したタブのカスタム名を変更する（#1437）。ダイアログはここで直接開かず、
    /// [`ModalDialogKind::TabRename`] へ投函する（#1940）。
    ///
    /// [`ModalDialogKind::TabRename`]:
    ///     crate::presentation::windows::main_window::app_message::ModalDialogKind::TabRename
    Rename,
}

impl TabMenuEffect {
    /// 押したタブが要るか。**タブの無い余白のメニューへ並べてよいのは偽のものだけ**で、
    /// 掲載側はこの述語で絞る——`on_blank` のようなフラグを別に持つと、足した項目で 2 つが
    /// 食い違いうる（ツリー余白 #1752 は不変条件を検査で見張っているが、ここは表を引く側が
    /// 述語そのものを使うので違反を作れない）。
    fn needs_tab(self) -> bool {
        !matches!(
            self,
            TabMenuEffect::NewTab
                | TabMenuEffect::ReopenClosed
                | TabMenuEffect::SaveTabSet
                | TabMenuEffect::OpenTabSet
        )
    }

    /// この項目を押せるか。**淡色化の判定と実際に閉じる対象を同じ関数から引く**
    /// （[`close_range_targets`]）——別々に書くと、淡色でないのに押しても何も起きない
    /// （またはその逆）が静かに生まれる。このメニューは `WM_INITMENUPOPUP` を通らないので
    /// 淡色化はここで確定させるしかない。
    ///
    /// 「閉じる」は 1 枚しか無くても押せる（ペインごと畳む）が、**押したタブがロック中
    /// （#1395）なら淡色**——実行しても `PaneLifecycleController::close_tab` が拒否するだけの
    /// 行を出さない。「複製」「新しいタブ」は常に押せる。「閉じたタブを開き直す」（#1343）は
    /// 閉じたタブの記録（`closed_tabs`＝`PaneManager::closed_tabs().len()`）が 1 件も無ければ
    /// 淡色——実行側（`reopen_closed_tab`）が空なら何もしないのと同じ条件で、押せるのに
    /// 何も起きない行を出さない。
    ///
    /// `locked` は表示 index ごとのロック状態（[`close_range_targets`] と同じ形）。
    ///
    /// **`Transfer`（#1417）の淡色化は [`tab_ops::transfer_availability`] へ委ねる**——
    /// 単一ペイン・元ペインが 1 枚だけの移動を弾く条件は掲載側と実行側で 1 つの関数から
    /// 引かないと、淡色でないのに押しても何も起きない（またはその逆）が静かに生まれる。
    ///
    /// [`close_range_targets`]: crate::presentation::keyboard::tab_ops::close_range_targets
    /// [`tab_ops::transfer_availability`]: crate::presentation::keyboard::tab_ops::transfer_availability
    fn is_enabled(
        self,
        tab_count: usize,
        tab_index: Option<usize>,
        closed_tabs: usize,
        locked: &[bool],
        pane_count: usize,
    ) -> bool {
        match (self, tab_index) {
            (TabMenuEffect::Close, Some(index)) => !locked.get(index).copied().unwrap_or(false),
            (TabMenuEffect::CloseRange(range), Some(index)) => {
                !crate::presentation::keyboard::tab_ops::close_range_targets(
                    range, tab_count, index, locked,
                )
                .is_empty()
            }
            (TabMenuEffect::CloseRange(_), None) => false,
            (TabMenuEffect::ReopenClosed, _) => closed_tabs > 0,
            (TabMenuEffect::Transfer(mode), Some(_)) => {
                crate::presentation::keyboard::tab_ops::transfer_availability(
                    pane_count, tab_count, mode,
                )
            }
            (TabMenuEffect::Transfer(_), None) => false,
            _ => true,
        }
    }

    /// この項目がチェック項目なら、現在のチェック状態を返す（#1395）。チェック項目でない
    /// 項目は `None`——呼び出し側はこれで `add_check_item` と `add_item`/`add_disabled_item`
    /// を分ける。
    ///
    /// チェックは**押したタブ**の `locked` を見る（アクティブタブではない）。押したタブが
    /// 無ければ（余白のメニューだが `needs_tab` が偽で並ばないので通常は起きない）`false`。
    fn is_checked(self, tab_index: Option<usize>, locked: &[bool]) -> Option<bool> {
        match self {
            TabMenuEffect::ToggleLock => {
                Some(tab_index.is_some_and(|index| locked.get(index).copied().unwrap_or(false)))
            }
            _ => None,
        }
    }

    /// 押されたときに投げるメッセージ。押したタブが要る項目は `tab_index` が無ければ `None`
    /// （余白のメニューには並べていないので、通常は起きない）。
    fn message(
        self,
        pane_index: usize,
        tab_index: Option<usize>,
    ) -> Option<crate::presentation::windows::main_window::app_message::AppMessage> {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, ModalDialogKind, PopupMenuKind, TabMenuAction,
        };
        use crate::presentation::windows::window_state::tab_set_menu::TabSetPurpose;

        match self {
            TabMenuEffect::NewTab => Some(AppMessage::NewTab { pane_index }),
            TabMenuEffect::Duplicate => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::Duplicate,
            }),
            TabMenuEffect::Close => Some(AppMessage::CloseTab {
                pane_index,
                tab_index: tab_index?,
            }),
            TabMenuEffect::CloseRange(range) => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::Close(range),
            }),
            TabMenuEffect::ToggleLock => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::ToggleLock,
            }),
            TabMenuEffect::ReopenClosed => Some(AppMessage::ReopenClosedTab { pane_index }),
            TabMenuEffect::SaveTabSet => {
                Some(AppMessage::ShowModalDialog(ModalDialogKind::TabSetSave))
            }
            TabMenuEffect::OpenTabSet => Some(AppMessage::ShowPopupMenu(PopupMenuKind::TabSet(
                TabSetPurpose::Open,
            ))),
            TabMenuEffect::Transfer(mode) => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::Transfer(mode),
            }),
            TabMenuEffect::Rename => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::Rename,
            }),
        }
    }
}

/// タブの右クリックメニューの 1 項目（#1734）。
pub(crate) struct TabMenuItem {
    /// コマンド id。**ラベルはレジストリの `menu_key` から引く**ので、ここに文言は書かない
    /// （書くとパレットに出る名前とメニューの名前が割れる）。
    pub(crate) command: usize,
    /// 押されたときの落とし先。
    effect: TabMenuEffect,
    /// 直前に区切り線を置くか。先頭に来たときは置かない。
    separator_before: bool,
}

/// タブの右クリックメニューに並べる項目（#1734）。**並び順・淡色化・落とし先をこの 1 つの表から
/// 引く。** 掲載と実行を別々に書くと、id を足したのにどこにも落ちない項目ができる（#1197）。
///
/// タブの無い余白（＋ボタンやスクロールボタンの脇を含む）では
/// [`TabMenuEffect::needs_tab`] が偽の項目だけを並べる——ツリー余白（#1752）と同じ線引きで、
/// 押したタブが無い場所に「押したタブ」を取る項目を出さない。ユーザーコマンドの帯も余白には並べない（対象になるタブが無く、アクティブタブで
/// 代用すると押していない場所で外部プロセスが動く）。
pub(crate) const TAB_MENU_ITEMS: &[TabMenuItem] = &[
    TabMenuItem {
        command: menu::IDM_TAB_NEW,
        effect: TabMenuEffect::NewTab,
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_DUPLICATE,
        effect: TabMenuEffect::Duplicate,
        separator_before: false,
    },
    // ペイン間移動／複製（#1417）。単一ペイン・最後の 1 枚の移動は淡色（`transfer_availability`）。
    TabMenuItem {
        command: menu::IDM_TAB_MOVE_TO_OTHER_PANE,
        effect: TabMenuEffect::Transfer(crate::presentation::keyboard::tab_ops::TransferMode::Move),
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_COPY_TO_OTHER_PANE,
        effect: TabMenuEffect::Transfer(crate::presentation::keyboard::tab_ops::TransferMode::Copy),
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_TOGGLE_LOCK,
        effect: TabMenuEffect::ToggleLock,
        separator_before: false,
    },
    // タブ名の変更（#1437）。「タブの色」サブメニューはこの直後に組む（`TAB_MENU_ITEMS` には
    // 乗せず、`show_tab_context_menu` が押したタブがあるときだけ手で足す）。
    TabMenuItem {
        command: menu::IDM_TAB_RENAME,
        effect: TabMenuEffect::Rename,
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_CLOSE,
        effect: TabMenuEffect::Close,
        separator_before: true,
    },
    TabMenuItem {
        command: menu::IDM_TAB_CLOSE_OTHERS,
        effect: TabMenuEffect::CloseRange(
            crate::presentation::keyboard::tab_ops::CloseRange::Others,
        ),
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_CLOSE_LEFT,
        effect: TabMenuEffect::CloseRange(crate::presentation::keyboard::tab_ops::CloseRange::Left),
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_CLOSE_RIGHT,
        effect: TabMenuEffect::CloseRange(
            crate::presentation::keyboard::tab_ops::CloseRange::Right,
        ),
        separator_before: false,
    },
    // 閉じる群の下に区切って置く（#1343）。ブラウザーのタブメニューと同じ並びで、
    // 「閉じる」を押した直後の目線の先に「開き直す」が来る。
    TabMenuItem {
        command: menu::IDM_TAB_REOPEN_CLOSED,
        effect: TabMenuEffect::ReopenClosed,
        separator_before: true,
    },
    // タブセット（#1396）。既存の閉じる/開き直す群と区切る。
    TabMenuItem {
        command: menu::IDM_TAB_SET_SAVE,
        effect: TabMenuEffect::SaveTabSet,
        separator_before: true,
    },
    TabMenuItem {
        command: menu::IDM_TAB_SET_OPEN,
        effect: TabMenuEffect::OpenTabSet,
        separator_before: false,
    },
];

/// メニューに実際に並ぶ項目を決める（#1734）。返すのは「項目・直前に区切り線を置くか・
/// 押せるか・チェック状態（チェック項目でなければ `None`）」の 4 つ組。
///
/// **組み立てから切り出した純関数にしてある。** ポップアップは実機でしか開かない
/// （外から `WM_CONTEXTMENU` を投げても自前描画の窓は現れない——`the_copy_path_submenu_*` の
/// 実測）ので、並びと淡色化を足場から確かめられる形がここに要る。
///
/// 区切り線は**先頭には置かない**。余白のメニューでは前半が丸ごと消えるため、
/// `separator_before` をそのまま流すと区切り線から始まるメニューになる。
///
/// `closed_tabs` は閉じたタブの記録の件数（#1343）。「閉じたタブを開き直す」の淡色化にだけ使う。
///
/// `locked` は表示 index ごとのロック状態（#1395）。「閉じる」「他/左/右を閉じる」の淡色化と、
/// 「タブをロック」のチェック状態に使う。
///
/// `pane_count` はウィンドウ全体のペイン数（#1417）。ペイン間移動／複製の淡色化
/// （[`TabMenuEffect::Transfer`]）にだけ使う。
fn tab_menu_layout(
    tab_count: usize,
    tab_index: Option<usize>,
    closed_tabs: usize,
    locked: &[bool],
    pane_count: usize,
) -> Vec<(&'static TabMenuItem, bool, bool, Option<bool>)> {
    let mut placed = false;
    TAB_MENU_ITEMS
        .iter()
        .filter(|item| tab_index.is_some() || !item.effect.needs_tab())
        .map(|item| {
            let separator = item.separator_before && placed;
            placed = true;
            (
                item,
                separator,
                item.effect
                    .is_enabled(tab_count, tab_index, closed_tabs, locked, pane_count),
                item.effect.is_checked(tab_index, locked),
            )
        })
        .collect()
}

/// タブの色帯サブメニュー（#1437）に並ぶ項目——id と、それが表す色（`None` は「なし」）。
/// **掲載（[`show_tab_context_menu`]）と選択の引き当て（[`tab_menu_message`]）の両方がここを
/// 引く。** 表を分けると、色を足したのに片方だけ更新して選んでも実行されない項目ができる
/// （[`TAB_MENU_ITEMS`] と同じ理由）。
pub(crate) const TAB_COLOR_ITEMS: &[(usize, Option<crate::domain::tag::TagColor>)] = &[
    (menu::IDM_TAB_COLOR_NONE, None),
    (
        menu::IDM_TAB_COLOR_RED,
        Some(crate::domain::tag::TagColor::Red),
    ),
    (
        menu::IDM_TAB_COLOR_ORANGE,
        Some(crate::domain::tag::TagColor::Orange),
    ),
    (
        menu::IDM_TAB_COLOR_YELLOW,
        Some(crate::domain::tag::TagColor::Yellow),
    ),
    (
        menu::IDM_TAB_COLOR_GREEN,
        Some(crate::domain::tag::TagColor::Green),
    ),
    (
        menu::IDM_TAB_COLOR_BLUE,
        Some(crate::domain::tag::TagColor::Blue),
    ),
    (
        menu::IDM_TAB_COLOR_PURPLE,
        Some(crate::domain::tag::TagColor::Purple),
    ),
    (
        menu::IDM_TAB_COLOR_GRAY,
        Some(crate::domain::tag::TagColor::Gray),
    ),
];

/// タブの色帯サブメニューに並ぶ項目を決める（#1437）。返すのは「id・色・チェックするか」の
/// 3 つ組。チェックは `current`（押したタブの現在色）と一致する 1 項目だけに立つ——`None` なら
/// 「なし」にチェックが立つ。
fn tab_color_menu_layout(
    current: Option<crate::domain::tag::TagColor>,
) -> Vec<(usize, Option<crate::domain::tag::TagColor>, bool)> {
    TAB_COLOR_ITEMS
        .iter()
        .map(|&(id, color)| (id, color, color == current))
        .collect()
}

/// 押したタブの同一性（`Tab::view_id`）から、**今の**表示 index を引き直す（#1734）。
///
/// メニューを開いている間にそのタブが閉じていれば `None`。#1991 の自動クローズ
/// （`DirWatcherController::apply_fallback` → `close_gone_tab`）は監視イベントと存在確認の
/// 非同期な結果が起点で、ポップアップのモーダルループがそれを配送するため、**開いたときの
/// 表示 index は閉じたときには別のタブを指しうる**。
///
/// `view_id` が `None`（タブの無い余白のメニュー）ならそのまま `None` を返す。
fn tab_index_of(
    state: &WindowState,
    pane_index: usize,
    view_id: Option<crate::application::roles_updater::ViewId>,
) -> Option<usize> {
    let view_id = view_id?;
    state
        .ui
        .pane_manager
        .panes
        .get(pane_index)?
        .tabs
        .iter()
        .position(|tab| tab.view_id == view_id)
}

/// タブの右クリックメニューが閉じたあと、選ばれた id を落とし先へ引き当てる（#1734）。
///
/// 掲載（[`TAB_MENU_ITEMS`]）と同じ表を引く。帯 id（ユーザーコマンド）はここへ来ない。
fn tab_menu_message(
    cmd: usize,
    pane_index: usize,
    tab_index: Option<usize>,
) -> Option<crate::presentation::windows::main_window::app_message::AppMessage> {
    use crate::presentation::windows::main_window::app_message::{AppMessage, TabMenuAction};

    if let Some(item) = TAB_MENU_ITEMS.iter().find(|item| item.command == cmd) {
        return item.effect.message(pane_index, tab_index);
    }
    let &(_, color) = TAB_COLOR_ITEMS.iter().find(|&&(id, _)| id == cmd)?;
    Some(AppMessage::TabMenuCommand {
        pane_index,
        tab_index: tab_index?,
        action: TabMenuAction::SetColor(color),
    })
}

/// ツリーのノードの vpath がドライブのルート（`E:\`）なら、その文字（大文字）を返す（#1414）。
///
/// ドライブセクション直下かの構造判定は呼び出し側が行う。`E:\Sub` のようなサブフォルダーは
/// 対象外。
fn tree_drive_root_letter(vpath: &VirtualPath) -> Option<char> {
    let VirtualPath::Physical(p) = vpath else {
        return None;
    };
    if p.parent().is_some() {
        return None;
    }
    crate::application::removable_drives::drive_letter_of_path(p).map(|c| c.to_ascii_uppercase())
}

/// ツリーのノードの vpath が `subst` で張られたドライブのルートなら、その文字を返す（#1414）。
///
/// `QueryDosDeviceW` は即座に戻るので右クリックのたびに引いてよい。
fn tree_subst_drive_letter(vpath: &VirtualPath) -> Option<char> {
    let letter = tree_drive_root_letter(vpath)?;
    crate::infrastructure::dos_device::subst_target(letter).map(|_| letter)
}

/// ツリーのノードの vpath がネットワークドライブ（接続中か、永続割り当ての未接続）のルートなら、
/// その文字を返す（#1378）。
///
/// `WNetGetConnectionW` は接続情報を引くだけ（実測は `network_drive::drive_connection` の doc）なので、右クリックのたびに
/// 引いてよい。
fn tree_network_drive_letter(vpath: &VirtualPath) -> Option<char> {
    let letter = tree_drive_root_letter(vpath)?;
    crate::infrastructure::network_drive::drive_connection(letter)
        .is_network()
        .then_some(letter)
}

/// ツリーのノードの vpath が取り外し可能なドライブのルート（`E:\`）なら、そのルートを返す（#1495）。
///
/// 取り外し可否はキャッシュ読みだけ（I/O 無し）。ドライブセクション直下かの構造判定は
/// 呼び出し側（[`TreeController::is_drives_section_node`]）が行う。
fn tree_ejectable_drive_root(vpath: &VirtualPath) -> Option<std::path::PathBuf> {
    let VirtualPath::Physical(p) = vpath else {
        return None;
    };
    // ドライブのルート自身だけ（`E:\Sub` のようなサブフォルダーは対象外）。
    if p.parent().is_some() {
        return None;
    }
    let letter = crate::application::removable_drives::drive_letter_of_path(p)?;
    crate::application::removable_drives::is_ejectable_drive(letter)
        .then(|| std::path::PathBuf::from(format!("{letter}:\\")))
}

/// ツリーの**余白**（ノードの無い場所）を右クリックしたときに並べる項目（#1752）。
///
/// **場所に依らない項目だけ**を置く。余白には対象ノードが無いので、ノードを取る項目
/// （新しいタブで開く / ピン留めを解除 / 接続先の管理）は 1 つも成り立たない——押していない
/// 場所を対象にしてしまうのが #1742 で塞いだ穴で、同じ穴を逆向きに開けないための線引きである。
/// 不変条件は `tree_blank_menu_items_do_not_depend_on_a_node` が見張る。
///
/// **どれもコマンドレジストリに登録済みにする。** 出どころがこのメニューだけだと、ツリーが行で
/// 埋まって余白が無いときに一生開けない項目になる（#1530 と同型）。登録してあればコマンド
/// パレットからも `[keybindings]` からも届く。
///
/// `[[user_commands]]` の帯はここには並べない。`context_menus` に「ツリーの背景」を足すと、
/// マクロの対象になるノードが無いためアクティブペイン（＝押した場所とは別の場所）を指すしか
/// なく、`$F` / `$D` が押していないフォルダーを指したまま外部プロセスが起動する。一覧の
/// `background` スコープはカレントフォルダーという自然な対象があるので同じ扱いにはできない。
pub(crate) const TREE_BLANK_MENU_COMMANDS: &[usize] = &[
    menu::IDM_TREE_REVEAL_CURRENT,
    menu::IDM_TREE_COLLAPSE_ALL,
    menu::IDM_TREE_COLLAPSE_OTHERS,
    menu::IDM_TREE_FILTER,
    menu::IDM_TREE_LOCK,
];

impl MainWindowActions {
    /// 右クリックされた場所を決め、そこに応じたメニューを開く。
    ///
    /// `WindowState` を引数に取らないのは、どのメニューもモーダルループを回すため（#1725）。
    /// 借用の区間割りは [`popup_host::with_state`] と [`Self::prepare_context_menu`] が持つ。
    ///
    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 context menu messages and raw pointer operations.
    pub unsafe fn handle_wm_context_menu(window: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            let hwnd_target = HWND(wparam.0 as *mut _);
            // 出どころは**どの枝より前に 1 回だけ**読む（#1753）。ここで読まずに枝の中で
            // `GetCursorPos` を引くと、キーボード由来のメニューが「打鍵したときにマウスが
            // どこにあったか」で決まる。
            let origin = ContextMenuOrigin::from_lparam(lparam);
            let Some(state) = popup_host::state_of(window) else {
                return LRESULT(0);
            };
            let site = Self::prepare_context_menu(state, window, hwnd_target, origin);

            // ここから先は借用を 1 つも持たない。
            match site {
                Some(ContextMenuSite::Header { pane_index, point }) => {
                    Self::show_column_menu(window, hwnd_target, pane_index, point);
                }
                Some(ContextMenuSite::List { pane_index, origin }) => {
                    Self::show_list_context_menu(window, hwnd_target, pane_index, origin);
                }
                Some(ContextMenuSite::TabBar { pane_index, origin }) => {
                    Self::show_tab_context_menu(window, hwnd_target, pane_index, origin);
                }
                None => Self::show_tree_context_menu(window, hwnd_target, origin),
            }
            LRESULT(0)
        }
    }

    /// 右クリックされた場所を決め、一覧の上なら**そのペインをアクティブにする**。
    ///
    /// 活性化と `PanelHost::url_changed` はメニューを開く前に済ませる副作用で、`WindowState` を
    /// 触るのはここまで（#1725）。一覧のどのペインでもなければ `None`——呼び出し側がツリー側の
    /// 判定へ回す。
    ///
    /// # Safety
    ///
    /// Win32 のウィンドウ階層を辿るため unsafe。UI スレッドから呼ぶこと。
    unsafe fn prepare_context_menu(
        state: &mut WindowState,
        window: HWND,
        hwnd_target: HWND,
        origin: ContextMenuOrigin,
    ) -> Option<ContextMenuSite> {
        unsafe {
            // タブバーは一覧の親でも子でもない別の子ウィンドウなので、**先に**引き当てる
            // （#1734）。ここを一覧の探索より後ろに置くと、遡り探索が親（メインウィンドウ）
            // まで行って空振りしたあと、ツリー側の判定へ落ちて何も出ない。
            //
            // タブバーは `DefWindowProc` の既定処理で `WM_RBUTTONUP` → `WM_CONTEXTMENU` を
            // 生み、それを親へ転送する（バー自身は `WM_CONTEXTMENU` を扱わない）。バーは
            // メインウィンドウの直接の子（`main_window_initializer`）なので、ここに
            // `hwnd_target` = バーで届く。
            //
            // **ペインのアクティブ化はしない。** 一覧側（下）がしているのは、あちらの
            // メニューの項目がアクティブペインを見て動くため。タブのメニューは対象を
            // 明示で運ぶので、開くだけで見えている状態を動かす理由が無い。
            if let Some(pane_index) = state.ui.pane_manager.panes.iter().position(|pane| {
                pane.tab_control
                    .as_ref()
                    .is_some_and(|tc| tc.get_handle() == hwnd_target)
            }) {
                return Some(ContextMenuSite::TabBar { pane_index, origin });
            }

            // リストビューのペインを特定 (親を遡って検索)
            let mut active_pane_idx = None;
            let mut current_hwnd = hwnd_target;
            while !current_hwnd.0.is_null() {
                for (i, pane) in state.ui.pane_manager.panes.iter().enumerate() {
                    if let Some(lv) = &pane.active_tab().list_view
                        && lv.get_handle() == current_hwnd
                    {
                        active_pane_idx = Some(i);
                        break;
                    }
                }
                if active_pane_idx.is_some() {
                    break;
                }
                current_hwnd = windows::Win32::UI::WindowsAndMessaging::GetParent(current_hwnd)
                    .unwrap_or(HWND(std::ptr::null_mut()));
            }

            let idx = active_pane_idx?;
            state.ui.pane_manager.set_active_pane_index(idx);
            // ペイン切替もアクティブ URL の変更。全 Panel（アドレスバー/ツリー）へ通知する。
            PanelHost::url_changed(state, window);

            // #836: 列ヘッダー上の右クリックは「表示する列」メニューを出し、通常のファイル一覧
            // コンテキストメニューへは進めない。詳細（List）モードのヘッダー帯のみで反応する。
            //
            // 判定にかけるのは **`WM_CONTEXTMENU` が運んだ点**で、実カーソルではない（#1753）。
            // キーボード由来はそもそも帯の判定を行わない（[`context_menu_on_header`]）。
            let on_header = context_menu_on_header(origin, &|x, y| {
                state.ui.pane_manager.panes[idx]
                    .active_tab()
                    .list_view
                    .as_ref()
                    .is_some_and(|lv| lv.point_in_header(x, y))
            });
            Some(if on_header {
                ContextMenuSite::Header {
                    pane_index: idx,
                    point: origin.popup_point(),
                }
            } else {
                ContextMenuSite::List {
                    pane_index: idx,
                    origin,
                }
            })
        }
    }

    /// 一覧の右クリックメニューを開き、選ばれた項目を実行する。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    unsafe fn show_list_context_menu(
        window: HWND,
        hwnd_target: HWND,
        idx: usize,
        origin: ContextMenuOrigin,
    ) {
        unsafe {
            popup_host::with_state(
                window,
                |state| Self::build_list_context_menu(state, window, hwnd_target, idx, origin),
                |state,
                 cmd,
                 ListMenuData {
                     entries: user_entries,
                     mount,
                 }| {
                    // シェル項目（#797）は `IContextMenu::InvokeCommand` で実行する。装着は
                    // ここで解き、**実行は借用を閉じてから**——`InvokeCommand` はダイアログを
                    // 出しうる＝また `wnd_proc` へ再入する（#1725）。
                    let is_shell = cmd != 0 && ShellContextMenu::contains(cmd as u32);
                    let shell = is_shell
                        .then(|| state.ui.active_shell_menu.take())
                        .flatten();
                    // メニューを閉じたのでシェルメニューを解放する（メッセージ転送先の掃除）。
                    state.ui.active_shell_menu = None;

                    // ユーザー定義外部コマンド（#1440）は**メニューを組んだときの設定**から
                    // 起動対象を決める。`WM_COMMAND` へ回すと受信側が config を読み直し、
                    // 開いている隙に設定が並べ替わっていれば別の登録が起動する
                    // （PR #1733 レビュー P2）。帯の id である以上その先に他の解釈は無いので、
                    // 引き当てられなくても `WM_COMMAND` へは流さない。**ここで実行してよい**
                    // のは `CreateProcessW` が `wnd_proc` へ再入しないため（シェル項目・
                    // `WM_COMMAND` との違い）。
                    let is_user_command = !is_shell && menu::user_cmd_index(cmd).is_some();
                    if is_user_command && let Some(entry) = user_entries.entry_for_command_id(cmd) {
                        UserCommandController::run_entry(
                            state,
                            entry,
                            MacroTarget::ActivePane,
                            window,
                        );
                    }

                    // マウント先の文字（#1414）。帯の id は `WM_COMMAND` へ流さない（受信側は
                    // フォルダーを知らない）。引き当てられなくても流さない。
                    let mount_letter = menu::mount_letter_of_cmd(cmd);

                    move || {
                        match shell {
                        Some(scm) => scm.invoke(cmd as u32, window),
                        // シェルの id は自前のディスパッチ表に無い。装着が外れていた場合は
                        // **何もしない**（`WM_COMMAND` へ回すと無関係のコマンドに化ける）。
                        // ユーザーコマンドは上で実行済み。
                        None if is_shell || is_user_command => {}
                        None if mount_letter.is_some() => {
                            if let Some((folder, letters)) = mount
                                && let Some(letter) =
                                    crate::presentation::windows::window_state::drive_mount_controller::chosen_mount_letter(cmd, &letters)
                            {
                                crate::presentation::windows::main_window::app_message::post_app_message(
                                    window,
                                    crate::presentation::windows::main_window::app_message::AppMessage::MountFolderRequested { folder, letter },
                                );
                            }
                        }
                        // 独自項目: 従来どおり `WM_COMMAND` へ回す。
                        None => popup_host::forward_as_command(window, cmd),
                    }
                    }
                },
            );
        }
    }

    /// 一覧の右クリックメニューを組む。`WindowState` を触るのはここまでで、表示と実行は
    /// [`popup_host::with_state`] が借用の外で行う（#1725）。
    ///
    /// # Safety
    ///
    /// Win32 のメニュー API と生ポインタを扱うため unsafe。UI スレッドから呼ぶこと。
    unsafe fn build_list_context_menu(
        state: &mut WindowState,
        window: HWND,
        hwnd_target: HWND,
        idx: usize,
        origin: ContextMenuOrigin,
    ) -> Option<PopupRequest<ListMenuData>> {
        unsafe {
            // メニューを開くスクリーン座標。**対象の行を決めるヒットテストとは別物**（#1753）
            // ——キーボード由来は押した場所が無いので、位置だけカーソルへ落とす。
            let point = origin.popup_point();

            // 項目向けメニューか、フォルダー向け（新規作成・貼り付け）メニューか。
            //
            // マウス由来の判定は**押した点の下に行があるか**（#884）。フォーカス行の有無では
            // 代用できない: 一覧には列挙直後から必ずフォーカス行があり、余白を右クリックしても
            // それは動かないため、常に項目向けメニューになって「新規作成」へ辿り着けなかった
            // （実機で確認）。Explorer と同じく、余白の右クリックはフォルダー向けメニューを出す。
            // 行の上での右クリックは `WM_RBUTTONDOWN` / `WM_RBUTTONUP` が既にその行を単独選択
            // している。
            //
            // **キーボード由来（`Shift+F10`）だけはフォーカス行**（#1753）。押した場所が無い
            // ので、代わりに実カーソルを引くと「打鍵したときにマウスがどこにあったか」でメニュー
            // が決まる。フォーカス行を対象にするのは実行側とも揃う——選択が空なら
            // `Pane::get_selected_file_items` がフォーカス行 1 件へフォールバックする（#1274）。
            // フォーカス行が無ければ `None`＝フォルダー向けメニュー。
            let target = state.ui.pane_manager.panes[idx]
                .active_tab()
                .list_view
                .as_ref()
                .and_then(|lv| {
                    context_menu_target(origin, &|x, y| lv.index_at_point(x, y), &|| {
                        lv.get_focused_item_index()
                            .and_then(|i| usize::try_from(i).ok())
                    })
                });

            let mut has_selection = false;
            let mut selected_is_dir = false;
            // 押した行がフォルダーのときの OS パス（マウント対象, #1414）。
            let mut selected_dir_path: Option<std::path::PathBuf> = None;
            let mut selected_is_registered = false;
            let mut selected_is_pinned = false;
            // 押した行の表示名（#1358）。`patterns` を書いたユーザーコマンドの掲載を絞るのに
            // 使う。`..` は対象にしない——マクロの対象から落とすのと同じ理由で、`..` に
            // 合わせて登録を出し分けても意味が無い。
            let mut target_name: Option<String> = None;
            if let Some(index) = target {
                has_selection = true;
                if let Some(lv) = &state.ui.pane_manager.panes[idx].active_tab().list_view
                    && let Some(item) = lv.item_at(index)
                {
                    if item.file_type == crate::domain::FileType::Directory {
                        selected_is_dir = true;
                        selected_dir_path = Some(item.path.clone());
                    }
                    if item.file_type != crate::domain::FileType::ParentDir {
                        target_name = Some(item.name.clone());
                    }
                }
            }
            // フォーカス項目の正規 URL（pinned:// 一覧・GD/Box 一覧の ID 対応, #657 レビュー）。
            // トグルハンドラー（pin.rs / folder_registration.rs）と同一の導出で、
            // メニューラベルと実際の動作を一致させる。
            if selected_is_dir
                && let Some(item_path) = NavigationController::focused_dir_canonical_url(state, idx)
            {
                selected_is_registered = state
                    .services
                    .registered_folder_manager
                    .get()
                    .iter()
                    .any(|f| f.path == item_path);
                selected_is_pinned = state
                    .services
                    .cloud_fs
                    .pinned_folder_manager()
                    .is_some_and(|m| m.contains(&item_path));
            }

            // ごみ箱内かどうかを確認
            let is_in_recycle_bin = state.ui.pane_manager.panes[idx]
                .get_current_path()
                .is_recycle_bin();
            // 書庫の中を開いているか（#1364）。真なら選択項目を取り出す「展開...」を載せる。
            // メニューバーに展開が無く `U` も一覧限定なので、書庫の中では**ここが主な入口**
            // になる。書庫の外では出さない——そちらの展開は「書庫ファイルを選ぶ」操作で、
            // 選択が書庫でなければ何も起きないためである。
            let is_in_archive = state.ui.pane_manager.panes[idx]
                .get_current_path()
                .is_in_archive();

            // ポップアップメニューを作成
            use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
            use crate::presentation::components::popup_menu::MenuPopupStyle;
            use crate::presentation::glyph_icon::glyph;
            // アイコン（#678）はテーマ追従色（text_primary）・DPI スケール 16px で描く。
            // ハイコントラストでは `None`（アイコンなし, #1110）。メニューは開くたびに
            // 組み直すので、テーマ切替は次に開いた時点で自然に反映される。
            let icon_style = MenuIconStyle::from_tokens(
                state.ui.theme_state.theme.colors(),
                state.ui.theme_state.theme.scale(16),
            );
            // 「ドライブ文字としてマウント」の対象と空き文字（#1414）。並べたときだけ `Some`。
            let mut mount_target: Option<(std::path::PathBuf, Vec<char>)> = None;
            {
                let builder = MenuBuilder::new_popup().ok()?;
                // Windows 11 スタイルの自前ポップアップ（#853）で出す。サブメニューは
                // 親のスタイルを引き継ぐので、ここだけに与えればよい。
                let builder = builder
                    .with_icon_style(icon_style)
                    .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));
                let mut builder = if has_selection {
                    // 選択あり: ファイル操作メニュー
                    let builder = builder.add_icon_item(
                        menu::IDM_FILE_OPEN,
                        &crate::fl!("menu-file-open"),
                        glyph::OPEN,
                    );
                    // 「新しいタブで開く」（#1418）と「もう一方のペインで開く」（#1496）は
                    // 「開く」の直後に並べる。**同じ行を別の場所で開く 2 項目**なので、掲載も
                    // 対象の解決も 1 つの判定から引く（`focused_new_tab_target`。コマンド・
                    // 中クリックとも同じ 1 か所）。フォルダー以外・合成リスティングでは
                    // **項目ごと出さない**——このメニューは `apply_menu_enable`
                    // （`WM_INITMENUPOPUP` 経由）を通らないため、淡色化ではなく非掲載で揃える
                    // （ターミナル・ショートカット作成と同じ扱い）。
                    //
                    // ペインが 1 枚でも出す。開き先はコマンド側が作る（#1496）ので、
                    // 「押しても何も起きない」項目にはならない。
                    let can_open_folder_elsewhere =
                            crate::presentation::windows::listview_notify_handler::
                                focused_new_tab_target(state, idx)
                                .is_some();
                    let builder = if can_open_folder_elsewhere {
                        builder
                            .add_icon_item(
                                menu::IDM_TAB_OPEN_IN_NEW_TAB,
                                &crate::fl!("menu-open-in-new-tab"),
                                glyph::FOLDER,
                            )
                            .add_icon_item(
                                menu::IDM_PANE_OPEN_IN_OTHER,
                                &crate::fl!("menu-open-in-other-pane"),
                                glyph::DUAL_PANE,
                            )
                    } else {
                        builder
                    };
                    let builder = builder.add_separator();
                    // このメニューの可否判定はすべてこの 1 つの文脈から引く（選択なし側と同じ
                    // 理由）。取り直すとクリップボードの形式問い合わせが項目ごとに走るうえ、
                    // その間に中身が変われば同じメニュー内で判定がずれる。
                    let write_ctx = StatusUiController::command_context(state);
                    let builder = if is_in_recycle_bin {
                        builder
                            .add_icon_item(
                                menu::IDM_EDIT_RESTORE,
                                &crate::fl!("menu-edit-restore"),
                                glyph::RESTORE,
                            )
                            .add_separator()
                    } else {
                        let builder = builder.add_icon_item(
                            menu::IDM_EDIT_COPY,
                            &crate::fl!("menu-edit-copy"),
                            glyph::COPY,
                        );
                        // 移動は削除・名前の変更（下）と同じくレジストリの可否で淡色にする（#2440）。
                        // 項目の id は `IDM_EDIT_CUT`（`IDM_EDIT_MOVE` と同じ処理へ配送）だが、
                        // 可否の登録は `IDM_EDIT_MOVE` にしかないのでそちらで引く。常に有効で出すと、
                        // 読み取り専用の場所や `sync://` 一覧で押せるのに断られる。
                        let move_label = crate::fl!("menu-edit-move");
                        let builder = if crate::presentation::command_registry::enabled(
                            menu::IDM_EDIT_MOVE,
                            &write_ctx,
                        ) {
                            builder.add_icon_item(menu::IDM_EDIT_CUT, &move_label, glyph::MOVE)
                        } else {
                            builder.add_disabled_item(menu::IDM_EDIT_CUT, &move_label)
                        };
                        let builder = builder
                            // クリップボード（OS）へのコピー/切り取り（#872）。ペイン間転送の
                            // 上記 2 項目とは別動作で、Explorer など他アプリへ渡す。
                            .add_icon_item(
                                menu::IDM_CLIPBOARD_COPY,
                                &crate::fl!("menu-clipboard-copy"),
                                glyph::COPY,
                            );
                        // 切り取りも移動と同じくレジストリの可否で淡色にする（#2449）。`sync://`
                        // 一覧の行（同期ルート）は門番が断るので、常に有効で出すと押せるのに断られる。
                        let cut_label = crate::fl!("menu-clipboard-cut");
                        let builder = if crate::presentation::command_registry::enabled(
                            menu::IDM_CLIPBOARD_CUT,
                            &write_ctx,
                        ) {
                            builder.add_icon_item(menu::IDM_CLIPBOARD_CUT, &cut_label, glyph::CUT)
                        } else {
                            builder.add_disabled_item(menu::IDM_CLIPBOARD_CUT, &cut_label)
                        };
                        // 選択フォルダーへの直接貼り付け（#1501）。クリップボードにファイルが
                        // 載っていて、対象がちょうど 1 件のフォルダーのときだけ**項目ごと出す**
                        // （淡色ではなく非掲載。ターミナル・ショートカット作成と同じ扱いで、
                        // このメニューは `apply_menu_enable` を通らない）。判定はメニューバー・
                        // パレットと同じレジストリから引き、条件をここへ書き写さない。
                        let builder = if crate::presentation::command_registry::enabled(
                            menu::IDM_PASTE_INTO_FOLDER,
                            &write_ctx,
                        ) {
                            builder.add_icon_item(
                                menu::IDM_PASTE_INTO_FOLDER,
                                &crate::fl!("menu-paste-into-folder"),
                                glyph::PASTE,
                            )
                        } else {
                            builder
                        };
                        // フォルダーの中身を引き上げ（#1439）。押した行がフォルダーで、レジストリの
                        // 可否（カレントが書き込み可能・一覧の対象あり）が立つときだけ項目ごと出す
                        // （#1501 と同じ非掲載方式）。
                        let builder = if selected_is_dir
                            && crate::presentation::command_registry::enabled(
                                menu::IDM_EDIT_LIFT_CONTENTS,
                                &write_ctx,
                            ) {
                            builder.add_icon_item(
                                menu::IDM_EDIT_LIFT_CONTENTS,
                                &crate::fl!("menu-lift-contents"),
                                glyph::MOVE,
                            )
                        } else {
                            builder
                        };
                        // パス文字列のコピー（#863）。3 種あるのでサブメニューにまとめ、
                        // コンテキストメニューの縦を伸ばさない。HMENU の確保に失敗したら
                        // 黙って省く（他の項目は通常どおり使える）。
                        let builder = match copy_path_submenu(icon_style) {
                            Some(submenu) => {
                                builder.add_submenu(submenu, &crate::fl!("menu-copy-path-submenu"))
                            }
                            None => builder,
                        };
                        // ショートカット（`.lnk`）作成（#882）。ローカルのカレント以外では
                        // 作れないため、その場合は項目ごと出さない（グレー表示の代わり。
                        // このメニューは `WM_INITMENUPOPUP` によるレジストリ連動の外にある）。
                        // 判定はコマンドの有効条件と同じ 1 か所を共有する。
                        let builder = if FileOperationController::local_physical_dest_ok(state, idx)
                        {
                            builder.add_icon_item(
                                menu::IDM_FILE_CREATE_SHORTCUT,
                                &crate::fl!("menu-create-shortcut"),
                                glyph::LINK,
                            )
                        } else {
                            builder
                        };
                        // リンク（シンボリックリンク / ハードリンク / ジャンクション）作成
                        // （#1342）。出所がローカルの実体でなければ作れないので、その場合は
                        // 項目ごと出さない。宛先（反対ペイン）の可否は入力を受けてから見る。
                        // 判定は `V`（登録ビューアー）と同じ「一覧の項目が OS のパスを持つか」。
                        let builder =
                            if FileOperationController::local_physical_source_ok(state, idx) {
                                builder.add_icon_item(
                                    menu::IDM_FILE_CREATE_LINK,
                                    &crate::fl!("menu-create-link"),
                                    glyph::LINK,
                                )
                            } else {
                                builder
                            };
                        // 選択項目を書庫から取り出す（#1364）。コマンド自体は書庫の外でも
                        // 有効だが、**掲載は書庫の中だけ**にする（判定は 1 つ上の
                        // `is_in_archive`）。
                        let builder = if is_in_archive {
                            builder.add_icon_item(
                                menu::IDM_FILE_EXTRACT,
                                &crate::fl!("menu-file-extract"),
                                glyph::EXTRACT,
                            )
                        } else {
                            builder
                        };
                        builder.add_separator()
                    };
                    // 削除・名前の変更（#1328）。アーカイブ等の読み取り専用 FS では実行できない
                    // ので淡色にする。このメニューは `apply_menu_enable`（`WM_INITMENUPOPUP`
                    // 経由）を通らないため、貼り付け（#873）と同じくレジストリの判定を自前で
                    // 引いて出し分ける（条件をここに書き写さない）。
                    //
                    // **ごみ箱では「完全に削除」を出す**（#1600）。ごみ箱の項目に対する削除は
                    // どちらのコマンドでも恒久削除になるので、「削除」と出すと戻せる操作に
                    // 見えてしまう。名前の変更はごみ箱項目に `rename` verb が無いため淡色のまま。
                    let (delete_id, delete_label) = if is_in_recycle_bin {
                        (
                            menu::IDM_EDIT_DELETE_PERMANENT,
                            crate::fl!("menu-edit-delete-permanent"),
                        )
                    } else {
                        (menu::IDM_EDIT_DELETE, crate::fl!("menu-edit-delete"))
                    };
                    let builder = [
                        (delete_id, delete_label, glyph::DELETE),
                        (
                            menu::IDM_EDIT_RENAME,
                            crate::fl!("menu-edit-rename"),
                            glyph::RENAME,
                        ),
                    ]
                    .into_iter()
                    .fold(builder, |builder, (id, label, glyph)| {
                        if crate::presentation::command_registry::enabled(id, &write_ctx) {
                            builder.add_icon_item(id, &label, glyph)
                        } else {
                            builder.add_disabled_item(id, &label)
                        }
                    });
                    let builder = builder.add_separator().add_icon_item(
                        menu::IDM_FILE_PROPERTIES,
                        &crate::fl!("menu-file-properties"),
                        glyph::PROPERTIES,
                    );
                    // ブロックの解除（#1373）。`Zone.Identifier` は NTFS の ADS なので、
                    // 一覧の項目が OS のパスを持つときだけ出す。ごみ箱の項目は元の場所へ
                    // 戻る前提のもので出さない。
                    let builder = if FileOperationController::local_physical_source_ok(state, idx)
                        && !is_in_recycle_bin
                    {
                        builder.add_item(menu::IDM_FILE_UNBLOCK, &crate::fl!("menu-file-unblock"))
                    } else {
                        builder
                    };
                    // タグ（#1317）。ごみ箱の中の項目は元の場所へ戻る前提のもので、
                    // 今のパスに付けても復元後には残らないため出さない。設定オフ・
                    // ハイコントラストでも出さない（付けても見えないため）。
                    let builder = if !is_in_recycle_bin && state.ui.tags.is_active() {
                        match tags_submenu(state, icon_style) {
                            Some(submenu) => builder
                                .add_separator()
                                .add_submenu(submenu, &crate::fl!("menu-tags-submenu")),
                            None => builder,
                        }
                    } else {
                        builder
                    };
                    if selected_is_dir && !is_in_recycle_bin {
                        let reg_label = if selected_is_registered {
                            crate::fl!("menu-unregister-folder")
                        } else {
                            crate::fl!("menu-register-folder")
                        };
                        let pin_label = if selected_is_pinned {
                            crate::fl!("menu-pin-remove")
                        } else {
                            crate::fl!("menu-pin-add")
                        };
                        let builder = builder
                            .add_separator()
                            .add_icon_item(
                                menu::IDM_TOGGLE_REGISTERED_FOLDER_ITEM,
                                &reg_label,
                                glyph::FAVORITE_FOLDER,
                            )
                            .add_icon_item(menu::IDM_TOGGLE_PINNED_ITEM, &pin_label, glyph::PIN);
                        // ドライブ文字としてマウント（#1414）。ローカルの実体のフォルダー
                        // （検索結果を含む）だけ。対象は**この行**。空きはここで 1 度だけ取る。
                        match selected_dir_path.as_ref().filter(|_| {
                            FileOperationController::local_physical_source_ok(state, idx)
                        }) {
                            Some(folder) => {
                                let letters =
                                    crate::infrastructure::dos_device::free_drive_letters();
                                match DriveMountController::letter_submenu(icon_style, &letters) {
                                    Some(submenu) => {
                                        mount_target = Some((folder.clone(), letters));
                                        builder.add_submenu(
                                            submenu,
                                            &crate::fl!("menu-mount-as-drive-submenu"),
                                        )
                                    }
                                    None => builder,
                                }
                            }
                            None => builder,
                        }
                    } else {
                        builder
                    }
                } else {
                    // 選択なし: 新規作成・更新メニュー
                    //
                    // 「新規作成」はサブメニュー（#884）。フォルダー / 空ファイルに加えて、
                    // ローカルならシェルのテンプレート（`ShellNew`）を並べる（`HMENU` 確保に
                    // 失敗したらフラットな従来項目へ戻す）。
                    let local_ok = FileOperationController::local_physical_dest_ok(state, idx);
                    // このメニューの可否判定はすべてこの 1 つの文脈から引く。取り直すと
                    // クリップボードの形式問い合わせが項目ごとに走るうえ、その間に中身が
                    // 変われば同じメニュー内で判定がずれる。
                    let ctx = StatusUiController::command_context(state);
                    // 読み取り専用（アーカイブ等）では作れないので淡色にする（#1328）。判定は
                    // メニューバー・コマンドバーと同じレジストリから引く。
                    let can_create =
                        crate::presentation::command_registry::enabled(menu::IDM_DIR_NEW, &ctx);
                    let new_label = crate::fl!("menu-dir-new");
                    let builder = match new_item_submenu(icon_style, local_ok, can_create) {
                        Some(submenu) => {
                            builder.add_submenu(submenu, &crate::fl!("menu-new-submenu"))
                        }
                        None if can_create => {
                            builder.add_icon_item(menu::IDM_DIR_NEW, &new_label, glyph::NEW_FOLDER)
                        }
                        None => builder.add_disabled_item(menu::IDM_DIR_NEW, &new_label),
                    };
                    let builder = builder.add_separator().add_icon_item(
                        menu::IDM_VIEW_REFRESH,
                        &crate::fl!("menu-view-refresh-context"),
                        glyph::REFRESH,
                    );
                    // 現在フォルダーの表示設定をサブツリー全体へ適用（#485）。実ディレクトリ
                    // ツリー以外（検索結果・セクション疑似ルート pinned/drives/cloud・ごみ箱・PC 等、#2298）では
                    // 走査が破綻するため出さない（#485 レビュー P1。トリガー側にもガードあり）。
                    let applicable = crate::presentation::utils::supports_apply_view_props(
                        state.ui.pane_manager.panes[idx].get_current_path(),
                    );
                    let builder = if applicable {
                        builder.add_item(
                            menu::IDM_VIEW_APPLY_VIEWPROPS,
                            &crate::fl!("menu-view-apply-viewprops"),
                        )
                    } else {
                        builder
                    };
                    // クリップボードからの貼り付け（#873）。このコンテキストメニューは
                    // `apply_menu_enable`（WM_INITMENUPOPUP 経由）を通らないため、Explorer と
                    // 同じく「常に出して不可なら淡色」を自前で出し分ける。可否はメニューバー・
                    // コマンドバーと同じレジストリの判定を引き、条件がずれないようにする
                    // （`command_context` はアクティブペイン基準。上で `idx` をアクティブ化済み）。
                    let paste_label = crate::fl!("menu-clipboard-paste");
                    let can_paste = crate::presentation::command_registry::enabled(
                        menu::IDM_CLIPBOARD_PASTE,
                        &ctx,
                    );
                    let builder = builder.add_separator();
                    let builder = if can_paste {
                        builder.add_icon_item(menu::IDM_CLIPBOARD_PASTE, &paste_label, glyph::PASTE)
                    } else {
                        builder.add_disabled_item(menu::IDM_CLIPBOARD_PASTE, &paste_label)
                    };
                    // クリップボード履歴から貼り付け（#1433）。同じく可否はレジストリの判定を引く。
                    let history_label = crate::fl!("menu-clipboard-paste-history");
                    let builder = if crate::presentation::command_registry::enabled(
                        menu::IDM_CLIPBOARD_PASTE_HISTORY,
                        &ctx,
                    ) {
                        builder.add_icon_item(
                            menu::IDM_CLIPBOARD_PASTE_HISTORY,
                            &history_label,
                            glyph::PASTE,
                        )
                    } else {
                        builder.add_disabled_item(menu::IDM_CLIPBOARD_PASTE_HISTORY, &history_label)
                    };
                    // ターミナルをここで開く（#877）。Explorer の余白右クリックと同じ位置づけ。
                    // 開けるのはローカルのカレントだけなので、それ以外では項目ごと出さない
                    // （ショートカット作成と同じ扱い。判定も同じ 1 か所を共有する）。
                    // 「エクスプローラーで開く」（#1360）も同じ帯に並べる。管理者ターミナルは
                    // ここには載せない——Explorer の余白メニューにも無く、UAC を伴う操作を
                    // 右クリック直下の常設項目にすると誤操作が重い（ツールメニューと
                    // コマンドパレットから起動する）。
                    let builder = if local_ok {
                        let builder = builder
                            .add_separator()
                            .add_icon_item(
                                menu::IDM_TOOLS_OPEN_TERMINAL,
                                &crate::fl!("menu-open-terminal"),
                                glyph::TERMINAL,
                            )
                            .add_icon_item(
                                menu::IDM_TOOLS_OPEN_IN_EXPLORER,
                                &crate::fl!("menu-open-in-explorer"),
                                glyph::FOLDER,
                            );
                        // ドライブ文字としてマウント（#1414）。対象はカレントフォルダー
                        // （`DriveMountController::mount_current_folder` と同じ境界パス）。
                        let letters = crate::infrastructure::dos_device::free_drive_letters();
                        match DriveMountController::letter_submenu(icon_style, &letters) {
                            Some(submenu) => {
                                mount_target = Some((
                                    state.ui.pane_manager.panes[idx]
                                        .get_current_path()
                                        .fs_boundary_path(),
                                    letters,
                                ));
                                builder.add_submenu(
                                    submenu,
                                    &crate::fl!("menu-mount-as-drive-submenu"),
                                )
                            }
                            None => builder,
                        }
                    } else {
                        builder
                    };
                    // ごみ箱の余白（#1326）。Explorer と同じく、選択していなくても
                    // 「すべて元に戻す」「ごみ箱を空にする」へ届くようにする。ごみ箱では
                    // 上の新規作成・貼り付け・ターミナルがどれも使えないため、ここが余白
                    // メニューの実質的な中身になる。
                    let builder = if is_in_recycle_bin {
                        builder
                            .add_separator()
                            .add_icon_item(
                                menu::IDM_EDIT_RESTORE_ALL,
                                &crate::fl!("menu-edit-restore-all"),
                                glyph::RESTORE,
                            )
                            .add_icon_item(
                                menu::IDM_EDIT_EMPTY_RECYCLE_BIN,
                                &crate::fl!("menu-edit-empty-recycle-bin"),
                                glyph::DELETE,
                            )
                    } else {
                        builder
                    };
                    builder
                        .add_separator()
                        .add_disabled_item(0, &crate::fl!("menu-file-properties"))
                };

                // ユーザー定義外部コマンドの掲載（#1440）。`[[user_commands]]` の
                // `context_menus` に書いたスコープのメニューへ、登録を末尾へフラットに
                // 並べる（サブメニューへ畳むと `Shift+X` のランチャーと手数が変わらず、
                // 右クリックへ出す意味が薄れる）。
                //
                // **項目向け / フォルダー向けの分岐を抜けた合流点に置く。** 掲載条件は
                // 「どちらのメニューか」だけなので、上の 2 つの枝へ書くと同じ判断が 2 か所へ
                // 割れる（#1718 と同型の取りこぼしを作らない）。
                //
                // 出せるかどうか（非ローカル・マクロの値欠け）は**ここでは見ない**。他の項目
                // （ターミナル・ショートカット作成）を非掲載で揃えているのは「その場所では
                // 構造的に成り立たない」ものだが、こちらは利用者が明示的にこのメニューへ
                // 出すと書いた登録である。黙って消すと「設定したのに出ない」になるので、
                // 出したうえで実行時に既存のトーストが理由を言う（判定は `run_action` の
                // 1 か所のまま）。
                let scope = if has_selection {
                    crate::domain::user_command::ContextMenuScope::Item
                } else {
                    crate::domain::user_command::ContextMenuScope::Background
                };
                // 設定はキャッシュを持たない（`config.toml` の読み込みと TOML 解析が走る）。
                // 右クリック 1 回につき 1 度だけ読み、**並べた登録そのものを選択の確定まで
                // 持ち回る**（PR #1733 レビュー P2 / PR #1923 レビュー P3）。運び先は
                // `PopupRequest` の `data`——`WindowState` を借りていない値だけが載る枠で、
                // まさにここで要るもの。読み直すと、メニューを開いたまま外部エディターで登録を
                // 並べ替えて保存したときに、見てクリックした名前とは別の登録が起動する
                // （帯 id は並びの位置を写しただけなので、範囲に収まっている限り範囲検査でも
                // 防げない）。運ぶのが `MenuEntries` なので、その取り違えは型で起きない。
                //
                // **`patterns`（#1358）と `when`（#1736）だけは掲載時に見る。** 上の
                // 「掲載時には見ない」は「その場所では実行できない」という**環境側の**事情の
                // 話で、こちらは利用者が「この名前・この条件のときだけ出す」と明示的に書いた
                // ものである。余白（対象なし）では `patterns` / `when` を書いた登録は出ない。
                let user_command_config = UserCommandController::config(state);
                let get_selected =
                    || state.ui.pane_manager.panes[idx].get_selected_file_items_with_metadata();
                let menu_target = if has_selection {
                    MenuTarget::selection(target_name.clone(), &get_selected)
                } else {
                    MenuTarget::none()
                };
                let user_entries = UserCommandController::context_menu_entries(
                    &user_command_config,
                    scope,
                    &menu_target,
                );
                if !user_entries.is_empty() {
                    builder = builder.add_separator();
                    for (id, name) in &user_entries.items() {
                        builder = builder.add_item(*id, name);
                    }
                }

                // 画像ファイルそのものの回転（#2016）。回せる画像を選んでいて、回せる場所（ローカルの
                // 実フォルダー）のときだけ出す——このメニューは `apply_menu_enable` を通らないため、
                // 淡色化ではなく非掲載で揃える（書庫のエンコーディングと同じ扱い）。判定はコマンド
                // 本体と同じ `ImageRotateController::targets` の 1 か所を共有する。
                if has_selection
                    && crate::presentation::windows::window_state::ImageRotateController::targets(
                        state, idx,
                    )
                    .is_ok()
                {
                    builder = builder
                        .add_separator()
                        .add_item(
                            menu::IDM_TOOLS_ROTATE_IMAGE_LEFT,
                            &crate::fl!("menu-rotate-image-left"),
                        )
                        .add_item(
                            menu::IDM_TOOLS_ROTATE_IMAGE_RIGHT,
                            &crate::fl!("menu-rotate-image-right"),
                        );
                }

                // 書庫のファイル名エンコーディング指定（#1502）。Issue が挙げる導線がここ
                // （書庫の中で右クリック）で、書庫を選んだ状態の右クリックからも同じ項目へ
                // 届く。対象が決まらない場所（普通のフォルダーで選択なし・クラウド等）や
                // コードページを使わない形式では**項目ごと出さない**——このメニューは
                // `apply_menu_enable`（`WM_INITMENUPOPUP` 経由）を通らないため、淡色化ではなく
                // 非掲載で揃える（ターミナル・ショートカット作成と同じ扱い）。判定は
                // コマンド本体と同じ 1 か所を共有する。
                // 書庫のパスワード（#2177）。エンコーディングと同じ判断（このメニューは
                // `apply_menu_enable` を通らないため、非掲載で揃える）を同じ帯へ並べる。両方の
                // 判定を先に取り、どちらかが真なら区切りを 1 回だけ足してから項目を並べる。
                let show_archive_encoding =
                    ArchiveEncodingController::resolve_target(state).is_ok();
                let show_archive_password =
                    ArchivePasswordController::resolve_target(state).is_ok();
                if show_archive_encoding || show_archive_password {
                    builder = builder.add_separator();
                    if show_archive_encoding {
                        builder = builder.add_item(
                            menu::IDM_ARCHIVE_ENCODING,
                            &crate::fl!("menu-archive-encoding"),
                        );
                    }
                    if show_archive_password {
                        builder = builder.add_item(
                            menu::IDM_ARCHIVE_PASSWORD,
                            &crate::fl!("menu-archive-password"),
                        );
                    }
                }

                // ローカル/SMB 選択なら、シェルのコンテキストメニュー（プログラムから開く／送る／
                // シェル拡張）を「その他」サブメニューへ合成する (#797)。クラウド／アーカイブ／疑似 FS
                // では `drag_source_local_paths` が `None` を返すため、独自メニューのみのまま。
                //
                // ただし pinned:// 一覧は例外扱い: `drag_source_local_paths` は各ピンの実体絶対パスを
                // 通すが、ピンは別々の親フォルダーにあり得る。本シェルメニューは単一親前提のため、
                // 疑似 FS たる pinned:// 一覧は従来メニューのまま（Issue の「疑似 FS は据え置き」に合わせる）。
                // sync:// 一覧（#2440）も除外する: 行は同期クライアントのルートで、シェルメニューの
                // 削除・切り取り・改名の verb は移動・削除の門番を迂回して同期ルートを動かせる。
                let rows_are_protected_listing = {
                    let current = state.ui.pane_manager.panes[idx].get_current_path();
                    crate::presentation::utils::is_pinned_root(current)
                        || crate::presentation::utils::is_synced_root(current)
                };
                if has_selection
                        && !rows_are_protected_listing
                        && let Some(paths) = FileOperationController::drag_source_local_paths(state)
                        // シェルが `HMENU` へ直接埋める中身は項目モデルを持たないため、
                        // このサブメニューだけは標準メニューで開く（#853 / #797）。
                        && let Ok(sub) = MenuBuilder::new_popup().map(MenuBuilder::mark_os_populated)
                {
                    if let Some(scm) = ShellContextMenu::query(&paths, sub.h_menu, 0) {
                        builder = builder
                            .add_separator()
                            .add_submenu(sub, &crate::fl!("menu-shell-more"));
                        state.ui.active_shell_menu = Some(scm);
                    } else {
                        let _ = DestroyMenu(sub.build());
                    }
                }

                // シェルメニュー装着時は、メニューメッセージ（`WM_INITMENUPOPUP` 等）転送のために
                // オーナーをメインウィンドウにする。未装着時は従来どおりリストビューをオーナーにする。
                let owner = if state.ui.active_shell_menu.is_some() {
                    window
                } else {
                    hwnd_target
                };

                // 起動対象を決めるための**並べた登録そのもの**を、選択の確定まで持ち越す
                // （#1440 / PR #1923 レビュー P3）。
                Some(
                    PopupRequest::new(builder, owner, (point.x, point.y)).with_data(ListMenuData {
                        entries: user_entries,
                        mount: mount_target,
                    }),
                )
            }
        }
    }

    /// ツリービューの右クリックメニューを開く。全ノード共通で「新しいタブで開く」（#1418）を
    /// 出し、ピンノードなら「ピン留めを解除」、クラウドルートなら「接続先の管理」を足す。
    /// 末尾には `context_menus = ["tree"]` を書いたユーザーコマンドが並ぶ（#1735）。
    ///
    /// **対象は押したノードで、決めるのは [`context_menu_target`]**（#1742。一覧と共有する
    /// 1 か所, #1753）。ノードの無い余白では**別のメニュー**を出す
    /// （[`TREE_BLANK_MENU_COMMANDS`]、#1752）——上の 3 項目はどれもノード依存で余白では
    /// 成り立たないため、場所に依らない項目だけを並べた中身に差し替える。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    unsafe fn show_tree_context_menu(window: HWND, hwnd_target: HWND, origin: ContextMenuOrigin) {
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::popup_menu::MenuPopupStyle;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let tv = state.ui.tree_view_state.view.as_ref()?;
                    if tv.get_handle() != hwnd_target {
                        return None;
                    }
                    let node = context_menu_target(origin, &|x, y| tv.node_at_point(x, y), &|| {
                        tv.selected_node()
                    });

                    let screen_pt = origin.popup_point();

                    // ノードが無い＝余白（#1752）。ノード依存の項目は 1 つも出せないので、
                    // 場所に依らない項目だけの別メニューへ分ける（Explorer のナビゲーション
                    // ウィンドウと同じ分け方）。
                    let Some(node) = node else {
                        let builder = MenuBuilder::new_popup()
                            .ok()?
                            .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));
                        // チェック付き項目（#1898 のロック）の状態用。ホットパスの文脈で足りる
                        // （config を読まない）ので 1 回だけ作る。
                        let ctx = StatusUiController::command_context(state);
                        let builder = TREE_BLANK_MENU_COMMANDS.iter().fold(builder, |b, &cmd| {
                            // ラベルはコマンドレジストリの `menu_key` から引く。ここに文言を
                            // 直書きすると、パレットに出る名前と余白メニューの名前が割れる。
                            let command = crate::presentation::command_registry::by_id(cmd);
                            let label = command
                                .and_then(|c| c.menu_key)
                                .map(crate::infrastructure::i18n::tr)
                                .unwrap_or_default();
                            match command.and_then(|c| c.checked) {
                                Some(pred) => b.add_check_item(cmd, &label, pred(&ctx), true),
                                None => b.add_item(cmd, &label),
                            }
                        });
                        // データは `None`。余白には帯を並べないので、**設定を読む必要も無い**
                        // （`UserCommandController::config` は `config.toml` の読み込みと
                        // TOML 解析を伴う。並べない一覧のために右クリックのたびに走らせない）。
                        return Some(
                            PopupRequest::new(builder, hwnd_target, (screen_pt.x, screen_pt.y))
                                .with_data(None),
                        );
                    };

                    let vpath = state.ui.tree_view_state.item_map.get(&node).cloned()?;

                    // ピンノード判定は vpath ではなく構造で行う（クラウドサービスルートを
                    // ピン留めした場合に vpath が衝突しても、pinned:// セクション直下かで区別する）。
                    // 削除（#1755）と同じ述語を共有する（#1753）。
                    let is_pin_node = TreeController::is_pinned_section_node(state, node);

                    // ノードの種類で決まる追加項目。「新しいタブで開く」と違い、出る条件が
                    // ノード構造に依るのでここで解決する。
                    let node_specific: Option<(usize, String)> = if is_pin_node {
                        Some((menu::IDM_UNPIN, crate::fl!("menu-pin-remove")))
                    } else if is_cloud_root_vpath(&vpath) {
                        Some((menu::IDM_CLOUD_MANAGE, crate::fl!("menu-cloud-manage")))
                    } else if tree_subst_drive_letter(&vpath).is_some()
                        && TreeController::is_drives_section_node(state, node)
                    {
                        // マウント解除（#1414）。subst ドライブは実体側が取り外し可能でも
                        // 取り外しを出さない（取り外しの判定より前に置く）。
                        Some((menu::IDM_UNMOUNT_DRIVE, crate::fl!("menu-unmount-drive")))
                    } else if tree_network_drive_letter(&vpath).is_some()
                        && TreeController::is_drives_section_node(state, node)
                    {
                        // ネットワークドライブの切断（#1378）。ネットワークドライブは取り外しの
                        // 対象にならないので、取り外しとは排他。
                        Some((
                            menu::IDM_DISCONNECT_NETWORK_DRIVE,
                            crate::fl!("menu-disconnect-network-drive"),
                        ))
                    } else if tree_ejectable_drive_root(&vpath).is_some()
                        && TreeController::is_drives_section_node(state, node)
                    {
                        // 取り外し（#1495）。ドライブセクション直下の行だけ（構造で判定。
                        // ピン留めした `E:\` は出さない）。
                        Some((menu::IDM_EJECT_DRIVE, crate::fl!("menu-eject-drive")))
                    } else {
                        None
                    };

                    // 「新しいタブで開く」は種類を問わず出す（#1418）。ツリーは `item_map` に
                    // 確定した `VirtualPath` を持っており、左クリックでナビゲートするのと同じ
                    // 場所をそのまま新規タブにできる——一覧側と違い、項目名から join して
                    // 導出する段が無いので出せない種類が無い。
                    //
                    // 実行時の対象は `last_focused_pane`（`IDM_TAB_OPEN_IN_NEW_TAB` の
                    // ハンドラー）が選ぶ。つまり**この項目だけは `node` ではなく選択ノードで
                    // 動く**が、両者は一致する（#1742）:
                    //
                    // - マウス由来: `WM_RBUTTONDOWN` / `WM_RBUTTONUP` は**押した点でヒット
                    //   テストした表示 index**を単独選択し、`WM_CONTEXTMENU` にもその押下点を
                    //   載せる。`node` は同じ点から引くので同じノードになる。右ドラッグ保留を
                    //   経る経路が解放位置を載せていたのがレビュー P2 で、そこを押下点へ揃えた
                    //   ——揃えないと、このメニューは中身が解放位置・この項目が押下行になる。
                    // - キーボード由来: `node` が選択ノードそのもの。
                    //
                    // **一致しない場合はメニューを出さない**（余白）ので、ここに「押していない
                    // 場所が開く」経路は残らない。
                    // 「もう一方のペインで開く」（#1496）も同じ扱いで並べる。対象の解決は
                    // 「新しいタブで開く」と共有の 1 か所（`focused_folder_target`）なので、
                    // 上の一致（押したノード == 選択ノード）がそのままこちらにも効く。
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme))
                        .add_item(
                            menu::IDM_TAB_OPEN_IN_NEW_TAB,
                            &crate::fl!("menu-open-in-new-tab"),
                        )
                        .add_item(
                            menu::IDM_PANE_OPEN_IN_OTHER,
                            &crate::fl!("menu-open-in-other-pane"),
                        );
                    let mut builder = match node_specific {
                        Some((cmd_id, label)) => builder.add_separator().add_item(cmd_id, &label),
                        None => builder,
                    };

                    // ユーザー定義外部コマンドの掲載（#1735）。一覧側（#1440）と同じ規約
                    // ——末尾へ区切り線 + フラット、掲載時に起動できるかは見ない（非ローカル
                    // ノードでは実行時のトーストが理由を言う）、id は**並べた順の位置**を写した
                    // 動的帯。設定は右クリック 1 回につき 1 度だけ読み、**並べた登録と押した
                    // ノード**を選択の確定まで持ち回る（`PopupRequest` の `data`）。読み直すと、
                    // 開いている隙に設定が並べ替わったときに別の外部プロセスが起動する。
                    //
                    // 絞り込み（#1358 / #1736）の対象は**押したノードが指す場所**。名前は
                    // ドライブルートのように取れないノードでは `None`（`patterns` を書いた
                    // 登録は出ない——ファイル名で出し分けるための欄なので、名前の無い場所に
                    // 一致させる意味が無い）。`when`（#1736）は場所（フォルダー）として
                    // 合成した項目で照合するので size/日付/attr を含む条件は出ない。
                    let user_command_config = UserCommandController::config(state);
                    let node_name = vpath.file_name();
                    let menu_target = MenuTarget::place(node_name.clone());
                    let user_entries = UserCommandController::context_menu_entries(
                        &user_command_config,
                        crate::domain::user_command::ContextMenuScope::Tree,
                        &menu_target,
                    );
                    if !user_entries.is_empty() {
                        builder = builder.add_separator();
                        for (id, name) in &user_entries.items() {
                            builder = builder.add_item(*id, name);
                        }
                    }

                    Some(
                        PopupRequest::new(builder, hwnd_target, (screen_pt.x, screen_pt.y))
                            .with_data(Some((user_entries, vpath))),
                    )
                },
                |state, cmd, data| {
                    // ユーザーコマンドの帯はここで起動し、`WM_COMMAND` へは流さない（一覧側と
                    // 同じ理由。`WM_COMMAND` は id しか運べず、受信側は設定を読み直すしかない）。
                    // マクロの対象は**このノード**で、アクティブペインの一覧ではない（#1735）。
                    // ここで実行してよいのは `CreateProcessW` が `wnd_proc` へ再入しないため。
                    // 余白のメニュー（#1752）には帯を並べていないのでデータは `None` で、
                    // ここは素通りして `WM_COMMAND` へ流れる。
                    let is_user_command = menu::user_cmd_index(cmd).is_some();
                    // 取り外し（#1495）は押したノードのドライブを `AppMessage` で運ぶ。
                    // `WM_COMMAND` は id しか運べず、アクティブペインの現在ドライブが対象に
                    // なってしまう。
                    let eject_drive = (cmd == menu::IDM_EJECT_DRIVE)
                        .then(|| {
                            data.as_ref()
                                .and_then(|(_, vpath)| tree_ejectable_drive_root(vpath))
                        })
                        .flatten();
                    // マウント解除（#1414）も押したノードの文字で運ぶ（`WM_COMMAND` へ流すと
                    // アクティブペインのドライブが対象になる）。
                    let unmount_letter = (cmd == menu::IDM_UNMOUNT_DRIVE)
                        .then(|| {
                            data.as_ref()
                                .and_then(|(_, vpath)| tree_drive_root_letter(vpath))
                        })
                        .flatten();
                    // ネットワークドライブの切断（#1378）も同じく押したノードの文字で運ぶ。
                    let disconnect_letter = (cmd == menu::IDM_DISCONNECT_NETWORK_DRIVE)
                        .then(|| {
                            data.as_ref()
                                .and_then(|(_, vpath)| tree_drive_root_letter(vpath))
                        })
                        .flatten();
                    if is_user_command
                        && let Some((user_entries, vpath)) = data
                        && let Some(entry) = user_entries.entry_for_command_id(cmd)
                    {
                        UserCommandController::run_entry(
                            state,
                            entry,
                            MacroTarget::TreeNode(vpath),
                            window,
                        );
                    }
                    move || {
                        if cmd == menu::IDM_UNMOUNT_DRIVE {
                            if let Some(letter) = unmount_letter {
                                crate::presentation::windows::main_window::app_message::post_app_message(
                                    window,
                                    crate::presentation::windows::main_window::app_message::AppMessage::UnmountDriveRequested { letter },
                                );
                            }
                            return;
                        }
                        if cmd == menu::IDM_DISCONNECT_NETWORK_DRIVE {
                            if let Some(letter) = disconnect_letter {
                                crate::presentation::windows::main_window::app_message::post_app_message(
                                    window,
                                    crate::presentation::windows::main_window::app_message::AppMessage::DisconnectNetworkDriveRequested { letter, force: false, expected: None },
                                );
                            }
                            return;
                        }
                        if cmd == menu::IDM_EJECT_DRIVE {
                            // 対象を引けなければ何もしない（アクティブペインのドライブへ化けさせない）。
                            if let Some(drive) = eject_drive {
                                crate::presentation::windows::main_window::app_message::post_app_message(
                                    window,
                                    crate::presentation::windows::main_window::app_message::AppMessage::EjectDriveRequested { drive },
                                );
                            }
                            return;
                        }
                        // 帯の id である以上その先に他の解釈は無いので、引き当てられなくても
                        // `WM_COMMAND` へは流さない（無関係のコマンドに化ける）。
                        if !is_user_command {
                            popup_host::forward_as_command(window, cmd);
                        }
                    }
                },
            );
        }
    }

    /// タブバーの右クリックメニューを開く（#1734）。押したタブを対象に、複製・閉じる・
    /// 他 / 左 / 右を閉じるを並べ、末尾に `context_menus = ["tab"]` を書いたユーザーコマンドが
    /// 付く。並び・淡色化・落とし先はすべて [`TAB_MENU_ITEMS`] から引く。
    ///
    /// **対象は押したタブで、アクティブタブでは代用しない**（[`context_menu_target`] を一覧・
    /// ツリーと共有する）。タブの無い場所では `on_blank` の項目だけの別メニューになる。
    ///
    /// # キーボード由来（`Shift+F10`）は今のところ届かない
    ///
    /// タブバーは `TabControlOperation::set_focus` の実装を持つが**呼び出し元が 1 か所も無い**
    /// （`tab_control::retarget_wheel` がホイールを振り替えているのも同じ理由）。フォーカスを
    /// 持てない窓は `WM_CONTEXTMENU` のキーボード由来の宛先にならないので、ここへ
    /// [`ContextMenuOrigin::Keyboard`] で来る経路は現状存在しない。将来フォーカスを持たせた
    /// ときに黙って壊れないよう、共有の [`context_menu_target`] へアクティブタブを渡す形だけ
    /// 揃えてある（「打鍵したときにマウスがどこにあったか」で対象が決まるのを避ける #1753 の
    /// 規約と同じ）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    unsafe fn show_tab_context_menu(
        window: HWND,
        hwnd_target: HWND,
        pane_index: usize,
        origin: ContextMenuOrigin,
    ) {
        use crate::infrastructure::i18n::tr;
        use crate::presentation::command_registry;
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use windows::Win32::Graphics::Gdi::ScreenToClient;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let closed_tabs = state.ui.pane_manager.closed_tabs().len();
                    let pane = state.ui.pane_manager.panes.get(pane_index)?;
                    let tab_control = pane.tab_control.as_ref()?;
                    let tab_count = pane.tabs.len();

                    // 当たり判定は帯（`tab_at`）に任せる。素の矩形走査にすると、スクロールで
                    // 窓の外へ出ている見えないタブが「閉じる」の対象になる（#1257）。
                    //
                    // # 持ち回るのは**同一性**（`Tab::view_id`）で、表示 index ではない
                    //
                    // 帯の押下（`forget_press`）や滞留（#1498）が index を捨てているのと同じ
                    // 理由。ここはメニューを開いている間——つまりモーダルループが `AppMessage`
                    // を再入させる間——対象を持ち越すので、その間に並びが動くと index は別の
                    // タブを指す。
                    //
                    // **#1991 で「表示中のフォルダーが消えたらタブを閉じる」が入り、タブが
                    // 利用者の入力なしに減るようになった**（`DirWatcherController::apply_fallback`
                    // → `close_gone_tab`。監視イベントと存在確認の非同期な結果が起点で、どちらも
                    // ポップアップのモーダルループが配送する）。それ以前は「消す経路も並べ替える
                    // 経路もすべて利用者入力が起点で、入力はメニューが掴んでいる」が成り立って
                    // いたが、今は成り立たない。
                    //
                    // 閉じたあとに引けなければ**何もしない**——押したタブが無くなった以上、
                    // 別のタブを対象にするより取りやめるほうが正しい。
                    let tab_index = context_menu_target(
                        origin,
                        &|x, y| {
                            let mut pt = POINT { x, y };
                            ScreenToClient(hwnd_target, &mut pt)
                                .as_bool()
                                .then(|| tab_control.hit_test(pt))
                                .flatten()
                        },
                        &|| Some(pane.active_tab_index()),
                    );
                    // 押したタブの同一性。閉じた後の引き直しはこれで行う（`pane` の借用は
                    // ここで用済みにして、下の `set_menu_target` が可変で借りられるようにする）。
                    let tab_view_id = tab_index
                        .and_then(|index| pane.tabs.get(index))
                        .map(|tab| tab.view_id);
                    let locked: Vec<bool> = pane.tabs.iter().map(|tab| tab.attrs.locked).collect();
                    let pane_count = state.ui.pane_manager.panes.len();
                    let screen_pt = origin.popup_point();

                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));
                    for (item, separator, enabled, checked) in
                        tab_menu_layout(tab_count, tab_index, closed_tabs, &locked, pane_count)
                    {
                        if separator {
                            builder = builder.add_separator();
                        }
                        let label = command_registry::by_id(item.command)
                            .and_then(|command| command.menu_key)
                            .map(tr)
                            .unwrap_or_default();
                        builder = match checked {
                            Some(checked) => {
                                builder.add_check_item(item.command, &label, checked, enabled)
                            }
                            None if enabled => builder.add_item(item.command, &label),
                            None => builder.add_disabled_item(item.command, &label),
                        };

                        // タブの色（#1437）。「タブ名を変更」の直後、押したタブがあるときだけ
                        // 組む——余白のメニューには対象の色が無い。掲載は `TAB_COLOR_ITEMS` を
                        // 1 つの表として引き、選択の引き当て（`tab_menu_message`）も同じ表を
                        // 引くので、色を足し忘れて片方だけ更新することが構造的に起きない。
                        if item.command == menu::IDM_TAB_RENAME
                            && let Some(index) = tab_index
                        {
                            let current_color = pane.tabs.get(index).and_then(|tab| {
                                let key = tab.navigator.get_current_path().to_canonical_url();
                                pane.tab_decorations
                                    .get(&key)
                                    .and_then(|decoration| decoration.color)
                            });
                            if let Ok(mut submenu) = MenuBuilder::new_popup() {
                                for (id, color, checked) in tab_color_menu_layout(current_color) {
                                    let label = match color {
                                        None => crate::fl!("menu-tab-color-none"),
                                        Some(c) => tr(c.label_key()),
                                    };
                                    submenu = submenu.add_check_item(id, &label, checked, true);
                                    if color.is_none() {
                                        submenu = submenu.add_separator();
                                    }
                                }
                                builder =
                                    builder.add_submenu(submenu, &crate::fl!("menu-tab-color"));
                            }
                        }
                    }

                    // ユーザー定義外部コマンドの掲載（#1734）。一覧（#1440）・ツリー（#1735）と
                    // 同じ規約——末尾へ区切り線 + フラット、出せるかどうかは掲載時に見ない
                    // （非ローカルなタブでは実行時のトーストが理由を言う）、id は**並べた順の
                    // 位置**を写した動的帯。設定は右クリック 1 回につき 1 度だけ読み、**並べた
                    // 登録と押したタブの場所**を選択の確定まで持ち回る（`PopupRequest` の
                    // `data`）。読み直すと、開いている隙に設定が並べ替わったときに別の外部
                    // プロセスが起動する。
                    //
                    // 絞り込み（#1358 / #1736）の対象は**押したタブのフォルダーそのもの**。
                    // 名前はドライブルートのように取れない場所では `None`（`patterns` を書いた
                    // 登録は出ない）。`when` は場所として合成した項目で照合する。
                    //
                    // 余白（`tab_index` が無い）では設定を読まない——並べないメニューのために
                    // `config.toml` の読み込みと TOML 解析を右クリックのたびに走らせない
                    // （ツリー余白 #1752 と同じ）。
                    let path = tab_index
                        .and_then(|index| pane.tabs.get(index))
                        .map(|tab| tab.navigator.get_current_path().clone());
                    let user_entries = match &path {
                        Some(path) => {
                            let config = UserCommandController::config(state);
                            let menu_target = MenuTarget::place(path.file_name());
                            let entries = UserCommandController::context_menu_entries(
                                &config,
                                crate::domain::user_command::ContextMenuScope::Tab,
                                &menu_target,
                            );
                            if !entries.is_empty() {
                                builder = builder.add_separator();
                                for (id, name) in &entries.items() {
                                    builder = builder.add_item(*id, name);
                                }
                            }
                            Some(entries)
                        }
                        None => None,
                    };

                    // 対象のタブに目印を出す（#1734）。メニューは押したタブを対象に取るが
                    // 選択もアクティブ化もしないので、これが**唯一**の「どれを基準に閉じよう
                    // としているか」の手がかりになる——ポインタの hover はポップアップが
                    // キャプチャを取った時点で `WM_MOUSELEAVE` で消える。破壊的な項目
                    // （他 / 左 / 右を閉じる）を対象不明のまま押させないための表示で、
                    // 閉じた直後に必ず倒す（下の `act`。選ばれずに閉じても呼ばれる）。
                    if let Some(tab_control) = state
                        .ui
                        .pane_manager
                        .panes
                        .get_mut(pane_index)
                        .and_then(|pane| pane.tab_control.as_mut())
                    {
                        tab_control.set_menu_target(tab_index);
                    }

                    Some(
                        PopupRequest::new(builder, hwnd_target, (screen_pt.x, screen_pt.y))
                            .with_data((tab_view_id, path, user_entries)),
                    )
                },
                |state, cmd, (tab_view_id, path, user_entries)| {
                    // 目印を倒す。**選ばれなくても `act` は呼ばれる**ので、`Esc` で閉じても
                    // 残らない。ユーザーコマンドの起動より前に倒すのは、起動が
                    // `MessageBoxW`（件数の確認 #1345）を経由しうるためで、そこで目印が
                    // 残ったままメニューだけ消えた画面になるのを避ける。
                    if let Some(tab_control) = state
                        .ui
                        .pane_manager
                        .panes
                        .get_mut(pane_index)
                        .and_then(|pane| pane.tab_control.as_mut())
                    {
                        tab_control.set_menu_target(None);
                    }

                    // ユーザーコマンドの帯はここで起動し、`WM_COMMAND` へは流さない（一覧・
                    // ツリーと同じ理由）。マクロの対象は**押したタブ**で、アクティブタブでも
                    // アクティブペインの一覧でもない。ここで実行してよいのは `CreateProcessW`
                    // が `wnd_proc` へ再入しないため。
                    let is_user_command = menu::user_cmd_index(cmd).is_some();
                    if is_user_command
                        && let (Some(entries), Some(path)) = (user_entries, path)
                        && let Some(entry) = entries.entry_for_command_id(cmd)
                    {
                        UserCommandController::run_entry(
                            state,
                            entry,
                            MacroTarget::Tab { pane_index, path },
                            window,
                        );
                    }

                    // **押したタブを同一性から引き直す。** メニューを開いている間に #1991 の
                    // 自動クローズがそのペインのタブを減らしていれば、開いたときの表示 index は
                    // 別のタブを指す。引けなければ `None` で、下の `message` が `None` になり
                    // 何も起きない（余白のメニューも同じ経路で、こちらは元から `None`）。
                    let tab_index = tab_index_of(state, pane_index, tab_view_id);

                    move || {
                        // タブ操作は**借用を閉じてから**投げる（`send_app_message` は同期＝
                        // 受信側が同じ `WindowState` を借り直す, #1725）。`WM_COMMAND` へ回さない
                        // のは id が押したタブを運べないためで、落とし先は掲載と同じ表から引く。
                        if !is_user_command
                            && let Some(message) = tab_menu_message(cmd, pane_index, tab_index)
                        {
                            crate::presentation::windows::main_window::app_message::send_app_message(
                                window, message,
                            );
                        }
                    }
                },
            );
        }
    }

    /// 列ヘッダー右クリックの「表示する列」メニュー（#836）を表示し、選択された列項目を
    /// `WM_COMMAND` として親へ回す。詳細（List）モードの各基本列（Name/Size/Type/Modified）を
    /// チェック式で列挙し、Name は必須のため無効（チェック済・トグル不可）で見せる。列選択の
    /// 実処理（トグル・永続化）は [`ViewHandler`](crate::presentation::command_handler) 経由で
    /// [`ViewSettingsController::toggle_column`] が行う。`point` はスクリーン座標。
    ///
    /// # Safety
    /// Win32 のメニュー API と生ポインタ（HWND）を扱うため unsafe。`WindowState` を引数に
    /// 取らないのはモーダルループを跨ぐため（#1725）。
    unsafe fn show_column_menu(window: HWND, hwnd_target: HWND, pane_index: usize, point: POINT) {
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::itemviews::columns::{self, ColumnId};

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // 現在の実効可視カラム（正準順・Name 含む）を取得してチェック状態を決める。
                    let visible = state.ui.pane_manager.panes[pane_index]
                        .active_tab()
                        .list_view
                        .as_ref()
                        .map(|lv| lv.visible_columns())
                        .unwrap_or_default();
                    let has = |c: ColumnId| visible.contains(&c);

                    // 列選択メニューはレジストリ（`columns::toggleable_columns`）を走査して組む
                    // （#1317）。以前は項目を列ごとに手で並べていたため、`toggleable: true` の列を
                    // 足してもここを直し忘れると「定義はあるのに一生表示できない列」ができた。
                    // ラベルは動的キー解決（`tr`）で、コマンド id は `columns::toggle_command_id`
                    // が単一ソース。
                    //
                    // 分岐側（`command_handler::view`）だけは `dispatch_commands!` がリテラル id を
                    // 要求するため列ごとのままだが、その抜けは
                    // `every_command_id_reaches_a_handler` が捕まえる。
                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));
                    for id in columns::toggleable_columns() {
                        let Some(cmd) = columns::toggle_command_id(id) else {
                            continue;
                        };
                        let label = columns::column_def(id)
                            .map(|d| crate::infrastructure::i18n::tr(d.label_key))
                            .unwrap_or_default();
                        // 名前列は必須（列ゼロ防止）。チェック済・無効で「外せない」ことを示す。
                        let required = id == columns::NAME;
                        builder =
                            builder.add_check_item(cmd, &label, required || has(id), !required);
                    }
                    // 列幅のオートフィット（#1499）。押した列は**この時点の座標**から安定 ID で
                    // 引き、payload としてメニューを跨いで運ぶ（コマンド id では運べない、
                    // `IDM_VIEW_COL_AUTOFIT` の宣言を参照）。ヘッダー帯の外で開くことは
                    // `prepare_context_menu` が弾いているが、引けなければ 1 列版は出さない。
                    let clicked = state.ui.pane_manager.panes[pane_index]
                        .active_tab()
                        .list_view
                        .as_ref()
                        .and_then(|lv| lv.column_at_point(point.x, point.y));
                    builder = builder.add_separator();
                    if clicked.is_some() {
                        builder = builder.add_item(
                            menu::IDM_VIEW_COL_AUTOFIT,
                            &crate::fl!("menu-view-col-autofit"),
                        );
                    }
                    builder = builder.add_item(
                        menu::IDM_VIEW_COL_AUTOFIT_ALL,
                        &crate::fl!("menu-view-col-autofit-all"),
                    );
                    Some(
                        PopupRequest::new(builder, hwnd_target, (point.x, point.y))
                            .with_data(clicked),
                    )
                },
                |state, cmd, clicked: Option<ColumnId>| {
                    // オートフィットだけはここで実行する。`WM_COMMAND` へ流すと対象列を運べず
                    // （#1440）、親へ同期通知を投げれば `WindowState` を借りたまま再入する
                    // （#1725）。幅を確定したら列ドラッグと同じ引き取り口で config へ保存する。
                    //
                    // 1 列版で押した列が引けていないときは**何もしない**。`Some(clicked)` と
                    // 書くと `clicked == None` がそのまま「全列」を意味してしまい、1 列の
                    // つもりの操作が表示中の全列を書き換える（メニュー構築側で弾いてはいるが、
                    // 2 つの意図が同じ値へ潰れる形は残さない）。
                    let is_autofit = matches!(
                        cmd,
                        menu::IDM_VIEW_COL_AUTOFIT | menu::IDM_VIEW_COL_AUTOFIT_ALL
                    );
                    let autofit = match cmd {
                        menu::IDM_VIEW_COL_AUTOFIT => clicked.map(Some),
                        menu::IDM_VIEW_COL_AUTOFIT_ALL => Some(None),
                        _ => None,
                    };
                    if let Some(target) = autofit {
                        let fitted = state.ui.pane_manager.panes[pane_index]
                            .active_tab()
                            .list_view
                            .as_ref()
                            .is_some_and(|lv| lv.autofit_columns(target));
                        if fitted {
                            crate::presentation::windows::listview_notify_handler::handle_column_resized(
                                state, pane_index,
                            );
                        }
                    }
                    move || {
                        if !is_autofit {
                            popup_host::forward_as_command(window, cmd);
                        }
                    }
                },
            );
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 notifications and raw pointer operations.
    pub unsafe fn handle_wm_notify(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) -> LRESULT {
        if lparam.0 != 0 {
            let nmhdr = unsafe { &*(lparam.0 as *const windows::Win32::UI::Controls::NMHDR) };
            let code = nmhdr.code;

            // フォーカス獲得時に状態を保存する（中央集権的な保存ポイント）
            // 各ペインのハンドラー（listview_notify_handler / treeview_notify_handler）に移管済

            // Check TreeView
            if let Some(tv) = &state.ui.tree_view_state.view
                && nmhdr.hwndFrom == tv.get_handle()
                && let Some(result) = unsafe {
                    super::treeview_notify_handler::handle(state, window, lparam, nmhdr, code)
                }
            {
                return result;
            }

            // Check HomeView (#681)
            if let Some(result) =
                unsafe { super::home_view_notify_handler::handle(state, window, lparam, code) }
            {
                return result;
            }

            // Check ListView
            if let Some(result) = unsafe {
                super::listview_notify_handler::handle(state, window, lparam, nmhdr, code)
            } {
                return result;
            }
        }
        LRESULT(0)
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse messages and raw pointer operations.
    pub unsafe fn handle_wm_mbutton_up(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{ClientToScreen, PtInRect, ScreenToClient};

        let x = (lparam.0 & 0xFFFF) as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
        let pt = POINT { x, y };

        // lparam is relative to the window that received the message (MainWindow)
        // We need to check if it's over a TabControl
        for (idx, pane) in state.ui.pane_manager.panes.iter_mut().enumerate() {
            if let Some(tc) = &pane.tab_control {
                let tc_hwnd = tc.get_handle();
                let mut tc_rect = windows::Win32::Foundation::RECT::default();
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(
                        tc_hwnd,
                        &mut tc_rect,
                    );
                }

                // Convert MainWindow client pt to Screen pt
                let mut screen_pt = pt;
                unsafe {
                    let _ = ClientToScreen(window, &mut screen_pt);
                }

                if unsafe { PtInRect(&tc_rect, screen_pt).as_bool() } {
                    // It's inside this TabControl. Convert screen_pt to tc client pt.
                    let mut tc_client_pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(tc_hwnd, &mut tc_client_pt);
                    }

                    if let Some(close_tab_idx) = tc.hit_test(tc_client_pt) {
                        // Consolidate tab closing logic to WindowState::close_tab
                        PaneLifecycleController::close_tab(
                            state,
                            window,
                            idx,
                            LPARAM(close_tab_idx as isize),
                        );
                        return LRESULT(0);
                    }
                }
            }
        }

        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// ドライブのルートだけが文字になる（サブフォルダー・非 Physical は `None`）。
    /// 解除の対象文字の取り出しで、`E:\Sub` の右クリックが `E:` の解除へ化けないことを守る。
    #[test]
    fn tree_drive_root_letter_only_for_drive_roots() {
        let physical = |s: &str| VirtualPath::Physical(std::path::PathBuf::from(s));
        assert_eq!(tree_drive_root_letter(&physical("e:\\")), Some('E'));
        assert_eq!(tree_drive_root_letter(&physical("E:\\")), Some('E'));
        assert_eq!(tree_drive_root_letter(&physical("E:\\Sub")), None);
        assert_eq!(
            tree_drive_root_letter(&VirtualPath::Shell("shell:Desktop".to_string())),
            None
        );
    }

    /// 「パスのコピー」サブメニューが [`menu::COPY_PATH_SUBMENU`] のとおりに組まれること（#1413）。
    ///
    /// # なぜ実 `HMENU` を読むのか
    ///
    /// フルパスの書式違い 5 種は**メニューバーに載せていない**ので、`MENUBAR` を見る既存の検査は
    /// 1 つも通らない。コマンド定義・レジストリ登録・ディスパッチが揃っていても、この関数へ
    /// 並べ忘れれば「パレットからは実行できるがメニューには出ない」状態が緑のまま残る
    /// （#1183 の `IDM_HELP_ABOUT` と同じ壊れ方）。
    ///
    /// 実機のコンテキストメニューは自前描画で、外から `WM_CONTEXTMENU` を投げても開かない
    /// （実測 2026-08-28: ポップアップの窓が 1 つも現れない）。**開いた姿を撮る道が無い**ので、
    /// 組み立ての出力そのものを読む。
    #[test]
    fn the_copy_path_submenu_is_built_from_the_declared_layout() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemCount, GetMenuItemID, GetMenuState, MENU_ITEM_FLAGS, MF_BYPOSITION,
            MF_SEPARATOR,
        };

        // アイコンなし（ハイコントラスト相当）で組む。HBITMAP を作らないぶんテストが軽く、
        // 見たいのは id の並びなので十分。
        let builder = copy_path_submenu(None).expect("HMENU を確保できること");
        let h_menu = builder.h_menu;

        // SAFETY: builder が生存中なので h_menu は有効。
        let count = unsafe { GetMenuItemCount(Some(h_menu)) };
        assert_eq!(
            count as usize,
            menu::COPY_PATH_SUBMENU.len(),
            "宣言した並びと項目数が一致すること"
        );

        for (index, node) in menu::COPY_PATH_SUBMENU.iter().enumerate() {
            let pos = index as u32;
            // SAFETY: 上で数えた範囲内の位置を読む。
            let state = unsafe { GetMenuState(h_menu, pos, MF_BYPOSITION) };
            let is_separator = MENU_ITEM_FLAGS(state) & MF_SEPARATOR != MENU_ITEM_FLAGS(0);
            match node {
                menu::MenuNode::Separator => {
                    assert!(is_separator, "位置 {index}: 区切り線であること");
                }
                menu::MenuNode::Item(id) => {
                    assert!(!is_separator, "位置 {index}: 項目であること");
                    // SAFETY: 同上。
                    let actual = unsafe { GetMenuItemID(h_menu, index as i32) };
                    assert_eq!(actual as usize, *id, "位置 {index}: コマンド id");
                }
            }
        }

        // 書式違い 5 種がここに載っていること（並びを縮めても気付けるよう名指しで押さえる）。
        for id in [
            menu::IDM_COPY_PATH_QUOTED,
            menu::IDM_COPY_PATH_FORWARD_SLASH,
            menu::IDM_COPY_PATH_DOUBLE_BACKSLASH,
            menu::IDM_COPY_PATH_EXTENDED,
            menu::IDM_COPY_PATH_SHORT,
        ] {
            assert!(
                menu::COPY_PATH_SUBMENU
                    .iter()
                    .any(|n| matches!(n, menu::MenuNode::Item(i) if *i == id)),
                "id {id} が「パスのコピー」サブメニューに載っていない（唯一のメニュー掲載先）"
            );
        }
    }

    /// マウス由来の対象は**押した点の行 / ノード**。現在の対象（選択・フォーカス）は引かない。
    #[test]
    fn mouse_context_menu_targets_the_node_under_the_cursor() {
        let hit_calls = Cell::new(0usize);
        let current_calls = Cell::new(0usize);
        let node = context_menu_target(
            ContextMenuOrigin::Mouse(120, 240),
            &|_, _| {
                hit_calls.set(hit_calls.get() + 1);
                Some(7)
            },
            &|| {
                current_calls.set(current_calls.get() + 1);
                Some(3)
            },
        );
        assert_eq!(node, Some(7));
        assert_eq!(hit_calls.get(), 1);
        // 現在の対象を引いた時点で「押した場所と違うノード」への逆戻り（#1742）。
        assert_eq!(current_calls.get(), 0);
    }

    /// **余白（ヒットテストが外れる位置）では対象なし。**
    ///
    /// 現在の対象があっても `None`。ここをフォールバックさせると、ツリーでは #1735 で載せた
    /// ユーザーコマンドが押していないフォルダーを対象に外部プロセスを起動する経路が戻り、
    /// 一覧では余白を右クリックしても「新規作成」へ辿り着けなくなる（#884）。
    ///
    /// `None` は「メニューを出さない」ではなく「**ノードを取る項目は出せない**」——呼び出し側は
    /// これを受けて余白向けのメニューへ分岐する（一覧は #884、ツリーは #1752）。
    #[test]
    fn mouse_context_menu_over_blank_has_no_target() {
        let current_calls = Cell::new(0usize);
        let node = context_menu_target(ContextMenuOrigin::Mouse(120, 4000), &|_, _| None, &|| {
            current_calls.set(current_calls.get() + 1);
            Some(3)
        });
        assert_eq!(node, None);
        assert_eq!(current_calls.get(), 0);
    }

    /// キーボード由来（`Shift+F10`）は現在の対象（ツリーの選択ノード / 一覧のフォーカス行）。
    /// カーソルがどこにあっても開ける。
    #[test]
    fn keyboard_context_menu_targets_the_selected_node() {
        let hit_calls = Cell::new(0usize);
        let node = context_menu_target(
            ContextMenuOrigin::Keyboard,
            &|_, _| {
                hit_calls.set(hit_calls.get() + 1);
                None
            },
            &|| Some(3),
        );
        assert_eq!(node, Some(3));
        // 打鍵とカーソル位置は無関係なので、ヒットテストは引かない。**ここが引かれていたのが
        // #1753**——一覧は実カーソルの下の行でメニューが決まっていた。
        assert_eq!(hit_calls.get(), 0);
    }

    /// キーボード由来で現在の対象が無ければ `None`。
    ///
    /// どちらも余白向けのメニューを出す（ツリーは #1752、一覧はフォルダー向けの
    /// 新規作成・貼り付け #884）。
    #[test]
    fn keyboard_context_menu_without_selection_has_no_target() {
        let node = context_menu_target(ContextMenuOrigin::Keyboard, &|_, _| Some(7), &|| None);
        assert_eq!(node, None);
    }

    /// 余白メニューに並べるのは**場所に依らない項目だけ**（#1752）。
    ///
    /// 「ノードに依らない」を機械的に測れる形へ落とす: ノード向けメニューの項目集合と交わらず、
    /// **ツリーが見えているだけの文脈**（選択も項目も履歴も無い）で有効なこと。選択や項目の
    /// 有無で有効/無効が変わる項目は、この文脈で `enabled` が false になるので弾かれる。
    #[test]
    fn tree_blank_menu_items_do_not_depend_on_a_node() {
        use crate::presentation::command_registry::{CommandContext, enabled};

        // ノード向けメニュー（`show_tree_context_menu` の本体）が出す項目。余白は「ノードが
        // 無い場所」なので、ここと 1 つでも重なったら押していない対象で動くことになる。
        const NODE_ITEMS: &[usize] = &[
            menu::IDM_TAB_OPEN_IN_NEW_TAB,
            menu::IDM_PANE_OPEN_IN_OTHER,
            menu::IDM_UNPIN,
            menu::IDM_CLOUD_MANAGE,
        ];

        // ツリーが見えているだけの文脈。選択・項目・履歴・クリップボードはすべて空。
        let ctx = CommandContext {
            tree_visible: true,
            ..CommandContext::default()
        };

        for &cmd in TREE_BLANK_MENU_COMMANDS {
            assert!(
                !NODE_ITEMS.contains(&cmd),
                "id={cmd} はノード向けメニューの項目。余白には置けない（#1742 / #1752）"
            );
            let c = crate::presentation::command_registry::by_id(cmd).unwrap_or_else(|| {
                panic!(
                    "id={cmd} がコマンドレジストリに無い。ツリーが行で埋まって余白が\
                     無いときに一生開けない項目になる（#1530）"
                )
            });
            assert!(
                c.in_palette,
                "'{}' がパレット非掲載。余白が無いときの到達性が消える",
                c.name
            );
            assert!(
                enabled(cmd, &ctx),
                "'{}' がツリー表示だけの文脈で無効。選択や項目に依る項目は余白に置けない",
                c.name
            );
        }
    }

    /// タブメニューの項目は**ラベルを持つ**（#1734）。
    ///
    /// ラベルはレジストリの `menu_key` から引き、無ければ `unwrap_or_default()` で
    /// **空文字列**になる。#1428 の 5 コマンドは元々 `menu_key: None` だったので、ここを
    /// 見張らないと「メニューに空の行が並ぶ」まで気付けない（空文字列を `DrawTextW` へ
    /// 渡すと落ちるのが #1073）。
    #[test]
    fn every_tab_menu_item_has_a_label() {
        use crate::infrastructure::i18n::tr;

        crate::tests::i18n::init_i18n();
        for item in TAB_MENU_ITEMS {
            let command = crate::presentation::command_registry::by_id(item.command)
                .unwrap_or_else(|| panic!("id={} がコマンドレジストリに無い", item.command));
            let key = command
                .menu_key
                .unwrap_or_else(|| panic!("'{}' に menu_key が無い", command.name));
            assert!(
                !tr(key).is_empty(),
                "'{}' のラベル（{key}）が空。メニューに空行が並ぶ",
                command.name
            );
        }
    }

    /// **掲載とディスパッチは同じ表から引く**（#1197 と同型）。並べた id はすべて落とし先を
    /// 持ち、表に無い id は `None`（＝`WM_COMMAND` へも流さない）。
    #[test]
    fn every_listed_tab_command_has_a_destination() {
        for item in TAB_MENU_ITEMS {
            assert!(
                tab_menu_message(item.command, 0, Some(0)).is_some(),
                "id={} を並べているのに落とし先が無い",
                item.command
            );
        }
        assert!(
            tab_menu_message(menu::IDM_TAB_PREV, 0, Some(0)).is_none(),
            "表に無い id は引き当てない"
        );
    }

    /// 余白（押したタブが無い）のメニューには**押したタブを取る項目を並べない**（#1734）。
    ///
    /// ツリー余白（#1752）と同じ線引き。並べた項目はどれも `tab_index` 無しで落とし先が
    /// 決まる——決まらないものが混じっていると、押しても何も起きない行になる。
    #[test]
    fn tab_blank_menu_items_do_not_depend_on_a_tab() {
        // 閉じたタブの記録を 1 件持たせる——「開き直す」は記録が無いと淡色になるので、
        // 「余白の項目は押せる」を測るには対象が在る状態で見る（空のときは下の
        // `reopen_is_grayed_out_without_closed_tabs` が測る）。
        let layout = tab_menu_layout(3, None, 1, &[false; 3], 2);
        assert!(!layout.is_empty(), "余白でもメニューは出す");
        for (item, _, enabled, _) in &layout {
            assert!(
                !item.effect.needs_tab(),
                "id={} は押したタブを取る項目。余白には置けない",
                item.command
            );
            assert!(
                tab_menu_message(item.command, 1, None).is_some(),
                "id={} が余白で落とし先を持たない",
                item.command
            );
            assert!(enabled, "余白の項目は押せる（対象に依らないものだけ）");
        }
        // 区切り線は先頭には置かない。余白では前半（複製・閉じる群）が丸ごと消えるので、
        // `separator_before` をそのまま流すと「閉じたタブを開き直す」（#1343）の区切り線から
        // 始まるメニューになる。2 つ目以降（新しいタブ｜開き直す）の区切り線は残る。
        assert!(!layout[0].1, "余白のメニューは区切り線から始まらない");

        // 並べない組み合わせは**安全側（押せない）へ倒す**。掲載側の絞り込みが壊れても、
        // 対象の決まらない「他を閉じる」が押せる状態にはならない。
        assert!(
            !TabMenuEffect::CloseRange(crate::presentation::keyboard::tab_ops::CloseRange::Others)
                .is_enabled(3, None, 1, &[false; 3], 2)
        );
    }

    /// 「閉じたタブを開き直す」（#1343）は**記録が無ければ淡色**で、余白でもタブの上でも
    /// 同じ条件——実行側 `reopen_closed_tab` が空なら何もしない条件をそのまま写す。
    /// 押した先の落とし先は**ペインだけ**を運ぶ（「新しいタブ」と同じ）。
    #[test]
    fn reopen_is_grayed_out_without_closed_tabs() {
        use crate::presentation::windows::main_window::app_message::AppMessage;

        let reopen_enabled = |tab_index: Option<usize>, closed_tabs: usize| {
            tab_menu_layout(3, tab_index, closed_tabs, &[false; 3], 2)
                .into_iter()
                .find(|(item, _, _, _)| item.command == menu::IDM_TAB_REOPEN_CLOSED)
                .map(|(_, _, enabled, _)| enabled)
                .expect("「閉じたタブを開き直す」が並んでいない")
        };
        for tab_index in [None, Some(1)] {
            assert!(
                !reopen_enabled(tab_index, 0),
                "記録が無ければ淡色（{tab_index:?}）"
            );
            assert!(
                reopen_enabled(tab_index, 1),
                "記録があれば押せる（{tab_index:?}）"
            );
        }
        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_REOPEN_CLOSED, 1, None),
            Some(AppMessage::ReopenClosedTab { pane_index: 1 })
        ));
    }

    /// **淡色化と「実際に閉じる対象」を同じ関数から引く**（#1734）。
    ///
    /// 別々に書くと、淡色でないのに押しても何も起きない（またはその逆）が静かに生まれる。
    /// このメニューは `WM_INITMENUPOPUP` を通らないので、押した後に有効・無効が直る余地は
    /// 無い。
    #[test]
    fn graying_matches_what_would_actually_close() {
        use crate::presentation::keyboard::tab_ops::close_range_targets;

        for tab_count in 1..=4 {
            let locked = vec![false; tab_count];
            for tab_index in 0..tab_count {
                for (item, _, enabled, _) in
                    tab_menu_layout(tab_count, Some(tab_index), 1, &locked, 2)
                {
                    match item.effect {
                        TabMenuEffect::CloseRange(range) => {
                            assert_eq!(
                                enabled,
                                !close_range_targets(range, tab_count, tab_index, &locked)
                                    .is_empty(),
                                "{range:?} / {tab_count} 枚 / 押したのは {tab_index} 番目"
                            );
                        }
                        // ペイン間移動／複製（#1417）の淡色化は別関数（`transfer_availability`）
                        // が持つので、ここは別に確かめる（`tab_menu_grays_move_for_the_last_tab`
                        // ほか）。この汎用テストは「常に押せる」前提を崩さないよう別扱いにする。
                        TabMenuEffect::Transfer(mode) => {
                            assert_eq!(
                                enabled,
                                crate::presentation::keyboard::tab_ops::transfer_availability(
                                    2, tab_count, mode,
                                ),
                                "{mode:?} / {tab_count} 枚 / 押したのは {tab_index} 番目"
                            );
                        }
                        _ => {
                            assert!(enabled, "範囲を閉じる項目以外は（記録があれば）常に押せる");
                        }
                    }
                }
            }
        }
    }

    /// ロック中のタブ（#1395）は右クリックメニューの「タブを閉じる」が淡色になる。
    /// 実行側（`PaneLifecycleController::close_tab`）が拒否するだけの行を出さないため。
    #[test]
    fn tab_menu_close_disabled_for_locked() {
        let locked = vec![false, true, false];
        let layout = tab_menu_layout(3, Some(1), 0, &locked, 2);
        let (_, _, close_enabled, _) = layout
            .iter()
            .find(|(item, _, _, _)| item.effect == TabMenuEffect::Close)
            .expect("「閉じる」が並んでいない");
        assert!(!close_enabled, "ロック中のタブでは淡色");

        // 対照: ロックされていないタブでは押せる。
        let layout = tab_menu_layout(3, Some(0), 0, &locked, 2);
        let (_, _, close_enabled, _) = layout
            .iter()
            .find(|(item, _, _, _)| item.effect == TabMenuEffect::Close)
            .expect("「閉じる」が並んでいない");
        assert!(close_enabled, "ロックされていないタブでは押せる");
    }

    /// ペイン間移動／複製（#1417）は**単一ペインでは両方とも淡色**（`transfer_availability`）。
    #[test]
    fn tab_menu_grays_transfer_in_single_pane() {
        let locked = vec![false, false, false];
        let layout = tab_menu_layout(3, Some(1), 0, &locked, 1);
        let move_enabled = layout
            .iter()
            .find(|(item, _, _, _)| {
                item.effect
                    == TabMenuEffect::Transfer(
                        crate::presentation::keyboard::tab_ops::TransferMode::Move,
                    )
            })
            .map(|(_, _, enabled, _)| *enabled)
            .expect("「移動」が並んでいない");
        let copy_enabled = layout
            .iter()
            .find(|(item, _, _, _)| {
                item.effect
                    == TabMenuEffect::Transfer(
                        crate::presentation::keyboard::tab_ops::TransferMode::Copy,
                    )
            })
            .map(|(_, _, enabled, _)| *enabled)
            .expect("「複製」が並んでいない");
        assert!(!move_enabled, "単一ペインでは移動は淡色");
        assert!(!copy_enabled, "単一ペインでは複製も淡色");
    }

    /// ペインが 2 つあっても、元ペインが 1 枚だけなら**移動だけ**淡色（最後の 1 枚は移動できない）。
    /// 複製は 1 枚でも実行できる。
    #[test]
    fn tab_menu_grays_move_for_the_last_tab() {
        let locked = vec![false];
        let layout = tab_menu_layout(1, Some(0), 0, &locked, 2);
        let move_enabled = layout
            .iter()
            .find(|(item, _, _, _)| {
                item.effect
                    == TabMenuEffect::Transfer(
                        crate::presentation::keyboard::tab_ops::TransferMode::Move,
                    )
            })
            .map(|(_, _, enabled, _)| *enabled)
            .expect("「移動」が並んでいない");
        let copy_enabled = layout
            .iter()
            .find(|(item, _, _, _)| {
                item.effect
                    == TabMenuEffect::Transfer(
                        crate::presentation::keyboard::tab_ops::TransferMode::Copy,
                    )
            })
            .map(|(_, _, enabled, _)| *enabled)
            .expect("「複製」が並んでいない");
        assert!(!move_enabled, "元ペインが 1 枚だけなら移動は淡色");
        assert!(copy_enabled, "複製は 1 枚でも押せる");
    }

    /// ペイン間移動／複製の 2 項目は「タブを複製」の直後に並ぶ（並び順の固定）。
    #[test]
    fn tab_menu_transfer_items_follow_duplicate() {
        use crate::presentation::keyboard::tab_ops::TransferMode;

        let positions: Vec<TabMenuEffect> = TAB_MENU_ITEMS.iter().map(|item| item.effect).collect();
        let duplicate_pos = positions
            .iter()
            .position(|effect| *effect == TabMenuEffect::Duplicate)
            .expect("「複製」が無い");
        assert_eq!(
            positions[duplicate_pos + 1],
            TabMenuEffect::Transfer(TransferMode::Move),
            "複製の直後は移動"
        );
        assert_eq!(
            positions[duplicate_pos + 2],
            TabMenuEffect::Transfer(TransferMode::Copy),
            "移動の直後は複製"
        );
    }

    /// メニュー id `IDM_TAB_MOVE_TO_OTHER_PANE` は `TabMenuAction::Transfer(Move)` へ落ちる
    /// （#1417）。
    #[test]
    fn tab_menu_move_to_other_pane_message() {
        use crate::presentation::keyboard::tab_ops::TransferMode;
        use crate::presentation::windows::main_window::app_message::{AppMessage, TabMenuAction};

        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_MOVE_TO_OTHER_PANE, 1, Some(2)),
            Some(AppMessage::TabMenuCommand {
                pane_index: 1,
                tab_index: 2,
                action: TabMenuAction::Transfer(TransferMode::Move)
            })
        ));
    }

    /// **落とし先は押したタブを運ぶ**（#1734）。`WM_COMMAND` へ流すと id しか運べず、受信側は
    /// アクティブタブを見るしかない——押したのが別のタブなら、そこで対象がすり替わる。
    #[test]
    fn tab_menu_messages_carry_the_clicked_tab() {
        use crate::presentation::keyboard::tab_ops::CloseRange;
        use crate::presentation::windows::main_window::app_message::{AppMessage, TabMenuAction};

        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_CLOSE, 1, Some(2)),
            Some(AppMessage::CloseTab {
                pane_index: 1,
                tab_index: 2
            })
        ));
        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_DUPLICATE, 1, Some(2)),
            Some(AppMessage::TabMenuCommand {
                pane_index: 1,
                tab_index: 2,
                action: TabMenuAction::Duplicate
            })
        ));
        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_CLOSE_LEFT, 0, Some(3)),
            Some(AppMessage::TabMenuCommand {
                pane_index: 0,
                tab_index: 3,
                action: TabMenuAction::Close(CloseRange::Left)
            })
        ));
        // 「新しいタブ」だけは押したタブに依らないが、**ペインは運ぶ**——非アクティブ側の
        // 帯を押したときに、アクティブペインへタブが増えては困る。
        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_NEW, 1, None),
            Some(AppMessage::NewTab { pane_index: 1 })
        ));
    }

    /// **押したタブは同一性で引き直す**（#1734）。
    ///
    /// メニューを開いている間に #1991 の自動クローズ（`DirWatcherController::apply_fallback`
    /// → `close_gone_tab`。監視イベントと存在確認の非同期な結果が起点で、ポップアップの
    /// モーダルループがそれを配送する）がそのペインのタブを減らすと、開いたときの表示 index は
    /// **別のタブ**を指す。表示 index を持ち回っていたときは、そこで「他のタブを閉じる」が
    /// 押していないタブに当たった。
    ///
    /// 消えたタブは `None` へ落ちる——別のタブを対象にするより取りやめるほうが正しい。
    #[test]
    fn the_clicked_tab_is_resolved_by_identity() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].tab_control = Some(Box::new(MockTabControl::new()));
        state.ui.pane_manager.panes[0].sync_tabs();
        for name in ["D:\\one", "D:\\two"] {
            state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(name.into()));
        }
        // 押したのは 2 番目。
        let clicked = state.ui.pane_manager.panes[0].tabs[1].view_id;
        assert_eq!(tab_index_of(&state, 0, Some(clicked)), Some(1));

        // メニューを開いている間に手前のタブが自動で閉じた。
        state.ui.pane_manager.panes[0].remove_tab(0);
        assert_eq!(
            tab_index_of(&state, 0, Some(clicked)),
            Some(0),
            "押したタブは繰り上がった位置で引ける（表示 index を持ち回ると別のタブを指す）"
        );

        // 押したタブ自身が閉じたら対象は無い。
        state.ui.pane_manager.panes[0].remove_tab(0);
        assert_eq!(tab_index_of(&state, 0, Some(clicked)), None);

        // 余白のメニューは元から対象を持たない。
        assert_eq!(tab_index_of(&state, 0, None), None);
    }

    /// タブロックのトグル（#1395）は**押したタブ**（`view_id` で引き直した index）を対象に
    /// する。メニューを開いている間に並びが変わっても、押したタブ自身がトグルされ、
    /// 他のタブは触らない。押したタブが消えていれば何も変わらない。
    #[test]
    fn toggle_lock_targets_clicked_tab_by_view_id() {
        use crate::presentation::keyboard::tab_ops;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].tab_control = Some(Box::new(MockTabControl::new()));
        state.ui.pane_manager.panes[0].sync_tabs();
        for name in ["D:\\one", "D:\\two"] {
            state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(name.into()));
        }
        // 押したのは 2 番目（D:\one）。
        let clicked = state.ui.pane_manager.panes[0].tabs[1].view_id;

        // メニューを開いている間に並びが変わった（先頭タブが自動で閉じた）。
        state.ui.pane_manager.panes[0].remove_tab(0);
        let resolved = tab_index_of(&state, 0, Some(clicked)).expect("押したタブはまだ在る");
        tab_ops::toggle_tab_lock(&mut state, 0, resolved);

        let locked_tabs: Vec<bool> = state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.attrs.locked)
            .collect();
        assert_eq!(
            locked_tabs,
            vec![true, false],
            "押したタブ（D:\\one）だけがロックされ、他のタブは触らない"
        );

        // 押したタブ自身が消えていれば何もしない。
        let mut state2 = create_test_state();
        state2.ui.pane_manager.panes[0].tab_control = Some(Box::new(MockTabControl::new()));
        state2.ui.pane_manager.panes[0].sync_tabs();
        state2.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical("D:\\one".into()));
        let gone = state2.ui.pane_manager.panes[0].tabs[1].view_id;
        state2.ui.pane_manager.panes[0].remove_tab(1);
        assert_eq!(tab_index_of(&state2, 0, Some(gone)), None);
        // `None` の対象へは実行側で流さない（`tab_menu_message` が `tab_index?` で弾く）。
        assert!(tab_menu_message(menu::IDM_TAB_TOGGLE_LOCK, 0, None).is_none());
    }

    /// タブの右クリックメニューの「タブをロック」はチェック項目で、押したタブの
    /// `attrs.locked` をそのまま映す（#1395）。余白のメニュー（`tab_index: None`）には
    /// 出ない（`needs_tab` が真のため）。
    #[test]
    fn tab_menu_lock_item_checked_state() {
        let locked = vec![false, true, false];

        let layout = tab_menu_layout(3, Some(1), 0, &locked, 2);
        let (_, _, _, checked) = layout
            .iter()
            .find(|(item, _, _, _)| item.effect == TabMenuEffect::ToggleLock)
            .expect("「タブをロック」が並んでいない");
        assert_eq!(*checked, Some(true), "ロック中のタブではチェック済み");

        let layout = tab_menu_layout(3, Some(0), 0, &locked, 2);
        let (_, _, _, checked) = layout
            .iter()
            .find(|(item, _, _, _)| item.effect == TabMenuEffect::ToggleLock)
            .expect("「タブをロック」が並んでいない");
        assert_eq!(
            *checked,
            Some(false),
            "ロックされていないタブではチェック無し"
        );

        let blank_layout = tab_menu_layout(3, None, 0, &locked, 2);
        assert!(
            !blank_layout
                .iter()
                .any(|(item, _, _, _)| item.effect == TabMenuEffect::ToggleLock),
            "余白のメニューには「タブをロック」を出さない"
        );
    }

    /// 「タブ名を変更」は「タブをロック」の直後に並び、余白のメニューには出ない（#1437）。
    #[test]
    fn tab_menu_lists_rename_after_lock() {
        let layout = tab_menu_layout(3, Some(0), 0, &[false; 3], 1);
        let lock_pos = layout
            .iter()
            .position(|(item, ..)| item.command == menu::IDM_TAB_TOGGLE_LOCK)
            .expect("「タブをロック」が並んでいない");
        let rename_pos = layout
            .iter()
            .position(|(item, ..)| item.command == menu::IDM_TAB_RENAME)
            .expect("「タブ名を変更」が並んでいない");
        assert_eq!(
            rename_pos,
            lock_pos + 1,
            "「タブ名を変更」は「タブをロック」の直後に並ぶべき"
        );

        let blank = tab_menu_layout(3, None, 0, &[false; 3], 1);
        assert!(
            !blank
                .iter()
                .any(|(item, ..)| item.command == menu::IDM_TAB_RENAME),
            "余白のメニューに「タブ名を変更」を出してはいけない"
        );
    }

    /// タブの色帯サブメニュー（#1437）は、押したタブの現在色にだけチェックを立てる。
    /// `None` なら「なし」にチェックが立つ。
    #[test]
    fn tab_color_menu_checks_current_color() {
        use crate::domain::tag::TagColor;

        let layout = tab_color_menu_layout(Some(TagColor::Blue));
        let checked: Vec<usize> = layout
            .iter()
            .filter(|&&(_, _, checked)| checked)
            .map(|&(id, _, _)| id)
            .collect();
        assert_eq!(
            checked,
            vec![menu::IDM_TAB_COLOR_BLUE],
            "現在色（青）だけにチェックが立つべき"
        );

        let none_layout = tab_color_menu_layout(None);
        let checked_none: Vec<usize> = none_layout
            .iter()
            .filter(|&&(_, _, checked)| checked)
            .map(|&(id, _, _)| id)
            .collect();
        assert_eq!(
            checked_none,
            vec![menu::IDM_TAB_COLOR_NONE],
            "色が無ければ「なし」にチェックが立つべき"
        );
    }

    /// `TAB_COLOR_ITEMS` の全 id は `tab_menu_message` で `TabMenuAction::SetColor`（期待した
    /// 色）になる（#1437）。`tab_index` が無ければ `None`（余白のメニューには出ない）。
    #[test]
    fn color_ids_map_to_set_color() {
        use crate::presentation::windows::main_window::app_message::{AppMessage, TabMenuAction};

        for &(id, color) in TAB_COLOR_ITEMS {
            let message = tab_menu_message(id, 0, Some(2))
                .unwrap_or_else(|| panic!("id={id} に落とし先が無い"));
            match message {
                AppMessage::TabMenuCommand {
                    pane_index,
                    tab_index,
                    action,
                } => {
                    assert_eq!(pane_index, 0);
                    assert_eq!(tab_index, 2);
                    assert_eq!(
                        action,
                        TabMenuAction::SetColor(color),
                        "id={id} は色 {color:?} への SetColor になるべき"
                    );
                }
                _ => panic!("id={id} は TabMenuCommand::SetColor になるべき"),
            }

            assert!(
                tab_menu_message(id, 0, None).is_none(),
                "id={id} は tab_index が無ければ None になるべき"
            );
        }
    }

    /// 列ヘッダー帯の判定は**マウス由来だけ**（#1753）。
    ///
    /// キーボード由来でここが引かれると、マウスがヘッダーの上にある間は `Shift+F10` が
    /// 「表示する列」メニューを出し、一覧のメニューへ辿り着けない。
    #[test]
    fn header_is_only_judged_for_mouse_origin() {
        let header_calls = Cell::new(0usize);
        let count = |x: i32, y: i32| {
            header_calls.set(header_calls.get() + 1);
            // 帯の中を必ず真にする問い合わせ。キーボード由来なら 1 度も呼ばれない。
            let _ = (x, y);
            true
        };
        assert!(context_menu_on_header(
            ContextMenuOrigin::Mouse(120, 8),
            &count
        ));
        assert_eq!(header_calls.get(), 1);

        assert!(!context_menu_on_header(ContextMenuOrigin::Keyboard, &count));
        assert_eq!(header_calls.get(), 1);
    }

    /// マウス由来でも帯の外なら偽（従来どおり `point_in_header` の答えをそのまま使う）。
    #[test]
    fn header_follows_the_hit_test_for_mouse_origin() {
        assert!(!context_menu_on_header(
            ContextMenuOrigin::Mouse(120, 400),
            &|_, _| false
        ));
    }

    /// `lparam` の読み分け。キーボード由来は両ワードが `-1`。
    #[test]
    fn context_menu_origin_reads_lparam() {
        assert_eq!(
            ContextMenuOrigin::from_lparam(LPARAM(-1isize)),
            ContextMenuOrigin::Keyboard
        );
        // 座標は符号付き 16bit ずつ。**マルチモニターでは負になる**ので、符号を落とすと
        // 副ディスプレイ上の右クリックがヒットテストを外して「余白」に化ける。
        let packed =
            |x: i32, y: i32| LPARAM((((y as u16 as u32) << 16) | x as u16 as u32) as isize);
        assert_eq!(
            ContextMenuOrigin::from_lparam(packed(120, 240)),
            ContextMenuOrigin::Mouse(120, 240)
        );
        assert_eq!(
            ContextMenuOrigin::from_lparam(packed(-1920, -100)),
            ContextMenuOrigin::Mouse(-1920, -100)
        );
        // 片方だけ `-1` はキーボード由来ではない（x = -1 の列上のクリック）。
        assert_eq!(
            ContextMenuOrigin::from_lparam(packed(-1, 240)),
            ContextMenuOrigin::Mouse(-1, 240)
        );
    }
}
