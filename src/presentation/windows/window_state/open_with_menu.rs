//! 同じ名前に複数の「開くアプリ」を割り当てたときの選択メニュー（#1919）。
//!
//! `[[open_rules]]`（`X` / Enter / ダブルクリック / 右クリック「開く」）と `[[viewer.rules]]`
//! （`V`）は 1 行に複数の前置きを持てる（[`LaunchRuleConfig::commands`]）。一致した行が 2 件
//! 以上を持っていたとき、どれで開くかをその場のポップアップで選ばせるのがこのモジュール。
//!
//! # 候補は「活性化した瞬間」に確定させて運ぶ
//!
//! [`OpenWithRequest`] は候補の並びと対象パスを**値で**持つ。ポップアップを開く側が設定を
//! 読み直さないのが要点で、id だけを `WM_COMMAND` で投げて受信側に引き直させると、開いて
//! いる隙に設定が変わったときに**選んだのと違う外部プロセスが起動する**（#1440 / #1358 で
//! 2 度踏んだ形）。帯（[`menu::OPEN_WITH_CMD_FIRST`]）の index が意味を持つのは、この
//! `OpenWithRequest` の並びの中だけである。
//!
//! # なぜ投函（`PostMessageW`）を挟むのか
//!
//! 開き先を決める合流点（`FileExecuteController::open_directly` / `handle_view_file`）は
//! `&mut WindowState` を握ったまま呼ばれる。ポップアップはモーダルループで、回している間に
//! 別の `AppMessage` が同じ窓から `&mut WindowState` を作って再入するため、借用を握ったまま
//! 開くことはできない（#1725）。そこで [`AppMessage::ShowOpenWithMenu`] として投函し、
//! `state_ptr` を渡さないアームから [`open`] を呼ぶ。借用の区間割りは [`popup_host`] が持つ。
//!
//! [`LaunchRuleConfig::commands`]: crate::domain::config::LaunchRuleConfig::commands

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;

use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::file_execute_controller::FileExecuteController;
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};

/// この選択メニューを出したコマンド（#1919）。
///
/// 起動そのものは同じだが、**断るときの文言が違う**——`V` は「ビューアー」、`X` / Enter は
/// 「開くアプリ」と言う。理由ごとに別の文言にする規約（#1384 / #1490）をここでも守るため、
/// どちらから来たかを候補と一緒に運ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenWithOrigin {
    /// `X` / Enter / ダブルクリック / 右クリック「開く」（`[[open_rules]]`）。
    Open,
    /// `V`（`[[viewer.rules]]`）。
    View,
}

/// 選択メニューを出すのに必要なものすべて（#1919）。
///
/// `WindowState` を一切参照しないので、投函（`PostMessageW`）を跨いでも意味が変わらない。
pub struct OpenWithRequest {
    /// 開く対象。外部プロセスへ渡せる OS のパス（呼び出し側が既に確認済み）。
    pub path: PathBuf,
    /// 候補の前置きの並び。**登録順そのまま**で、これがメニューの並びになる。
    pub candidates: Vec<String>,
    /// どのコマンドから来たか。
    pub origin: OpenWithOrigin,
}

/// メニューで選ばれたものに対して次に何をするか（#1919）。
///
/// プロセスを起こさずに表として検証できるよう、判定を副作用から切り離してある
/// （`FileExecuteController` の `OpenRuleAction` / `ViewerAction` と同じ方針）。
#[derive(Debug, PartialEq, Eq)]
enum OpenWithChoice {
    /// この前置きで起動する。
    Launch(String),
    /// 組み立てたコマンドラインが `CreateProcessW` の上限を超える。
    ///
    /// **候補を並べる時点では落とさない。** 長さは対象パスと組み合わせて初めて決まるので、
    /// 一覧から消すと「登録したはずのアプリがメニューに出ない」という、原因が読み取れない
    /// 消え方になる。選んだあとに理由を言う方が直しに行ける。
    TooLong,
    /// 何も選ばれなかった（`Esc` / メニュー外クリック）、または帯の外の id。
    Nothing,
}

/// ラベルに載せる前置きの最大文字数（#1919）。
///
/// 前置きは「実行ファイルのパス + 引数」の自由記述なので、そのまま並べるとメニューが画面幅を
/// 超えて広がる。**中間を省略する**のは、区別に要る情報が両端に寄っているため——先頭は実行
/// ファイルのパス、末尾は `-readonly` のような引数で、同じアプリの引数違いを並べたときは
/// **末尾だけが違う**。末尾省略にすると、その組み合わせが見分けられなくなる。
const MAX_LABEL_CHARS: usize = 64;

/// 選択メニューを開き、選ばれた前置きで起動する（#1919）。
///
/// `build` が `None` を返す（メニューを作れない）ときは何も起動しない。無反応になるので
/// 記録だけは残す——ここに落ちるのはメニューハンドルを作れないときだけで、実運用では起きない。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウで、`GWLP_USERDATA` に有効な
/// `WindowState`（または null）が載っていること。
pub unsafe fn open(window: HWND, request: OpenWithRequest) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let Some(builder) = build_menu(state, &request) else {
                    log::warn!("開くアプリの選択メニューを作れなかった");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(request))
            },
            |state, cmd, request| {
                match choice(&request, cmd) {
                    OpenWithChoice::Launch(command) => {
                        if let Err(error) =
                            crate::infrastructure::external_app_launch::open_in_external_app(
                                &command,
                                std::slice::from_ref(&request.path),
                            )
                        {
                            FileExecuteController::notify_error(window, &error);
                        }
                    }
                    OpenWithChoice::TooLong => {
                        if let Some(toast) = &mut state.ui.toast_manager {
                            toast.show(ToastOptions::warning(too_long_message(request.origin)));
                        }
                    }
                    OpenWithChoice::Nothing => {}
                }
                // ここで済ませてよいのは、どの枝も `wnd_proc` へ再入しないから
                // ——起動は `CreateProcessW` 1 回、断りはトースト（自前の重ね描き）。
                // 失敗の通知だけは `ErrorPresenter` がトーストマネージャーを持たないときに
                // モーダルへ落ちるが、それが無いのは起動直後とヘッドレスだけで、この
                // ポップアップはそこからは開けない。ツリーの右クリックがユーザーコマンドを
                // 起こすのと同じ扱い。
                || {}
            },
        );
    }
}

/// 選ばれた id に対する判定（#1919）。プロセスは起こさない。
///
/// **index は `request.candidates` の中だけで意味を持つ。** 帯の外の id（0 = 未選択、
/// 省略件数の無効項目）はここで `Nothing` に落ち、無関係なコマンドに化けない。
fn choice(request: &OpenWithRequest, cmd: usize) -> OpenWithChoice {
    let Some(index) = menu::open_with_cmd_index(cmd) else {
        return OpenWithChoice::Nothing;
    };
    let Some(command) = request.candidates.get(index) else {
        return OpenWithChoice::Nothing;
    };
    if !crate::infrastructure::external_app_launch::fits_command_line(
        command,
        std::slice::from_ref(&request.path),
    ) {
        return OpenWithChoice::TooLong;
    }
    OpenWithChoice::Launch(command.clone())
}

/// 長さ超過を知らせる文言。出したコマンドごとに変える（#1919）。
fn too_long_message(origin: OpenWithOrigin) -> String {
    match origin {
        OpenWithOrigin::Open => crate::fl!("toast-open-rule-command-too-long"),
        OpenWithOrigin::View => crate::fl!("toast-viewer-command-too-long"),
    }
}

/// 候補をポップアップへ積む。
fn build_menu(state: &WindowState, request: &OpenWithRequest) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    let (items, dropped) = menu_items(&request.candidates);
    for (id, label) in &items {
        builder = builder.add_item(*id, label);
    }
    if dropped > 0 {
        builder = builder
            .add_separator()
            // 無効項目の id は「何も選ばれなかった」と同じ 0 にする。
            .add_disabled_item(0, &crate::fl!("open-with-truncated", count = dropped));
    }
    Some(builder)
}

/// 候補から (コマンド id, ラベル) の並びと、**帯に載りきらず落とした件数**を作る。
///
/// id は帯の先頭からの通し番号で、[`choice`] が同じ並びを引く。落とした件数を返すのは、
/// 黙って切ると「全部出ている」と誤読されるため（ユーザーコマンドのランチャーと同じ規約）。
fn menu_items(candidates: &[String]) -> (Vec<(usize, String)>, usize) {
    let shown = candidates.len().min(menu::OPEN_WITH_CMD_CAPACITY);
    let items = candidates[..shown]
        .iter()
        .enumerate()
        .map(|(index, command)| {
            (
                menu::OPEN_WITH_CMD_FIRST + index,
                numbered_label(index, &display_label(command)),
            )
        })
        .collect();
    (items, candidates.len() - shown)
}

/// 前置きをラベルに載る長さへ詰める（[`MAX_LABEL_CHARS`]）。
///
/// 数えるのは**文字**（`char`）で、バイトではない。バイトで切ると日本語を含むパスが
/// 途中で割れてパニックする。
fn display_label(command: &str) -> String {
    let chars: Vec<char> = command.chars().collect();
    if chars.len() <= MAX_LABEL_CHARS {
        return command.to_string();
    }
    let head = (MAX_LABEL_CHARS - 1) / 2;
    let tail = MAX_LABEL_CHARS - 1 - head;
    let mut label: String = chars[..head].iter().collect();
    label.push('…');
    label.extend(chars[chars.len() - tail..].iter());
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(candidates: &[&str]) -> OpenWithRequest {
        OpenWithRequest {
            path: PathBuf::from(r"C:\dir\a.md"),
            candidates: candidates.iter().map(|c| (*c).to_string()).collect(),
            origin: OpenWithOrigin::Open,
        }
    }

    /// id は帯の先頭からの通し番号で、ラベルは先頭 9 件が番号付き（#1919）。
    #[test]
    fn candidates_are_numbered_from_the_start_of_the_band() {
        let (items, dropped) = menu_items(&[
            "a.exe".to_string(),
            "b.exe".to_string(),
            "c.exe".to_string(),
        ]);

        assert_eq!(dropped, 0);
        assert_eq!(
            items,
            vec![
                (menu::OPEN_WITH_CMD_FIRST, "&1 a.exe".to_string()),
                (menu::OPEN_WITH_CMD_FIRST + 1, "&2 b.exe".to_string()),
                (menu::OPEN_WITH_CMD_FIRST + 2, "&3 c.exe".to_string()),
            ]
        );
    }

    /// 帯に載りきらない分は落とし、**落とした件数を返す**（黙って切らない）。
    #[test]
    fn candidates_beyond_the_band_are_reported_as_dropped() {
        let many: Vec<String> = (0..menu::OPEN_WITH_CMD_CAPACITY + 3)
            .map(|i| format!("app{i}.exe"))
            .collect();

        let (items, dropped) = menu_items(&many);

        assert_eq!(items.len(), menu::OPEN_WITH_CMD_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(
            items.last().map(|(id, _)| *id),
            Some(menu::OPEN_WITH_CMD_LAST),
            "最後の項目でも帯の中に収まる"
        );
    }

    /// 選んだ index の前置きがそのまま起動対象になる（#1919）。
    #[test]
    fn the_selected_index_picks_the_command_at_that_position() {
        let request = request(&["a.exe", "b.exe", "c.exe"]);

        assert_eq!(
            choice(&request, menu::OPEN_WITH_CMD_FIRST + 1),
            OpenWithChoice::Launch("b.exe".to_string())
        );
    }

    /// 未選択（0）・帯の外・候補より後ろの index は何も起こさない（#1919）。
    ///
    /// **`0` を index 0 と読まないこと**が要点。`TrackPopupMenu` は「選ばれなかった」を 0 で
    /// 返すので、読み違えると `Esc` で 1 つ目のアプリが起動する。
    #[test]
    fn nothing_launches_for_a_non_candidate_command_id() {
        let request = request(&["a.exe"]);

        assert_eq!(choice(&request, 0), OpenWithChoice::Nothing);
        assert_eq!(
            choice(&request, menu::OPEN_WITH_CMD_FIRST + 1),
            OpenWithChoice::Nothing,
            "帯の中でも候補が無い位置は起動しない"
        );
        assert_eq!(
            choice(&request, menu::USER_CMD_FIRST),
            OpenWithChoice::Nothing
        );
    }

    /// 長すぎる組み合わせは選んでから断る（候補一覧からは消さない、#1919）。
    #[test]
    fn an_overlong_command_line_is_refused_after_the_choice() {
        let request = OpenWithRequest {
            path: PathBuf::from(r"C:\dir\a.md"),
            candidates: vec!["short.exe".to_string(), "x".repeat(40_000)],
            origin: OpenWithOrigin::Open,
        };

        let (items, _) = menu_items(&request.candidates);
        assert_eq!(items.len(), 2, "長すぎる候補もメニューには並ぶ");
        assert_eq!(
            choice(&request, menu::OPEN_WITH_CMD_FIRST + 1),
            OpenWithChoice::TooLong
        );
    }

    /// 長い前置きは**中間**を省略する。両端が残るので引数違いを見分けられる（#1919）。
    #[test]
    fn a_long_prefix_is_elided_in_the_middle() {
        let command = format!(r#""C:\{}\viewer.exe" -readonly"#, "d".repeat(80));

        let label = display_label(&command);

        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.contains('…'), "{label}");
        assert!(label.starts_with(r#""C:\dd"#), "{label}");
        assert!(label.ends_with("-readonly"), "{label}");
    }

    /// 断りの文言は**出したコマンドで変わる**（#1919）。
    ///
    /// [`OpenWithOrigin`] が存在する理由はこの 1 点だけなので、対応が入れ替わっても他の
    /// テストは緑のまま——`X` を押したのに「ビューアーを起動できません」と言われる、という
    /// 見え方でしか気付けない。
    #[test]
    fn the_refusal_names_the_command_the_menu_came_from() {
        use crate::presentation::dialogs::layout_constants::ftl_message;

        crate::tests::i18n::init_i18n();
        for locale in ["ja", "en"] {
            let open = ftl_message(locale, "toast-open-rule-command-too-long");
            let view = ftl_message(locale, "toast-viewer-command-too-long");
            assert_ne!(open, view, "{locale}: 2 つの文言は別物であること");
        }

        assert_eq!(
            too_long_message(OpenWithOrigin::Open),
            crate::fl!("toast-open-rule-command-too-long")
        );
        assert_eq!(
            too_long_message(OpenWithOrigin::View),
            crate::fl!("toast-viewer-command-too-long")
        );
    }

    /// 上限ちょうどまでは省略しない（境界）。
    #[test]
    fn a_prefix_within_the_budget_is_kept_as_written() {
        let command = "a".repeat(MAX_LABEL_CHARS);

        assert_eq!(display_label(&command), command);
    }

    /// マルチバイトの前置きでも**文字境界**で切る（バイトで切るとパニックする）。
    #[test]
    fn a_multibyte_prefix_is_elided_at_character_boundaries() {
        let command = format!("{}.exe", "あ".repeat(100));

        let label = display_label(&command);

        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.ends_with(".exe"), "{label}");
    }
}
