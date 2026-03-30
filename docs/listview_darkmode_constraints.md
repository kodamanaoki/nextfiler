# ListView / TreeView ダークモード適用の問題と制約まとめ

過去のUIコンポーネントにおける描画に関する調査（特にタブコントロールの `TCS_OWNERDRAWFIXED` 断念時などの会話やコードベース全体の推移）および Win32 API の仕様に基づき、**ListView（リストビュー）コントロールに対してダークモードを適用しようとした際に発生する問題と制約**をまとめます。

## 1. ヘッダーコントロール（SysHeader32）の非対応問題
Win32 の ListView において `SetWindowTheme(hwnd, w!("DarkMode_Explorer"), null)` を呼び出すと、スクロールバーや大枠の背景には（ある程度）Windows 10/11 の非公式ダークモードが適用されます。
しかし、**詳細表示（LVS_REPORT）で上部に表示されるヘッダーコントロールは、このテーマ設定だけではダークモードになりません**。白やグレーのライトモードのまま残ってしまい、著しい不自然さが生じます。

## 2. カスタムドロー（NM_CUSTOMDRAW / OwnerDraw）導入による副作用
ヘッダーコントロールや細部の背景色を強制的にダークモード化するためには、`NM_CUSTOMDRAW` ハンドラを実装するか、オーナードローを行う必要がありますが、これには以下の重大な制約（タブ描画時と同様の制約）が伴います。

* **OS標準のビジュアルスタイルの喪失**:
  自前で描画を行うと、OSが提供するモダンなホバーエフェクト（マウスオーバー時のハイライト）、選択状態の半透明な青い矩形（Explorerスタイルの選択）、ソート用の矢印などのネイティブな表現が失われ、クラシックな（Windows 95風の）外観に退行してしまいます。
* **実装コストとバグの温床化**:
  これらをすべて手動で再現（`UxTheme.dll` を駆使した描画）しようとすると、状態管理やヒットテストが爆発的に複雑化します。
* **高DPIスケーリングやフォント変更時の崩れ**:
  フォントの動的変更（`WM_SETFONT`）や高DPI環境下において、自分で計算した描画位置・パディングがズレやすく、レイアウト崩れの原因となります。

## 3. 「Explorer」テーマとの機能的な競合
現在のソースコード（[src/presentation/components/listview.rs](file:///C:/home/workspace/project/nextfiler/src/presentation/components/listview.rs)）では、OS標準の動作（ダブルバッファリング `LVS_EX_DOUBLEBUFFER` やフルロウセレクト `LVS_EX_FULLROWSELECT`、そしてモダンなチェックボックス等）を活用するため、Win32 ネイティブのListViewに依存しています。
テキスト色や背景色を `LVM_SETBKCOLOR` 等で強制上書きしようとすると、これらのモダンな Explorer テーマの描画パイプラインと競合し、背景が正しく再描画されなかったり、文字が読めなくなったりする現象が起きます。

## 4. uxtheme.dll 非公開 API による試み（2026-03-29、効果なし）

### 試みた内容

以下のすべてを組み合わせたが、ListView・TreeView ともに背景は白いままで変化なし。

1. **`SetPreferredAppMode(ForceDark/AllowDark)`** (uxtheme.dll 序数 135)
   アプリ起動時（`main()` の先頭、ウィンドウ作成前）に呼び出し。

2. **`RefreshImmersiveColorPolicyState()`** (uxtheme.dll 序数 104)
   `SetPreferredAppMode` 直後に呼び出し。

3. **`AllowDarkModeForWindow(hwnd, true)`** (uxtheme.dll 序数 133)
   ListView・TreeView・ListView ヘッダー（`LVM_GETHEADER` 経由）それぞれに対して `SetWindowTheme` 前に呼び出し。

4. **`SetWindowTheme(listview_hwnd, "DarkMode_Explorer", null)`**
   すでに実施していた既存コードと同じ。

5. **`SetWindowTheme(header_hwnd, "DarkMode_ItemsView", null)`**
   ヘッダーコントロールに個別適用。

6. **`WM_THEMECHANGED` 送信**
   ListView・TreeView・ヘッダーに `SendMessageW(hwnd, WM_THEMECHANGED, ...)` を送信。

7. **`DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1, 4)`**
   メインウィンドウのタイトルバーへの明示適用。

### 変化した点

* なし。スクリーンショット上、全コントロールの背景・テキスト色が以前と完全に同一。

### 未調査の可能性

* 非公開 API の呼び出し自体が失敗している（返り値・ログ確認をしていない）
* uxtheme.dll の序数が環境（Windows 11 ビルドバージョン）によって異なる可能性
* `#[tokio::main]` によるスレッドの影響（`SetPreferredAppMode` はメインスレッドから呼ぶ必要があるが、tokio の async main が原因で別スレッドになっている可能性）
* アプリケーションマニフェスト（`app.manifest`）の DPI 設定や互換性設定が影響している可能性
* `LVS_EX_CHECKBOXES` 拡張スタイルがダークモードと競合している可能性
* `WM_SETTINGCHANGE` ("ImmersiveColorSet") ハンドリングが必要な可能性
* `comctl32.dll` のバージョンや読み込み順の問題

## 結論

現状の制約として、「非公開API（uxtheme.dll 序数関数）を使っても ListView/TreeView のダークモードが適用されない原因が不明」という状態にある。
**次のステップとして、まず API 呼び出しの成否をログで確認し、それを踏まえて計画を立てることが必要。**

カスタムドローを断念した理由（タブと同様）は変わっていないため、OS標準の仕組みで解決できない場合の代替案（仮想スクロール、WM_CTLCOLOR 系のフック等）も含めた深い調査が必要。
