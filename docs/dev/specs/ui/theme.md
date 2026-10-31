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
    pub backdrop: String,            // "auto" | "off"（#1421, §2.7）
    pub animations: String,          // "auto" | "off"（#1421, §5.5.5）
    pub alternating_rows: bool,      // 詳細表示の交互行色（#1430）。既定 false
    pub alternating_row_light: Option<String>, // 帯色のライト用上書き "#RRGGBB"
    pub alternating_row_dark: Option<String>,  // 帯色のダーク用上書き "#RRGGBB"
}
```

TOML 表現例:

```toml
[theme]
mode = "dark"
font_family = "Consolas"
font_size = 12
backdrop = "auto"
animations = "auto"
alternating_rows = false
# alternating_row_light = "#F0F0F0"   # 省略するとトークンからの導出色
# alternating_row_dark = "#2A2A2A"
```

`theme` が `None` の場合は既定値（`mode="system"`, フォント未指定, 描画効果は `"auto"`）で
動作する。`backdrop` / `animations` は **`"off"`（大小文字は無視）だけが無効**で、空文字・
`"auto"`・未知の綴りはすべて自動判定へ倒す（`mode` が未知の文字列を `System` へ倒すのと同じ
規約。解決は `ThemeConfig::backdrop_allowed` / `animations_allowed` の 2 つだけが持つ）。

`alternating_rows`（#1430）は詳細（List）表示で 1 行おきに帯を敷くか。**既定はオフ**で、素の `bool`
なので `[theme]` に必ず書き出される（`Option<bool>` にしないのは、オンからオフへ戻したときにキーごと
消えて旧 `true` が生き残る事故を型で防ぐため）。`alternating_row_light` / `alternating_row_dark` は
帯の色を `"#RRGGBB"` で上書きし、`None` はトークンの `list_alternating_fill`。読めない値はそのキー
だけを捨てて導出色へ落ちる。実際に敷く色は `Theme::alternating_row_fill`（§2）が決め、
ハイコントラストでは常に敷かない（§2.5.1 / §2.5.2）。キーの詳細は
[設定 1.24](../operations/configuration.md#124-alternating-row-color-alternating_rows)。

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
| `TabColors` / `CommandBarColors` / `BreadcrumbColors` / `DriveBarColors` / `HomeColors` | 各コンポーネントの配色。いずれも `from_tokens(&ColorTokens)` による薄い導出ビュー。この 5 つだけは `theme.rs` に同居し、`Theme` のアクセサ（`tab_colors()` / `home_colors()` など）から取る。`HomeColors` はホーム画面（#681）のカード用で、面は `card_fill_*`、ページの地はリスト本体と同じ `layer_fill_default` |
| `Palette` | 一覧ビュー（`itemviews/item_list_view.rs`）の行・ヘッダー配色。list / tree の両モードを 1 つの型で賄う（`tree_sel_*` を併せ持つ）。ビューの内部でしか使わないため型も `from_tokens` も非公開 |
| `TipPalette` / `ToastColors` / `PreviewColors` | 同じく `from_tokens(&ColorTokens)` の導出ビュー。自前描画のポップアップ・ペイン（InfoTip #896 / トースト #1108 / プレビュー #1109）は `theme.rs` ではなく各コンポーネント側に配色型を持ち、`apply_theme_all` が各 `HWND` へ配る（§5.2） |
| `MenuIconStyle` | メニュー項目アイコン（#678）のグリフ色とキャンバス寸法（`components/menu_builder.rs`）。**`from_tokens` が `Option` を返す唯一の導出**で、ハイコントラストでは `None`＝アイコンを付けない（#1110, §2.5.5）。`TrackPopupMenu` へ落ちる経路専用（#853 以降） |
| `MenuPopupStyle` / `MenuColors` | 自前ポップアップメニュー（#853）のテーマ（`components/popup_menu.rs`）。前者は `ColorTokens` + DPI を運ぶ `Copy` な値で、`MenuBuilder::with_style` に渡す。後者が地・枠・ホバー・区切り線の導出規則を持ち、**項目の状態（有効/選択中）で前景色を出し分ける唯一の配色型**（[popup_menu.md](popup_menu.md)） |

---

## 2. theme モジュールの構成と責務

配色・フォント生成・ダークモード適用をまとめる。単一ファイルではなく、`theme.rs` と
`theme/` サブモジュールに分かれる。

| ファイル | 持ち物 |
| --- | --- |
| `theme.rs` | `ThemeMode` / `Theme`（実行時状態と Win32 への適用）、`theme.rs` に同居する 5 つの配色ビュー（`TabColors` / `CommandBarColors` / `BreadcrumbColors` / `DriveBarColors` / `HomeColors`）、システム状態の判定（`is_system_dark_mode()` / `is_high_contrast()` / `effective_mode()`） |
| `theme/color_tokens.rs` | `ColorTokens`（描画色の単一ソース）と `AccentColors` / `SystemColors` / `system_accent()`、および合成ヘルパー（#671） |
| `theme/typography.rs` | `TextStyle`（Windows 11 タイプランプ）と `create_font()`。フェイス搭載判定とフォールバックもここ（#673） |

`AccentColors` / `ColorTokens` / `SystemColors` / `TextStyle` は `theme.rs` が `pub use` で
再エクスポートするため、利用側は `presentation::theme::` から直接使える。

`Theme` のメソッド:

| メソッド | 役割 |
| --- | --- |
| `Theme::new(config)` | `ThemeConfig` から実行時 `Theme` を構築。末尾で `refresh_colors()` を呼ぶ |
| `scale(v)` | 96 DPI 基準値を現在 DPI へスケール |
| `dpi()` | 現在の DPI（`scale` の逆算などに使う） |
| `create_font()` | 本文（`TextStyle::Body`）の `HFONT` を生成。メイン UI（リスト・ツリー・アドレスバー等）用 |
| `create_text_font(style)` | タイプランプの `TextStyle` に沿った `HFONT` を生成 |
| `create_system_menu_font()` | システムメニューフォント（`NONCLIENTMETRICSW::lfMenuFont`）を現在 DPI へ再スケールして生成 |
| `colors()` | 現在の `ColorTokens`。アプリ内の描画色はすべてここから導出する |
| `refresh_colors()` | モード・アクセント・ハイコントラストを読み直してトークンを再構築 |
| `tab_colors()` / `command_bar_colors()` / `breadcrumb_colors()` / `drive_bar_colors()` / `home_colors()` | トークンから各コンポーネントの配色を導出 |
| `backdrop_requested()` | 半透明のシステムバックドロップを**要求してよいか**（#1421）。`backdrop_allowed && !high_contrast`。メインウィンドウの Mica とポップアップメニューの Acrylic（`MenuPopupStyle::backdrop`）が同じ 1 つの判定を見る。真でも OS が受理するとは限らない（§2.7） |
| `animations_allowed()` | 利用者がアプリ内アニメーションを許しているか（`[theme] animations`、#1421）。実際に動くかはシステム設定にも依り、掛け合わせた結論は `motion::animations_enabled` が持つ（§5.5.5） |
| `alternating_row_fill()` | 詳細表示の交互行の帯色（#1430）。`None` は帯を描かない（設定オフ・ハイコントラスト）。ダーク／ライトで上書き色を選び、無ければ `list_alternating_fill` |
| `is_dark()` | 実効モードが暗色か。`get_current_mode()` がハイコントラスト中に `Light` を返すので、ハイコントラストでは暗色化しない |
| `apply_dark_mode_to_window(hwnd)` | `SetWindowTheme` でコントロールにダークモードを適用 |
| `apply_window_frame_attributes(hwnd, header_height, extend)` | タイトルバーの明暗（`DWMWA_USE_IMMERSIVE_DARK_MODE`）と Mica（`DWMWA_SYSTEMBACKDROP_TYPE`）＋ヘッダー帯のフレーム延長。戻り値は Mica の受理可否 |
| `set_header_frame_extension(hwnd, top)` | フレーム延長量だけを 0↔帯高さで切り替える軽い入口（#833）。DWM 属性は触らず、Mica 受理可否の再問い合わせもしない |
| `get_current_mode()` | 実効モード。`System` はレジストリから解決し、ハイコントラスト中は常に `Light` |
| `is_high_contrast()` | 最後の `refresh_colors()` 時点でハイコントラストだったか |

フォント生成 3 種はいずれも**呼び出し元が `DeleteObject` で解放する責任**を持つ
（`apply_theme_all` は差し替え前に旧ハンドルを破棄する。§5.2）。

`is_system_dark_mode()` は
`HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize` の
`AppsUseLightTheme`（0=ダーク, 1=ライト）を読み、OS のダークモード状態を判定する。読みは
`infrastructure::registry::RegKey` 経由（#1071）で、キーが開けない・値が無い・型が違う場合は
**ライト扱い**へ落とす（Windows 側の既定＝値未設定はライト、と一致させるため）。`System` モードでは
この値を**毎回動的に読む**。

設定モード・ハイコントラスト・OS のダーク設定から実効モードを決める規則そのものは、
`Theme` から切り出した純関数 `effective_mode(mode, high_contrast, system_dark)` に置いてある。
ハイコントラストは OS 設定なのでテストから作れないが、決定規則はこの関数で固定できる（#905）。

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
| 選択の面（`selection_fill` 系・`tree_selection_*`・`accent_fill_default`） | `COLOR_HIGHLIGHT` |
| 選択面の上の前景（`selection_text` / `selection_stroke`） | `COLOR_HIGHLIGHTTEXT`（枠も、自分が乗る面ではなくその面の文字色から採る） |
| hover の枠（`hover_stroke`） | `COLOR_HOTLIGHT` |
| hover の面（`list_hover_fill` / `subtle_fill_*`） | 地と同色（＝塗っても何も出ない） |
| 交互行色の帯（`list_alternating_fill`, #1430） | 地と同色。そもそも `Theme::alternating_row_fill` が `None` を返して描かないが、塗る経路が残っても「何も出ない」側へ倒す |
| 状態を示す 4 色（`system_fill_critical` / `success` / `caution` / `attention`） | 4 本とも `COLOR_HOTLIGHT`（＝色では分かれない） |
| 入力欄の島の面（`input_field_fill` / `input_field_hover_fill` / `input_field_pressed_fill`, #2609） | 3 本とも `COLOR_WINDOW`（編集時の COMBOBOX がハイコントラストで描かれる色。hover / pressed は面でなく枠で示すので面は地のまま） |
| ホーム画面のカードの面（`card_fill_default` / `card_fill_secondary`, #681） | `COLOR_WINDOW`（面の濃淡で示さず、`control_stroke_default` の枠だけで見せる） |
| 検索一致範囲の強調（`search_match_fill`, #1469） | 塗らない。一致範囲の下に現在の文字色で下線を引く（色でなく形で区別する） |
| 一致位置マーカー（`search_marker_fill`, #2294） | `COLOR_WINDOWTEXT`。ハイコントラストでも塗る（描画側が帯の地を背景色で塗ってから描くので、その上で必ず見える文字色にする） |

`SystemFillColor*` の 4 本（WinUI の InfoBar / InfoBadge と同じ用途。ライト / ダークは対の実値を持つ）は、ハイコントラストでは同値へ潰してあります。「見える／見えない」の 2 値で組まれた配色に、4 種を塗り分ける中間色が無いためです。この 4 色に頼る表現は**色以外の軸**で区別を作る必要があり、トースト（#1108）は種別グリフの形で区別しています。

アクセント 7 色（`accent`）はハイコントラストでは参照しない。型を満たすために既定値
（`AccentColors::DEFAULT`）を入れてあるだけで、この配色から色は生まれない。

`SystemColors` を引数に切り出しているのは、`ColorTokens::high_contrast` を純関数に保って
ハイコントラストでない開発機／CI でも導出規則を検証できるようにするため。

選択はアクティブ／非アクティブペインを区別しない。ハイコントラストの配色は「見える／見えない」の
2 値で組まれていて、淡くした中間色を作れないため。

同じ理由で、**非アクティブペインの減光（#1429）もハイコントラストでは効かない**。設定
（`[panes] dim_inactive`）がオンでも、`apply_theme_all` が減光量を 0 にして各ビューへ配る。
地色を半透明で重ねる装飾なので、この配色では区別の手掛かりを増やさずコントラストだけを削る。
ライト／ダークでは既定オフのオプトインで、どちらのペインが操作対象かの手掛かりを
フォーカス枠と選択色に足す（詳細は[設定 1.11](../operations/configuration.md#111-how-panes-are-shown-panes)）。

`selection_text` はライト／ダークでは `text_primary` と同値になる（Explorer 実測どおり選択で
文字色を変えない, #731）。したがってこのトークンの追加でライト／ダークの見た目は変わらない。

### 2.5.2 装飾の無効化

| 装飾 | ハイコントラストでの扱い |
| --- | --- |
| Mica（`DWMWA_SYSTEMBACKDROP_TYPE` ＋フレーム延長） | 張らない。`apply_window_frame_attributes` が延長 0 で `false` を返し、非対応 OS と同じ不透明帯へ落ちる（設定 `backdrop = "off"` も同じ経路。§2.7） |
| ポップアップメニューの Acrylic（#853） | 張らない。`MenuPopupStyle::backdrop` が偽になり、地を不透明で塗る（同上） |
| 角丸（バックプレート・タブ上辺・DriveBar の島・パンくずの島） | 半径 0 |
| パンくずの島（#2609） | 面は `COLOR_WINDOW`。hover は面を変えず、帯全体の hover 中だけ枠を `hover_stroke` にする（DriveBar と同じ規則。§5.5.4 の ID 2） |
| 検索一致範囲の強調（#1469） | 塗らず、一致範囲の下に現在の文字色で下線を引く |
| hover / pressed のバックプレート（ツールバー・パンくず・タブ・DriveBar・一覧の未選択行） | 塗らず、`hover_stroke` の 1px 枠で示す |
| 選択行 / 選択タブ | 面は残す（`COLOR_HIGHLIGHT`）。前景は `selection_text` / `tab_selected_text_color` へ切り替える |
| 交互行色（#1430、オプトイン） | 敷かない。設定でオンにしていても、色を明示的に書いてあっても同じ（`Theme::alternating_row_fill` が `None`）。淡い帯は行を追う手掛かりを増やさずコントラストだけを削る |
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
- `SetWindowTheme(DarkMode_*)`（`apply_dark_mode_to_window` / `AddressBarOperation::apply_field_theme`）
- `SetPreferredAppMode`（`LayoutController` がハイコントラスト中は `FORCE_LIGHT` を渡す）

ダイアログ群（#903）にハイコントラスト専用の分岐は無い。`DialogPalette` のライト分岐が
`GetSysColor` の写しそのもので、ハイコントラストではその戻り値が正解の配色になるため。
`dialog_theme` 側で要るのは 2 点だけ:

1. `resolve_is_dark(mode, high_contrast)` がハイコントラスト中は設定が `Dark` でも `false` を返す
2. `publish()` がハイコントラストの出入りで `Surface` を作り直す（ブラシに `GetSysColor` の値が
   焼き付いているため、作り直さないと旧配色のまま残る）

### 2.5.4 動的切替

配色の切替は `main_window/layout.rs` の次の 3 経路が `LayoutController::apply_theme_all` を呼ぶ
（同ファイルにはこのほかに `WM_DPICHANGED` の経路もある）。`apply_theme_all` は冪等なので、
同じ切替で複数届いても構わない。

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

`hbmpItem = HBMMENU_CALLBACK` で描画だけ引き取る案は、`WM_DRAWITEM`（`wParam == 0`）を
シェルコンテキストメニュー（#797）への転送が先に飲むため、そのままでは自前項目の描画を奪われる。

**#853 で自前ポップアップ（[popup_menu.md](popup_menu.md)）へ移り、この制約は解けた。** 描画を
自分で持つので項目の状態を知っており、ハイコントラストでは選択中だけ前景を `selection_text`
（`COLOR_HIGHLIGHTTEXT`）へ差し替えてアイコンを出せる（`MenuColors::foreground`）。上記の
`MenuIconStyle` は、スタイル未指定・ウィンドウ生成失敗で `TrackPopupMenu` へ落ちる経路のために
残っている——**そちらは今も 1 色しか置けないので、`None` を返す規則も据え置き**。

### 2.5.6 既知の限界

- プレビューペインで `IPreviewHandler`（#849）がホストする実プレビュー内容（PDF 等）の配色は
  ハンドラー側の領分。ホストが描くプレースホルダーは追随する（#1109）。

---

## 2.7 描画効果の手動制御（#1421）

2.5.2 と 5.5.5 の無効化は**自動判定**（ハイコントラスト・OS の対応可否・システムのアニメーション
設定）で、利用者が手で切る口は無かった。`[theme] backdrop` / `[theme] animations`（1.2）は
そこへ「張れるのに張らない」を足す。描画が乱れる環境・低スペック機・リモートデスクトップ
のための逃げ道で、**既定 `"auto"` は現行の挙動そのまま**。

| 設定 | `"off"` で止まるもの | 判定を持つ場所 |
| --- | --- | --- |
| `backdrop` | メインウィンドウの Mica（#822）＋ヘッダー帯のフレーム延長、ポップアップメニューの Acrylic（#853） | `Theme::backdrop_requested()` |
| `animations` | hover のフェード（#682）、タブの読み込みスピナーの回転（#679） | `motion::animations_enabled()` |

**判定は 1 つずつしか置かない。**

- `Theme::backdrop_requested()` が「手動設定 ∧ ハイコントラストでない」を畳んで持ち、
  `apply_window_frame_attributes` と `MenuPopupStyle::from_theme` の両方がそこを見る。
  ハイコントラストを消費側で二重に見ると、片方だけ直したときに条件が割れる
  （Mica は切れたのにメニューだけ透ける、という状態を作らない）。
- アニメーションは `motion` にシステム設定とアプリ設定を**別々の写し**で持ち、
  `animations_enabled()` がその論理積を返す。1 つに畳むと `WM_SETTINGCHANGE` の
  `refresh_from_system` がアプリ設定を上書きし、OS のアクセント変更ひとつで
  「切ったはずのアニメーションが復活する」。

反映は再起動不要（5.2 の経路にそのまま乗る）。`backdrop` は `apply_theme_all` が
`apply_window_frame_attributes` を呼び直す時点で切り替わり（`DWMSBT_NONE` を明示的に入れるので、
実行中に切っても直前の `DWMSBT_MAINWINDOW` が残らない）、`animations` は同じ関数が
`motion::set_app_animations` へ流し込む。フェードの購読者は値を直接見るので配線は要らないが、
**タイマーを張り直す必要があるスピナーだけ**は値が変わったときに
`LayoutController::refresh_animation_setting` で配る。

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

`uxtheme.dll` のハンドルと関数ポインタは `OnceLock` でキャッシュする。公開関数は 3 本:

| 関数 | 呼ぶ場所 |
| --- | --- |
| `set_preferred_app_mode(mode)` | `main.rs` の起動処理（ウィンドウ生成前）と、以降は `apply_theme_all` が**毎回**（§5.2 の 2）。内部で `RefreshImmersiveColorPolicyState`（序数 104）も続けて呼ぶため、104 に単独のラッパーは無い |
| `allow_dark_mode_for_window(hwnd, allow)` | `SetWindowTheme` の前。主な呼び出し元は `Theme::apply_dark_mode_to_window` の中、`AddressBar`（`apply_field_theme`）、`ItemListView`、`dialog_theme`、`preview_host` の `find_bar` / `text_body`（網羅は呼び出し箇所の grep を正典とする） |
| `flush_menu_themes()` | モード変更後（`apply_theme_all`） |

---

## 4. テーマ状態の保持（theme_state.rs）

`src/presentation/windows/window_state/theme_state.rs`:

```rust
pub struct ThemeState {
    pub theme: Theme,                 // 実行時テーマ
    pub language: Option<String>,     // 現在の言語設定
    pub h_font: Option<HFONT>,        // 本文（Body 14px）。リスト・ツリー等
    pub ui_font: Option<HFONT>,       // システムメニュー（アドレスバー・ツールバー・パンくず・タブ）
    pub caption_font: Option<HFONT>,  // 補助情報（Caption 12px）。ステータスバー（#673）
}
```

`update_dpi(dpi)` で `theme.dpi` を更新し、フォント再生成に備える。3 本のフォントはいずれも
`apply_theme_all` が破棄→再生成する（§5.2 の 5）。

---

## 4.5 ダイアログの配色（dialog_theme.rs, #903）

`src/presentation/dialogs/` のダイアログは真の Win32 ダイアログではなく、自前クラスの
ポップアップウィンドウ。したがって `WM_CTLCOLORDLG` は飛ばず、地は `WNDCLASS.hbrBackground`
（`COLOR_WINDOW+1` 固定）で塗られてしまう。ダークモードは共通 wnd_proc が
①`WM_ERASEBKGND` を自前で塗る ②`WM_CTLCOLOR*` へ暗色ブラシを返す
③`WM_CREATE` 後に子コントロールへ `SetWindowTheme` を配る、の 3 点で実現する。
`dialog_theme.rs` はその配色（`DialogPalette`）とブラシを一元管理する。

ダイアログ側はメインウィンドウの `Theme` を持たないため、値は `publish(mode, accent)` で
モジュール内の `static` キャッシュへ流し込む（`apply_theme_all` の 3）。`accent` を引数で渡すのは、
問い合わせのたびに WinRT の `UISettings` を叩かずにトークンを組み直せるようにするため。

| 面 | 由来 |
| --- | --- |
| ダーク | `ColorTokens::new(true, accent)` から導出（メイン UI と同じトークン） |
| ライト | 現行描画が使っている `GetSysColor` の写しそのもの。既存ダイアログのレイアウトが白地（`COLOR_WINDOW`）前提で組まれているため、見た目を変えない |

配色はダイアログ単位で一律だが、**個々の STATIC だけ文字色を差し替える**口が 1 つある
（`DialogHandler::ctl_text_color`, #801）。上書き競合ダイアログが「新しい」「大きい」側の行を
`DialogPalette::emphasis`（ライト／ハイコントラストは `COLOR_HOTLIGHT`、ダークは
`system_fill_attention`）で描くために使う。共通 wnd_proc は `WM_CTLCOLORSTATIC` で
**`on_ctl_color` より先に**このフックを見る（後に置くとダークでは一律配色に食われ、
強調がライトでしか効かない）。地の色は差し替えられない —— 面を塗り分けると明暗と
ハイコントラストの両方で組み直しが要るため、上書きできるのは文字色だけに絞ってある。

**配色はフックの引数で渡す**（実装側で `palette_for` を呼び直させない）。モードが焼き付いて
いるのはメッセージを受けた側（ダイアログ本体かコンテナ）だけで、素の STATIC には焼き付いて
いない。子の HWND から解決すると凍結を無視して現在のシステム設定を読むため、開いたまま
テーマやハイコントラストを切り替えると、地と通常文字は作成時のままで強調文字だけが新しい
配色へ移り、読めない組み合わせになる。
なお強調の意味そのものはラベルの**文言**が担っており、色はその補助でしかない（§2.5.3 のとおり、
ハイコントラストでは色で区別させない）。

実効モード（`ThemeMode::System` の解決）を決めるのは `apply_to_dialog`、すなわち**ダイアログを
作る瞬間の 1 点だけ**。決めた値はウィンドウプロパティへ焼き付けられ、その窓が閉じるまで変わらない
（以後の描画は `palette_for(hwnd)` が凍結値を読む）。
問い合わせのたびに解決し直すと、開いたままの窓で地と `WM_CTLCOLOR*` だけが新モードへ動き、
`SetWindowTheme` を作成時にしか掛けていない子が旧モードで取り残されて混在する。凍結すれば
開いている窓は最後まで一貫し、**次に開いた窓から**新しいモードになる。ハイコントラストでの
振る舞いは §2.5.3 を参照。

### 4.5.1 ラジオボタンのラベルだけは自前で描く（#1671）

テーマ済みの `BUTTON` はラベルを自分で描き、その文字色を
`GetThemeColor(part, state, TMT_TEXTCOLOR)` から取る。ところが **`BP_RADIOBUTTON` パートは
この属性を持たない**。実測（144dpi / OS ライト / アクセント既定）:

| 開いたテーマ | `BP_CHECKBOX` の `TMT_TEXTCOLOR` | `BP_RADIOBUTTON` の同 |
| --- | --- | --- |
| `DarkMode_Explorer` | `#FFFFFF` | `E_ELEMENTNOTFOUND (0x80070490)` |
| `DarkMode_CFD` / `DarkMode_ItemsView` / `DarkMode` / `Explorer` / 既定 | — | `E_ELEMENTNOTFOUND` |

属性が無いと既定の黒へ落ちる。ライトではそれが正解なので露見しないが、ダークではラベルが
地（`#202020`）に沈んで読めなくなる。**ダーク固有の欠落ではなく、常設の構造がダークで初めて
牙を剥いた**形で、同じダイアログのチェックボックスと STATIC は白いまま——それが「ラジオだけ
黒い」という症状になる。

代替はすべて実測で潰してある:

| 手 | グリフ | ラベル |
| --- | --- | --- |
| `WM_CTLCOLORSTATIC` で文字色を渡す | ✅ | ❌ 黒のまま（テーマ済みボタンは DC の色を見ない） |
| `NM_CUSTOMDRAW` の `CDDS_PREPAINT` で `SetTextColor` → `CDRF_DODEFAULT` | ✅ | ❌ 黒のまま |
| `pszSubIdList` を差し替える / テーマを外す | ❌ 古典描画の白い丸 | ✅ |
| **グリフはテーマ・ラベルは自前** | ✅ | ✅ |

したがって `darken_control` は、ラジオにだけラベル描画のサブクラス
（`install_radio_label_subclass`）を重ねる。`WM_PAINT` と **`WM_PRINTCLIENT` の両方**で同じ絵を
描くのが要点で、後者を落とすと `PrintWindow` で撮った検証画像だけが既定描画（黒文字）になる。
グリフは `DrawThemeBackground(BP_RADIOBUTTON, state)` に描かせるので見た目は変わらない
（実測でも画素まで一致）。ラベルの左端はグリフ幅の 1/4 を足した位置で、これは OS の描画を
採寸して決めた（144dpi・グリフ幅 20px でラベル左端が +5px）。

`BS_PUSHLIKE` のラジオは対象外——押しボタンとして `BP_PUSHBUTTON` パートで描かれ、そちらは
テーマが文字色を持つ。テーマそのものが開けない環境でも対象外で、既定描画へ返す
（そのときは `WM_CTLCOLORSTATIC` の文字色が効くので色は正しい）。ライトとハイコントラストは
`darken_control` を通らないため、経路ごと無関係。

---

## 5. 設定変更と即時反映フロー

### 5.1 テーマパネル

`src/presentation/dialogs/settings_dialog/category/panel_theme.rs`。System / Light / Dark のラジオボタンと、
描画効果（2.7）のチェックボックス 2 つで構成。初期状態は `config.theme` を読んで該当ボタンを
チェックする。OK まで設定には反映しない。

**チェック済み＝`"auto"`**（自動判定に任せる）で、外したときだけ `"off"` を書く。`"on"` を書かないのは、
この設定が「必ず出す」ではなく「自動判定を殺さない」を意味するため。初期状態の判定にも
`ThemeConfig::backdrop_allowed` / `animations_allowed` をそのまま使い、パネルと解決側で
`"off"` の綴りの解釈が割れないようにする。

フォント（`font_family` / `font_size`）は同じ `[theme]` セクションだが**別パネル**
（`panel_font.rs` の `FontPanel`）が持つ。両パネルとも `config.theme` を clone→変更→格納する
書き方で、設定ダイアログがパネルを順に（テーマ → フォントの順で）処理するため、
互いの書き込みを壊さない。

### 5.2 反映の流れ

```text
1. 設定ダイアログ OK
     各パネルの SettingsPanel::write_to_config(&mut config) を index 順に呼ぶ
       ThemePanel → config.theme.mode / .backdrop / .animations
       FontPanel  → config.theme.font_family, font_size
     config_store.save(&config) で TOML 保存（保存に失敗したら 2 へ進まない）
2. window_registry::broadcast(|| AppMessage::SettingsChanged)   // 全窓へ投函（#798。WM_APP_DISPATCH で搬送）
3. 各メインウィンドウ（main_window/app_messages.rs）が受信
     config_repository.load() で再ロード → Theme::new(&config.theme) で再構築
     ThemeState.theme に反映（DPI は現在値を引き継ぐ）
     LayoutController::apply_theme_all(state, hwnd)
```

`apply_theme_all`（`window_state/layout_controller.rs`）が行う主な段（網羅は `apply_theme_all` 本体を正典とする）:

1. `theme.refresh_colors()` でカラートークンを組み直す（ダーク/ライト・アクセント・
   ハイコントラストをここで読み直す）
2. `dark_mode::set_preferred_app_mode()` / `flush_menu_themes()` でアプリ全体ポリシーとメニューを更新
   （ハイコントラスト中は設定が `Dark` でも `FORCE_LIGHT` を渡す。§2.5.3）
3. `motion::set_app_animations()` へ `[theme] animations`（§2.7）を流し込み、**変わったときだけ**
   `refresh_animation_setting` でスピナーのタイマーを張り直す
4. `dialog_theme::publish()` でダイアログ側（#903, §4.5）へ設定モードとアクセントを流し込む
5. `theme.apply_window_frame_attributes()` でタイトルバーの明暗と Mica（ヘッダー帯のフレーム延長）を切替。
   戻り値（Mica 受理可否）を `header_mica_active` へ保持し、親クライアント領域を `InvalidateRect` する
   （子に覆われない帯の隙間は、明示的に無効化しないと旧色が残る）。`backdrop = "off"` では
   ハイコントラストと同じ経路へ落ちて `false` になる
6. 既存フォント 3 本を破棄し、`create_font()`（本文）/ `create_system_menu_font()`（メニュー）/
   `create_text_font(TextStyle::Caption)`（補助情報）で再生成
7. 各コントロール（ListView / TabControl / TreeView / StatusBar / AddressBar / Breadcrumb /
   Toolbar / DriveBar）へ配色・フォントを適用。自前描画のもの（タブ・パンくず・コマンドバー＋
   DriveBar）には DPI も併せて渡し、ヘッダー帯に載るパンくずとコマンドバーには Mica の実効値
   （`header_mica_effective()`。Omnibar 編集中は `false`, #833）を配る
8. 自前描画で `HWND` を別に持つもの（トースト #1108 / プレビューホスト #1109）へ配色を配る。
   親クライアント領域の無効化は子ウィンドウへ伝播しないため、受け取った側が自身を無効化する。
   プレビューホストへは DPI も同じ 1 点で渡す（余白・詳細ストリップ高も DPI から出るため, #1126）

このほかに、同じ関数の中で次を行う（番号の順ではなく本体の並びに従う）。

- 拡張子色（#865）・状態オーバーレイ（#479）・タグ色（#1317）の色表を、確定したトークンと現在の
  設定から組み直す（テーマ変更と設定変更がどちらもここを通るので、片方だけ古い色が残らない）
- 非アクティブペインの減光量（#1429）を `config` から引いて配る。ハイコントラストでは 0（§2.5.1）
- タグ色を焼いたアイコン（ツリー・一覧）を焼き直す（`refresh_tag_section` /
  `refresh_section_listing_icons`）。メタデータ条件のタグ規則の走査も起こす（`ensure_tag_rule_scans`）
- 詳細タブ（#1507）のタグのチップは色を焼き込んで渡しているので、組み直す（`PreviewController::refresh_info`）
- `HomeView`（#681）へ配色・DPI・フォント・カード寸法をまとめて配る（`apply_theme`）
- COMBOBOX の可視部の高さが変わるので、パンくずの島の高さを合わせ直す（`sync_breadcrumb_height`、#2609）

これにより、再起動なしでアプリ全体のテーマが切り替わる。**起動時・設定適用・システム設定変更
（ライト/ダーク・アクセント・ハイコントラスト）・DPI 変更のすべてがこの 1 点を通る。**

---

## 5.5 モーション（#682）

hover の出入りを即時切替ではなく短いフェードで繋ぐ。計算は `src/presentation/motion.rs`
（Win32 に触れない純粋な部分）と `motion/window_fade.rs`（タイマーと再描画の配線）に分かれる。

### 5.5.1 時間とイージング

Fluent の基準値をそのまま使う。

| 名前 | 時間 | 用途 |
| --- | --- | --- |
| `CONTROL_FASTER_MS` | 83ms | hover の**退場**（`HOVER_OUT_MS`） |
| `CONTROL_FAST_MS` | 167ms | hover の**入場**（`HOVER_IN_MS`） |
| `CONTROL_NORMAL_MS` | 250ms | パネルの開閉・入場（現在の購読者なし） |

イージングは入場が decelerate `cubic-bezier(0,0,0,1)`、退場が accelerate `cubic-bezier(1,0,1,1)`。
`CubicBezier::eval` が `x(t) = p` を二分法で解いてから `y(t)` を返す（Newton 法は decelerate の
`t = 0` で導関数が 0 になり破綻する）。

**退場を入場より短くしてある。** 一覧を素早く横切ると通過した行が次々に退場するので、同じ
167ms だとカーソルの後ろに消え残りの尾を引く。

### 5.5.2 濃さの表し方

`ColorTokens` が「半透明トークンを生成時に不透明な下地へ事前合成して保持する」設計（2 章）
なのに合わせ、フェードも**アルファ合成ではなく色そのものの補間**（`motion::lerp_color`）で表す。
地が不透明な面ではこれで足り、`alpha == 0` / `1` は #675 / #731 が決めた配色と厳密に一致する。

例外は**地を塗らない面**で、Mica 帯（#822）上のコマンドバーとパンくずは背景を塗らずグラスを
透かすため、補間の始点になる地の色が存在しない。ここだけ `AaCanvas::fill_round_rect_alpha`
（GDI+ の ARGB 塗り）で重ねる。GDI+ を取れない環境では帯の地との補間へ落ち、`alpha == 1` で
従来の不透明塗りに一致する。

### 5.5.3 同時に動くのは 2 つまで

`HoverFade<K>` は入場 1 件・退場 1 件しか持たない。3 件目の対象が来たら退場中を切り捨てる
（そのキーは即座に hover なしへ戻る）。一覧を高速に横切ってもアニメーション対象が増えないので、
再描画は常に 2 項目ぶんで頭打ちになる。

中断（入場の途中で離れる／退場の途中で戻る）では、**今出ている濃さを始点にして向きだけを
変える**。線形の進捗だけを持ち回して描画時にイージングを掛ける作りだと、曲線が
decelerate ⇄ accelerate で入れ替わった瞬間に同じ進捗が別の濃さへ写って**濃度が跳ぶ**。
尺は動く幅に比例させる（濃さ 0.9 まで出た行へ戻るのに満尺は掛けない）。

### 5.5.4 タイマー

フェードが進行中のあいだだけ `SetTimer(16ms)` を張り、収束したら `KillTimer` する。進行量は
`FadeClock` が測った**実経過**から出す（`WM_TIMER` は合体されるので 16ms 固定で数えると尺が
伸びる）。タイマーを張っているかどうかの記録は `FadeClock` の計時状態ひとつで、別のフラグを
持たない。

タイマー ID は HWND ローカルなので、コントロールをまたぐ調整は要らない。

| コントロール | タイマー ID |
| --- | --- |
| 一覧ビュー（`ItemListView`） | 6（1〜5 は既存） |
| タブバー | 3（本体 / + / シェブロン）・4（× ボタン） |
| コマンドバー / DriveBar / ホーム画面 | 1 |
| パンくず | 1（セグメント単位の hover）・2（帯全体の島の面、`FIELD_HOVER_FADE_TIMER_ID`、#2609） |

一覧ビューだけは共通配線（`WindowHoverFade`）を使わない。大量の行を抱えるので窓全体の
再描画は高く、入場・退場の 2 項目だけを部分再描画する。

### 5.5.5 無効化

以下のいずれかでフェードを丸ごと省き、即時切替へ戻す（`motion::fade_enabled`）。1 コマも
タイマーを回さないので、CPU も使わない。

- **`SPI_GETCLIENTAREAANIMATION` が false**（「Windows でアニメーションを表示する」オフ、
  または「視覚効果を減らす」）。値は `motion::animations_enabled` に 1 か所だけ持ち、
  `WM_SETTINGCHANGE(SPI_SETCLIENTAREAANIMATION)` で更新する（5 章のテーマ経路とは別）。
  各コントロールへ bool を配る配線は無い — 次に hover した時点で新しい値で動く。タイマーの
  張り直しが要るスピナー（#679）だけが従来どおり `refresh_animation_setting` で配られる。
- **ハイコントラスト**（2.5.2）。この配色の hover は面ではなく 1px 枠なので、色を補間しても
  淡く現れる代わりに違う色の枠が出るだけでフェードにならない。
- **アプリ設定 `[theme] animations = "off"`**（2.7）。OS の設定を変えずにアプリだけ止めたい場合の
  逃げ道で、`motion::set_app_animations` が写しへ流し込む。システム設定とは別々の写しに持ち、
  `animations_enabled` がその論理積を返すため、`WM_SETTINGCHANGE` で復活しない。

### 5.5.6 対象外

自前ポップアップメニュー（#853）の項目強調は入れていない。あれは矢印キーとニーモニックでも
動く「選択」で hover 専用ではなく、フェードするとキー操作が鈍る。Acrylic 上で選択面を
不透明な島にする処理も、選択の 2 値を前提にしている。フライアウト／メニューのスライドイン
（`CONTROL_NORMAL_MS`）も #682 のスコープ外。

---

## 6. 関連ドキュメント

- [UI 仕様（レイアウト）](layout.md) — 外観・テーマ・フォントの概要
- [設定 / 構成](../operations/configuration.md) — `[theme]` セクションと設定ダイアログのカテゴリ一覧
- [トースト通知](toast_notification.md) — `ToastColors` と種別グリフ（#1108）
- [プロパティダイアログ](dialogs/properties.md) — `DateTimeField`（#996）。`dialog_theme` の配色を使う自前描画コントロールの例
