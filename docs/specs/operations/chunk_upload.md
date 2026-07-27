# チャンクアップロード 仕様書

SharePoint・OneDrive への大容量ファイルアップロードの仕組み。
Microsoft Graph API のレジュームアップロードセッションを使用し、`ChunkUploader` がプロバイダー非依存のオーケストレーションを担う。

---

## 1. アーキテクチャ概要

```
Application 層
  cross_fs_copy_items         ファイル転送ループ（進捗コールバック付き）

Infrastructure 層
  GraphFileSystem<P>          Graph 双子（SharePoint / OneDrive）の共通基盤。
                              open_write でモードを判定しバックグラウンドタスクをスポーン
  GraphWriter                 std::io::Write 実装（UI スレッド / ジョブワーカーから呼ばれる）。
                              GraphUploadMode::SimplePut / UploadSession を内包
  ChunkUploader               チャンク送信オーケストレーター（バックグラウンド Tokio タスク）
  GraphApiChunkStrategy       Graph API 向け HTTP 送信（ChunkUploadStrategy 実装）
```

SharePoint / OneDrive は共通基盤 `GraphFileSystem<P>` に載っており、アップロード経路の型とファイルは
Graph 双子で 1 系統に統合されている（provider 別の Writer は存在しない）。クラスタ構成の詳細は
[`docs/development/cloud_storage_providers.md`](../../development/cloud_storage_providers.md) を参照。

実装ファイル:
- [`src/infrastructure/chunk_uploader.rs`](../../../src/infrastructure/chunk_uploader.rs) — オーケストレーター・ストラテジートレイト
- [`src/infrastructure/upload_config.rs`](../../../src/infrastructure/upload_config.rs) — サイズ定数
- [`src/infrastructure/graph_filesystem.rs`](../../../src/infrastructure/graph_filesystem.rs) — `open_write`（モード判定・タスクのスポーン）
- [`src/infrastructure/graph_filesystem/writer.rs`](../../../src/infrastructure/graph_filesystem/writer.rs) — Graph 双子共通の Writer（`GraphWriter` / `GraphUploadMode`）
- [`src/infrastructure/graph_filesystem/upload.rs`](../../../src/infrastructure/graph_filesystem/upload.rs) — Graph 双子共通のセッション作成・バックグラウンドタスク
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
| `MAX_CHUNK_ATTEMPTS` | 3 回 | ネットワーク瞬断や 5xx に対する最大試行回数（初回 + リトライ 2 回） |

ファイルサイズが `SIMPLE_UPLOAD_LIMIT` 以下の場合は単純 PUT (`SimplePut` モード)、超える場合はアップロードセッション (`UploadSession` モード) を使用する。

---

## 3. アップロードセッションのフロー

```
呼び出し元 (cross_fs_copy_items)
  │
  ▼
GraphFileSystem::open_write()
  ├─ ファイルサイズ ≤ 4 MiB      → SimplePut モード (flush 時に単純 PUT)
  └─ ファイルサイズ > 4 MiB / 不明 → UploadSession モード
       │
       ├─ POST .../createUploadSession  →  uploadUrl を取得
       ├─ mpsc チャネル (tx/rx) と ACK チャネル (ack_tx/ack_rx) を作成
       └─ background_upload_task を Tokio でスポーン

GraphWriter::write(buf)                   ← UI スレッド / JobManager ワーカー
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

GraphWriter::flush()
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
| ネットワークエラー (`reqwest::Error`) | 最大 `MAX_CHUNK_ATTEMPTS` 回試行（初回 + リトライ 2 回） |
| HTTP 5xx (サーバーエラー) | 最大 `MAX_CHUNK_ATTEMPTS` 回試行（初回 + リトライ 2 回） |
| HTTP 4xx またはその他 | 即座に失敗 (リトライしない) |

バックオフ: `500ms × attempt` の線形バックオフ（attempt は 1 始まり）。

試行上限（`MAX_CHUNK_ATTEMPTS` 回）まで成功しなかった場合、`ChunkUploader::run` はチャネルを枯渇させて `result_tx` にエラーを送信し、`flush()` でエラーが返る。

---

## 6. キャンセル

`ChunkUploader::run` はチャンクの送信前に `cancellation_token` の `AtomicBool` を確認する。
`true` が検出された場合、`ErrorKind::Interrupted` を `result_tx` に送信してループを抜ける。

キャンセルは UI スレッドから `AppMessage::FileOpCancel { job_id }` を経て `JobManager::request_cancel()` が呼ばれることで要求される。

---

## 7. 進捗通知のメッセージフロー

```
ChunkUploader::run
  └─ チャンク完了ごとに progress_callback(chunk_len) を呼び出す

cross_fs_copy_items の progress_callback
  └─ FileOperationNotifier::notify_progress(ProgressInfo)
       └─ post_app_message(hwnd, AppMessage::FileOpProgress(ProgressPayload))

UI スレッド (WndProc)
  └─ WM_APP_DISPATCH → AppMessage::FileOpProgress
       └─ FileOperationController::handle_file_op_progress()
            └─ 進捗ダイアログ・ステータスバーを更新
```

ACK 方式により `write()` は実際のアップロード速度でブロックするため、`progress_callback` はローカル読み込み速度ではなくクラウドへの実転送速度を反映する。

---

## 8. SharePoint と OneDrive の差異

共通基盤 `GraphFileSystem<P>` への統合により、アップロード経路の型とファイルはすべて Graph 双子で
共通になった（`GraphWriter` / `graph_filesystem/upload.rs::background_upload_task` /
`GraphApiChunkStrategy` / `ChunkUploader`）。残る provider 差は `GraphProvider` の実装差だけである。

| 項目 | SharePoint | OneDrive (Business / Personal) |
|---|---|---|
| コンテンツ URL の起点 (`GraphProvider::content_root`) | `{base_url}/drives/{drive_id}` | `{base_url}/me/drive` |
| パス解決 (`GraphProvider::resolve_context`) | site/library → `drive_id` を解決（provider 内キャッシュ付き） | URL prefix と `items/{id}` の正規パス解決 |
| 認証トークン | `AuthService` (Business OAuth) | Business: `AuthService` / Personal: 専用 `AuthService` |

いずれも `open_write` が URL を組み立てるまでの差異にとどまる。`:/content` →
`:/createUploadSession` の変換（`create_upload_session`）以降は、チャンク送信・リトライ・進捗通知・
キャンセルまで完全に共通の実装であり、HTTP 送信ロジックに provider 差はない。

---

## 9. 制約・既知の制限

- **チャンクサイズは 320 KiB の倍数でなければならない** (Graph API 仕様)。`SESSION_CHUNK_SIZE` を変更する場合は `4 * 327_680` の形式を維持すること。
- **ファイルサイズが不明な場合**、最終チャンクを判定するためにチャネルの切断 (`Disconnected`) を利用する。ファイルサイズが既知の場合は `total_size: Some(n)` を渡すことを推奨する。
- **アップロードセッションの有効期限** (Graph API 側: 通常 24 時間) は管理していない。長時間の一時停止後に再開する機能は未実装。
- **部分的な失敗のリジューム** は未対応。リトライは同一チャンクの再送のみで、セッション全体を再開する機能はない。
- **`try_recv` によるデッドロック回避**: `write()` が `ack_rx.recv()` でブロック中に `rx.recv().await` を呼ぶと循環デッドロックになるため、ピークアヘッドには必ず `try_recv()` を使用する。
