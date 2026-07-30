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

### 1.3 実行時の Theme / ColorTokens

| 型 | 役割 |
| --- | --- |
| `Theme` | 実行時のテーマ情報（`mode`, `font_family`, `font_size`, `dpi`）と現在の `ColorTokens`。`ThemeConfig` から `Theme::new()` で構築 |
| `ColorTokens` | **アプリ内の描画色の単一ソース**（`theme/color_tokens.rs`）。ライト/ダークは Fluent 実値を不透明な下地へ事前合成して作り、ハイコントラストは `SystemColors` から作る（§2.5） |
| `TabColors` / `CommandBarColors` / `BreadcrumbColors` / `DriveBarColors` | 各コンポーネントの配色。いずれも `from_tokens(&ColorTokens)` による薄い導出ビュー |
| `TipPalette` / `ToastColors` / `PreviewColors` | 同じく `from_tokens(&ColorTokens)` の導出ビュー。自前描画のポップアップ・ペイン（InfoTip #896 / トースト #1108 / プレビュー #1109）は `theme.rs` ではなく各コンポーネント側に配色型を持つ |

---

## 2. theme.rs の責務

カラーパレット・フォント生成・ダークモード適用をまとめる。

| メソッド | 役割 |
| --- | --- |
| `Theme::new(config)` | `ThemeConfig` から実行時 `Theme` を構築 |
| `scale(v)` | 96 DPI 基準値を現在 DPI へスケール |
| `create_font(...)` | フォント・サイズ・DPI から `HFONT` を生成（テキスト用） |
| `create_text_font(style)` | タイプランプの `TextStyle` に沿った `HFONT` を生成 |
| `create_system_menu_font(...)` | システムメニューフォント（ツールバー用）を生成 |
| `colors()` | 現在の `ColorTokens`。アプリ内の描画色はすべてここから導出する |
| `refresh_colors()` | モード・アクセント・ハイコントラストを読み直してトークンを再構築 |
| `tab_colors()` / `command_bar_colors()` / `breadcrumb_colors()` / `drive_bar_colors()` | トークンから各コンポーネントの配色を導出 |
| `apply_dark_mode_to_window(hwnd)` | `SetWindowTheme` でコントロールにダークモードを適用 |
| `apply_window_frame_attributes(hwnd, header_height, extend)` | タイトルバーの明暗（`DWMWA_USE_IMMERSIVE_DARK_MODE`）と Mica（`DWMWA_SYSTEMBACKDROP_TYPE`）＋ヘッダー帯のフレーム延長。戻り値は Mica の受理可否 |
| `get_current_mode()` | 実効モード。`System` はレジストリから解決し、ハイコントラスト中は常に `Light` |
| `is_high_contrast()` | 最後の `refresh_colors()` 時点でハイコントラストだったか |

`is_system_dark_mode()` は
`HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize` の
`AppsUseLightTheme`（0=ダーク, 1=ライト）を読み、OS のダークモード状態を判定する。`System` モードでは
この値を**毎回動的に読む**。

---

## 2.5 ハイコントラスト（#905）

`is_high_contrast()`（`SPI_GETHIGHCONTRAST` の `HCF_HIGHCONTRASTON`）が真のとき、アプリは
Fluent の自前パレットを捨ててシステム配色へ切り替える。判定に `HCF_AVAILABLE`（＝切替可能）は
使わない。問い合わせに失敗した場合は**無効扱い**へ落とす。

### 2.5.1 パレット

`ColorTokens::high_contrast(SystemColors)` が `GetSysColor` の写しだけからトークンを組む。
規則はひとつ、**合成（半透明の重ね）を通さない**こと。淡色・ベール・アクセント淡色はいずれも
コントラストを下げる方向の道具なので、経路ごと使わない。

| トークン群 | ハイコントラストでの値 |
| --- | --- |
| 面（`solid_background_base` / `layer_fill_default`） | `COLOR_WINDOW` |
| 文字（`text_primary` / `text_secondary`） | `COLOR_WINDOWTEXT`（補助テキストも弱めない） |
| 無効な文字（`text_disabled`） | `COLOR_GRAYTEXT` |
| 線（`divider_stroke_default` / `control_stroke_*` / `focus_stroke`） | `COLOR_WINDOWTEXT` |
| 選択（`selection_fill` 系・`accent_fill_default`） | `COLOR_HIGHLIGHT` |
| 選択の文字（`selection_text`） | `COLOR_HIGHLIGHTTEXT` |
| hover の枠（`hover_stroke`） | `COLOR_HOTLIGHT` |
| hover の面（`list_hover_fill` / `subtle_fill_*`） | 地と同色（＝塗っても何も出ない） |
| 状態を示す 4 色（`system_fill_critical` / `success` / `caution` / `attention`） | 4 本とも `COLOR_HOTLIGHT`（＝色では分かれない） |

`SystemFillColor*` の 4 本（WinUI の InfoBar / InfoBadge と同じ用途。ライト / ダークは対の実値を持つ）は、ハイコントラストでは同値へ潰してあります。「見える／見えない」の 2 値で組まれた配色に、4 種を塗り分ける中間色が無いためです。この 4 色に頼る表現は**色以外の軸**で区別を作る必要があり、トースト（#1108）は種別グリフの形で区別しています。

`SystemColors` を引数に切り出しているのは、`ColorTokens::high_contrast` を純関数に保って
ハイコントラストでない開発機／CI でも導出規則を検証できるようにするため。

選択はアクティブ／非アクティブペインを区別しない。ハイコントラストの配色は「見える／見えない」の
2 値で組まれていて、淡くした中間色を作れないため。

`selection_text` はライト／ダークでは `text_primary` と同値になる（Explorer 実測どおり選択で
文字色を変えない, #731）。したがってこのトークンの追加でライト／ダークの見た目は変わらない。

### 2.5.2 装飾の無効化

| 装飾 | ハイコントラストでの扱い |
| --- | --- |
| Mica（`DWMWA_SYSTEMBACKDROP_TYPE` ＋フレーム延長） | 張らない。`apply_window_frame_attributes` が延長 0 で `false` を返し、非対応 OS と同じ不透明帯へ落ちる |
| 角丸（バックプレート・タブ上辺・DriveBar の島） | 半径 0 |
| hover / pressed のバックプレート（ツールバー・パンくず・タブ・DriveBar・一覧の未選択行） | 塗らず、`hover_stroke` の 1px 枠で示す |
| 選択行 / 選択タブ | 面は残す（`COLOR_HIGHLIGHT`）。前景は `selection_text` / `tab_selected_text_color` へ切り替える |
| フォーカス枠 | `COLOR_WINDOWTEXT` の実線・半径 0 |
| トーストの種別アクセントバー（#1108） | 描かない。同じ位置に種別グリフを `COLOR_WINDOWTEXT` で描き、色ではなく形で区別する |
| メニュー項目のアイコン（#678） | 付けない。`MenuIconStyle::from_tokens` が `None` を返し、項目は文言・ID・動作を変えずに素の項目になる（#1110。理由は 2.5.5） |

hover を枠にするのは、**前景色を差し替えられない箇所があるため**。ツールバーのアイコンは
`apply_theme` の時点で色を焼き込んだ `HICON` で、面を `COLOR_HIGHLIGHT` で塗るとグリフだけ
取り残されてコントラストが崩れる。一覧の行テキストも、デコレータ（#887）が色を上書きしうる以上、
面に合わせて前景を選び直せる保証がない。選択だけは「どれを選んでいるか」を面でしか表せないため
例外とし、前景を選択用の色へ切り替えて成立させる。

### 2.5.3 システムコントロール

`get_current_mode()` がハイコントラスト中に `Light` を返すことで、以下が一括で抑止される。
結果としてアドレスバー（COMBOBOX）・ステータスバー・メニューは **OS のハイコントラストテーマ**で
描かれる。

- タイトルバーの `DWMWA_USE_IMMERSIVE_DARK_MODE`
- `SetWindowTheme(DarkMode_*)`（`apply_dark_mode_to_window` / `AddressBar::apply_dark_mode`）
- `SetPreferredAppMode`（`LayoutController` がハイコントラスト中は `FORCE_LIGHT` を渡す）

ダイアログ群（#903）にハイコントラスト専用の分岐は無い。`DialogPalette` のライト分岐が
`GetSysColor` の写しそのもので、ハイコントラストではその戻り値が正解の配色になるため。
`dialog_theme` 側で要るのは 2 点だけ:

1. `resolve_is_dark(mode, high_contrast)` がハイコントラスト中は設定が `Dark` でも `false` を返す
2. `publish()` がハイコントラストの出入りで `Surface` を作り直す（ブラシに `GetSysColor` の値が
   焼き付いているため、作り直さないと旧配色のまま残る）

### 2.5.4 動的切替

`main_window/layout.rs` が次の 3 経路から `LayoutController::apply_theme_all` を呼ぶ。
`apply_theme_all` は冪等なので、同じ切替で複数届いても構わない。

| メッセージ | 契機 |
| --- | --- |
| `WM_SETTINGCHANGE` + `wparam == SPI_SETHIGHCONTRAST` | ハイコントラストの切替（lparam に文字列は付かない） |
| `WM_THEMECHANGED` | テーマ入れ替え（ハイコントラストの出入りに伴う） |
| `WM_SETTINGCHANGE` + lparam `"ImmersiveColorSet"` | ライト/ダーク・アクセントの変更 |

### 2.5.5 メニュー項目のアイコンとハイライト（#1110）

メニュー項目のアイコン（#678）は色を焼き込んだビットマップを `MENUITEMINFO::hbmpItem` へ渡す。
標準の `TrackPopupMenu` では**項目の描画状態を取れない**ため、OS が選択中の項目に敷く地に合わせて
色を出し分けられない。成立するかは「非選択の地」と「選択中の地」がどれだけ離れているかで決まる。

| テーマ | 非選択の地 | 選択中の地 | `text_primary` のコントラスト |
| --- | --- | --- | --- |
| ライト | `#F9F9F9` | `#F0F0F0` | `#1A1A1A` で 15.27:1 |
| ダーク | `#2C2C2C` | `#353535` | `#FFFFFF` で約 12:1 |
| ハイコントラスト（砂漠） | `COLOR_MENU` | `COLOR_HIGHLIGHT` = `#903909` | `#3D3D3D` で判別不能 |

ライト／ダークは Win11 の immersive メニューテーマが hot 状態に**淡いグレー**を敷くだけ（アクセント色
ではない）なので、2 つの地がほぼ同色で 1 色のまま成立する。ハイコントラストだけは両者が最大限に
離れており、**静的な 1 色ではどちらの状態も満たせない**。よって `MenuIconStyle::from_tokens` は
ハイコントラストで `None` を返し、アイコンを付けない（見えないアイコンがあるより良い）。項目の
文言・ID・動作は変わらない。

項目の状態に応じて描き分ける本格対応は #853（コンテキストメニューの自前ポップアップ化）の領分。
`hbmpItem = HBMMENU_CALLBACK` で描画だけ引き取る案は、`WM_DRAWITEM`（`wParam == 0`）を
シェルコンテキストメニュー（#797）への転送が先に飲むため、そのままでは自前項目の描画を奪われる。

### 2.5.6 既知の限界

- プレビューペインで `IPreviewHandler`（#849）がホストする実プレビュー内容（PDF 等）の配色は
  ハンドラー側の領分。ホストが描くプレースホルダーは追随する（#1109）。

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

1. `theme.refresh_colors()` でカラートークンを組み直す（ダーク/ライト・アクセント・
   ハイコントラストをここで読み直す）
2. `dark_mode::set_preferred_app_mode()` / `flush_menu_themes()` でアプリ全体ポリシーとメニューを更新
3. `dialog_theme::publish()` でダイアログ側（#903）へ設定モードとアクセントを流し込む
4. `theme.apply_window_frame_attributes()` でタイトルバーの明暗と Mica（ヘッダー帯のフレーム延長）を切替
5. 既存フォントを破棄し、`create_font()` / `create_system_menu_font()` / `create_text_font()` で再生成
6. 各コントロール（ListView / TabControl / TreeView / StatusBar / AddressBar / Breadcrumb /
   Toolbar / DriveBar）へ配色・フォントを適用
7. 自前描画で `HWND` を別に持つもの（トースト #1108 / プレビューホスト #1109）へ配色を配る。
   親クライアント領域の無効化は子ウィンドウへ伝播しないため、受け取った側が自身を無効化する

これにより、再起動なしでアプリ全体のテーマが切り替わる。**起動時・設定適用・システム設定変更
（ライト/ダーク・アクセント・ハイコントラスト）・DPI 変更のすべてがこの 1 点を通る。**

---

## 6. 関連ドキュメント

- [UI 仕様（レイアウト）](layout.md) — 外観・テーマ・フォントの概要
