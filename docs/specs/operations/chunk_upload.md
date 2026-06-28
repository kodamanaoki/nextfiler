# チャンクアップロード 仕様書

SharePoint・OneDrive への大容量ファイルアップロードの仕組み。
Microsoft Graph API のレジュームアップロードセッションを使用し、`ChunkUploader` がプロバイダー非依存のオーケストレーションを担う。

---

## 1. アーキテクチャ概要

```
Application 層
  cross_fs_copy_items         ファイル転送ループ（進捗コールバック付き）

Infrastructure 層
  SharePointWriter / OneDriveWriter   std::io::Write 実装（UI スレッドから呼ばれる）
  ChunkUploader               チャンク送信オーケストレーター（バックグラウンド Tokio タスク）
  GraphApiChunkStrategy       Graph API 向け HTTP 送信（ChunkUploadStrategy 実装）
```

実装ファイル:
- [`src/infrastructure/chunk_uploader.rs`](../../../src/infrastructure/chunk_uploader.rs) — オーケストレーター・ストラテジートレイト
- [`src/infrastructure/upload_config.rs`](../../../src/infrastructure/upload_config.rs) — サイズ定数
- [`src/infrastructure/sharepoint_filesystem/writer.rs`](../../../src/infrastructure/sharepoint_filesystem/writer.rs) — SharePoint Writer
- [`src/infrastructure/onedrive_filesystem/upload.rs`](../../../src/infrastructure/onedrive_filesystem/upload.rs) — OneDrive アップロードタスク
- [`src/infrastructure/box_filesystem/writer.rs`](../../../src/infrastructure/box_filesystem/writer.rs) — Box Writer

> [!NOTE]
> `ChunkUploadStrategy` は HTTP 送信を担うプロバイダー固有トレイトで、`GraphApiChunkStrategy`
> （SharePoint / OneDrive）・`GoogleDriveChunkStrategy`・`BoxChunkStrategy` の実装がある。Box は全パート
> 送信後に `commit` が必要なため、トレイトに**既定 no-op の `finalize()` フック**を設け、`BoxChunkStrategy`
> がそこで commit する（Graph / Google Drive は既定実装のままで挙動不変）。Box はセッション作成時に総サイズが
> 必須で、パートサイズはサーバー指定の `part_size`、パートごとと全体に SHA-1 の `Digest` を付ける点が Graph と
> 異なる。詳細は [`docs/specs/filesystem/box.md`](../filesystem/box.md) を参照。

---

## 2. チャンク分割のサイズ設定

| 定数 | 値 | 根拠 |
|---|---|---|
| `SIMPLE_UPLOAD_LIMIT` | 4 MiB | Graph API の単純 PUT エンドポイントの上限 |
| `SESSION_CHUNK_SIZE` | 1.25 MiB (4 × 320 KiB) | Graph API 仕様: チャンクは 320 KiB の倍数でなければならない。4 倍数にすることで HTTP ラウンドトリップを抑えつつ進捗の粒度を確保する |
| `MAX_CHUNK_RETRIES` | 3 回 | ネットワーク瞬断や 5xx に対する最大リトライ回数 |

ファイルサイズが `SIMPLE_UPLOAD_LIMIT` 以下の場合は単純 PUT (`SimplePut` モード)、超える場合はアップロードセッション (`UploadSession` モード) を使用する。

---

## 3. アップロードセッションのフロー

```
呼び出し元 (cross_fs_copy_items)
  │
  ▼
Writer::open_writer()
  ├─ ファイルサイズ ≤ 4 MiB  → SimplePut モード (flush 時に単純 PUT)
  └─ ファイルサイズ > 4 MiB  → UploadSession モード
       │
       ├─ POST .../createUploadSession  →  uploadUrl を取得
       ├─ mpsc チャネル (tx/rx) と ACK チャネル (ack_tx/ack_rx) を作成
       └─ background_upload_task を Tokio でスポーン

Writer::write(buf)                        ← UI スレッド / JobManager ワーカー
  │
  ├─ chunk_buf に追記
  └─ chunk_buf.len() >= SESSION_CHUNK_SIZE になったら:
       ├─ tx.blocking_send(chunk)          → バックグラウンドタスクへ送信
       └─ ack_rx.recv()                    ← チャンク完了まで呼び出し元をブロック

background_upload_task (Tokio)
  └─ ChunkUploader::run()
       ├─ rx.recv() でチャンクを受信
       ├─ ピークアヘッド: try_recv() で次チャンクの有無を確認し is_last を判定
       ├─ GraphApiChunkStrategy::upload_chunk() で PUT
       ├─ 成功 → offset 更新 → progress_callback(chunk_len) → ack_tx.send(())
       └─ 失敗 → チャネルを枯渇させて result_tx にエラーを送信

Writer::flush()
  ├─ 残余バイトを tx で送信
  ├─ tx を Drop (EOF 通知)
  └─ result_rx.recv() でバックグラウンドタスクの最終結果を待機
```

---

## 4. Content-Range ヘッダーの組み立て

Graph API はチャンクごとに `Content-Range: bytes {start}-{end}/{total}` を要求する。
`GraphApiChunkStrategy::build_content_range` が次のルールで値を決定する:

| 条件 | total フィールド |
|---|---|
| `total_size` が既知 | ファイルサイズの数値 |
| `total_size` 不明かつ最終チャンク (`is_last = true`) | `offset + chunk_len` (実際のサイズが確定する) |
| `total_size` 不明かつ途中チャンク | `*` (不明を示す) |

---

## 5. リトライ戦略

`GraphApiChunkStrategy::upload_chunk` はチャンク単位でリトライを行う。

| 条件 | 挙動 |
|---|---|
| ネットワークエラー (`reqwest::Error`) | 最大 `MAX_CHUNK_RETRIES` 回リトライ |
| HTTP 5xx (サーバーエラー) | 最大 `MAX_CHUNK_RETRIES` 回リトライ |
| HTTP 4xx またはその他 | 即座に失敗 (リトライしない) |

バックオフ: `500ms × attempt` の線形バックオフ（attempt は 1 始まり）。

リトライ上限を超えた場合、`ChunkUploader::run` はチャネルを枯渇させて `result_tx` にエラーを送信し、`flush()` でエラーが返る。

---

## 6. キャンセル

`ChunkUploader::run` はチャンクの送信前に `cancellation_token` の `AtomicBool` を確認する。
`true` が検出された場合、`ErrorKind::Interrupted` を `result_tx` に送信してループを抜ける。

キャンセルは `JobManager::request_cancel()` から `WM_APP_FILE_OP_CANCEL` メッセージ経由で UI スレッドから要求される。

---

## 7. 進捗通知のメッセージフロー

```
ChunkUploader::run
  └─ チャンク完了ごとに progress_callback(chunk_len) を呼び出す

cross_fs_copy_items の progress_callback
  └─ FileOperationNotifier::notify_progress(ProgressInfo)
       └─ PostMessage(hwnd, WM_APP_FILE_OP_PROGRESS, ...)

UI スレッド (WndProc)
  └─ WM_APP_FILE_OP_PROGRESS
       └─ FileOperationController::handle_file_op_progress()
            └─ 進捗ダイアログ・ステータスバーを更新
```

ACK 方式により `write()` は実際のアップロード速度でブロックするため、`progress_callback` はローカル読み込み速度ではなくクラウドへの実転送速度を反映する。

---

## 8. SharePoint と OneDrive の差異

| 項目 | SharePoint | OneDrive (Business / Personal) |
|---|---|---|
| エンドポイント変換 | `.../root:/{path}:/content` → `.../createUploadSession` | 同上 |
| 認証トークン | `AuthService` (Business OAuth) | Business: `AuthService` / Personal: 専用 `AuthService` |
| Writer 実装 | `SharePointWriter` (`writer.rs`) | `OneDriveWriter` (`onedrive_filesystem/writer.rs`) |
| バックグラウンドタスク | `sharepoint_filesystem/writer.rs::background_upload_task` | `onedrive_filesystem/upload.rs::background_upload_task` |
| ストラテジー | `GraphApiChunkStrategy` (共通) | `GraphApiChunkStrategy` (共通) |

どちらも同一の `GraphApiChunkStrategy` と `ChunkUploader` を使用するため、HTTP 送信ロジックは共有されている。

---

## 9. 制約・既知の制限

- **チャンクサイズは 320 KiB の倍数でなければならない** (Graph API 仕様)。`SESSION_CHUNK_SIZE` を変更する場合は `4 * 327_680` の形式を維持すること。
- **ファイルサイズが不明な場合**、最終チャンクを判定するためにチャネルの切断 (`Disconnected`) を利用する。ファイルサイズが既知の場合は `total_size: Some(n)` を渡すことを推奨する。
- **アップロードセッションの有効期限** (Graph API 側: 通常 24 時間) は管理していない。長時間の一時停止後に再開する機能は未実装。
- **部分的な失敗のリジューム** は未対応。リトライは同一チャンクの再送のみで、セッション全体を再開する機能はない。
- **`try_recv` によるデッドロック回避**: `write()` が `ack_rx.recv()` でブロック中に `rx.recv().await` を呼ぶと循環デッドロックになるため、ピークアヘッドには必ず `try_recv()` を使用する。
