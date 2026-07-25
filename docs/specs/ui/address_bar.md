# AddressBar 仕様

## 1. 概要

`AddressBar` は編集可能なコンボボックスで、現在のパスを表示・編集します。ユーザーが手動でパスを入力して Enter を押すとナビゲーションが発生します。過去に訪れたパスをドロップダウン履歴として保持します。

- **ウィンドウクラス:** `WC_COMBOBOX`（`CBS_DROPDOWN | WS_CHILD | WS_VISIBLE`）
- **実装ファイル:** `src/presentation/components/address_bar.rs`

---

## 2. 構造体

```rust
pub struct AddressBar {
    handle: HWND,
    theme: *mut ComboTheme, // ダーク配色データ（サブクラスへ dwRefData で渡す。#833）
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `CBS_DROPDOWN` スタイルの `WC_COMBOBOX` ハンドル |
| `theme` | `*mut ComboTheme` | ダーク時の背景ブラシ・文字/背景色（#833）。COMBOBOX サブクラスへ `dwRefData` として渡すため生存が安定な生ポインタで保持する。アプリ生存＝コントロール生存のため明示解放せず OS へ委ねる |

`CBS_DROPDOWN` により編集フィールドとドロップダウンリストの両方を持ちます（`CBS_DROPDOWNLIST` と異なり直接入力が可能です）。

---

## 3. 公開メソッド

いずれも `AddressBarOperation`（`components/specs.rs`）のメソッドです。`UIComponents` は本トレイトの trait object として保持するため、UI 層からの呼び出しはすべてここを通ります。

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `resize(x, y, w, h)` | 位置・サイズを変更する |
| `set_path(path)` | 編集フィールドのテキストを設定する |
| `get_path()` | 編集フィールドの現在テキストを返す |
| `get_selected_history()` | ドロップダウン選択項目のテキストを返す |
| `add_history(path)` | ドロップダウンにパス履歴を追加する |
| `select_all()` | 編集フィールド内のテキストを全選択する |
| `apply_font(font)` | フォントを適用する |
| `set_item_height(index, height)` | ドロップダウンアイテムの高さを設定する |
| `delete_word_backwards()` | Ctrl+Backspace で単語単位削除する |
| `apply_dark_mode(is_dark, text, bg)` | ダークテーマへ追随させる（#833）。詳細は §8 |

---

## 4. 単語削除の仕様

`delete_word_backwards()` は Ctrl+Backspace に対応するカスタム実装です。`\`・`/`・`:` をパス区切り文字として認識し、直前のパスセグメントを削除します。

Win32 の `EM_GETSEL` / `EM_SETSEL` でカーソル位置を操作します。

---

## 5. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `CB_ADDSTRING` | 履歴項目を追加 |
| `CB_SETEDITSEL` | 編集フィールドを全選択 |
| `CB_GETCURSEL` | ドロップダウン選択インデックス取得 |
| `CB_GETLBTEXTLEN` / `CB_GETLBTEXT` | 項目テキスト取得 |
| `CB_SETITEMHEIGHT` | アイテム高さ設定 |
| `EM_GETSEL` / `EM_SETSEL` | 単語削除用カーソル操作 |
| `WM_SETFONT` | フォント適用 |
| `WM_CTLCOLOREDIT` / `WM_CTLCOLORLISTBOX` | サブクラスで受け、ダーク時に暗色ブラシ・文字色を返す（#833、§8） |
| `WM_NCDESTROY` | サブクラスを解除する（`RemoveWindowSubclass`） |

---

## 6. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `UIComponents` 内で `Option<Box<dyn AddressBarOperation>>` として保持（#983。本物は実 HWND を要求するため、テストでは `MockAddressBar` を差し込む） |
| `presentation/theme` | フォント情報 |

---

## 7. リソース管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。
- `theme`（`ComboTheme`）は生ポインタで保持しつつ明示解放しません（アプリ生存＝コントロール生存で、プロセス終了時に OS が回収）。サブクラスの `WM_NCDESTROY` と Drop の二重解放を避けるための割り切りです。ダーク時の背景ブラシは `apply_dark_mode` がテーマ変更のたびに旧ブラシを破棄して作り直します。

---

## 8. Mica ヘッダー帯上の編集モードとダーク追随（#822 / #833）

`AddressBar`（システム COMBOBOX）は既定のパンくず表示（#676）と同じ矩形に重なり、編集系モード（Path 編集 / Filter / Command / Search / Mark）でのみ可視になります。ヘッダー帯へ Mica を広げた（#822）ことで、この編集 COMBOBOX に 2 つの課題が生じ、#833 で対処しました。

### 8.1 退色（案A：編集中はフレーム延長を 0 に畳む）

延長フレームのグラス面では、システム COMBOBOX が GDI で描く箇所がアルファ 0 のまま残り退色します。親（`WS_CLIPCHILDREN`）が子コンボ矩形をクリップするため背後に不透明バックプレートを描けません。そこで**編集系モードの間だけヘッダー帯のフレーム延長を 0 に畳んで帯を不透明化**します（編集中は Mica を諦める）。

- 実効値は `WindowState::header_mica_effective()`＝`header_mica_active && !omnibar_mode.uses_edit_control()`。フレーム延長量・親 WM_PAINT の帯スキップ・子（パンくず／コマンドバー／ドライブバー）の glass 描画切替をこの 1 箇所から導きます。
- 全モード遷移が通る `OmnibarController::set_mode` から `LayoutController::apply_header_backdrop` を呼び、編集の出入りでフレーム延長（0↔帯高さ）・子の glass 切替・帯再描画を一括適用します。ダーク／バックドロップ属性は変えないため軽く、ちらつきも生じません。
- 非対応 OS（`header_mica_active == false`）では実効値が常に false のため延長 0・不透明のまま変化せず、従来表示を保ちます。

### 8.2 ダーク追随（A'：COMBOBOX をサブクラス化して WM_CTLCOLOR で暗色を返す）

案Aで帯を不透明化しても、システム COMBOBOX 自体はダークモード未適用だとダークテーマで白背景黒文字のまま悪目立ちします。`apply_dark_mode(is_dark, text, bg)` で追随させます。

- COMBOBOX 本体・ドロップダウンリストには `AllowDarkModeForWindow` ＋ `SetWindowTheme(DarkMode_CFD)` を当て、非クライアント（ドロップダウンボタン／枠／スクロールバー）を暗くします。
- **EDIT 子にはテーマを当てません**。`DarkMode_CFD` を当てるとテーマ描画が `WM_CTLCOLOREDIT` の送出を抑止し、暗色ブラシを返せなくなるためです（実測）。EDIT の背景・文字色は `WM_CTLCOLOREDIT` が返す暗色ブラシで与えます。
- システム COMBOBOX は内部 EDIT／リストが送る `WM_CTLCOLOREDIT` / `WM_CTLCOLORLISTBOX` を自身で処理し親へ転送しないため、**COMBOBOX 自体を `SetWindowSubclass` でサブクラス化**して捕捉します（メインウィンドウでは受け取れません）。
- 配色は DriveBar（#832）と同じ `layer_fill_default`（背景）／`text_primary`（文字）で島と色を揃えます。
- ライト時はブラシ `None`＝既定描画へフォールバックし、白背景黒文字（Explorer 同等）を保ちます。
