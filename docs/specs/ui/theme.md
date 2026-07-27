# テーマ / ダークモード 詳細仕様

NextFiler の外観テーマ（ライト / ダーク / システム追従）とフォント、および Win32 へのダークモード適用の仕様。

---

## 1. データモデル

### 1.1 ThemeMode

`src/presentation/theme.rs` に定義されるテーマ種別:

```rust
pub enum ThemeMode {
    System,  // OS のライト/ダーク設定に追従（既定）
    Light,
    Dark,
}
```

文字列 `"light"` / `"dark"` / その他 → `System` として `From<&str>` で変換する。

### 1.2 ThemeConfig（永続化）

`src/domain/config.rs` の `AppConfig::theme: Option<ThemeConfig>` に保持する:

```rust
pub struct ThemeConfig {
    pub mode: String,                // "system" | "light" | "dark"
    pub font_family: Option<String>, // None ならタイプランプ既定の面
    pub font_size: Option<i32>,      // pt 指定。None ならタイプランプ既定の px サイズ
}
```

TOML 表現例:

```toml
[theme]
mode = "dark"
font_family = "Consolas"
font_size = 12
```

`theme` が `None` の場合は既定値（`mode="system"`, フォント未指定）で動作する。

`font_family` / `font_size` が未指定のときは Windows 11 のタイプランプ既定を使う
（`presentation/theme/typography.rs`）。面は用途に応じて `Segoe UI Variable Text`（本文・
リスト・ツリー）/ `Segoe UI Variable Small`（補助情報・ステータスバー）で、これらが搭載されない
環境（Windows 10 等）では `Segoe UI` へフォールバックする。サイズは 96 DPI 基準の px 指定で
本文 14px / 補助 12px。ユーザーが `font_size` を指定した場合のみ **pt** として解釈する
（px 既定と pt 指定で換算式が異なる）。

### 1.3 実行時の Theme / TabColors

| 型 | 役割 |
| --- | --- |
| `Theme` | 実行時のテーマ情報（`mode`, `font_family`, `font_size`, `dpi`）。`ThemeConfig` から `Theme::new()` で構築 |
| `TabColors` | タブの配色（選択/通常/ホバー背景・文字色・閉じるボタン色・区切り色）。`light()` / `dark()` で具体値を返す |

---

## 2. theme.rs の責務

カラーパレット・フォント生成・ダークモード適用をまとめる。

| メソッド | 役割 |
| --- | --- |
| `Theme::new(config)` | `ThemeConfig` から実行時 `Theme` を構築 |
| `scale(v)` | 96 DPI 基準値を現在 DPI へスケール |
| `create_font(...)` | フォント・サイズ・DPI から `HFONT` を生成（テキスト用） |
| `create_system_menu_font(...)` | システムメニューフォント（ツールバー用）を生成 |
| `tab_colors()` | 現在モードに応じた `TabColors` を返す |
| `apply_dark_mode_to_window(hwnd)` | `SetWindowTheme` でコントロールにダークモードを適用 |
| `apply_dark_titlebar(hwnd)` | `DwmSetWindowAttribute(DWMWA_USE_IMMERSIVE_DARK_MODE)` でタイトルバーを切替 |
| `get_current_mode()` | `System` のときはレジストリから実際の設定を解決 |

`is_system_dark_mode()` は
`HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize` の
`AppsUseLightTheme`（0=ダーク, 1=ライト）を読み、OS のダークモード状態を判定する。`System` モードでは
この値を**毎回動的に読む**。

---

## 3. dark_mode.rs の責務

`src/presentation/dark_mode.rs`。`uxtheme.dll` の**非公開（序数）API** をラップする。

| 序数 | 関数 | 用途 |
| --- | --- | --- |
| 104 | `RefreshImmersiveColorPolicyState` | カラーポリシー状態のリセット |
| 133 | `AllowDarkModeForWindow` | ウィンドウ/コントロールへのダークモード許可 |
| 135 | `SetPreferredAppMode` | アプリ全体のダークモード追従ポリシー設定 |
| 136 | `FlushMenuThemes` | メニューテーマのフラッシュ |

`SetPreferredAppMode` のモード値:

```rust
pub mod app_mode {
    pub const DEFAULT: i32 = 0;     // ライト扱い
    pub const ALLOW_DARK: i32 = 1;  // システム設定に追従（推奨）
    pub const FORCE_DARK: i32 = 2;  // 常にダーク
    pub const FORCE_LIGHT: i32 = 3; // 常にライト
}
```

`uxtheme.dll` のハンドルと関数ポインタは `OnceLock` でキャッシュする。主な公開関数は
`set_preferred_app_mode()`（起動時に 1 回）、`allow_dark_mode_for_window()`（`SetWindowTheme` の前）、
`flush_menu_themes()`（モード変更後）。

---

## 4. テーマ状態の保持（theme_state.rs）

`src/presentation/windows/window_state/theme_state.rs`:

```rust
pub struct ThemeState {
    pub theme: Theme,              // 実行時テーマ
    pub language: Option<String>,  // 現在の言語設定
    pub h_font: Option<HFONT>,     // UI テキスト用フォント
    pub ui_font: Option<HFONT>,    // システムメニュー（ツールバー）用フォント
}
```

`update_dpi(dpi)` で `theme.dpi` を更新し、フォント再生成に備える。

---

## 5. 設定変更と即時反映フロー

### 5.1 テーマパネル

`src/presentation/dialogs/settings_dialog/panel_theme.rs`。System / Light / Dark のラジオボタンで構成。
初期状態は `config.theme.mode` を読んで該当ボタンをチェックする。OK まで設定には反映しない。

### 5.2 反映の流れ

```text
1. 設定ダイアログ OK
     panel_theme::read_theme_mode(...) で "system"|"light"|"dark" を取得
     config.theme.mode を更新 → config_repository で TOML 保存
2. post_app_message(main_window, AppMessage::SettingsChanged)   // WM_APP_DISPATCH で搬送
3. メインウィンドウ（main_window/app_messages.rs）が受信
     config を再ロード → Theme::new(&config.theme) で再構築
     ThemeState.theme に反映
     LayoutController::apply_theme_all(state, hwnd)
```

`apply_theme_all`（`window_state/layout_controller.rs`）が行う処理:

1. `dark_mode::set_preferred_app_mode()` / `flush_menu_themes()` でアプリ全体ポリシーとメニューを更新
2. `theme.apply_dark_titlebar()` でタイトルバーを切替
3. 既存フォントを破棄し、`create_font()` / `create_system_menu_font()` で再生成
4. 各コントロール（ListView / TabControl / TreeView / StatusBar / AddressBar / Toolbar / DriveBar）へ
   配色・フォントを適用

これにより、再起動なしでアプリ全体のテーマが切り替わる。

---

## 6. 関連ドキュメント

- [UI 仕様（レイアウト）](layout.md) — 外観・テーマ・フォントの概要
