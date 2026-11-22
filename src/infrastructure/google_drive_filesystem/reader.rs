use super::provider::{check_drive_response, extract_file_id, probe_item, shortcut_target_of};
use crate::domain::error::AppError;
use crate::domain::file_system::ExportPlan;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{
    spawn_streaming_download, spawn_streaming_download_sized,
};
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::Read;
use std::path::Path;

/// Returns a reader that downloads on a background thread and is read through a pipe.
///
/// It fetches the file body with `GET /files/{id}?alt=media` (the common `open_read` convergence
/// of #752).
///
/// **Native formats such as Google Docs (`application/vnd.google-apps.*`) cannot pass through
/// here** (#1868). The actual item exists only on Drive, and `?alt=media` returns 403. In a
/// listing, `to_file_item` makes everything except a folder a plain `FileType::File`, so they can
/// be selected like ordinary files, and cross-FS copy, the lazy rendering of D&D / paste to the
/// outside, hash verification, file splitting and duplicate scanning all pass through here. The
/// error translation is done by [`check_drive_response`] — the response body names the reason, so this
/// function does not have to change the URL.
///
/// **Even after #1874, this function does not divert to export (`export`).** A conversion
/// changes the semantics of a copy, so only the routes where that makes sense — copy and D&D /
/// paste to the outside — call [`open_export`] (via [`ExportableFileSystem`]). If this were
/// rewritten, hash verification, file splitting and duplicate scanning would all fall to a
/// conversion as well. A native format that arrives at this function **is correctly stopped by
/// the diagnosis of #1868, even if it is a kind that can be exported**.
///
/// [`ExportableFileSystem`]: crate::domain::file_system::ExportableFileSystem
///
/// A failure surfaces in the **return value** of `open_read` (since #1864,
/// `spawn_streaming_download` waits until it has inspected the response headers).
///
/// **This alone does not guarantee that no 0-byte container is left at the destination**
/// (PR#1876 review P3 / #1878). For a destination whose `requires_create_before_write()` is true
/// (Box / Google Drive), `open_write` needs a real id, so the actual item to write to may be
/// created **before this function is called** — indeed it was so until #1878, and a container was
/// left only when the destination was a cloud (the in-app verification of #1864 used a local
/// destination, where `open_write` comes after `open_read`, and generalized from that side alone
/// to "nothing is left"). Now `copy_one_item` places `create_file` **after** `open_read`, so
/// **this failure makes nothing get created at the destination**. Dropping the laziness on the FS
/// side (#1864) is not enough to close it; **it holds only in combination with the ordering on
/// the job side**.
///
/// **A shortcut also has no body bytes**, so only on failure the target is looked up and
/// downloaded again once (#1869). With the reverse order — looking up "is it a shortcut?" first —
/// **every time an ordinary file is opened, one more round trip is added**. Whether something is a
/// shortcut cannot be told from the id, and the callers that hand it over (a listing row, a pin,
/// the cross-cutting aggregation of tags) do not carry it around either.
///
/// "Failure" is enough as the trigger for the second try because [`spawn_streaming_download`] now
/// returns after seeing the response headers (#1864). If it were still lazy, this failure would
/// surface at the first `read()` — not here but **after the destination container had been
/// created** — and there would have been no place to try again.
///
/// If it is not a shortcut, **the first failure is returned as it is**. The diagnosis is not
/// replaced with "could not look up the target". Native formats also pass through this arm — the
/// 403 of `?alt=media` is the same, but they have no `shortcutDetails`, so the target is `None`
/// and the diagnosis of #1868 remains as it is.
///
/// # The name rides on that single request (PR#1876 review P2)
///
/// The wording of `GoogleDriveNotDownloadable` instructs "open that item in the browser and export
/// it", so without a name, under a folder or with a multi-selection, it stops with **no way to
/// tell which one to export**. The FS boundary path of Drive is the opaque id `gdrive://{id}` and
/// contains no name, and the `FileItem.name` that the caller (`cross_fs_copy_items`) has is
/// discarded by `open_read(&src_path)?`, so **only this layer can look up the name**.
///
/// However, no dedicated round trip is added — the `SHORTCUT_FIELDS` that the lookup above
/// requests already contains `name`, so **both the "target" and the "name" are taken from the
/// same single response**. As a result, the round trips `open_read` uses have not grown by even
/// one since #1869.
///
/// If the name cannot be looked up, it stays `None` and falls to a **wording that does not touch
/// the name**. The id is not substituted because `1a2B3c…` is only noise to the user (#1427).
///
/// A failure retried on the target also carries **the name of the item that was looked up (= the
/// shortcut the user selected in the listing)**. It is not the target's name because the spelling
/// shown on the selected row is easier for the user to identify.
pub fn open_read(http: &CloudHttp<'_>, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = extract_file_id(path);
    let first_error = match download(http, &file_id) {
        Ok(reader) => return Ok(reader),
        Err(e) => e,
    };
    // If the lookup itself fails, treat it as "could not look up" = the same as `None` (guide with
    // the original error).
    let probe = block_on_async(probe_item(http, &file_id)).unwrap_or_default();
    let name = probe.as_ref().map(|file| file.name.clone());
    match probe
        .as_ref()
        .and_then(|file| shortcut_target_of(file, &file_id))
    {
        Some(target) => download(http, target).map_err(|e| with_name(e, name)),
        None => Err(with_name(first_error, name)),
    }
}

/// Returns a reader that reads a native format while exporting it with `export`, and its actual
/// byte count (#1874).
///
/// `GET /files/{id}/export?mimeType=…`. The format to request is
/// [`ExportPlan::mime_type`](crate::domain::file_system::ExportPlan::mime_type), which comes from
/// **the same single kind** as the name created at the destination (`domain::google_export`). If a
/// different spelling were built here, it would be possible to write the content of an xlsx under
/// a `.docx` name.
///
/// # The `size` in a listing cannot be used
///
/// The `Option<u64>` in the return value is the `Content-Length` of the response. Drive also
/// returns `size` for native formats, but it is not the amount of body bytes (measurement
/// 2026-08-26: the listed value of a document is 25,403, whereas the docx is 3,032,344 = about 119
/// times). **The denominator can be swapped for this value only because `open_read` comes before
/// `open_write`** (#1878) — in the reverse order, the real total would be known only after the
/// writing has started.
///
/// # One round trip only on failure
///
/// The same shape as [`open_read`] (#1869 / PR#1876 review P2). **The success route adds no round
/// trip**.
///
/// - A **shortcut** (#1869) cannot be exported with its own id. The target's kind is already
///   reflected in the plan via `effective_mime` (= the format and the name are correct), so only
///   the id is looked up again
/// - If the reason for the failure is `GoogleDriveNotDownloadable` /
///   `GoogleDriveExportTooLarge`, the wording instructs "open that item in the browser", so **the
///   name is attached**
pub fn open_export(
    http: &CloudHttp<'_>,
    path: &Path,
    plan: &ExportPlan,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
    let file_id = extract_file_id(path);
    let first_error = match export(http, &file_id, plan.mime_type) {
        Ok(sized) => return Ok(sized),
        Err(e) => e,
    };
    let probe = block_on_async(probe_item(http, &file_id)).unwrap_or_default();
    let name = probe.as_ref().map(|file| file.name.clone());
    match probe
        .as_ref()
        .and_then(|file| shortcut_target_of(file, &file_id))
    {
        Some(target) => export(http, target, plan.mime_type).map_err(|e| with_name(e, name)),
        None => Err(with_name(first_error, name)),
    }
}

/// Puts the name **only into errors that come from the absence of body bytes** (PR#1876 review
/// P2 / #1874).
///
/// Other errors are left alone. The name is a "nice to have", not the reason for the failure itself.
fn with_name(err: AppError, name: Option<String>) -> AppError {
    match err {
        AppError::GoogleDriveNotDownloadable(_) => AppError::GoogleDriveNotDownloadable(name),
        AppError::GoogleDriveExportTooLarge(_) => AppError::GoogleDriveExportTooLarge(name),
        other => other,
    }
}

/// Reads `file_id` while exporting it to `mime_type`. It may be called **twice within the same
/// operation** from `open_export` (the retry on a shortcut's target).
fn export(
    http: &CloudHttp<'_>,
    file_id: &str,
    mime_type: &str,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
    // `mimeType` contains `/` and `+` (`…wordprocessingml.document` / `…script+json`), so
    // embedding it raw breaks it as a query value. The construction is aligned with the other URLs
    // of the provider, using `urlencoding::encode`.
    let url = format!(
        "{}/files/{}/export?mimeType={}",
        http.base_url,
        file_id,
        urlencoding::encode(mime_type)
    );
    let request = http.transfer_client.get(&url).bearer_auth(http.token);

    spawn_streaming_download_sized(request, |r| async move {
        check_drive_response(r, "open_export").await
    })
}

/// Goes to fetch the body of `file_id`. It may be called **twice within the same operation** from
/// `open_read`.
fn download(http: &CloudHttp<'_>, file_id: &str) -> Result<Box<dyn Read + Send>, AppError> {
    let url = format!("{}/files/{}?alt=media", http.base_url, file_id);
    let request = http.transfer_client.get(&url).bearer_auth(http.token);

    spawn_streaming_download(request, |r| async move {
        check_drive_response(r, "open_read").await
    })
}
