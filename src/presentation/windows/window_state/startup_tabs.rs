//! 起動時に各ペインが最初に開く場所を決める（#1472）。
//!
//! 「前回のセッションを復元 / 固定フォルダー / ホーム」の 3 モード（[`StartupLocation`]）を
//! **タブ列 1 つ**へ落とすのがこのモジュールの役目で、[`WindowState::new`] はその結果を
//! `Pane` へ渡すだけになる。判定をここへ引き出してあるのは、起動時のペイン構築が HWND も
//! FS も要求する（＝単体で動かせない）のに対し、「どこを開くか」は config だけで決まる純粋な
//! 判断だから——変異検証でモード分岐を潰せるのはこちら側だけである。
//!
//! [`StartupLocation`]: crate::domain::config::StartupLocation
//! [`WindowState::new`]: super::WindowState::new

use std::path::{Path, PathBuf};

use crate::domain::config::{AppConfig, StartupLocation};
use crate::domain::virtual_path::{VirtualPath, is_pseudo_root_path};
use crate::presentation::windows::window_state::tab::TabAttributes;

/// 窓を建てるときにどのタブ列で始めるか（#798）。
///
/// 起動時の 1 枚目は config（[`startup_tabs`]）から決めるが、2 枚目以降は「今いる場所を
/// もう 1 枚」や argv の `--new-window <path>` のように、**開く場所が先に決まっている**。
/// 後者を config の判断へ回すと、復元モードでは前回セッションのタブ列が新しい窓へも
/// 複製される。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowOpen {
    /// config の起動時の判断（[`startup_tabs`]）に従う。プロセスの 1 枚目。
    Startup,
    /// 左ペインをこのタブ列で開く。右ペインは `config.window.is_dual_pane` のときだけ、
    /// config の判断（[`startup_tabs`] の `Right`）で組む。
    Tabs(StartupTabs),
}

/// 開く場所が決まらなかったときの行き先。復元パスが実在しないときの既定でもある
/// （#1472 以前からの挙動で、固定フォルダーが実在しないときもここへ倒す）。
pub const FALLBACK_START_PATH: &str = "C:\\";

/// どちらのペインぶんを決めるか。復元モードだけが左右で違う材料（`left_*` / `right_*`）を読む。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneSide {
    Left,
    Right,
}

/// 1 ペインぶんの起動時タブ列。`tabs` は**必ず 1 件以上**。
///
/// #1396 のタブセットも同じ形で読む（[`saved_tabs`]。適用は実行時の `TabSetController::apply`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupTabs {
    pub tabs: Vec<StartupTab>,
    pub active_index: usize,
}

/// [`StartupTabs`] の 1 枚ぶん。場所と、タブ単位の属性（#1395 のロック等）の組。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupTab {
    pub path: VirtualPath,
    pub attrs: TabAttributes,
}

impl StartupTab {
    /// 属性を持たない（未ロックの）タブ。復元以外の入口（新規ウィンドウ・argv・IPC）は
    /// 常にこちらを使う——ロックはそのタブ固有の状態で、開き直しでは引き継がない。
    pub fn unlocked(path: VirtualPath) -> Self {
        Self {
            path,
            attrs: TabAttributes::default(),
        }
    }
}

impl StartupTabs {
    /// タブ 1 枚ぶん（未ロック）。固定フォルダーとホームはこの形になる。
    pub fn single(path: VirtualPath) -> Self {
        Self {
            tabs: vec![StartupTab::unlocked(path)],
            active_index: 0,
        }
    }
}

/// 起動時に `side` のペインが開くタブ列を決める。
///
/// `exists` は物理パスの実在プローブ。`Path::exists()` を直接呼んではいけない——前回終了時が
/// ネットワークドライブだと `CreateFileW` が数十秒返らず、ウィンドウが出るまで固まる（#1198。
/// 本番は `presentation::utils::path_probably_exists`）。プローブを引数にしてあるのは、
/// この判断をファイルシステムに触れずに測れるようにするためでもある。
///
/// 固定フォルダーのアーカイブ解決はここでは**行わない**。「実体としてアーカイブファイルか」は
/// ルーターしか答えられず、ルーターはペインを組んで初めて手に入るため、
/// [`resolve_startup_folder`] として分けてある（argv の `classify_paths` と
/// `virtual_path_from_arg` の分かれ方と同じ）。
pub fn startup_tabs(
    config: &AppConfig,
    side: PaneSide,
    exists: &dyn Fn(&Path) -> bool,
) -> StartupTabs {
    match config.startup_location() {
        // 綴りは [`HomeController::home_path`] から取る。ホームビューへの入れ替えは
        // `HomeController::is_home` の一致で決まるので、ここで同じ形を組み直すと、
        // 表現が変わった日に**ホームで起動したときだけ**一覧が出る形で食い違う。
        StartupLocation::Home => StartupTabs::single(super::HomeController::home_path()),
        // 固定フォルダーは左右とも同じ場所を開く。デュアルペインで復元を切った利用者に対し、
        // 右だけ `C:\` になるより「指定した場所が 2 枚」の方が指定の意味に近い。
        StartupLocation::Folder(folder) => StartupTabs::single(guarded_start_path(folder, exists)),
        StartupLocation::Restore => restore_tabs(config, side, exists),
    }
}

/// 固定フォルダー（利用者の自由入力）を「その場所へ入る」規則で解釈し直す（#1212）。
///
/// アドレスバーの Enter と同じ [`VirtualPath::from_physical_entering_archives`] を通すので、
/// `C:\work\src.zip` は**書庫の中身のルート**になる。argv 向けの
/// `from_physical_resolving_archives`（末尾は分割しない＝「親を開いてその 1 項目を選択する」）
/// ではないのは、ここが「開く場所」の指定だから。
///
/// 対象は疑似ルートでない [`VirtualPath::Physical`] だけ。クラウド・接続型・`tag://` などは
/// そもそも物理パスの成分を持たない。`is_archive_file` は拡張子で足切りしてから実体を問うので
/// （[`VirtualPath::from_physical_entering_archives`]）、普通のフォルダー指定で I/O は増えない。
pub fn resolve_startup_folder(
    path: VirtualPath,
    is_archive_file: impl Fn(&VirtualPath) -> bool,
) -> VirtualPath {
    match path {
        VirtualPath::Physical(p) if !is_pseudo_root_path(&p) => {
            VirtualPath::from_physical_entering_archives(p, is_archive_file)
        }
        other => other,
    }
}

/// 前回のセッションを復元する（既定＝#1472 以前からの挙動）。
///
/// `*_tabs` があればそれを、無ければ `*_pane_path` を、それも無ければ
/// [`FALLBACK_START_PATH`] を開く。**タブ列は実在を確かめない**——保存側
/// （`layout_controller::filter_local_tabs`）が「ログインも接続も要らずそのまま開ける場所」
/// しか書かないうえ、ここで全タブを突いたら起動が遅くなる。
fn restore_tabs(config: &AppConfig, side: PaneSide, exists: &dyn Fn(&Path) -> bool) -> StartupTabs {
    let window = &config.window;
    let (tabs, active_index, pane_path, locked_tabs) = match side {
        PaneSide::Left => (
            &window.left_tabs,
            window.left_active_tab_index,
            &window.left_pane_path,
            &window.left_locked_tabs,
        ),
        PaneSide::Right => (
            &window.right_tabs,
            window.right_active_tab_index,
            &window.right_pane_path,
            &window.right_locked_tabs,
        ),
    };

    if let Some(tabs) = tabs
        && let Some(saved) = saved_tabs(
            tabs,
            locked_tabs.as_deref().unwrap_or_default(),
            active_index,
        )
    {
        return saved;
    }

    StartupTabs::single(match pane_path {
        Some(path) => guarded_start_path(path, exists),
        None => VirtualPath::from_string(FALLBACK_START_PATH),
    })
}

/// 保存されたタブ列（パス文字列・ロック index・アクティブ index）を [`StartupTabs`] へ組む。
/// タブが 1 枚も無ければ `None`。
///
/// 起動時の復元（`left_tabs` 系）とタブセット（#1396, `tab_sets.toml`）が**同じ規則**で
/// 読むための 1 か所。どちらも手で編集されうるファイルなので、壊れた index で panic しない:
///
/// - ロック index（#1395）の範囲外は無視する——保存後にタブ数が変わった古い値が残っていても、
///   他のタブへ波及しない。
/// - アクティブ index の範囲外は 0 へ倒す（手編集と、保存時の絞り込みでタブが減った場合の両方）。
///
/// **実在は確かめない**（[`restore_tabs`] の doc と同じ理由。保存側が `filter_local_tabs` の
/// 基準で絞ってある）。
pub fn saved_tabs(
    paths: &[String],
    locked: &[usize],
    active_index: Option<usize>,
) -> Option<StartupTabs> {
    if paths.is_empty() {
        return None;
    }
    let mut tabs: Vec<StartupTab> = paths
        .iter()
        .map(|p| StartupTab::unlocked(VirtualPath::from_string(p)))
        .collect();
    for &i in locked {
        if let Some(tab) = tabs.get_mut(i) {
            tab.attrs.locked = true;
        }
    }
    let active_index = active_index.filter(|&i| i < tabs.len()).unwrap_or(0);
    Some(StartupTabs { tabs, active_index })
}

/// 実在しない物理パスを [`FALLBACK_START_PATH`] へ倒す。
///
/// プローブを掛けるのは**疑似ルートでない物理パスだけ**。`drives://` や `tag://{id}` は
/// ファイルシステム上の実体を持たないので、突けば必ず「無い」と答える——素通ししないと、
/// 指定できるはずの場所が起動のたびに `C:\` へ化ける。
fn guarded_start_path(raw: &str, exists: &dyn Fn(&Path) -> bool) -> VirtualPath {
    let path = VirtualPath::from_string(raw);
    match &path {
        VirtualPath::Physical(p) if !is_pseudo_root_path(p) && !exists(p) => {
            VirtualPath::Physical(PathBuf::from(FALLBACK_START_PATH))
        }
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{
        STARTUP_LOCATION_FOLDER, STARTUP_LOCATION_HOME, STARTUP_LOCATION_RESTORE, WindowConfig,
    };
    use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;

    /// 何を渡しても「実在する」と答えるプローブ。実在の足切りが論点でないケース用。
    fn all_exist(_: &Path) -> bool {
        true
    }

    /// 何を渡しても「無い」と答えるプローブ。
    fn none_exist(_: &Path) -> bool {
        false
    }

    fn config_with(window: WindowConfig) -> AppConfig {
        AppConfig {
            window,
            ..Default::default()
        }
    }

    /// 前回のセッションが残っている状態の config（左右にタブ 2 枚ずつ）。
    fn restored_session() -> WindowConfig {
        WindowConfig {
            left_tabs: Some(vec!["C:\\left-a".to_string(), "C:\\left-b".to_string()]),
            left_active_tab_index: Some(1),
            left_pane_path: Some("C:\\left-a".to_string()),
            right_tabs: Some(vec!["D:\\right-a".to_string()]),
            right_active_tab_index: Some(0),
            right_pane_path: Some("D:\\right-a".to_string()),
            is_dual_pane: true,
            ..Default::default()
        }
    }

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    /// 未ロックの `StartupTab`。既存の `physical(...)` 比較を `StartupTab` へ薄く包む。
    fn unlocked_tab(path: &str) -> StartupTab {
        StartupTab::unlocked(physical(path))
    }

    /// 既定（未設定）は前回のセッションを復元する＝#1472 以前とまったく同じ行き先。
    #[test]
    fn restores_the_previous_session_by_default() {
        let config = config_with(restored_session());

        let left = startup_tabs(&config, PaneSide::Left, &all_exist);
        assert_eq!(
            left.tabs,
            vec![unlocked_tab("C:\\left-a"), unlocked_tab("C:\\left-b")]
        );
        assert_eq!(left.active_index, 1);

        let right = startup_tabs(&config, PaneSide::Right, &all_exist);
        assert_eq!(right.tabs, vec![unlocked_tab("D:\\right-a")]);
        assert_eq!(right.active_index, 0);
    }

    /// タブが無ければ `*_pane_path` へ、それも無ければ `C:\` へ落ちる（従来どおり）。
    #[test]
    fn restore_falls_back_to_the_pane_path_then_to_the_default_drive() {
        let config = config_with(WindowConfig {
            left_pane_path: Some("C:\\only-pane-path".to_string()),
            right_pane_path: None,
            ..Default::default()
        });

        assert_eq!(
            startup_tabs(&config, PaneSide::Left, &all_exist).tabs,
            vec![unlocked_tab("C:\\only-pane-path")]
        );
        assert_eq!(
            startup_tabs(&config, PaneSide::Right, &all_exist).tabs,
            vec![unlocked_tab(FALLBACK_START_PATH)]
        );
    }

    /// 実在しない復元パスは `C:\` へ倒す（#1198 のプローブ経由）。タブ列の側は突かない。
    #[test]
    fn restore_replaces_a_missing_pane_path_but_never_probes_the_tab_list() {
        let missing_pane_path = config_with(WindowConfig {
            left_pane_path: Some("Z:\\gone".to_string()),
            ..Default::default()
        });
        assert_eq!(
            startup_tabs(&missing_pane_path, PaneSide::Left, &none_exist).tabs,
            vec![unlocked_tab(FALLBACK_START_PATH)]
        );

        // タブ列があるときは 1 件も突かず、そのまま開く。プローブが呼ばれていないことまで
        // 見る——「無い」と答えるプローブで結果が変わらないだけでは、突いてから無視している
        // 実装（起動が遅くなる）と区別が付かない。
        let with_tabs = config_with(restored_session());
        let probed = std::cell::Cell::new(0usize);
        let recording = |_: &Path| {
            probed.set(probed.get() + 1);
            false
        };
        let left = startup_tabs(&with_tabs, PaneSide::Left, &recording);
        assert_eq!(left.tabs.len(), 2);
        assert_eq!(probed.get(), 0, "復元タブの実在は突かない");
    }

    /// `*_locked_tabs` が無い（旧 config／ロックを一度も使っていない）とき、全タブ未ロックで
    /// 復元される（#1395）。
    #[test]
    fn config_without_locked_tabs_loads_unlocked() {
        let config = config_with(restored_session());
        let left = startup_tabs(&config, PaneSide::Left, &all_exist);
        assert!(
            left.tabs.iter().all(|t| !t.attrs.locked),
            "left_locked_tabs が無いのにロックされたタブがある"
        );
    }

    /// `*_locked_tabs` に指定した index だけがロックされて復元される（#1395）。
    #[test]
    fn startup_tabs_restore_lock_attrs() {
        let config = config_with(WindowConfig {
            left_locked_tabs: Some(vec![1]),
            ..restored_session()
        });
        let left = startup_tabs(&config, PaneSide::Left, &all_exist);
        assert!(!left.tabs[0].attrs.locked, "index 0 はロックしていない");
        assert!(left.tabs[1].attrs.locked, "index 1 はロックしている");
    }

    /// 範囲外の index が `*_locked_tabs` に残っていても panic せず、他のタブへも波及しない
    /// （#1395。手編集や、保存後にタブ数が減った古い値を想定）。
    #[test]
    fn out_of_range_locked_index_is_ignored() {
        let config = config_with(WindowConfig {
            left_locked_tabs: Some(vec![99]),
            ..restored_session()
        });
        let left = startup_tabs(&config, PaneSide::Left, &all_exist);
        assert!(
            left.tabs.iter().all(|t| !t.attrs.locked),
            "範囲外の index が他のタブへロックを波及させた"
        );
    }

    /// 保存済みの index が範囲外なら先頭タブへ倒す。
    #[test]
    fn restore_clamps_an_out_of_range_active_index() {
        let config = config_with(WindowConfig {
            left_tabs: Some(vec!["C:\\a".to_string()]),
            left_active_tab_index: Some(7),
            ..Default::default()
        });
        assert_eq!(
            startup_tabs(&config, PaneSide::Left, &all_exist).active_index,
            0
        );
    }

    /// どのモードでも**タブは必ず 1 件以上**返る。`WindowState::new` は `tabs[0]` で
    /// ペインを組むので、空を返した瞬間に起動が panic する。
    #[test]
    fn every_mode_yields_at_least_one_tab() {
        let modes = [
            None,
            Some(STARTUP_LOCATION_RESTORE),
            Some(STARTUP_LOCATION_FOLDER),
            Some(STARTUP_LOCATION_HOME),
        ];
        for mode in modes {
            for folder in [None, Some("")] {
                // 復元の材料も実在するパスも無い、いちばん材料の少ない config。
                let config = config_with(WindowConfig {
                    startup_location: mode.map(str::to_string),
                    startup_folder: folder.map(str::to_string),
                    ..Default::default()
                });
                for side in [PaneSide::Left, PaneSide::Right] {
                    let result = startup_tabs(&config, side, &none_exist);
                    assert!(!result.tabs.is_empty(), "{mode:?} / {folder:?} / {side:?}");
                    assert!(result.active_index < result.tabs.len());
                }
            }
        }
    }

    /// ホームモードは左右ともタブ 1 枚の `home://`。**復元の材料が残っていても無視する**
    /// ——ここが効かないと、モードを切り替えても前回のタブが開いたままになる。
    ///
    /// 綴りは `HomeController::is_home`（ホームビューへの入れ替えを決める述語）で確かめる。
    #[test]
    fn home_mode_opens_a_single_home_tab_in_both_panes() {
        let config = config_with(WindowConfig {
            startup_location: Some(STARTUP_LOCATION_HOME.to_string()),
            ..restored_session()
        });

        for side in [PaneSide::Left, PaneSide::Right] {
            let result = startup_tabs(&config, side, &all_exist);
            assert_eq!(result.tabs, vec![unlocked_tab(HOME_ROOT_PATH)], "{side:?}");
            assert_eq!(result.active_index, 0, "{side:?}");
            // 一覧をホームビューへ入れ替える述語が真になる形であること（#681）。
            assert!(
                super::super::HomeController::is_home(&result.tabs[0].path),
                "{side:?}"
            );
        }
    }

    /// 固定フォルダーモードも左右ともタブ 1 枚で、復元の材料を無視する。
    #[test]
    fn folder_mode_opens_the_fixed_folder_in_both_panes() {
        let config = config_with(WindowConfig {
            startup_location: Some(STARTUP_LOCATION_FOLDER.to_string()),
            startup_folder: Some("E:\\fixed".to_string()),
            ..restored_session()
        });

        for side in [PaneSide::Left, PaneSide::Right] {
            let result = startup_tabs(&config, side, &all_exist);
            assert_eq!(result.tabs, vec![unlocked_tab("E:\\fixed")], "{side:?}");
        }
    }

    /// 実在しない固定フォルダーは `C:\` へ倒す（復元パスと同じ足切り）。
    ///
    /// 前回のセッションを**残したまま**測る。材料が無い config で測ると、復元へ落ちたときも
    /// 同じ `C:\` になり、「固定フォルダーの足切り」と「モードごと復元へ落ちた」を区別できない。
    #[test]
    fn folder_mode_replaces_a_missing_folder_with_the_default_drive() {
        let config = config_with(WindowConfig {
            startup_location: Some(STARTUP_LOCATION_FOLDER.to_string()),
            startup_folder: Some("E:\\gone".to_string()),
            ..restored_session()
        });
        assert_eq!(
            startup_tabs(&config, PaneSide::Left, &none_exist).tabs,
            vec![unlocked_tab(FALLBACK_START_PATH)]
        );
    }

    /// 疑似ルートを固定フォルダーにしたときは実在プローブを通さない。突けば必ず「無い」と
    /// 答えるので、素通ししないと指定できるはずの場所が起動のたびに `C:\` へ化ける。
    #[test]
    fn folder_mode_keeps_pseudo_roots_that_have_no_filesystem_entry() {
        for pseudo in [
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
            HOME_ROOT_PATH,
        ] {
            let config = config_with(WindowConfig {
                startup_location: Some(STARTUP_LOCATION_FOLDER.to_string()),
                startup_folder: Some(pseudo.to_string()),
                ..Default::default()
            });
            assert_eq!(
                startup_tabs(&config, PaneSide::Left, &none_exist).tabs,
                vec![unlocked_tab(pseudo)],
                "{pseudo} should be opened as written"
            );
        }
    }

    /// 明示された `"restore"` は既定と同じ（モードを一度切り替えて戻した config が
    /// 未設定と同じ結果になる）。
    #[test]
    fn explicit_restore_matches_the_default() {
        let explicit = config_with(WindowConfig {
            startup_location: Some(STARTUP_LOCATION_RESTORE.to_string()),
            ..restored_session()
        });
        let default = config_with(restored_session());
        assert_eq!(
            startup_tabs(&explicit, PaneSide::Left, &all_exist),
            startup_tabs(&default, PaneSide::Left, &all_exist)
        );
    }

    /// 固定フォルダーが書庫を指していたら、その中身のルートを開く（#1212 の入口規則）。
    #[test]
    fn resolve_startup_folder_enters_a_trailing_archive() {
        let archive = physical("C:\\work\\src.zip");
        let resolved = resolve_startup_folder(archive.clone(), |p| *p == archive);

        match resolved {
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                assert_eq!(*archive_path, archive);
                assert_eq!(internal_path, PathBuf::new());
            }
            other => panic!("書庫の中身へ入るべき: {other:?}"),
        }
    }

    /// `foo.zip` という名前の**ディレクトリ**は書庫にしない（判定は拡張子でなく実体）。
    #[test]
    fn resolve_startup_folder_keeps_a_directory_named_like_an_archive() {
        let path = physical("C:\\work\\src.zip");
        assert_eq!(resolve_startup_folder(path.clone(), |_| false), path);
    }

    /// 疑似ルートと非物理パスは解釈し直さない（書庫成分を持たない）。
    #[test]
    fn resolve_startup_folder_leaves_non_physical_locations_alone() {
        for raw in [
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            HOME_ROOT_PATH,
        ] {
            let path = VirtualPath::from_string(raw);
            // 述語が全肯定でも触られないことを見る（疑似ルートで足切りされている）。
            assert_eq!(
                resolve_startup_folder(path.clone(), |_| true),
                path,
                "{raw}"
            );
        }
    }
}
