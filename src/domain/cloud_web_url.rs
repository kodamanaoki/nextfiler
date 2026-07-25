//! ID ベースのクラウド（Google Drive / Box）の項目 ID を、ブラウザで開ける Web URL に
//! 変換する（#858）。
//!
//! これらのサービスの項目パスは `gdrive://{id}` / `box://{id}` という内部表現で、
//! そのままではブラウザに渡せない。URL の形は「サービスごとに 1 か所だけが知っている」
//! 状態を保ちたいため、クリップボードへのパスコピー（`presentation` の `path_text`、#863）
//! と実行時の外部オープン（`infrastructure` の各 provider、#858）の共通の置き場として
//! domain に置く。API 往復を伴わない純関数のみを扱う。

/// Google Drive の項目 ID からブラウザで開ける URL を作る。
///
/// `open?id=` はファイル・フォルダーのどちらでも Google 側が適切なビューへ振り分けるため、
/// 種別を知らなくてよい。ルート（`root`）と ID 不明のときは ID を持たないマイドライブ
/// なので固定 URL。
pub fn google_drive_web_url(file_id: &str) -> String {
    if file_id.is_empty() || file_id == "root" {
        "https://drive.google.com/drive/my-drive".to_string()
    } else {
        format!("https://drive.google.com/open?id={}", file_id)
    }
}

/// Box の項目 ID からブラウザで開ける URL を作る。Box の Web URL はファイルとフォルダーで
/// 経路が異なるため `is_dir` で分岐する。ルートフォルダーの ID は `0`。
pub fn box_web_url(item_id: &str, is_dir: bool) -> String {
    let id = if item_id.is_empty() { "0" } else { item_id };
    if is_dir || id == "0" {
        format!("https://app.box.com/folder/{}", id)
    } else {
        format!("https://app.box.com/file/{}", id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_drive_uses_open_id_for_items() {
        assert_eq!(
            google_drive_web_url("1AbC_xyz"),
            "https://drive.google.com/open?id=1AbC_xyz"
        );
    }

    // マイドライブは ID を持たないため固定 URL へ落とす（`open?id=root` は開けない）。
    #[test]
    fn google_drive_root_falls_back_to_my_drive() {
        for id in ["root", ""] {
            assert_eq!(
                google_drive_web_url(id),
                "https://drive.google.com/drive/my-drive"
            );
        }
    }

    // Box はファイルとフォルダーで URL 経路が違う。取り違えると 404 になる。
    #[test]
    fn box_distinguishes_file_and_folder() {
        assert_eq!(
            box_web_url("123456", false),
            "https://app.box.com/file/123456"
        );
        assert_eq!(
            box_web_url("123456", true),
            "https://app.box.com/folder/123456"
        );
    }

    // ルート ID `0` はファイル扱いで来てもフォルダー URL にする（ファイル `0` は存在しない）。
    #[test]
    fn box_root_is_always_a_folder() {
        for id in ["0", ""] {
            assert_eq!(box_web_url(id, false), "https://app.box.com/folder/0");
        }
    }
}
