//! 場所へ移動（GoTo 統合ナビゲーション、#1425）の純粋モデル。
//!
//! 登録フォルダー・ピン留め・ドライブ・定番フォルダー・訪問履歴を 1 つの候補一覧に合流させ、
//! 打鍵で絞り込む。器はタブ一覧（#1392、[`super::tab_list`]）と同じ Omnibar のドロップダウンで、
//! Win32 に依存しない部分（行の組み立て・重複の除去・絞り込み）だけをここへ置く。候補源を
//! 集める（I/O を伴う）側と確定する側は `OmnibarController::activate_go` /
//! `execute_selected_go` が担う。
//!
//! 並び規則:
//!
//! 1. グループ順に **登録フォルダー → ピン留め → ドライブ → 定番フォルダー → 履歴**。
//!    グループ内は各候補源の順（登録・ピンは利用者の並べた順、ドライブは文字順、
//!    定番は [`BuiltinFolder::ALL`] の順、履歴は新しい順）。
//! 2. 同じ場所（正規 URL が一致）を指すパスの行は、**先に現れた行だけを残す**——登録した
//!    フォルダーが履歴にも載っていれば、名前（ラベル・エイリアス）を持つ登録の行が勝つ。
//!    落とした候補の名前とキーワードは残る行の検索語へ引き継ぐ（表示と行き先は残る行のまま）。
//!    ドライブの行は「そのドライブで最後に居た場所へ入る」（#1350）という別の動作なので、
//!    同じルートを指すパスの行と重ねても落とさない。
//! 3. 絞り込みは名前・表示パス・キーワード（エイリアス、定番フォルダーの英語名）それぞれに
//!    [`fuzzy_score`] を掛けた最大値の降順で、**安定ソート**（同点はグループ順を保つ）。

use super::tab_list::LABEL_SEPARATOR;
use crate::application::location_alias::BuiltinFolder;
use crate::domain::config::RegisteredFolder;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::command_registry::fuzzy_score;
use crate::presentation::utils::display_path;
use std::collections::HashMap;

/// 行の出どころ。並び規則 1 の順に宣言する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GotoGroup {
    Registered,
    Pinned,
    Drive,
    Builtin,
    History,
}

impl GotoGroup {
    /// 行の接頭辞（`登録: …`）。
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

/// 一覧の 1 行が確定されたときの行き先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GotoTarget {
    /// 場所（`VirtualPath::from_string` へ渡せる文字列）へ移動する（登録フォルダー・定番・履歴）。
    Path(String),
    /// ピン留め。ホームのピン留め一覧から開くのと同じ経路（`open_pinned_listing_item`：
    /// クラウドのサービスルートはログイン確認、ドライブのルートは #1350 の入場）で開く。
    Pinned(String),
    /// ドライブへ入る。記憶した最終訪問先（#1350）の解決は `navigate_to_drive` に任せる。
    Drive(char),
}

/// ドライブ 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveSource {
    /// ルート（`"C:\\"` 形式）。
    pub root: String,
    /// 確定したときに入る場所がルートでなければその場所（#1350 の記憶先）。行に併記する。
    /// 集める側が `NavigationController::drive_entry_target`（確定時の行き先を決める同じ規則）で
    /// 求めた値を渡す——記録をそのまま載せると、記憶が無効のときや今そのドライブに居るとき
    /// （どちらもルートへ入る）に、行の表示と実際の行き先が食い違う。
    pub entry: Option<String>,
}

/// 定番フォルダー 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinSource {
    pub folder: BuiltinFolder,
    /// 実パス。
    pub path: String,
    /// 表示名（Explorer のローカライズ名）。引けなければ `None` でパスの末尾を使う。
    pub name: Option<String>,
}

/// 候補源。集める側（I/O を伴う）が素のデータとして渡す。
#[derive(Debug, Clone, Default)]
pub struct GotoSources {
    pub registered: Vec<RegisteredFolder>,
    /// ピン留め（正規 URL）。
    pub pinned: Vec<String>,
    pub drives: Vec<DriveSource>,
    pub builtin: Vec<BuiltinSource>,
    /// 訪問履歴（新しい順、正規 URL）。
    pub history: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GotoRow {
    pub group: GotoGroup,
    pub target: GotoTarget,
    /// ドロップダウンに出す 1 行。
    pub label: String,
    /// 絞り込みの照合対象（名前）。ラベルから復元しないよう別に持つ。
    pub name: String,
    /// 絞り込みの照合対象（表示パス）。
    pub path_display: String,
    /// 絞り込みの照合対象（エイリアス・定番フォルダーの英語名）。
    pub keywords: Vec<String>,
}

/// 候補源から一覧の行を並び規則どおりに組み立てる（モジュール doc の 1〜2）。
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

/// パスを指す行を 1 本足す。同じ場所（正規 URL）の行が既にあれば足さない（並び規則 2）。
/// `name` が `None` なら表示パスの末尾を名前にする。
///
/// 足さなかった候補の**検索語は残る行へ引き継ぐ**——名前（定番フォルダーのローカライズ名・
/// 登録のラベル）とキーワード（定番の英語名・エイリアス）を、残る行のキーワードへ足す。
/// 捨てると、ホームをピン留めしただけで `home` で引けなくなる（残るピンの行は名前が
/// ユーザー名でキーワードを持たない）。表示と行き先は先の行のまま。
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

/// 表示パスの末尾の要素。ルート（`C:\`）のように要素が無ければ表示パスそのもの。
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

/// `query` で `rows` を絞り込む（並び規則 3）。空クエリは全行を順序どおり返す。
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

    /// 空クエリでは全候補源の行がグループ順（登録 → ピン → ドライブ → 定番 → 履歴）に並ぶ。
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

    /// 同じ場所が複数の候補源に載っていれば、先のグループ（名前を持つ登録）の行だけが残る。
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

    /// ドライブの行は「最後に居た場所へ入る」別の動作なので、同じルートのパス行と重ねても
    /// 落とさない。行き先は `Drive`（記憶先の解決は `navigate_to_drive` 側）。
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
            "確定時に入る場所（記憶先）が併記されるべき: {:?}",
            rows[1]
        );
    }

    /// 定番フォルダーは表示名が日本語でも、英語名（`/downloads` と同じ綴り）で引ける。
    #[test]
    fn builtin_folder_matches_its_english_name() {
        let rows = filter_rows("downl", &collect_rows(&sample_sources()));

        assert_eq!(groups(&rows), vec![GotoGroup::Builtin]);
        assert_eq!(rows[0].name, "ダウンロード");
    }

    /// 重複で落ちた候補の検索語は残る行へ引き継がれる。ホームをピン留めすると定番の Home 行は
    /// 落ちるが、英語名（`home`）でもローカライズ名でもピンの行が当たる。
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
                "'{query}' で残ったピンの行が当たるべき: {hits:?}"
            );
        }
    }

    /// 登録フォルダーはエイリアス（#1461）でも引ける。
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

    /// 名前の無いパスの行は、表示パスの末尾を名前にする。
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
            "ピンの行はピン留めの開き方で開く"
        );
    }

    /// 同点の行はグループ順を保つ（安定ソート）。どちらも名前の前方一致で同じ長さ。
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

    /// 当たらない行は落ちる。
    #[test]
    fn non_matching_rows_are_dropped() {
        let rows = filter_rows("zzzz", &collect_rows(&sample_sources()));

        assert!(rows.is_empty(), "{rows:?}");
    }
}
