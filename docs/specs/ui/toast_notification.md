# ToastNotification 仕様

## 1. 概要

`ToastManager` は操作結果（コピー完了・エラー等）をウィンドウ左下にポップアップ通知します。複数のトーストはスタック表示され、一定時間後に自動消去されます。クリックで即座に閉じることもできます。クリック時に URI を開くこともできます（#803 の更新通知でリリースページへ誘導するのに使用）。

- **ウィンドウクラス:** カスタム `NextFilerToast`（`WS_POPUP | WS_CLIPCHILDREN`）
- **実装ファイル:** `src/presentation/components/toast_notification.rs`

---

## 2. 構造体

```rust
pub struct ToastManager {
    parent: HWND,
    bottom_offset: i32,
    dpi: u32,
    active_toasts: Vec<HWND>,
}

pub struct ToastOptions {
    pub message: String,
    pub kind: ToastKind,
    pub duration_ms: Option<u32>,
    pub click_uri: Option<String>,
}

pub enum ToastKind { Info, Success, Warning, Error }
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `parent` | `HWND` | 親ウィンドウハンドル（位置計算に使用） |
| `bottom_offset` | `i32` | ステータスバー等の高さ（96dpi 基準 px） |
| `dpi` | `u32` | 現在の DPI |
| `active_toasts` | `Vec<HWND>` | 表示中のトーストウィンドウハンドル一覧 |

---

## 3. レイアウト定数（96dpi 基準）

| 定数 | 値 | 説明 |
| --- | --- | --- |
| `TOAST_WIDTH` | 320px | トースト幅 |
| `TOAST_HEIGHT` | 56px | トースト高さ |
| `TOAST_MARGIN` | 16px | 左端からの余白 |
| `TOAST_SPACING` | 8px | トースト間の間隔 |
| `TOAST_ACCENT_WIDTH` | 6px | 左端アクセントバー幅 |
| `TOAST_TEXT_LEFT_PADDING` | 16px | 左端〜テキスト左端（= `TOAST_ACCENT_WIDTH` 6px + 余白 10px） |
| `TOAST_TEXT_RIGHT_PADDING` | 10px | テキスト右端の余白 |
| `TOAST_DEFAULT_DURATION_MS` | 3000ms | デフォルト表示時間 |

---

## 4. 色仕様

### アクセント色（`ToastKind` 別）

| 種別 | 色 | COLORREF |
| --- | --- | --- |
| `Info` | 青 | `RGB(0, 120, 212)` |
| `Success` | 緑 | `RGB(16, 124, 16)` |
| `Warning` | オレンジ | `RGB(202, 80, 16)` |
| `Error` | 赤 | `RGB(196, 43, 28)` |

### 固定色

| 要素 | 色 | COLORREF |
| --- | --- | --- |
| 背景 | 白 | `RGB(255, 255, 255)` |
| テキスト | ダークグレー | `RGB(30, 30, 30)` |
| 枠線 | ライトグレー | `RGB(200, 200, 200)` |

---

## 5. 公開 API

| メソッド | 説明 |
| --- | --- |
| `ToastManager::new(parent, bottom_offset)` | `ToastManager` を生成する |
| `update_dpi(dpi)` | DPI 変更時に呼び出す |
| `show(options)` | トーストを表示する |
| `ToastOptions::info(msg)` | Info トーストのオプションを生成する |
| `ToastOptions::success(msg)` | Success トーストのオプションを生成する |
| `ToastOptions::warning(msg)` | Warning トーストのオプションを生成する |
| `ToastOptions::error(msg)` | Error トーストのオプションを生成する |
| `options.with_duration(ms)` | 表示時間を上書きする |
| `options.with_click_uri(uri)` | クリック時に既定のハンドラーで開く URI を設定する（未設定ならクリックは閉じるだけ） |

---

## 6. Win32 メッセージ（WndProc: `NextFilerToast`）

| メッセージ | 処理 |
| --- | --- |
| `WM_NCCREATE` | `lpCreateParams`（`Box<ToastState>` ポインタ）を `GWLP_USERDATA` に保存 |
| `WM_PAINT` | 背景・アクセントバー・テキスト・枠線を描画 |
| `WM_TIMER` | タイマー満了時に `KillTimer` + `DestroyWindow` |
| `WM_LBUTTONUP` | `click_uri` があれば `external_open::open_uri` で開いてから `KillTimer` + `DestroyWindow`（閉じる前に開く。閉じた後では親ウィンドウが無効になるため） |
| `WM_DESTROY` | `Box::from_raw` で `ToastState` を再構築して `drop` |

---

## 7. スタック表示の仕様

複数のトーストは左下から上へ積み上がります。`show()` 呼び出し時に `active_toasts` 内の破棄済みウィンドウを `IsWindow` で検出して除去し、残存トーストの数に応じて新しいトーストの Y 座標を計算します。

```text
┌────────────────┐  ← 3枚目（最新）
└────────────────┘
┌────────────────┐  ← 2枚目
└────────────────┘
┌────────────────┐  ← 1枚目（最初）
└────────────────┘
[StatusBar]
```

---

## 8. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/state.rs` | `UIState` 内に `ToastManager` を保持 |
| `presentation/theme` | DPI 情報 |
| `infrastructure/external_open.rs` | `click_uri` を既定のハンドラーで開く（`ShellExecuteW`） |

---

## 9. リソース管理

- 各トーストの `HWND` は `WM_TIMER` またはクリックで `DestroyWindow` が呼ばれ破棄されます。
- `GWLP_USERDATA` に格納した `Box<ToastState>` ポインタは `WM_DESTROY` 内で `Box::from_raw` により再構築・解放します。
- カスタムウィンドウクラス `"NextFilerToast"` は `std::sync::Once` で一度だけ登録します。
