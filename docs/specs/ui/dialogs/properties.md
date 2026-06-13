# プロパティ / タイムスタンプ変更ダイアログ 詳細仕様

選択アイテムの情報表示・属性編集・タイムスタンプ変更に関するダイアログの仕様。
制御は `src/presentation/windows/window_state/file_ops_properties.rs` の `FilePropertiesController` が担う。

---

## 1. 3 つの導線

ファイル情報・属性・タイムスタンプは、それぞれ別のキーと処理経路に分かれている。

| キー | 動作 | 経路 | 実体 |
| --- | --- | --- | --- |
| **I** | ファイル情報表示 | `handle_show_file_properties` → `handle_show_path_properties` | Windows シェルの**ネイティブ**プロパティシート |
| **A** | 属性変更 | `handle_show_properties` | 独自の `PropertyDialog`（属性チェックボックス） |
| **T** | タイムスタンプ変更 | `handle_update_timestamp` | 独自の `TimestampDialog`（日時ピッカー） |

> 各キーは [キーボードショートカット](../../operations/keyboard.md) の「ファイル操作」に対応する。

---

## 2. ファイル情報表示（I キー）

`handle_show_path_properties` は、ファイルシステムが `as_shell_actionable()` を返す場合に
`ShellActionFileSystem::show_properties(path, hwnd)` を呼び、**Windows 標準のプロパティシート**
（エクスプローラーと同じダイアログ）を表示する。

- ローカルファイルシステムなど、シェル操作可能な FS でのみ機能する
- 表示内容・タブ構成は OS のプロパティシートに準ずる（全般・セキュリティ・詳細など）

---

## 3. 属性変更ダイアログ（A キー）

`src/presentation/dialogs/property_dialog.rs` の `PropertyDialog`。フォーカス中アイテムのファイル属性を
チェックボックスで表示する独自ダイアログ。

- タイトルにファイル名を表示
- 編集対象の属性（チェックボックス 4 種）:
  - 読み取り専用（`FILE_ATTRIBUTE_READONLY`）
  - 隠しファイル（`FILE_ATTRIBUTE_HIDDEN`）
  - システム（`FILE_ATTRIBUTE_SYSTEM`）
  - アーカイブ（`FILE_ATTRIBUTE_ARCHIVE`）
- `show(name, attributes, font)` は変更後の属性値を `Option<u32>` で返す

> [!WARNING]
> 現状、ダイアログが返した新しい属性値は**まだ適用されていない**。`handle_show_properties` 内に
> `// TODO: Apply attributes change if needed` のコメントがあり、`FileSystem::set_attributes`
> への配線は未実装。したがって A キーの属性ダイアログは現時点では**表示専用**である。
> 属性適用の本実装は今後の課題。

---

## 4. タイムスタンプ変更ダイアログ（T キー）

`src/presentation/dialogs/timestamp_dialog.rs` の `TimestampDialog`。日時を 1 つ編集する独自ダイアログ。

- `DateTimePicker`（`components/date_time_picker.rs`）コンポーネントを 1 つ配置
  - Win32 コモンコントロール `SysDateTimePick32` のラッパー
  - 書式は `"yyyy-MM-dd HH:mm:ss"`
- 初期値はフォーカス中アイテムの**更新日時**（取得できない場合は現在時刻）
- `show(name, current_time, font)` は変更後の `SystemTime` を `Option` で返す

> [!NOTE]
> UI で編集できるのは 1 つの日時で、これは**更新日時（modified）として適用**される。作成日時・アクセス
> 日時を個別に選んで編集する UI は現状なく、`handle_update_timestamp` は `created = None` /
> `accessed = None` で呼び出す。

### 4.1 適用フロー（非同期ジョブ）

タイムスタンプ変更はジョブ経由で非同期に適用される:

```text
TimestampDialog.show() で新しい日時を確定
  → FilePropertiesController::handle_update_path_timestamp(... modified = Some(new_time) ...)
  → JobManager::request_update_timestamps(path, created, modified, accessed, fs, hwnd)
  → UpdateTimestampsJob を Exclusive レーンに投入
  → ワーカースレッドで fs.as_writable().update_timestamps(...) を実行
```

`created` / `modified` / `accessed` がすべて `None` の場合は何もせず early return する。

### 4.2 FileSystem 側の対応

`update_timestamps` の対応状況は FS ごとに異なる:

| ファイルシステム | 対応 | 実装 |
| --- | --- | --- |
| ローカル | ✅ | `CreateFileW` + `SetFileTime`（`local_filesystem/crud.rs`） |
| Google Drive | ⚠️ 更新日時のみ | `PATCH /files/{id}` `{ "modifiedTime": ... }` |
| OneDrive / SharePoint / Dropbox | ❌ 非サポート | `AppError::Unsupported`（Dropbox は no-op で `Ok(())`） |

ローカル FS では作成 / 更新 / アクセス日時の 3 種を `SetFileTime` で設定できるが、前述のとおり現状 UI から
渡されるのは更新日時のみ。

---

## 5. 関連ドキュメント

- [キーボードショートカット](../../operations/keyboard.md)
- [ファイル操作ジョブ](../../../architecture/file_operation_jobs.md) — `UpdateTimestampsJob` の実行モデル
- [プログレスダイアログ](progress.md)
