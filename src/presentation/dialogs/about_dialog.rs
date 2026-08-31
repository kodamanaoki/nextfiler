//! バージョン情報ダイアログ（#1183、メニューバー「ヘルプ > バージョン情報」）。
//!
//! `IDM_HELP_ABOUT` は id 定義・メニューバー掲載・コマンドレジストリ登録まで揃っていながら
//! `command_handler` のどの段にもハンドラーが無く、押しても `LRESULT(0)` で終わっていた。
//! ここはその受け皿で、[`ViewHandler`](crate::presentation::command_handler::view::ViewHandler)
//! から呼ばれる。
//!
//! ## 器の選び方
//!
//! 既存 19 種と同じ [`DialogHelper::register_and_create_window`] + [`dialog_wnd_proc`] の経路に
//! 載せる。`WM_CREATE` の直後に `dialog_theme::apply_to_dialog` が走るので、ダーク（#903）と
//! ハイコントラスト（#905）への追随はこの画面のために何も書かずに付く。
//!
//! ## 中身と器を分ける
//!
//! 表示する事実は [`AboutFacts::current`] が持ち、ここはそれを STATIC へ流し込むだけにする
//! （#906 のチートシートと同じ形）。ビルドに焼き付く値なので、ユニットテストで
//! 「実際のビルドと一致すること」を固定できる。
//!
//! ## ライセンス行の出どころ
//!
//! ライセンスは `env!("CARGO_PKG_LICENSE")` で `Cargo.toml` の `license` を焼き付ける（#1838）。
//! 同じ事実は `LICENSE` の見出しと `README.md` のライセンス節にも書かれているが、その 3 つが
//! 一致することは `tests/publishing_test.rs` が固定している（#1511）。表示用に別の綴りを
//! 持ち出すと、ライセンスを変えたときにこの画面だけが黙って古い名前を出し続ける。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, GetDlgItem, MoveWindow, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::constants::{APP_NAME, id};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_GAP, BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, MARGIN_RIGHT, WindowCreateParams,
    scale_to_dpi,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH};

/// リポジトリの URL。更新チェック（#803）が見に行く先と同じリポジトリを指す
/// （食い違わないことは本モジュールのテストで固定している）。
pub const REPOSITORY_URL: &str = "https://github.com/kodamanaoki/nextfiler";

/// バージョン情報として見せる事実。すべてビルド時に確定する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AboutFacts {
    /// `Cargo.toml` の `version`。
    pub version: &'static str,
    /// ビルド構成。cargo のプロファイル名なので訳さない。
    pub profile: &'static str,
    /// ターゲットアーキテクチャ（`x86_64` / `aarch64`）。ARM64 版と x64 版を取り違えないため。
    pub arch: &'static str,
    /// リポジトリ URL。
    pub repository_url: &'static str,
    /// `Cargo.toml` の `license`（SPDX 識別子）。ライセンス名は訳さないのでそのまま出す。
    pub license: &'static str,
}

impl AboutFacts {
    /// 実行中のバイナリの事実を返す。
    pub fn current() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            // `debug_assertions` は cargo の dev プロファイル（既定で有効）と release
            // （既定で無効）を分ける。プロファイル名そのものは実行時に取れない。
            profile: if cfg!(debug_assertions) {
                "Debug"
            } else {
                "Release"
            },
            arch: std::env::consts::ARCH,
            repository_url: REPOSITORY_URL,
            license: env!("CARGO_PKG_LICENSE"),
        }
    }
}

// コントロール ID
const ID_NAME: i32 = 101;
const ID_VERSION: i32 = 102;
const ID_BUILD: i32 = 103;
const ID_REPOSITORY: i32 = 104;
const ID_LICENSE: i32 = 105;
const ID_BTN_OPEN_REPO: i32 = 106;
/// `Esc` は `IsDialogMessageW` が `IDCANCEL` として届けるので、閉じるボタンはこの id で受ける。
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

/// 本文の STATIC。フォントの配布対象（見出しだけは別フォントなので含めない）。
const BODY_CONTROL_IDS: [i32; 6] = [
    ID_VERSION,
    ID_BUILD,
    ID_REPOSITORY,
    ID_LICENSE,
    ID_BTN_OPEN_REPO,
    ID_BTN_CLOSE,
];

// レイアウト定数（96 DPI 基準）
const MARGIN: i32 = 16;
/// 製品名（BodyStrong）1 行ぶん。
const NAME_HEIGHT: i32 = 24;
/// 本文 1 行ぶん。
const LINE_HEIGHT: i32 = 20;
/// 製品名と、その下のバージョン行との間。
const NAME_GAP: i32 = 6;
/// バージョン・ビルドの組と、リポジトリ・ライセンスの組との間。
const SECTION_GAP: i32 = 12;
/// ボタン下端〜クライアント下端。
const BUTTON_BOTTOM_MARGIN: i32 = 12;
/// 「リポジトリを開く」ボタンの幅。既定の 96 では日英どちらの文言も収まらない。
const OPEN_REPO_BUTTON_WIDTH: i32 = 160;

/// 各行の y 座標（クライアント座標・DPI スケール済み）。
struct Rows {
    name: i32,
    version: i32,
    build: i32,
    repository: i32,
    license: i32,
    /// ボタン帯の上辺（区切り線の位置）。
    button_area_top: i32,
}

fn rows(dpi: u32) -> Rows {
    let s = |v: i32| scale_to_dpi(v, dpi);
    let name = s(MARGIN);
    let version = name + s(NAME_HEIGHT) + s(NAME_GAP);
    let build = version + s(LINE_HEIGHT);
    let repository = build + s(LINE_HEIGHT) + s(SECTION_GAP);
    let license = repository + s(LINE_HEIGHT);
    Rows {
        name,
        version,
        build,
        repository,
        license,
        button_area_top: license + s(LINE_HEIGHT) + s(MARGIN),
    }
}

/// クライアント高さ。行の積み上げから決まるので、DPI が変わっても比率が崩れない。
fn client_height(dpi: u32) -> i32 {
    let s = |v: i32| scale_to_dpi(v, dpi);
    rows(dpi).button_area_top
        + s(BUTTON_AREA_TOP_MARGIN)
        + s(BUTTON_HEIGHT)
        + s(BUTTON_BOTTOM_MARGIN)
}

/// ボタン 2 個の左上 x（右揃え）。幅が違うので
/// [`DialogHelper::calc_right_aligned_buttons`]（等幅前提）は使えない。
fn button_x(dpi: u32) -> (i32, i32) {
    let s = |v: i32| scale_to_dpi(v, dpi);
    let close_x = s(DIALOG_WIDTH) - s(MARGIN_RIGHT) - s(BUTTON_WIDTH);
    let open_x = close_x - s(BUTTON_GAP) - s(OPEN_REPO_BUTTON_WIDTH);
    (open_x, close_x)
}

struct DialogState {
    facts: AboutFacts,
    /// 本文用フォント（呼び出し元の UI フォント、DPI 変更後は自前生成）。
    h_font: HFONT,
    /// DPI 変更で自前生成した本文フォント（`on_destroy` で解放）。
    owned_font: Option<HFONT>,
    /// 製品名の見出しフォント（常に自前生成なので必ず解放する）。
    name_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let s = |v: i32| scale_to_dpi(v, dpi);
        let r = rows(dpi);
        let text_width = s(DIALOG_WIDTH) - s(MARGIN) * 2;

        for (text, y, height, ctrl_id) in [
            (APP_NAME.to_string(), r.name, s(NAME_HEIGHT), ID_NAME),
            (
                crate::fl!("about-version", version = self.facts.version),
                r.version,
                s(LINE_HEIGHT),
                ID_VERSION,
            ),
            (
                crate::fl!(
                    "about-build",
                    profile = self.facts.profile,
                    arch = self.facts.arch
                ),
                r.build,
                s(LINE_HEIGHT),
                ID_BUILD,
            ),
            (
                crate::fl!("about-repository", url = self.facts.repository_url),
                r.repository,
                s(LINE_HEIGHT),
                ID_REPOSITORY,
            ),
            (
                crate::fl!("about-license", license = self.facts.license),
                r.license,
                s(LINE_HEIGHT),
                ID_LICENSE,
            ),
        ] {
            ControlBuilder::new(window, dpi)
                .text(&text)
                .rect_raw(s(MARGIN), y, text_width, height)
                .id(ctrl_id)
                .build()?;
        }

        let (open_x, close_x) = button_x(dpi);
        let button_y = r.button_area_top + s(BUTTON_AREA_TOP_MARGIN);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("about-open-repository"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(
                open_x,
                button_y,
                s(OPEN_REPO_BUTTON_WIDTH),
                s(BUTTON_HEIGHT),
            )
            .id(ID_BTN_OPEN_REPO)
            .build()?;
        // 既定ボタンは「閉じる」。`IsDialogMessageW` は Enter を既定ボタンへ送るので、
        // Enter と Esc のどちらでも閉じる（開くのは明示クリックのときだけ）。
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            // ボタン帯の 2 個目。矢印キーで隣のボタンへ移れる Win32 の作法を残す（#1697）。
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(close_x, button_y, s(BUTTON_WIDTH), s(BUTTON_HEIGHT))
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &BODY_CONTROL_IDS, self.h_font);
        if let Some(font) = self.name_font {
            DialogHelper::apply_font_to_controls(window, &[ID_NAME], font);
        }
        Ok(())
    }

    /// 現在の DPI に合わせて子を敷き直す（`WM_DPICHANGED` 専用。大きさは固定なので `WM_SIZE`
    /// では動かさない）。
    fn layout(&self, window: HWND) {
        let dpi = self.dpi;
        let s = |v: i32| scale_to_dpi(v, dpi);
        let r = rows(dpi);
        let text_width = s(DIALOG_WIDTH) - s(MARGIN) * 2;

        let place = |ctrl_id: i32, x: i32, y: i32, w: i32, h: i32| {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
                unsafe {
                    let _ = MoveWindow(ctrl, x, y, w, h, true);
                }
            }
        };
        place(ID_NAME, s(MARGIN), r.name, text_width, s(NAME_HEIGHT));
        place(ID_VERSION, s(MARGIN), r.version, text_width, s(LINE_HEIGHT));
        place(ID_BUILD, s(MARGIN), r.build, text_width, s(LINE_HEIGHT));
        place(
            ID_REPOSITORY,
            s(MARGIN),
            r.repository,
            text_width,
            s(LINE_HEIGHT),
        );
        place(ID_LICENSE, s(MARGIN), r.license, text_width, s(LINE_HEIGHT));

        let (open_x, close_x) = button_x(dpi);
        let button_y = r.button_area_top + s(BUTTON_AREA_TOP_MARGIN);
        place(
            ID_BTN_OPEN_REPO,
            open_x,
            button_y,
            s(OPEN_REPO_BUTTON_WIDTH),
            s(BUTTON_HEIGHT),
        );
        place(
            ID_BTN_CLOSE,
            close_x,
            button_y,
            s(BUTTON_WIDTH),
            s(BUTTON_HEIGHT),
        );
    }

    /// リポジトリを既定のブラウザーで開く。
    ///
    /// 失敗（既定ブラウザー未設定など）を握り潰さない——押しても何も起きない画面を直すのが
    /// この Issue なので、ここで無反応を作らない。文言は `AppError` の写像を唯一の源とする
    /// （#696）。
    fn open_repository(&self, window: HWND) {
        if let Err(e) = crate::infrastructure::external_open::open_uri(
            self.facts.repository_url,
            Some(window.0 as isize),
        ) {
            log::error!("リポジトリを開けませんでした: {e}");
            DialogHelper::show_error_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::presentation::error_notification::ErrorPresenter::localize(&e),
            );
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_BTN_OPEN_REPO => self.open_repository(window),
            ID_BTN_CLOSE => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(rows(self.dpi).button_area_top)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            self.h_font = new_font;
            DialogHelper::apply_font_to_controls(window, &BODY_CONTROL_IDS, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
        if let Some(new_font) = create_name_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &[ID_NAME], new_font);
            if let Some(old) = self.name_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.layout(window);
        // 区切り線とボタン帯は WM_PAINT で描くので、位置が変わったら塗り直させる。
        unsafe {
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        self.release_fonts();
        LRESULT(0)
    }
}

impl DialogState {
    /// 自前で生成したフォントを解放する。`take()` するので二度呼んでも安全。
    fn release_fonts(&mut self) {
        for font in [self.owned_font.take(), self.name_font.take()]
            .into_iter()
            .flatten()
        {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
    }
}

/// `on_destroy` が呼ばれない経路の受け皿。
///
/// 見出しフォントは**ウィンドウ生成より前**に作るため、`register_and_create_window` が
/// `WM_CREATE` へ到達せずに失敗すると（`GetModuleHandleW` / `LoadCursorW` の失敗）
/// `on_destroy` は一度も走らず HFONT が漏れる。`show()` はその経路でも `Rc` を落とすので、
/// ここで確実に回収する。通常経路では `on_destroy` が既に `take()` 済みで、何も起きない。
impl Drop for DialogState {
    fn drop(&mut self) {
        self.release_fonts();
    }
}

/// 製品名の見出しフォント（BodyStrong）。呼び出し元が解放する。
fn create_name_font(dpi: u32) -> Option<HFONT> {
    use crate::presentation::theme::{TextStyle, typography};
    let font = typography::create_font(TextStyle::BodyStrong, dpi, None, None);
    if font.is_invalid() { None } else { Some(font) }
}

pub struct AboutDialog {
    parent: HWND,
}

impl AboutDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// バージョン情報を開く（#1183）。閉じるまで戻らない（モーダル）。
    pub fn show(&self, h_font: HFONT) -> anyhow::Result<()> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            facts: AboutFacts::current(),
            h_font,
            owned_font: None,
            name_font: create_name_font(dpi),
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerAboutDialog"),
            title: &crate::fl!("about-title"),
            width: scale_to_dpi(DIALOG_WIDTH, dpi),
            height: client_height(dpi),
            style: dialog_style(),
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);
        // モーダルなので `WM_DESTROY` では解放されない（所有権はここ）。
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        Ok(())
    }
}

/// ウィンドウスタイル。中身が固定量なので広げられるようにはしない（`WS_THICKFRAME` なし）。
fn dialog_style() -> WINDOW_STYLE {
    WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 受け入れ条件「バージョン番号が実際のビルドと一致する」を固定する。
    /// 表示用に別の定数を持ち出すと、`Cargo.toml` を上げたときに黙って古い値が残る。
    #[test]
    fn facts_report_the_compiled_in_package_version() {
        assert_eq!(AboutFacts::current().version, env!("CARGO_PKG_VERSION"));
        assert!(!AboutFacts::current().version.is_empty());
    }

    /// ライセンスの出どころは `Cargo.toml` の `license` ただ 1 つ（#1838）。表示用に
    /// `"MIT"` を直書きすると、ライセンスを変えたときにこの画面だけが古い名前を出し続ける
    /// （`Cargo.toml` / `LICENSE` / `README.md` の 3 点一致は `tests/publishing_test.rs`）。
    #[test]
    fn facts_report_the_compiled_in_package_license() {
        assert_eq!(AboutFacts::current().license, env!("CARGO_PKG_LICENSE"));
        assert!(
            !AboutFacts::current().license.is_empty(),
            "Cargo.toml に `license` が無いと空行を出すことになる（#1511）"
        );
    }

    /// ビルド構成は `debug_assertions` から導く。テスト自体が dev プロファイルで走るとは
    /// 限らない（`cargo test --release`）ので、同じ条件式で照合する。
    #[test]
    fn facts_report_the_build_profile_and_architecture() {
        let facts = AboutFacts::current();
        let expected = if cfg!(debug_assertions) {
            "Debug"
        } else {
            "Release"
        };
        assert_eq!(facts.profile, expected);
        assert_eq!(facts.arch, std::env::consts::ARCH);
    }

    /// 「バージョン情報が案内するリポジトリ」と「更新チェックが新版を探しに行くリポジトリ」
    /// （#803）は同じでなければならない。別々の文字列で持つと片方だけ移設したときに、
    /// ユーザーを更新の来ない方のページへ案内し続ける。
    #[test]
    fn repository_url_points_at_the_update_check_repository() {
        let expected = format!(
            "https://github.com/{}",
            crate::infrastructure::github_release_source::REPO
        );
        assert_eq!(REPOSITORY_URL, expected);
    }

    /// 行は上から順に重ならず、ボタン帯はすべての行より下にあること。
    /// 96 DPI と 192 DPI の双方で見る（スケールの取りこぼしで行が重なると、文字が欠ける）。
    #[test]
    fn rows_stack_downward_at_every_dpi() {
        for dpi in [96u32, 120, 144, 192] {
            let r = rows(dpi);
            assert!(r.name < r.version, "dpi={dpi}");
            assert!(r.version < r.build, "dpi={dpi}");
            assert!(r.build < r.repository, "dpi={dpi}");
            assert!(r.repository < r.license, "dpi={dpi}");
            assert!(r.license < r.button_area_top, "dpi={dpi}");
            assert!(
                r.button_area_top < client_height(dpi),
                "ボタン帯はクライアント内に収まるべき dpi={dpi}"
            );
        }
    }

    /// ボタンは左から「リポジトリを開く」「閉じる」の順に重ならず並び、右端の余白を守ること。
    #[test]
    fn buttons_are_right_aligned_without_overlap() {
        for dpi in [96u32, 144, 192] {
            let s = |v: i32| scale_to_dpi(v, dpi);
            let (open_x, close_x) = button_x(dpi);
            assert!(
                open_x + s(OPEN_REPO_BUTTON_WIDTH) <= close_x,
                "ボタン同士が重なっている dpi={dpi}"
            );
            assert_eq!(
                close_x + s(BUTTON_WIDTH),
                s(DIALOG_WIDTH) - s(MARGIN_RIGHT),
                "右端の余白が崩れている dpi={dpi}"
            );
            assert!(open_x >= s(MARGIN), "左マージンを割っている dpi={dpi}");
        }
    }
}
