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
/// **#1874 の後も、この関数は書き出し（`export`）へ振らない。** 変換はコピーの意味論を
/// 変えるので、それが意味を持つ経路——コピーと外部への D&D／貼り付け——だけが
/// [`open_export`] を呼ぶ（[`ExportableFileSystem`] 経由）。ここを書き換えると、ハッシュ検証・
/// ファイル分割・重複走査まで一律に変換へ倒れる。この関数へ来たネイティブ形式は
/// **書き出せる種別でも #1868 の診断で止まるのが正しい**。
///
/// [`ExportableFileSystem`]: crate::domain::file_system::ExportableFileSystem
///
/// 失敗は `open_read` の**戻り値**で表面化する（#1864 で `spawn_streaming_download` が応答
/// ヘッダーの検査まで待つようになった）。
///
/// **これだけでは宛先に 0 バイトの器が残らないとは言えない**（PR#1876 レビュー P3 / #1878）。
/// `requires_create_before_write()` が真の宛先（Box / Google Drive）は `open_write` に実 id が
/// 要るため、書き込み先の実体を作るのが**この関数の呼び出しより前**になりうる——実際 #1878 まで
/// そうなっていて、宛先がクラウドのときだけ器が残っていた（#1864 の実機検証がローカル宛先で、
/// `open_write` が `open_read` の後にある側だけを見て「残らない」と一般化していた）。
/// いまは `copy_one_item` が `create_file` を `open_read` の**後ろ**へ置いているので、
/// **この失敗は宛先に何も作らせない**。FS 側の遅延をやめる（#1864）だけでは閉じず、
/// **ジョブ側の順序と対で初めて成立する**。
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
///
/// # 名前はその 1 本に相乗りさせる（PR#1876 レビュー P2）
///
/// `GoogleDriveNotDownloadable` の文言は「その項目をブラウザーで開いて書き出せ」と指示する
/// ものなので、名前が無いとフォルダー配下や複数選択で**どれを書き出せばいいのか分からない**
/// まま止まる。Drive の FS 境界パスは `gdrive://{id}` の不透明 id で名前を含まず、呼び出し側
/// （`cross_fs_copy_items`）が持つ `FileItem.name` は `open_read(&src_path)?` で捨てられるため、
/// **名前を引けるのはこの層だけ**。
///
/// ただし専用の往復は足さない——上の探索が要求する `SHORTCUT_FIELDS` は元から `name` を
/// 含んでいるので、**同じ 1 本の応答から「参照先」と「名前」の両方**を取る。結果、`open_read`
/// が使う往復は #1869 の時点から 1 本も増えていない。
///
/// 名前を引けなければ `None` のまま**名前に触れない文言**へ倒す。id で代用しないのは
/// `1a2B3c…` が利用者にとって雑音でしかないから（#1427）。
///
/// 参照先で引き直した失敗にも**探索した項目（＝利用者が一覧で選んだショートカット）の名前**を
/// 添える。参照先の名前ではないのは、選んだ行に出ている綴りのほうが利用者にとって同定しやすい
/// ため。
pub fn open_read(http: &CloudHttp<'_>, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = extract_file_id(path);
    let first_error = match download(http, &file_id) {
        Ok(reader) => return Ok(reader),
        Err(e) => e,
    };
    // 探索そのものが失敗したら「引けなかった」＝ `None` と同じ扱い（元のエラーで案内する）。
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

/// ネイティブ形式を `export` で書き出しながら読むリーダーと、その実バイト数を返す（#1874）。
///
/// `GET /files/{id}/export?mimeType=…`。撃つ形式は
/// [`ExportPlan::mime_type`](crate::domain::file_system::ExportPlan::mime_type) で、宛先に作る
/// 名前と**同じ 1 つの種別**から出ている（`domain::google_export`）。ここで別の綴りを組むと、
/// `.docx` という名前で xlsx の中身を書く形が作れてしまう。
///
/// # 一覧の `size` は使えない
///
/// 戻り値の `Option<u64>` は応答の `Content-Length`。Drive はネイティブ形式にも `size` を
/// 返すが、それは本体バイトの量ではない（実測 2026-08-26: document の一覧値 25,403 に対し
/// docx は 3,032,344 ＝約 119 倍）。**分母をこの値に取り替えられるのは、`open_read` が
/// `open_write` より前にあるから**（#1878）——順序が逆なら、書き込みを始めた後にしか
/// 本当の総量が分からない。
///
/// # 失敗したときだけ 1 往復
///
/// [`open_read`] と同じ形（#1869 / PR#1876 レビュー P2）。**成功経路では往復を増やさない**。
///
/// - **ショートカット**（#1869）は自分の id で `export` できない。参照先の種別は
///   `effective_mime` 経由で計画に既に反映されている（＝形式と名前は正しい）ので、
///   引き直すのは id だけ
/// - 落ちた理由が `GoogleDriveNotDownloadable` / `GoogleDriveExportTooLarge` なら、文言が
///   「その項目をブラウザーで開け」と指示するものなので**名前を添える**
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

/// **本体バイトが無いことに由来するエラーにだけ**名前を入れる（PR#1876 レビュー P2 / #1874）。
///
/// 他のエラーには触らない。名前は「あると助かる」ものであって、失敗の理由そのものではない。
fn with_name(err: AppError, name: Option<String>) -> AppError {
    match err {
        AppError::GoogleDriveNotDownloadable(_) => AppError::GoogleDriveNotDownloadable(name),
        AppError::GoogleDriveExportTooLarge(_) => AppError::GoogleDriveExportTooLarge(name),
        other => other,
    }
}

/// `file_id` を `mime_type` へ書き出しながら読む。`open_export` から**同じ操作の中で 2 回**
/// 呼ばれうる（ショートカットの引き直し）。
fn export(
    http: &CloudHttp<'_>,
    file_id: &str,
    mime_type: &str,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
    // `mimeType` は `/` と `+` を含む（`…wordprocessingml.document` / `…script+json`）ので、
    // 素で埋めるとクエリの値として壊れる。組み立ては provider の他の URL と同じ
    // `urlencoding::encode` に揃える。
    let url = format!(
        "{}/files/{}/export?mimeType={}",
        http.base_url,
        file_id,
        urlencoding::encode(mime_type)
    );
    let request = http.client.get(&url).bearer_auth(http.token);

    spawn_streaming_download_sized(request, |r| async move {
        check_drive_response(r, "open_export").await
    })
}

/// `file_id` の本体を取りに行く。`open_read` から**同じ操作の中で 2 回**呼ばれうる。
fn download(http: &CloudHttp<'_>, file_id: &str) -> Result<Box<dyn Read + Send>, AppError> {
    let url = format!("{}/files/{}?alt=media", http.base_url, file_id);
    let request = http.client.get(&url).bearer_auth(http.token);

    spawn_streaming_download(request, |r| async move {
        check_drive_response(r, "open_read").await
    })
}
