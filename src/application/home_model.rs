//! ホーム画面（`home://`, #681）に並べるカードの組み立て。
//!
//! ドライブ／ピン留め／最近のファイルという 3 つの供給元
//! （[`build_drives_children`](crate::infrastructure::drives_root_filesystem::build_drives_children) /
//! [`build_pinned_children`](crate::infrastructure::pinned_root_filesystem::build_pinned_children) /
//! [`list_recent_files`](crate::infrastructure::recent_files::list_recent_files)）が返した
//! [`FileItem`] を、カード表示のためのモデルへ揃える純粋な層。Win32 にも描画にも触れないので
//! そのままユニットテストできる。
//!
//! **数値は数値のまま持つ。** ドライブ容量は `(空き, 総容量)` のバイト数で保持し、
//! 「空き 120.5 GB / 全体 465.8 GB」への整形はビュー側（`presentation::utils` の
//! `format_disk_free_total`）が行う。整形済みの文字列をここへ入れると、application が
//! presentation の文言に依存してしまう。

use crate::domain::file_system::FileItem;
use std::collections::HashMap;
use std::path::PathBuf;

/// ホーム画面のセクション種別。表示順もこの並び。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeSectionId {
    /// ローカルドライブ（容量バー付き）。
    Drives,
    /// ピン留めしたフォルダー（#657 と同一ソース）。
    Pinned,
    /// 最近使ったファイル（シェルの Recent）。
    Recent,
}

impl HomeSectionId {
    /// 見出しのローカライズ表示名。
    ///
    /// ドライブ・ピン留めは**ツリーの見出しと同じキー**を使う。同じものを指すのに別の言い方を
    /// すると、ツリーとホームで違う機能に見える。
    pub fn title(self) -> String {
        match self {
            Self::Drives => crate::fl!("tree-section-drives"),
            Self::Pinned => crate::fl!("tree-section-pinned"),
            Self::Recent => crate::fl!("home-section-recent"),
        }
    }
}

/// カード 1 枚の種別と、種別ごとの付随情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeCardKind {
    /// ドライブ。容量バーと「空き / 全体」を出す。
    ///
    /// `capacity` が `None` なのは、まだ問い合わせが返っていないか取得できないドライブ
    /// （メディア無し・切断済みマップドライブ）。**バーも数値も出さずドライブ名だけ**にする
    /// （0 として描くと「空きゼロ」に見える）。
    Drive { capacity: Option<(u64, u64)> },
    /// フォルダー（ピン留め）。
    Folder,
    /// ファイル（最近）。`location` は所在を示す副題（親フォルダー名）。
    File { location: String },
}

/// ホーム画面のカード 1 枚。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeCard {
    /// 見出し（ドライブのシェル表示名 / ピンの表示名 / ファイル名）。
    pub title: String,
    /// クリックで開く場所。ローカルは実体の絶対パス、クラウドのピンは正規 URL 文字列
    /// （`VirtualPath::from_string` で復元できる形。`build_pinned_children` と同じ規約）。
    pub target: PathBuf,
    /// 種別と付随情報。
    pub kind: HomeCardKind,
}

/// カードのセクション 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeSection {
    pub id: HomeSectionId,
    pub cards: Vec<HomeCard>,
}

/// ホーム画面全体のモデル。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeModel {
    /// 表示するセクション（**カードが 1 枚も無いセクションは含まない**）。
    pub sections: Vec<HomeSection>,
}

impl HomeModel {
    /// カードの総数。空判定に使う。
    pub fn card_count(&self) -> usize {
        self.sections.iter().map(|s| s.cards.len()).sum()
    }
}

/// ドライブ項目を容量付きカードへ。
///
/// `capacities` は [`probe`](crate::presentation) 系のキャッシュと同じ「ドライブ文字列 →
/// `(空き, 総容量)`」。載っていないドライブは `None` のまま（＝バーを出さない）。
pub fn build_drive_cards(
    drives: &[FileItem],
    capacities: &HashMap<String, (u64, u64)>,
) -> Vec<HomeCard> {
    drives
        .iter()
        .map(|item| HomeCard {
            title: item.name.clone(),
            target: item.path.clone(),
            kind: HomeCardKind::Drive {
                capacity: capacities
                    .get(&item.path.to_string_lossy().to_string())
                    .copied(),
            },
        })
        .collect()
}

/// ピン留め項目をフォルダーカードへ。
pub fn build_pinned_cards(pinned: &[FileItem]) -> Vec<HomeCard> {
    pinned
        .iter()
        .map(|item| HomeCard {
            title: item.name.clone(),
            target: item.path.clone(),
            kind: HomeCardKind::Folder,
        })
        .collect()
}

/// 最近のファイル項目をファイルカードへ。副題は**所在（親フォルダー名）**。
///
/// 同名のファイルが別フォルダーに複数あることは珍しくないので、名前だけのカードでは区別が
/// つかない。親の名前が取れないもの（ドライブ直下など）は親のパス表記へ落とす。
pub fn build_recent_cards(recent: &[FileItem]) -> Vec<HomeCard> {
    recent
        .iter()
        .map(|item| HomeCard {
            title: item.name.clone(),
            target: item.path.clone(),
            kind: HomeCardKind::File {
                location: location_label(&item.path),
            },
        })
        .collect()
}

/// ファイルの所在を表す短いラベル（親フォルダー名。無ければ親のパス表記、それも無ければ空）。
fn location_label(path: &std::path::Path) -> String {
    let Some(parent) = path.parent() else {
        return String::new();
    };
    parent
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| parent.to_string_lossy().to_string())
}

/// 3 つの供給元からホーム画面のモデルを組む。
///
/// **空のセクションは落とす。** 中身の無い見出しだけが残ると、読み込み中なのか本当に空なのか
/// が見分けられない（ピンを 1 つも作っていない・Recent が空、はどちらも普通に起こる）。
pub fn build_home_model(
    drives: &[FileItem],
    capacities: &HashMap<String, (u64, u64)>,
    pinned: &[FileItem],
    recent: &[FileItem],
) -> HomeModel {
    let sections = [
        (HomeSectionId::Drives, build_drive_cards(drives, capacities)),
        (HomeSectionId::Pinned, build_pinned_cards(pinned)),
        (HomeSectionId::Recent, build_recent_cards(recent)),
    ]
    .into_iter()
    .filter(|(_, cards)| !cards.is_empty())
    .map(|(id, cards)| HomeSection { id, cards })
    .collect();
    HomeModel { sections }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;

    fn dir(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn file(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn ids(model: &HomeModel) -> Vec<HomeSectionId> {
        model.sections.iter().map(|s| s.id).collect()
    }

    /// セクションの並びは ドライブ → ピン留め → 最近 で固定。
    #[test]
    fn sections_are_in_display_order() {
        let model = build_home_model(
            &[dir("ローカル ディスク (C:)", "C:\\")],
            &HashMap::new(),
            &[dir("Desktop", "C:\\Users\\foo\\Desktop")],
            &[file("a.txt", "C:\\Users\\foo\\Documents\\a.txt")],
        );
        assert_eq!(
            ids(&model),
            vec![
                HomeSectionId::Drives,
                HomeSectionId::Pinned,
                HomeSectionId::Recent
            ]
        );
        assert_eq!(model.card_count(), 3);
    }

    /// 空のセクションは見出しごと落とす。中身の無い見出しは「読み込み中」と区別が付かない。
    #[test]
    fn empty_sections_are_dropped() {
        let model = build_home_model(
            &[dir("ローカル ディスク (C:)", "C:\\")],
            &HashMap::new(),
            &[],
            &[],
        );
        assert_eq!(ids(&model), vec![HomeSectionId::Drives]);
        // 供給元が全部空ならセクションも 0（ビュー側はプレースホルダーを出す）。
        assert!(
            build_home_model(&[], &HashMap::new(), &[], &[])
                .sections
                .is_empty()
        );
    }

    /// 容量はキャッシュに載っているドライブだけに付く。未取得は `None` のまま
    /// （0 を入れると「空きゼロ」のバーとして描かれてしまう）。
    #[test]
    fn drive_capacity_comes_from_the_cache_only() {
        let capacities = HashMap::from([("C:\\".to_string(), (10u64, 20u64))]);
        let cards = build_drive_cards(&[dir("C", "C:\\"), dir("E", "E:\\")], &capacities);
        assert_eq!(
            cards[0].kind,
            HomeCardKind::Drive {
                capacity: Some((10, 20))
            }
        );
        assert_eq!(cards[1].kind, HomeCardKind::Drive { capacity: None });
    }

    /// カードの行き先は供給元の `FileItem.path` そのまま。ローカルは実体の絶対パス、
    /// クラウドのピンは round-trip できる正規 URL 文字列（`build_pinned_children` の規約）。
    #[test]
    fn pinned_cards_keep_the_source_path_verbatim() {
        let cards = build_pinned_cards(&[
            dir("Desktop", "C:\\Users\\foo\\Desktop"),
            dir("Google Drive", "gdrive://root"),
        ]);
        assert_eq!(cards[0].target, PathBuf::from("C:\\Users\\foo\\Desktop"));
        assert_eq!(cards[1].target, PathBuf::from("gdrive://root"));
        assert!(cards.iter().all(|c| c.kind == HomeCardKind::Folder));
    }

    /// **容量の有無はカードの並びを変えない。**
    ///
    /// ホームの中身は 2 通に分けて届く（先にカード、あとから容量, #681）。アイコンは 1 通目の
    /// 並びに合わせて 1 度だけ解決し、2 通目でも同じ列を使い回すため、容量を入れた途端に
    /// セクションやカードの数がずれると**アイコンが 1 つずつずれて**別のカードの絵になる。
    #[test]
    fn capacities_do_not_change_the_card_order() {
        let drives = [dir("C", "C:\\"), dir("D", "D:\\")];
        let pinned = [dir("Desktop", "C:\\Users\\foo\\Desktop")];
        let recent = [file("a.txt", "C:\\a.txt")];
        let without = build_home_model(&drives, &HashMap::new(), &pinned, &recent);
        let with = build_home_model(
            &drives,
            &HashMap::from([("C:\\".to_string(), (1u64, 2u64))]),
            &pinned,
            &recent,
        );

        let targets = |m: &HomeModel| -> Vec<PathBuf> {
            m.sections
                .iter()
                .flat_map(|s| s.cards.iter())
                .map(|c| c.target.clone())
                .collect()
        };
        assert_eq!(ids(&without), ids(&with), "セクションの構成が変わっている");
        assert_eq!(
            targets(&without),
            targets(&with),
            "カードの並びが変わっている"
        );
    }

    /// 最近のファイルの副題は親フォルダー名。同名ファイルが別フォルダーにあっても区別が付く。
    #[test]
    fn recent_cards_are_labelled_with_the_parent_folder() {
        let cards = build_recent_cards(&[
            file("report.xlsx", "C:\\Users\\foo\\Documents\\report.xlsx"),
            file("report.xlsx", "D:\\Backup\\report.xlsx"),
        ]);
        assert_eq!(
            cards[0].kind,
            HomeCardKind::File {
                location: "Documents".to_string()
            }
        );
        assert_eq!(
            cards[1].kind,
            HomeCardKind::File {
                location: "Backup".to_string()
            }
        );
    }

    /// 親がドライブルート（名前を持たない）なら、パス表記へ落として空文字にしない。
    /// 空の副題は「所在が無い」に見え、行の高さだけを取る。
    #[test]
    fn recent_card_location_falls_back_to_the_path() {
        let cards = build_recent_cards(&[file("a.txt", "C:\\a.txt")]);
        let HomeCardKind::File { location } = &cards[0].kind else {
            panic!("最近のファイルは File カード");
        };
        assert!(!location.is_empty(), "所在が空になっている");
    }
}
