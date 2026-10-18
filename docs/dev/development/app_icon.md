# アプリアイコン

主窓のタイトルバー・タスクバー・Alt+Tab、ダイアログのタイトルバー、通知領域（トレイ）、
そして exe ファイル自身（Explorer・ジャンプリスト・スタートアップ登録）に出るアイコンは、
すべて 1 つの原本 SVG から生成した `.ico` を共有している（#2193）。
この文書は、原本と生成物の関係・作り直し方・各窓が引く経路をまとめる。

---

## 原本と生成物

| ファイル | 役割 |
| --- | --- |
| `assets/icons/nextfiler.svg` | 原本。`viewBox` は `256` |
| `assets/icons/nextfiler.ico` | 生成物。`cargo run --bin gen_app_icon` の出力をコミットしたもの |

**`.ico` を手で置かない。** 原本を直すのは SVG だけで、`.ico` は必ず生成器の出力で置き換える。
この規約の門番は `tests/app_icon_test.rs` の一致検査
（`the_committed_ico_is_what_the_generator_writes_from_the_svg`）——コミット済みの `.ico` を
今の SVG から生成し直した結果とバイト単位で比較しており、手描きの `.ico` へ差し替えるとここが
落ちる。もう 1 本の `the_committed_ico_holds_every_size_the_shell_asks_for` は、`.ico` が
下記「サイズの根拠」の全サイズを備え、ビット深度が揃っているかを検査する。

---

## 作り直し方

SVG を直したら、リポジトリのルートで生成器を実行する。

```text
cargo run --bin gen_app_icon -- [SVG] [ICO]
```

引数は省略できる。省略時は `assets/icons/nextfiler.svg` → `assets/icons/nextfiler.ico`
（カレントディレクトリ相対）。生成後は必ず一致テストを回して確認する。

```text
cargo test --test app_icon_test
```

外部ツール（ImageMagick 等）は不要。ラスタライズは本体が既に依存している
`resvg` / `tiny-skia` で行っており、`.ico` のディレクトリ構造の組み立てもこのリポジトリの
コード（`src/app_icon.rs` の `build_ico`）で完結する。

---

## サイズの根拠

`.ico` に含めるサイズは `src/app_icon.rs` の `SIZES` の 6 つ。

| サイズ | 用途 |
| --- | --- |
| 16px | `SM_CXSMICON` の 100%（96 DPI）。タイトルバー・トレイ・エクスプローラーの小アイコン |
| 20px | `SM_CXSMICON` の 125%（120 DPI） |
| 24px | `SM_CXSMICON` の 150%（144 DPI） |
| 32px | `SM_CXICON` の 100%。タスクバー・Alt+Tab・「大アイコン」表示 |
| 48px | `SM_CXICON` の 150% |
| 256px | エクスプローラーの特大アイコン表示。Vista 以降の慣例でこのサイズだけ PNG 圧縮のエントリ（`src/app_icon.rs` の `PNG_THRESHOLD`）にし、それ未満は 32bpp の BMP エントリにする |

`.ico` に無いサイズを引こうとすると（後述の `LoadImageW` の `LR_SHARED`）、近いエントリから
拡縮された絵になる。新しい DPI 倍率や表示箇所を足すときは、対応する `SM_CXSMICON` /
`SM_CXICON` の値を確認したうえで `SIZES` へ足す。

---

## 埋め込みと取得の経路

1. `resources.rc` の `1 ICON "assets/icons/nextfiler.ico"`。`RT_GROUP_ICON` の最小 ID なので
   exe の既定アイコンにもなる。
2. `build.rs` の `embed_resource::compile_for_everything` がこれをリンクへ埋め込む。
   テストバイナリにも同じリソースが載る。
3. 実行時に引く入口は `src/presentation/icon_helper.rs` の
   `app_icon(size_px) -> Option<HICON>` の**1 点**。`LoadImageW` を `LR_SHARED` で呼ぶため
   (リソース, サイズ) ごとに OS がキャッシュし、呼び出し側は `DestroyIcon` しない
   （共有ハンドルを壊すと次の呼び出しが壊れる）。
4. 各窓はここから引く。

| 入口 | 経路 |
| --- | --- |
| 主窓 | `main_window.rs` の `WNDCLASSEXW.hIcon` / `hIconSm`（システム DPI）。生成直後と `main_window/layout.rs` の `WM_DPICHANGED` で `apply_app_icon` が窓のモニター DPI へ付け直す |
| ダイアログ | `dialogs/dialog_helper.rs::register_and_create_window` の `WNDCLASSW.hIcon`。生成直後（同関数）と `dialogs/handler.rs` の `WM_DPICHANGED`（#2193）で `apply_app_icon` が窓の DPI へ付け直す |
| トレイ | `windows/resident/host.rs::tray_icon()` が主モニターの実効 DPI（`GetDpiForMonitor`。ホスト窓は表示しないので窓の DPI は使わない）での `SM_CXSMICON` サイズを引く。主モニターの拡大率が変わった後の差し替えは `refresh_tray_icon` の `NIM_MODIFY` で、引き金はホスト窓への `WM_DPICHANGED` と、全トップレベル窓へブロードキャストされる `WM_DISPLAYCHANGE` の 2 つ（一度も表示しない窓へ前者が配達される保証を文書から取れなかったため。実機では `WM_DISPLAYCHANGE` の投函で経路を確認した——OS の拡大率変更そのものは手動確認）。引けなければ `IDI_APPLICATION` へフォールバックする |

`apply_app_icon(hwnd, dpi)` はトップレベル窓のタイトルバー（`ICON_SMALL`）とタスクバー・
Alt+Tab（`ICON_BIG`）を `WM_SETICON` で付け直す共通ヘルパー。クラス登録時の `hIcon` /
`hIconSm` はシステム DPI の大きさで固定なので、別 DPI のモニターに建った窓や
`WM_DPICHANGED` で移った窓では拡縮されてぼける——それを直すために生成直後と
`WM_DPICHANGED` の 2 か所から呼ぶ（主窓とダイアログのどちらも同じ）。

---

## 依存を更新したとき

`resvg` / `tiny-skia` はピクセル単位のアンチエイリアス結果を保証しない。また 256px の
エントリは `Pixmap::encode_png` の出力そのものなので、ラスタが同じでも `png` とその deflate
実装（tiny-skia の `png-format` 経由の推移依存）の更新で圧縮結果が変わりうる。どちらでも
上記の一致テストが落ちる。そのときは `cargo run --bin gen_app_icon` で `.ico` を作り直して
コミットし直す（依存更新の PR で落ちたら原因探しをせずに作り直してよい）。
