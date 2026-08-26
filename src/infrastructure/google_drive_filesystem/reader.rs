use super::provider::{check_drive_response, extract_file_id, shortcut_target};
use crate::domain::error::AppError;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::Read;
use std::path::Path;

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
///
/// `GET /files/{id}?alt=media` でファイル本体を取得する（#752 の共通 `open_read` 収束）。
///
/// **Google ドキュメント等のネイティブ形式（`application/vnd.google-apps.*`）はここを通れない**
/// （#1868）。Drive 上にしか実体が無く、`?alt=media` は 403 を返す。一覧では
/// `to_file_item` が folder 以外を一律 `FileType::File` にするので普通のファイルと同じように
/// 選べてしまい、クロス FS コピー・外部への D&D／貼り付けの遅延レンダリング・ハッシュ検証・
/// ファイル分割・重複走査が全部ここを通る。翻訳は [`check_drive_response`] が行う——応答本文
/// が理由を名乗るので、この関数は URL を変えずに済む。
///
/// 失敗は `open_read` の**戻り値**で表面化する（#1864 で `spawn_streaming_download` が応答
/// ヘッダーの検査まで待つようになった）ため、宛先に 0 バイトの器は残らない。
///
/// **ショートカットも本体バイトを持たない**ので、失敗したときだけ参照先を引いて
/// 1 度だけ引き直す（#1869）。順序が逆——先に「ショートカットか」を引く形——だと、
/// **ふつうのファイルを開くたびに 1 往復増える**。ショートカットかどうかは id からは
/// 分からず、渡してくる側（一覧の行・ピン留め・タグの横断集約）も持ち回っていない。
///
/// 引き直しの引き金が「失敗」で足りるのは、[`spawn_streaming_download`] が応答ヘッダーを
/// 見てから戻るようになったため（#1864）。遅延したままなら、この失敗は最初の `read()`
/// ——ここではなく**書き込み先の器を作った後**——で表面化して、引き直す場所が無かった。
///
/// ショートカットでなければ**最初の失敗をそのまま返す**。診断を「参照先を引けなかった」に
/// すり替えない。ネイティブ形式もこの腕を通る——`?alt=media` の 403 は同じでも、
/// `shortcutDetails` を持たないので参照先は `None` になり、#1868 の診断がそのまま残る。
pub fn open_read(http: &CloudHttp<'_>, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = extract_file_id(path);
    let first_error = match download(http, &file_id) {
        Ok(reader) => return Ok(reader),
        Err(e) => e,
    };
    match block_on_async(shortcut_target(http, &file_id)) {
        Ok(Some(target)) => download(http, &target),
        _ => Err(first_error),
    }
}

/// `file_id` の本体を取りに行く。`open_read` から**同じ操作の中で 2 回**呼ばれうる。
fn download(http: &CloudHttp<'_>, file_id: &str) -> Result<Box<dyn Read + Send>, AppError> {
    let url = format!("{}/files/{}?alt=media", http.base_url, file_id);
    let request = http.client.get(&url).bearer_auth(http.token);

    spawn_streaming_download(request, |r| async move {
        check_drive_response(r, "open_read").await
    })
}
