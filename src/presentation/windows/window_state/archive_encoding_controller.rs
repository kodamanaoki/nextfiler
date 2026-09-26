//! 書庫のファイル名エンコーディング指定（#1502）。
//!
//! ZIP のエントリ名は UTF-8 フラグが無ければコードページ依存で、設定
//! `zip_filename_encoding` の 1 値では「日本語 Windows で中国語圏の ZIP を開く」ような
//! ケースを救えない。ここはその救済の UI 側で、**書庫 1 つ単位**の上書きを
//! [`ArchiveEncoding`] へ書き込み、その書庫を開いているタブを掃き出す。
//!
//! # 指定は一覧と展開の双方へ同時に効く
//!
//! 上書きを預かる [`ArchiveEncoding`] は、閲覧側（`ZipArchiveProvider`）と展開側
//! （`LocalFileSystem`）へ配ったのと同じ `Arc`。ここが書き換われば次の列挙も次の展開も
//! そろって新しいコードページで動くので、「一覧の名前と展開されるファイル名が食い違う」
//! （#1283）は構造的に起きない。
//!
//! # 対象は物理アーカイブだけ
//!
//! 書庫内書庫（ネスト）は内側を一時ファイルへ書き出してから開くため、provider が受け取る
//! パスは実行のたびに変わる一時パスで、利用者が指せるパスと対応しない。対象解決
//! （[`target_archive`](ArchiveEncodingController::target_archive)）が物理パスだけを通し、
//! それ以外はトーストで返す。
//!
//! [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding

use super::popup_host::{self, PopupRequest};
use super::{FsInvalidationController, NavigationController, WindowState};
use crate::application::archive_encoding::{MENU_CANDIDATES, same_archive};
use crate::domain::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::MenuBuilder;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;

pub struct ArchiveEncodingController;

/// コマンドを実行できない理由（[`ArchiveEncodingController::open_menu`] のトースト）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum EncodingBlocked {
    /// 対象の書庫が決まらない（書庫を選んでもいないし、書庫の中にも居ない）。
    NoTarget,
    /// 対象は決まったが、その形式はファイル名の文字コードを持たない（7z / tar 等）。
    NotCodePageBased,
}

impl ArchiveEncodingController {
    /// 「書庫の文字コードを指定」（`IDM_ARCHIVE_ENCODING`）。候補のポップアップを出し、
    /// 選んだコードページを**その書庫だけ**に効かせる。
    ///
    /// 対象が決まらないときはトーストで返す。有効条件（`Command::enabled`）で塞がないのは
    /// #867 / #1361 と同じ理由で、`CommandContext` に「選択項目の provider 解決」を
    /// 持ち込まないため（選択が動くたびに評価される）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと（ポップアップのモーダルループを
    /// 回すため `WindowState` を引数に取らない, #1725。コマンドディスパッチは `&mut WindowState`
    /// を握ったまま呼ぶので、`AppMessage::ShowPopupMenu` で投函してから来る）。
    pub unsafe fn open_menu(window: HWND) {
        use crate::presentation::components::menu_builder::MenuIconStyle;
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::components::toast_notification::ToastOptions;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let archive = match Self::resolve_target(state) {
                        Ok(archive) => archive,
                        Err(blocked) => {
                            if let Some(toast) = &mut state.ui.toast_manager {
                                toast.show(ToastOptions::warning(match blocked {
                                    EncodingBlocked::NoTarget => {
                                        crate::fl!("toast-archive-encoding-no-target")
                                    }
                                    EncodingBlocked::NotCodePageBased => {
                                        crate::fl!("toast-archive-encoding-unsupported")
                                    }
                                }));
                            }
                            return None;
                        }
                    };
                    let current = state.services.archive_encoding.override_for(&archive);
                    let default_code_page = Self::default_for_display(state, &archive);
                    let anchor = Self::popup_anchor(state, window);
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme));
                    let builder =
                        Self::build_encoding_menu(builder, &archive, current, default_code_page);
                    Some(PopupRequest::new(builder, window, anchor).with_data(archive))
                },
                |state, cmd, archive| {
                    if let Some(choice) =
                        menu::archive_encoding_cmd_index(cmd).and_then(Self::code_page_for_index)
                    {
                        Self::apply(state, window, &archive, choice);
                    }
                    || {}
                },
            );
        }
    }

    /// 対象の書庫を決める。
    ///
    /// 見るのは**現在地が物理フォルダーか書庫の中か**で、選択を見るのは前者のときだけ。
    /// 書庫の中に居るあいだ、一覧の項目が持つパスは書庫内の相対パスなので、選択から物理の
    /// 書庫を取り出せない（ネストした書庫を選んでいても、それは対象外＝物理ではない）。
    pub(crate) fn resolve_target(state: &WindowState) -> Result<PathBuf, EncodingBlocked> {
        let active = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active];
        let archive =
            Self::target_archive(pane.get_current_path(), &pane.get_selected_file_items())
                .ok_or(EncodingBlocked::NoTarget)?;
        if !Self::uses_code_page(state, &archive) {
            return Err(EncodingBlocked::NotCodePageBased);
        }
        Ok(archive)
    }

    /// 現在地と選択から対象の書庫（物理パス）を選ぶ。
    ///
    /// 純関数にしてあるのは、ここが「どの書庫に効かせるか」の唯一の判断で、間違えると
    /// **別の書庫の見え方を変えてしまう**から。規則は 2 つだけ:
    ///
    /// - 書庫の中に居る → その書庫（多段ネストの場合も**根の物理書庫**。上書きは根に効き、
    ///   内側の名前もその復号結果として変わる）。このとき選択は見ない——書庫の中の項目が
    ///   持つのは書庫内の相対パスで、物理の書庫を指せないため
    /// - 物理フォルダーに居る → 対象がちょうど 1 件で、それが**ファイル**のときだけその 1 件
    ///
    /// それ以外（クラウド・検索結果・複数選択・対象なし）は `None`。
    ///
    /// `selected` は [`Pane::get_selected_file_items`] の結果で、**チェックが無ければフォーカス
    /// 行 1 件**が入る（`..` は中央で除かれている）。パス列ではなく `FileItem` 列を受けるのは
    /// **ディレクトリを落とす**ため——`assets.zip` という名前のフォルダーは `supports()` の
    /// 拡張子判定を通ってしまい、開くことのない場所に上書きを書き込んで「設定した」トーストまで
    /// 出る。判定材料をここへ持ち込めば、その分岐もテストで固定できる。
    ///
    /// [`Pane::get_selected_file_items`]:
    ///     crate::presentation::components::pane::Pane::get_selected_file_items
    pub(crate) fn target_archive(current: &VirtualPath, selected: &[FileItem]) -> Option<PathBuf> {
        match current {
            VirtualPath::Archive { archive_path, .. } => Self::root_archive(archive_path),
            VirtualPath::Physical(_) => match selected {
                [only] if !only.is_dir() => Some(only.path.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// 書庫チェーンの根にある物理パス。多段ネストなら一番外側。
    ///
    /// コードページ（#1502）の上書きを引く**唯一のキーの作り方**。書き起こすと、多段ネストで
    /// 別の書庫を指す実装が並んでしまう。
    ///
    /// **鍵（#1397）はここを使わない**（#1972）。上書きは根の復号結果として内側の名前ごと
    /// 変えるので根が正しいが、鍵は書庫 1 つずつ違うので最内殻まで含めた同一性
    /// （[`archive_password::identity_of`]）で引く。
    ///
    /// [`archive_password::identity_of`]: crate::application::archive_password::identity_of
    pub(crate) fn root_archive(archive_path: &VirtualPath) -> Option<PathBuf> {
        match archive_path {
            VirtualPath::Physical(path) => Some(path.clone()),
            VirtualPath::Archive { archive_path, .. } => Self::root_archive(archive_path),
            _ => None,
        }
    }

    /// `archive` を扱う provider がファイル名のコードページを使うか（#1502）。
    ///
    /// **拡張子をここに書き写さない。** 判断は復号を実際に行う provider
    /// （[`ArchiveProvider::uses_filename_code_page`]）が持つ。書き写すと、対応形式が増えた
    /// ときに導線の出し分けだけ取り残される。
    ///
    /// [`ArchiveProvider::uses_filename_code_page`]:
    ///     crate::domain::archive_provider::ArchiveProvider::uses_filename_code_page
    fn uses_code_page(state: &WindowState, archive: &Path) -> bool {
        state
            .services
            .archive_providers
            .iter()
            .find(|provider| provider.supports(archive))
            .is_some_and(|provider| provider.uses_filename_code_page())
    }

    /// ポップアップの先頭「既定」に併記するコードページ（#1633）。
    ///
    /// **復号側と同じ規則で決める**——形式が既定を申告していればそれ、無ければ設定
    /// `zip_filename_encoding`（[`ArchiveEncoding::effective_default`]）。ここだけ設定値を
    /// 直接見ると、LZH で「既定 (1252)」と出しながら CP932 で読む状態になり、利用者は何を
    /// 選び直せばよいか判断できない。
    ///
    /// [`ArchiveEncoding::effective_default`]:
    ///     crate::application::archive_encoding::ArchiveEncoding::effective_default
    pub(crate) fn default_for_display(state: &WindowState, archive: &Path) -> u32 {
        let format_default = state
            .services
            .archive_providers
            .iter()
            .find(|provider| provider.supports(archive))
            .and_then(|provider| provider.filename_code_page_default());
        state
            .services
            .archive_encoding
            .effective_default(format_default)
    }

    /// ポップアップの並び順 index を指定へ写す（#1502）。
    ///
    /// 先頭は「既定に戻す」なので `Some(None)`、以降が [`MENU_CANDIDATES`] の並び。範囲外
    /// （帯は取れたが候補が無い）は `None` で、何もしない。
    ///
    /// 純関数にしてあるのは、この対応こそが「選んだのと違うコードページで読み直す」ずれの
    /// 発生源だから（帯 → index は `menu::archive_encoding_cmd_index` が別に見張っている）。
    fn code_page_for_index(index: usize) -> Option<Option<u32>> {
        match index {
            0 => Some(None),
            n => MENU_CANDIDATES.get(n - 1).map(|c| Some(c.code_page)),
        }
    }

    /// 候補の項目を積む。表示位置は**アクティブペインの一覧の左上**（#867 / #1361 と同じ判断。
    /// コマンドパレットやキーからも開くので、マウスカーソル位置に出すと別モニターのどこかに
    /// 開きうる）で、そちらは [`popup_anchor`](Self::popup_anchor) が決める。
    ///
    /// `WindowState` を触らないので、ポップアップの「開く前」の区間から呼べる（#1725）。
    fn build_encoding_menu(
        builder: MenuBuilder,
        archive: &Path,
        current: Option<u32>,
        default_code_page: u32,
    ) -> MenuBuilder {
        let name = archive
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| archive.to_string_lossy().to_string());

        // 見出しに対象の書庫名を出す。ここで選ぶのは「いま見ている一覧の設定」ではなく
        // 「この書庫の設定」なので、どれに効くのかを押す前に見せる。id 0 ＝ 選択なし扱い。
        let mut builder = builder
            .add_disabled_item(0, &crate::fl!("archive-encoding-target", name = name))
            .add_separator();

        // 先頭は「既定に戻す」。既定の値を併記して、戻したときに何になるかを見せる。
        builder = builder.add_check_item(
            menu::ARCHIVE_ENCODING_CMD_FIRST,
            &crate::fl!(
                "archive-encoding-default",
                code_page = default_code_page.to_string()
            ),
            current.is_none(),
            true,
        );
        builder = builder.add_separator();
        for (index, choice) in MENU_CANDIDATES.iter().enumerate() {
            builder = builder.add_check_item(
                menu::ARCHIVE_ENCODING_CMD_FIRST + 1 + index,
                choice.label,
                current == Some(choice.code_page),
                true,
            );
        }
        builder
    }

    /// ポップアップを出す画面座標（アクティブペインの一覧の左上から少し内側）。
    /// 一覧がまだ無い（起動直後・ヘッドレス）ときはウィンドウの左上へ落とす。
    fn popup_anchor(state: &WindowState, window: HWND) -> (i32, i32) {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let target = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|list_view| list_view.get_handle())
            .filter(|hwnd| !hwnd.0.is_null())
            .unwrap_or(window);

        let mut rect = RECT::default();
        // SAFETY: 有効なウィンドウハンドルと、書き込み先の RECT を渡している。
        if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
            return (0, 0);
        }
        let offset = state.ui.theme_state.theme.scale(8);
        (rect.left + offset, rect.top + offset)
    }

    /// 上書きを設定し、その書庫を開いているタブを書庫ルートへ掃き出す（#1502）。
    ///
    /// **現在地の再表示ではなく書庫ルートへ移す。** コードページが変われば内部パスを構成する
    /// 名前ごと変わるため、いま居るフォルダーは新しい復号のもとでは存在しない（`表/` が
    /// CP437 では別の名前になる）。ルートは必ず存在する唯一の行き先。
    pub(crate) fn apply(
        state: &mut WindowState,
        window: HWND,
        archive: &Path,
        code_page: Option<u32>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;

        state
            .services
            .archive_encoding
            .set_override(archive, code_page);

        let swept = Self::sweep_tabs(state, window, archive);

        // 掃き出しが 1 枚も起きなければ画面は何も変わらない（選択しただけの書庫に指定した
        // 場合）。黙って終わると効いたのか分からないので、結果をトーストで返す。
        if !swept && let Some(toast) = &mut state.ui.toast_manager {
            let label = code_page
                .map(Self::label_of)
                .unwrap_or_else(|| crate::fl!("archive-encoding-default-short"));
            toast.show(ToastOptions::info(crate::fl!(
                "toast-archive-encoding-applied",
                encoding = label
            )));
        }
    }

    /// コードページ番号の表示名。候補に無い番号（設定ファイルへ手で書いた値）は番号のまま出す。
    fn label_of(code_page: u32) -> String {
        MENU_CANDIDATES
            .iter()
            .find(|c| c.code_page == code_page)
            .map(|c| c.label.to_string())
            .unwrap_or_else(|| code_page.to_string())
    }

    /// `archive` の中を開いている全ペイン × 全タブを、その書庫のルートへ据え直す。
    ///
    /// 1 枚でも動かしたら `true`。掃き出しの形は [`FsInvalidationController`] と同じで、
    /// アクティブタブは通常のナビゲーション（列挙あり）、背面タブは列挙せず据え直す。
    /// ペインごとに背面を先に処理するのも同じ理由（アクティブの非同期列挙を挟むと、
    /// 「どのタブがアクティブか」を前提にした状態同期と交差する）。
    fn sweep_tabs(state: &mut WindowState, window: HWND, archive: &Path) -> bool {
        let root = Self::archive_root(archive);
        let mut swept = false;

        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let active_index = state.ui.pane_manager.panes[pane_index].active_tab_index();
            let hits: Vec<usize> = state.ui.pane_manager.panes[pane_index]
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| Self::is_inside(tab.navigator.get_current_path(), archive))
                .map(|(index, _)| index)
                .collect();
            if hits.is_empty() {
                continue;
            }
            swept = true;

            for tab_index in hits.iter().copied().filter(|&i| i != active_index) {
                FsInvalidationController::relocate_background_tab(
                    state,
                    pane_index,
                    tab_index,
                    root.clone(),
                    "was open inside an archive whose filename encoding changed",
                );
            }

            if hits.contains(&active_index) {
                NavigationController::navigate_to_path_as_fallback(
                    state,
                    window,
                    pane_index,
                    root.clone(),
                    None,
                );
            }
        }
        swept
    }

    /// `archive` のルート（`internal_path` が空の [`VirtualPath::Archive`]）。
    fn archive_root(archive: &Path) -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(archive.to_path_buf())),
            internal_path: PathBuf::new(),
        }
    }

    /// `path` が `archive` の中か。**多段ネストの内側も含む**（根の書庫の復号が変われば、
    /// 内側の書庫へ至る名前ごと変わるため）。
    ///
    /// 同一性の判定は上書き表の引き当てと**同じ規則**（[`same_archive`]）を通す。ここで
    /// 畳み方を書き直すと、上書きは効いたのにタブが掃き出されない（＝古い名前の一覧が残った
    /// まま、展開だけ新しい名前になる）形でずれる。
    ///
    /// [`same_archive`]: crate::application::archive_encoding::same_archive
    pub(crate) fn is_inside(path: &VirtualPath, archive: &Path) -> bool {
        match path {
            VirtualPath::Archive { archive_path, .. } => {
                Self::root_archive(archive_path).is_some_and(|root| same_archive(&root, archive))
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    fn inside(archive: &str, internal: &str) -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(physical(archive)),
            internal_path: PathBuf::from(internal),
        }
    }

    fn file(path: &str) -> FileItem {
        let p = PathBuf::from(path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        FileItem::new(name, p, crate::domain::FileType::File, 0, None, 0)
    }

    fn dir(path: &str) -> FileItem {
        let p = PathBuf::from(path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        FileItem::new(name, p, crate::domain::FileType::Directory, 0, None, 0)
    }

    /// 書庫の中に居るときは、選択ではなくその書庫が対象になる。
    ///
    /// 書庫内の選択が持つパスは書庫内の相対パス（`docs/a.txt`）なので、そのまま対象に
    /// すると存在しない物理パスへ上書きを書き込むことになる。
    #[test]
    fn inside_an_archive_the_archive_itself_is_the_target() {
        let current = inside(r"C:\work\src.zip", "docs");
        let selected = vec![file("docs/a.txt")];

        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &selected),
            Some(PathBuf::from(r"C:\work\src.zip"))
        );
    }

    /// 多段ネストでも対象は**根の物理書庫**。内側の書庫は物理ファイルとして存在しない。
    #[test]
    fn nested_archives_resolve_to_the_outermost_physical_archive() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(inside(r"C:\work\outer.zip", "inner.zip")),
            internal_path: PathBuf::from("docs"),
        };

        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[]),
            Some(PathBuf::from(r"C:\work\outer.zip"))
        );
    }

    /// 物理フォルダーでは対象がちょうど 1 件のときだけ決まる。
    #[test]
    fn in_a_physical_folder_exactly_one_selected_item_is_the_target() {
        let current = physical(r"C:\work");

        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[file(r"C:\work\a.zip")]),
            Some(PathBuf::from(r"C:\work\a.zip"))
        );
        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[]),
            None,
            "対象なしでは決まらない"
        );
        assert_eq!(
            ArchiveEncodingController::target_archive(
                &current,
                &[file(r"C:\work\a.zip"), file(r"C:\work\b.zip")]
            ),
            None,
            "複数選択ではどちらに効かせるか決まらない"
        );
    }

    /// **ディレクトリは対象にしない。** `assets.zip` という名前のフォルダーは provider の
    /// 拡張子判定（`supports`）を通ってしまうので、ここで落とさないと「開くことのない場所へ
    /// 上書きを書き込み、設定した旨のトーストまで出す」ことになる。
    #[test]
    fn a_directory_named_like_an_archive_is_not_a_target() {
        let current = physical(r"C:\work");

        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[dir(r"C:\work\assets.zip")]),
            None
        );
    }

    /// クラウド・検索結果など、物理でも書庫でもない場所では対象が決まらない。
    #[test]
    fn non_physical_locations_have_no_target() {
        let current = VirtualPath::from_string("gdrive://root");
        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[file("a.zip")]),
            None
        );
    }

    /// 掃き出しの対象は「その書庫の中に居るタブ」だけ。別の書庫や物理フォルダーは動かさない。
    #[test]
    fn is_inside_matches_only_the_target_archive() {
        let target = Path::new(r"C:\work\src.zip");

        assert!(ArchiveEncodingController::is_inside(
            &inside(r"C:\work\src.zip", "docs"),
            target
        ));
        assert!(
            ArchiveEncodingController::is_inside(&inside(r"c:\WORK\SRC.ZIP", ""), target),
            "パスの大文字小文字は Windows では同じ書庫"
        );
        assert!(!ArchiveEncodingController::is_inside(
            &inside(r"C:\work\other.zip", "docs"),
            target
        ));
        assert!(!ArchiveEncodingController::is_inside(
            &physical(r"C:\work"),
            target
        ));
    }

    /// ネストの内側に居るタブも掃き出す（根の復号が変われば内側へ至る名前ごと変わる）。
    #[test]
    fn is_inside_reaches_tabs_in_nested_archives() {
        let nested = VirtualPath::Archive {
            archive_path: Box::new(inside(r"C:\work\outer.zip", "inner.zip")),
            internal_path: PathBuf::from("docs"),
        };

        assert!(ArchiveEncodingController::is_inside(
            &nested,
            Path::new(r"C:\work\outer.zip")
        ));
    }

    /// index → コードページの対応。先頭は「既定に戻す」で、以降が候補の並び。
    ///
    /// ずれると「選んだのと違うコードページで読み直す」形で現れるので、両端と範囲外を押さえる。
    #[test]
    fn code_page_for_index_maps_the_popup_order() {
        assert_eq!(
            ArchiveEncodingController::code_page_for_index(0),
            Some(None),
            "先頭は既定へ戻す"
        );
        assert_eq!(
            ArchiveEncodingController::code_page_for_index(1),
            Some(Some(MENU_CANDIDATES[0].code_page))
        );
        assert_eq!(
            ArchiveEncodingController::code_page_for_index(MENU_CANDIDATES.len()),
            Some(Some(MENU_CANDIDATES[MENU_CANDIDATES.len() - 1].code_page))
        );
        assert_eq!(
            ArchiveEncodingController::code_page_for_index(MENU_CANDIDATES.len() + 1),
            None,
            "候補の外は何もしない"
        );
    }

    /// **ポップアップの「既定」は、その書庫を実際に読む値と一致する**（#1633）。
    ///
    /// LZH は設定 `zip_filename_encoding` ではなく形式の既定（CP932）で読む。表示だけ設定値を
    /// 見ていると「既定 (1252)」と出しながら CP932 で読むことになり、化けていない名前を見て
    /// 「1252 が効いている」と誤解させる。判定材料は**復号側と同じ provider の申告**。
    #[test]
    fn the_popup_default_is_the_value_the_archive_is_read_with() {
        use crate::application::archive_encoding::ArchiveEncoding;
        use crate::infrastructure::lzh_provider::LzhArchiveProvider;
        use crate::infrastructure::sevenz_provider::SevenZArchiveProvider;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        // 設定は 1252（非日本語環境）。本番と同じく 1 つの解決器を provider と共有する。
        let encoding = Arc::new(ArchiveEncoding::new(1252));
        state.services.archive_encoding = encoding.clone();
        state.services.archive_providers = vec![
            Arc::new(ZipArchiveProvider::new(encoding.clone())),
            Arc::new(LzhArchiveProvider::new(encoding.clone())),
            Arc::new(SevenZArchiveProvider::default()),
        ];

        let lzh = Path::new(r"C:\work\old.lzh");
        let zip = Path::new(r"C:\work\new.zip");

        assert_eq!(
            ArchiveEncodingController::default_for_display(&state, lzh),
            932,
            "LZH の既定は設定値ではなく形式の申告"
        );
        assert_eq!(
            ArchiveEncodingController::default_for_display(&state, zip),
            1252,
            "ZIP は申告しないので設定値が既定"
        );

        // 導線の出し分けも provider の申告どおり（LZH でも開ける・7z では開かない）。
        assert!(ArchiveEncodingController::uses_code_page(&state, lzh));
        assert!(ArchiveEncodingController::uses_code_page(&state, zip));
        assert!(!ArchiveEncodingController::uses_code_page(
            &state,
            Path::new(r"C:\work\a.7z")
        ));

        // 上書きは表示ではなくチェック位置に出る（「既定」は既定のまま）。
        encoding.set_override(lzh, Some(65001));
        assert_eq!(
            ArchiveEncodingController::default_for_display(&state, lzh),
            932
        );
        assert_eq!(encoding.override_for(lzh), Some(65001));
    }

    /// 候補に無いコードページ（設定ファイルへ手で書いた値）でも表示名が作れること。
    #[test]
    fn label_of_falls_back_to_the_number() {
        assert_eq!(ArchiveEncodingController::label_of(932), "Shift_JIS (932)");
        assert_eq!(ArchiveEncodingController::label_of(20932), "20932");
    }
}
