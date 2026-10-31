//! Assembly of the cards laid out on the Home screen (`home://`, #681).
//!
//! A pure layer that arranges the [`FileItem`]s returned by the three suppliers of drives / Pinned
//! / recent files
//! ([`build_drives_children`](crate::infrastructure::drives_root_filesystem::build_drives_children)
//! /
//! [`build_pinned_children`](crate::infrastructure::pinned_root_filesystem::build_pinned_children)
//! / [`list_recent_files`](crate::infrastructure::recent_files::list_recent_files)) into a model
//! for card display. It touches neither Win32 nor drawing, so it can be unit-tested as it is.
//!
//! **Numbers are kept as numbers.** Drive capacity is held as the byte counts of `(free, total)`,
//! and the formatting into "120.5 GB free of 465.8 GB" is done by the view side
//! (`format_disk_free_total` in `presentation::utils`). If a formatted string were put in here,
//! application would come to depend on the wording of presentation.

use crate::domain::file_system::FileItem;
use std::collections::HashMap;
use std::path::PathBuf;

/// The kind of a section on the Home screen. The display order is also this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeSectionId {
    /// Local drives (with a capacity bar).
    Drives,
    /// Pinned folders (the same source as #657).
    Pinned,
    /// Recently used files (the shell's Recent).
    Recent,
}

impl HomeSectionId {
    /// The localized display name of the heading.
    ///
    /// Drives and Pinned use **the same key as the tree's heading**. If the same thing is called by
    /// a different name, the tree and Home look like different features.
    pub fn title(self) -> String {
        match self {
            Self::Drives => crate::fl!("tree-section-drives"),
            Self::Pinned => crate::fl!("tree-section-pinned"),
            Self::Recent => crate::fl!("home-section-recent"),
        }
    }
}

/// The kind of one card, and the accompanying information for each kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeCardKind {
    /// A drive. Shows the capacity bar and "free / total".
    ///
    /// `capacity` is `None` for a drive whose query has not returned yet or cannot be obtained (no
    /// media, a disconnected network drive). It shows **only the drive name, with neither the bar
    /// nor the numbers** (drawing it as 0 would look like "no free space").
    Drive { capacity: Option<(u64, u64)> },
    /// A folder (Pinned).
    Folder,
    /// A file (recent). `location` is a subtitle showing where it is (the parent folder name).
    File { location: String },
}

/// One card on the Home screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeCard {
    /// The heading (the drive's shell display name / the pin's display name / the file name).
    pub title: String,
    /// The place opened by a click. For local, the absolute path of the entity; for a cloud pin,
    /// the canonical URL string (in a form that `VirtualPath::from_string` can restore. The same
    /// convention as `build_pinned_children`).
    pub target: PathBuf,
    /// The kind and the accompanying information.
    pub kind: HomeCardKind,
}

/// One section of cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeSection {
    pub id: HomeSectionId,
    pub cards: Vec<HomeCard>,
}

/// The model of the whole Home screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeModel {
    /// The sections to show (**a section with no cards at all is not included**).
    pub sections: Vec<HomeSection>,
}

impl HomeModel {
    /// The total number of cards. Used to decide emptiness.
    pub fn card_count(&self) -> usize {
        self.sections.iter().map(|s| s.cards.len()).sum()
    }
}

/// Turns drive items into cards with capacity.
///
/// `capacities` is the same "drive string → `(free, total)`" as the
/// [`probe`](crate::presentation)-family cache. A drive that is not in it stays `None` (= no bar is
/// shown).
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

/// Turns pinned items into folder cards.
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

/// Turns recent file items into file cards. The subtitle is the **location (the parent folder
/// name)**.
///
/// It is not rare for several files of the same name to exist in different folders, so a card with
/// only the name cannot be told apart. For one whose parent name cannot be obtained (directly under
/// a drive, etc.), it falls back to the parent's path notation.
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

/// A short label showing where a file is (the parent folder name; if there is none, the parent's
/// path notation; if that is also missing, empty).
fn location_label(path: &std::path::Path) -> String {
    let Some(parent) = path.parent() else {
        return String::new();
    };
    parent
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| parent.to_string_lossy().to_string())
}

/// Builds the model of the Home screen from the three suppliers.
///
/// **Empty sections are dropped.** If only a heading with no content remained, it could not be told
/// whether it is loading or truly empty (having made no pins at all and Recent being empty both
/// happen normally).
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

    /// The order of the sections is fixed as drives → Pinned → Recent.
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

    /// An empty section is dropped together with its heading. A heading with no content cannot be
    /// told apart from "loading".
    #[test]
    fn empty_sections_are_dropped() {
        let model = build_home_model(
            &[dir("ローカル ディスク (C:)", "C:\\")],
            &HashMap::new(),
            &[],
            &[],
        );
        assert_eq!(ids(&model), vec![HomeSectionId::Drives]);
        // If all the suppliers are empty, the sections are also 0 (the view side shows a
        // placeholder).
        assert!(
            build_home_model(&[], &HashMap::new(), &[], &[])
                .sections
                .is_empty()
        );
    }

    /// Capacity is attached only to drives that are in the cache. Not yet obtained stays `None`
    /// (putting 0 in would draw it as a "no free space" bar).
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

    /// The destination of a card is the supplier's `FileItem.path` as it is. For local, the
    /// absolute path of the entity; for a cloud pin, a canonical URL string that can round-trip
    /// (the convention of `build_pinned_children`).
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

    /// **The presence or absence of capacity does not change the order of the cards.**
    ///
    /// The contents of Home arrive in two deliveries (the cards first, the capacity afterward,
    /// #681). The icons are resolved only once according to the order of the first delivery, and
    /// the same sequence is reused for the second, so the moment capacity is put in, if the number
    /// of sections or cards shifts, **the icons shift one by one** and become the pictures of other
    /// cards.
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
        assert_eq!(ids(&without), ids(&with), "the sections have changed");
        assert_eq!(
            targets(&without),
            targets(&with),
            "the order of the cards has changed"
        );
    }

    /// The subtitle of a recent file is the parent folder name. Even if a file of the same name is
    /// in a different folder, they can be told apart.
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

    /// If the parent is a drive root (which has no name), it falls back to the path notation and is
    /// not made an empty string. An empty subtitle looks like "there is no location" and only takes
    /// up row height.
    #[test]
    fn recent_card_location_falls_back_to_the_path() {
        let cards = build_recent_cards(&[file("a.txt", "C:\\a.txt")]);
        let HomeCardKind::File { location } = &cards[0].kind else {
            panic!("a recent file should be a File card");
        };
        assert!(!location.is_empty(), "the location has become empty");
    }
}
