//! The pure model of go to a location (the GoTo unified navigation, #1425).
//!
//! Merges bookmarks, pins, drives, built-in folders and the visit history into one candidate list
//! and narrows it by keystrokes. The container is the same Omnibar dropdown as the tab list
//! (#1392, [`super::tab_list`]), and only the parts that do not depend on Win32 (assembling rows,
//! removing duplicates, narrowing) are placed here. The side that gathers the candidate sources
//! (which involves I/O) and the side that confirms are handled by `OmnibarController::activate_go`
//! / `execute_selected_go`.
//!
//! Ordering rules:
//!
//! 1. In group order: **bookmarks → pins → drives → built-in folders → history**. Within a group,
//!    each candidate source's order (bookmarks and pins in the order the user arranged them,
//!    drives by letter, built-in folders in the order of [`BuiltinFolder::ALL`], history newest
//!    first).
//! 2. For rows of paths pointing at the same location (the canonical URLs match), **only the row
//!    that appeared first is kept** — if a registered folder is also in the history, the
//!    bookmark's row, which has a name (label, alias), wins. The names and keywords of the dropped
//!    candidate are handed over to the search words of the kept row (the display and the
//!    destination stay those of the kept row). A drive's row is a different action, "enter the
//!    place last visited on that drive" (#1350), so it is not dropped even when overlapped with a
//!    path row pointing at the same root.
//! 3. Narrowing is in descending order of the maximum of [`fuzzy_score`] applied to each of the
//!    name, the display path and the keywords (aliases, the English names of built-in folders),
//!    with a **stable sort** (ties keep the group order).

use super::tab_list::LABEL_SEPARATOR;
use crate::application::location_alias::BuiltinFolder;
use crate::domain::config::RegisteredFolder;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::command_registry::fuzzy_score;
use crate::presentation::utils::display_path;
use std::collections::HashMap;

/// Where a row comes from. Declared in the order of ordering rule 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GotoGroup {
    Registered,
    Pinned,
    Drive,
    Builtin,
    History,
}

impl GotoGroup {
    /// The row's prefix (`Bookmarks: …`).
    fn prefix(self) -> String {
        match self {
            GotoGroup::Registered => crate::fl!("omnibar-go-group-registered"),
            GotoGroup::Pinned => crate::fl!("omnibar-go-group-pinned"),
            GotoGroup::Drive => crate::fl!("omnibar-go-group-drive"),
            GotoGroup::Builtin => crate::fl!("omnibar-go-group-builtin"),
            GotoGroup::History => crate::fl!("omnibar-go-group-history"),
        }
    }
}

/// The destination when a row of the list is confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GotoTarget {
    /// Navigate to a location (a string that can be passed to `VirtualPath::from_string`)
    /// (bookmarks, built-in folders, history).
    Path(String),
    /// A pin. It is opened by the same route as opening from the home pinned list
    /// (`open_pinned_listing_item`: login confirmation for a cloud service root, the entry of
    /// #1350 for a drive root).
    Pinned(String),
    /// Enter a drive. Resolving the remembered last-visited place (#1350) is left to
    /// `navigate_to_drive`.
    Drive(char),
}

/// One drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveSource {
    /// The root (in the form `"C:\\"`).
    pub root: String,
    /// If the place entered on confirming is not the root, that place (the remembered destination
    /// of #1350). It is shown alongside in the row. The gathering side passes the value obtained
    /// with `NavigationController::drive_entry_target` (the same rule that decides the
    /// destination on confirming) — if the record were put in as it is, then when the memory is
    /// disabled or when we are currently on that drive (both enter the root), the row's display and
    /// the actual destination would disagree.
    pub entry: Option<String>,
}

/// One built-in folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinSource {
    pub folder: BuiltinFolder,
    /// The real path.
    pub path: String,
    /// The display name (Explorer's localized name). If it could not be looked up, `None` and the
    /// tail of the path is used.
    pub name: Option<String>,
}

/// The candidate sources. The gathering side (which involves I/O) passes them as plain data.
#[derive(Debug, Clone, Default)]
pub struct GotoSources {
    pub registered: Vec<RegisteredFolder>,
    /// Pins (canonical URLs).
    pub pinned: Vec<String>,
    pub drives: Vec<DriveSource>,
    pub builtin: Vec<BuiltinSource>,
    /// The visit history (newest first, canonical URLs).
    pub history: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GotoRow {
    pub group: GotoGroup,
    pub target: GotoTarget,
    /// The one line shown in the dropdown.
    pub label: String,
    /// The matching target for narrowing (the name). Held separately so as not to be restored from
    /// the label.
    pub name: String,
    /// The matching target for narrowing (the display path).
    pub path_display: String,
    /// The matching target for narrowing (aliases, the English names of built-in folders).
    pub keywords: Vec<String>,
}

/// Assembles the list's rows from the candidate sources according to the ordering rules (1 to 2 of
/// the module doc).
pub fn collect_rows(sources: &GotoSources) -> Vec<GotoRow> {
    let mut rows = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    for folder in &sources.registered {
        let keywords = folder.alias.iter().cloned().collect();
        push_path_row(
            &mut rows,
            &mut seen,
            GotoGroup::Registered,
            &folder.path,
            Some(folder.display_label()),
            keywords,
        );
    }
    for path in &sources.pinned {
        push_path_row(
            &mut rows,
            &mut seen,
            GotoGroup::Pinned,
            path,
            None,
            Vec::new(),
        );
    }
    for drive in &sources.drives {
        let Some(letter) = drive.root.chars().next().filter(char::is_ascii_alphabetic) else {
            continue;
        };
        let letter = letter.to_ascii_uppercase();
        let name = format!("{letter}:");
        let path_display = drive
            .entry
            .as_deref()
            .map(|dir| display_path(&VirtualPath::from_string(dir)))
            .unwrap_or_else(|| drive.root.clone());
        rows.push(GotoRow {
            group: GotoGroup::Drive,
            target: GotoTarget::Drive(letter),
            label: row_label(GotoGroup::Drive, &name, &path_display),
            name,
            path_display,
            keywords: Vec::new(),
        });
    }
    for builtin in &sources.builtin {
        push_path_row(
            &mut rows,
            &mut seen,
            GotoGroup::Builtin,
            &builtin.path,
            builtin.name.clone(),
            vec![builtin.folder.name().to_string()],
        );
    }
    for path in &sources.history {
        push_path_row(
            &mut rows,
            &mut seen,
            GotoGroup::History,
            path,
            None,
            Vec::new(),
        );
    }

    rows
}

/// Adds one row pointing at a path. If a row for the same location (canonical URL) already exists,
/// it is not added (ordering rule 2). If `name` is `None`, the tail of the display path becomes the
/// name.
///
/// **The search words of the candidate not added are handed over to the kept row** — the names
/// (the localized name of a built-in folder, the bookmark's label) and the keywords (the English
/// name of a built-in folder, aliases) are added to the kept row's keywords. If they were
/// discarded, merely pinning Home would make it impossible to find with `home` (the remaining
/// pin's row has the user name as its name and no keywords). The display and the destination stay
/// those of the earlier row.
fn push_path_row(
    rows: &mut Vec<GotoRow>,
    seen: &mut HashMap<String, usize>,
    group: GotoGroup,
    path: &str,
    name: Option<String>,
    keywords: Vec<String>,
) {
    let vpath = VirtualPath::from_string(path);
    let key = vpath.to_canonical_url();
    if let Some(&index) = seen.get(&key) {
        let kept = &mut rows[index];
        for word in name.into_iter().chain(keywords) {
            if word != kept.name && !kept.keywords.contains(&word) {
                kept.keywords.push(word);
            }
        }
        return;
    }
    seen.insert(key, rows.len());
    let path_display = display_path(&vpath);
    let name = name.unwrap_or_else(|| last_segment(&path_display));
    let target = match group {
        GotoGroup::Pinned => GotoTarget::Pinned(path.to_string()),
        _ => GotoTarget::Path(path.to_string()),
    };
    rows.push(GotoRow {
        group,
        target,
        label: row_label(group, &name, &path_display),
        name,
        path_display,
        keywords,
    });
}

/// The last element of the display path. If there is no element, as with a root (`C:\`), the
/// display path itself.
fn last_segment(path_display: &str) -> String {
    path_display
        .rsplit(['\\', '/'])
        .find(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| path_display.to_string())
}

fn row_label(group: GotoGroup, name: &str, path_display: &str) -> String {
    format!("{}: {name}{LABEL_SEPARATOR}{path_display}", group.prefix())
}

/// Narrows `rows` by `query` (ordering rule 3). An empty query returns all rows in order.
pub fn filter_rows(query: &str, rows: &[GotoRow]) -> Vec<GotoRow> {
    let mut scored: Vec<(i32, GotoRow)> = rows
        .iter()
        .filter_map(|row| {
            let score = std::iter::once(row.name.as_str())
                .chain(std::iter::once(row.path_display.as_str()))
                .chain(row.keywords.iter().map(String::as_str))
                .filter_map(|target| fuzzy_score(query, target))
                .max()?;
            Some((score, row.clone()))
        })
        .collect();

    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, row)| row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registered(path: &str, label: Option<&str>, alias: Option<&str>) -> RegisteredFolder {
        let mut folder = RegisteredFolder::new(path.to_string());
        folder.label = label.map(str::to_string);
        folder.alias = alias.map(str::to_string);
        folder
    }

    fn groups(rows: &[GotoRow]) -> Vec<GotoGroup> {
        rows.iter().map(|r| r.group).collect()
    }

    fn sample_sources() -> GotoSources {
        GotoSources {
            registered: vec![registered(r"D:\work", Some("Work"), Some("w"))],
            pinned: vec![r"D:\pinned".to_string()],
            drives: vec![DriveSource {
                root: r"E:\".to_string(),
                entry: None,
            }],
            builtin: vec![BuiltinSource {
                folder: BuiltinFolder::Downloads,
                path: r"C:\Users\me\Downloads".to_string(),
                name: Some("ダウンロード".to_string()),
            }],
            history: vec![r"D:\recent".to_string()],
        }
    }

    /// With an empty query, the rows of all candidate sources line up in group order (bookmarks →
    /// pins → drives → built-in folders → history).
    #[test]
    fn empty_query_lists_every_group_in_order() {
        let rows = filter_rows("", &collect_rows(&sample_sources()));

        assert_eq!(
            groups(&rows),
            vec![
                GotoGroup::Registered,
                GotoGroup::Pinned,
                GotoGroup::Drive,
                GotoGroup::Builtin,
                GotoGroup::History,
            ]
        );
    }

    /// If the same location is in several candidate sources, only the row of the earlier group (the
    /// bookmark, which has a name) remains.
    #[test]
    fn same_location_keeps_only_the_earlier_group() {
        let sources = GotoSources {
            registered: vec![registered(r"D:\work", Some("Work"), None)],
            pinned: vec![r"D:\work".to_string()],
            history: vec![r"D:\work".to_string(), r"D:\other".to_string()],
            ..Default::default()
        };

        let rows = collect_rows(&sources);

        assert_eq!(
            groups(&rows),
            vec![GotoGroup::Registered, GotoGroup::History]
        );
        assert_eq!(rows[0].name, "Work");
        assert_eq!(rows[1].target, GotoTarget::Path(r"D:\other".to_string()));
    }

    /// A drive's row is a different action, "enter the place last visited", so it is not dropped
    /// even when overlapped with a path row of the same root. The destination is `Drive` (resolving
    /// the remembered place is on the `navigate_to_drive` side).
    #[test]
    fn drive_rows_target_the_drive_and_survive_a_same_root_path_row() {
        let sources = GotoSources {
            registered: vec![registered(r"E:\", None, None)],
            drives: vec![DriveSource {
                root: r"e:\".to_string(),
                entry: Some(r"E:\photos".to_string()),
            }],
            ..Default::default()
        };

        let rows = collect_rows(&sources);

        assert_eq!(groups(&rows), vec![GotoGroup::Registered, GotoGroup::Drive]);
        assert_eq!(rows[1].target, GotoTarget::Drive('E'));
        assert_eq!(rows[1].name, "E:");
        assert!(
            rows[1].path_display.contains("photos"),
            "the place entered on confirming (the remembered destination) should be shown alongside: {:?}",
            rows[1]
        );
    }

    /// A built-in folder can be found by its English name (the same spelling as `/downloads`) even
    /// when the display name is Japanese.
    #[test]
    fn builtin_folder_matches_its_english_name() {
        let rows = filter_rows("downl", &collect_rows(&sample_sources()));

        assert_eq!(groups(&rows), vec![GotoGroup::Builtin]);
        assert_eq!(rows[0].name, "ダウンロード");
    }

    /// The search words of a candidate dropped as a duplicate are handed over to the kept row.
    /// Pinning Home drops the built-in Home row, but the pin's row is hit by both the English name
    /// (`home`) and the localized name.
    #[test]
    fn dropped_duplicate_hands_its_search_words_to_the_kept_row() {
        let sources = GotoSources {
            pinned: vec![
                r"C:\Users\alice".to_string(),
                r"C:\Users\alice\Documents".to_string(),
            ],
            builtin: vec![
                BuiltinSource {
                    folder: BuiltinFolder::Home,
                    path: r"C:\Users\alice".to_string(),
                    name: None,
                },
                BuiltinSource {
                    folder: BuiltinFolder::Documents,
                    path: r"C:\Users\alice\Documents".to_string(),
                    name: Some("ドキュメント".to_string()),
                },
            ],
            ..Default::default()
        };
        let rows = collect_rows(&sources);
        assert_eq!(groups(&rows), vec![GotoGroup::Pinned, GotoGroup::Pinned]);

        for (query, expected_name) in [("home", "alice"), ("ドキュメント", "Documents")] {
            let hits = filter_rows(query, &rows);
            assert_eq!(
                hits.first().map(|r| r.name.as_str()),
                Some(expected_name),
                "'{query}' should hit the pin's row that remained: {hits:?}"
            );
        }
    }

    /// A bookmark can also be found by its alias (#1461).
    #[test]
    fn registered_folder_matches_its_alias() {
        let sources = GotoSources {
            registered: vec![registered(r"D:\projects\nextfiler", None, Some("nf"))],
            history: vec![r"D:\other".to_string()],
            ..Default::default()
        };

        let rows = filter_rows("nf", &collect_rows(&sources));

        assert_eq!(groups(&rows), vec![GotoGroup::Registered]);
    }

    /// A path row with no name uses the tail of the display path as its name.
    #[test]
    fn unnamed_path_row_uses_last_segment() {
        let sources = GotoSources {
            pinned: vec![r"D:\a\deep\folder".to_string()],
            ..Default::default()
        };

        let rows = collect_rows(&sources);

        assert_eq!(rows[0].name, "folder");
        assert_eq!(
            rows[0].target,
            GotoTarget::Pinned(sources.pinned[0].clone()),
            "a pin's row is opened the way pins are opened"
        );
    }

    /// Tied rows keep the group order (stable sort). Both are prefix matches of the name with the
    /// same length.
    #[test]
    fn ties_keep_group_order() {
        let sources = GotoSources {
            pinned: vec![r"D:\x\proj".to_string()],
            history: vec![r"D:\y\proj".to_string()],
            ..Default::default()
        };

        let rows = filter_rows("proj", &collect_rows(&sources));

        assert_eq!(groups(&rows), vec![GotoGroup::Pinned, GotoGroup::History]);
    }

    /// Rows that do not match are dropped.
    #[test]
    fn non_matching_rows_are_dropped() {
        let rows = filter_rows("zzzz", &collect_rows(&sample_sources()));

        assert!(rows.is_empty(), "{rows:?}");
    }
}
