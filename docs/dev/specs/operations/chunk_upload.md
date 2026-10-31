# Chunked Upload Specification

How large files are uploaded to SharePoint, OneDrive, Google Drive and Box.
It uses the Microsoft Graph API resumable upload session (SharePoint and OneDrive), the Google Drive resumable session and the Box upload session, and `ChunkUploader` carries the provider-independent orchestration.
Unless noted otherwise, the rest of this document describes the route of the Graph twins (SharePoint and OneDrive).

---

## 1. Architecture overview

```
Application layer
  cross_fs_copy_items         File transfer loop (with a progress callback)

Infrastructure layer
  GraphFileSystem<P>          Common base of the Graph twins (SharePoint / OneDrive).
                              open_write decides the mode and spawns the background task
  GraphWriter                 std::io::Write implementation (called from the UI thread / job workers).
                              Wraps GraphUploadMode::SimplePut / UploadSession
  ChunkUploader               Chunk-sending orchestrator (background Tokio task)
  GraphApiChunkStrategy       HTTP sending for the Graph API (ChunkUploadStrategy implementation)
```

SharePoint / OneDrive sit on the common base `GraphFileSystem<P>`, so the types and files of the upload
route are unified into one line for the Graph twins (there is no per-provider Writer). For the details of
the cluster layout, see
[`docs/dev/development/cloud_storage_providers.md`](../../development/cloud_storage_providers.md).

Implementation files:
- [`src/infrastructure/chunk_uploader.rs`](../../../../src/infrastructure/chunk_uploader.rs) — orchestrator and strategy trait
- [`src/infrastructure/upload_config.rs`](../../../../src/infrastructure/upload_config.rs) — size constants
- [`src/infrastructure/graph_filesystem.rs`](../../../../src/infrastructure/graph_filesystem.rs) — `open_write` (mode decision and task spawn)
- [`src/infrastructure/graph_filesystem/writer.rs`](../../../../src/infrastructure/graph_filesystem/writer.rs) — Writer shared by the Graph twins (`GraphWriter` / `GraphUploadMode`)
- [`src/infrastructure/graph_filesystem/upload.rs`](../../../../src/infrastructure/graph_filesystem/upload.rs) — session creation and background task shared by the Graph twins
- [`src/infrastructure/box_filesystem/writer.rs`](../../../../src/infrastructure/box_filesystem/writer.rs) — Box Writer (creates a `ChunkUploader` with `BoxChunkStrategy`)
- [`src/infrastructure/google_drive_filesystem/writer.rs`](../../../../src/infrastructure/google_drive_filesystem/writer.rs) — Google Drive Writer (creates a `ChunkUploader` with `GoogleDriveChunkStrategy`)

> [!NOTE]
> `ChunkUploadStrategy` is a provider-specific trait responsible for HTTP sending, and it has the
> implementations `GraphApiChunkStrategy` (SharePoint / OneDrive), `GoogleDriveChunkStrategy` and
> `BoxChunkStrategy`. Box needs a `commit` after all parts are sent, so the trait has a **`finalize()` hook
> that is a no-op by default**, and `BoxChunkStrategy` commits there (Graph / Google Drive keep the default
> implementation, so their behavior does not change). Box differs from Graph in that the total size is
> required when the session is created, the part size is the server-specified `part_size`, and a SHA-1
> `Digest` is attached to each part and to the whole. For the details, see
> [`docs/dev/specs/filesystem/box.md`](../filesystem/box.md).

---

## 2. Chunk size settings

| Constant | Value | Rationale |
|---|---|---|
| `SIMPLE_UPLOAD_LIMIT` | 4 MiB | Upper limit of the Graph API simple PUT endpoint |
| `SESSION_CHUNK_SIZE` | 1.25 MiB (4 × 320 KiB) | Graph API specification: a chunk must be a multiple of 320 KiB. Using a multiple of 4 keeps down the HTTP round trips while securing the granularity of progress |
| `MAX_CHUNK_ATTEMPTS` | 3 times | Maximum number of attempts for a network blip or a 5xx (first try + 2 retries) |

When the file size is at most `SIMPLE_UPLOAD_LIMIT`, a simple PUT (`SimplePut` mode) is used; when it is larger, an upload session (`UploadSession` mode) is used.

---

## 3. Upload session flow

```
Caller (cross_fs_copy_items)
  │
  ▼
GraphFileSystem::open_write()
  ├─ file size ≤ 4 MiB           → SimplePut mode (simple PUT at flush)
  └─ file size > 4 MiB / unknown → UploadSession mode
       │
       ├─ POST .../createUploadSession  →  get uploadUrl
       ├─ create an mpsc channel (tx/rx) and an ACK channel (ack_tx/ack_rx)
       └─ spawn background_upload_task on Tokio

GraphWriter::write(buf)                   ← UI thread / JobManager worker
  │
  ├─ append to chunk_buf
  └─ when chunk_buf.len() > SESSION_CHUNK_SIZE (strictly greater):
       ├─ tx.blocking_send(UploadChunk { data, is_last: false })  → send to the background task
       └─ ack_rx.recv()                    ← blocks the caller until the chunk is done

background_upload_task (Tokio)
  └─ ChunkUploader::run()
       ├─ receive a chunk with rx.recv()
       ├─ PUT with GraphApiChunkStrategy::upload_chunk() (is_last is passed as the message has it)
       ├─ success → update offset → progress_callback(chunk_len) → ack_tx.send(())
       │            → if is_last, leave for the finalization
       └─ failure → send the error to result_tx and leave

GraphWriter::flush()
  ├─ send the held-back remaining bytes as UploadChunk { data, is_last: true }
  ├─ drop tx
  └─ wait for the final result of the background task with result_rx.recv()
```

> [!IMPORTANT]
> The end (the last chunk) travels as `UploadChunk::is_last` in the same message as the data.
> `write()` cuts a chunk out only when the buffer is `> SESSION_CHUNK_SIZE` (**strictly greater**), so the
> buffer always keeps 1..=`SESSION_CHUNK_SIZE` bytes and the last chunk is always sent from `flush()`.
> It used to infer the end from the channel's disconnection (`Disconnected` of `try_recv`), but because
> `flush()` does "send the last chunk" and "drop the Sender" in two steps, a receiver that woke up between
> them missed `is_last`. When the amount written was a multiple of the chunk size, it missed it
> deterministically (#1553).
> The Google Drive / Box Writers signal the end in the same way.

---

## 4. Building the Content-Range header

The Graph API requires `Content-Range: bytes {start}-{end}/{total}` for every chunk.
`GraphApiChunkStrategy::build_content_range` decides the value by these rules:

| Condition | total field |
|---|---|
| `total_size` is known | The file size as a number |
| `total_size` is unknown and this is the last chunk (`is_last = true`) | `offset + chunk_len` (the actual size is now fixed) |
| `total_size` is unknown and this is an intermediate chunk | `*` (indicates unknown) |

---

## 5. Retry strategy

`GraphApiChunkStrategy::upload_chunk` retries per chunk.

| Condition | Behavior |
|---|---|
| Network error (`reqwest::Error`) | Up to `MAX_CHUNK_ATTEMPTS` attempts (first try + 2 retries) |
| HTTP 5xx (server error) | Up to `MAX_CHUNK_ATTEMPTS` attempts (first try + 2 retries) |
| HTTP 4xx or anything else | Fails immediately (no retry) |

Backoff: a linear backoff of `500ms × attempt` (attempt starts at 1).

When it has not succeeded by the attempt limit (`MAX_CHUNK_ATTEMPTS` times), `ChunkUploader::run` does not drain the channel; it `break`s out of the receive loop. This drops `rx` (the Receiver) and `ack_tx`, so the writer side's `ack_rx.recv()` / `blocking_send` return with an error (the same treatment as the cancel branch). It also sends the error to `result_tx`, so `flush()` returns the error.

---

## 6. Cancel

`ChunkUploader::run` checks the `AtomicBool` of `cancellation_token` before sending a chunk.
When `true` is detected, it sends `ErrorKind::Interrupted` to `result_tx` and leaves the loop.

A cancel is requested when `JobManager::request_cancel()` is called from the UI thread via `AppMessage::FileOpCancel { job_id }`.

---

## 7. Message flow of progress notification

```
ChunkUploader::run
  └─ calls progress_callback(chunk_len) each time a chunk completes

progress_callback of cross_fs_copy_items
  └─ FileOperationNotifier::notify_progress(ProgressInfo)
       └─ post_app_message(hwnd, AppMessage::FileOpProgress(ProgressPayload))

UI thread (WndProc)
  └─ WM_APP_DISPATCH → AppMessage::FileOpProgress
       └─ FileOperationController::handle_file_op_progress()
            └─ updates the progress dialog and the status bar
```

Because the ACK scheme makes `write()` block at the actual upload speed, `progress_callback` reflects the real transfer speed to the cloud rather than the local read speed.

---

## 8. Differences between SharePoint and OneDrive

With the integration into the common base `GraphFileSystem<P>`, the types and files of the upload route
are all shared by the Graph twins (`GraphWriter` / `graph_filesystem/upload.rs::background_upload_task` /
`GraphApiChunkStrategy` / `ChunkUploader`). The only provider differences left are the differences in the
`GraphProvider` implementations.

| Item | SharePoint | OneDrive (Business / Personal) |
|---|---|---|
| Origin of the content URL (`GraphProvider::content_root`) | `{base_url}/drives/{drive_id}` | `{base_url}/me/drive` |
| Path resolution (`GraphProvider::resolve_context`) | Resolves site/library → `drive_id` (with a cache inside the provider) | Canonical path resolution of the URL prefix and `items/{id}` |
| Authentication token | `AuthService` (Business OAuth) | Business: `AuthService` / Personal: a dedicated `AuthService` |

Both differences stop at the point where `open_write` builds the URL. From the conversion of `:/content` →
`:/createUploadSession` (`create_upload_session`) onward — chunk sending, retry, progress notification
and cancel — the implementation is entirely shared, and there is no provider difference in the HTTP
sending logic.

---

## 9. Constraints and known limitations

- **The chunk size must be a multiple of 320 KiB** (Graph API specification). When changing `SESSION_CHUNK_SIZE`, keep the form `4 * 327_680`.
- **Even when the file size is unknown**, the last chunk can be identified by `UploadChunk::is_last`, so the total of `Content-Range` is fixed as `offset + chunk_len`. However, a caller that can pass `total_size: Some(n)` should do so (the total is then fixed for every chunk, and the server-side validation also works).
- **The expiry of an upload session** (on the Graph API side: normally 24 hours) is not managed. A feature to resume after a long pause is not implemented.
- **Resuming after a partial failure** is not supported. A retry only resends the same chunk; there is no feature to resume the whole session.
- **Order of sending and receiving the ACK**: `write()` blocks on `ack_rx.recv()`, so after sending a
  chunk, `ChunkUploader::run` **must first `ack_tx.send(())`** and only then enter the next
  `rx.recv().await`. In the reverse order, the `write()` waiting for the ACK and the `run()` waiting for
  the next chunk deadlock in a cycle.
- **Treat it as a failure if `run` exits without having observed the last chunk**. If the caller drops the Writer without reaching `flush()` because of a cancel or a read failure, the channel closes and the loop exits. Treating this as success would make Box `commit` only the parts that were ACKed and **finalize a partial file as a finished one**. Neither the finalization nor a success report is made.
- **0 bytes × unknown size**: entering the session route with this combination leaves no chunk to send, and no file is created on the server. It is treated the same as above, and `flush()` returns a failure (returning `Ok` would falsely report "written"). The current callers do not create this combination (on the route that passes `size_hint`, 0 bytes is sorted to the simple PUT side).
