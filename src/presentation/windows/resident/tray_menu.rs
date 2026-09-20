//! タスクトレイ右クリックメニューの組み立て（#1441）。Win32 には触れない純粋なモデル。
//!
//! 並びは「開く / 新しいウィンドウ / （ピン留め ▸）/ （最近使った場所 ▸）/ 終了」。真ん中の
//! 2 つはタスクバーのジャンプリスト（#799）と**同じ材料**
//! （[`build_categories`](crate::application::jump_list::build_categories) の結果）から作り、
//! 選んだ項目の起動引数もジャンプリストの `argument` をそのまま使う——受け側は
//! `IpcCommand::ShowFolders` で、ジャンプリストのクリックと同じ口から同じ形で入る。
//!
//! 項目 id は**このメニューの中でだけ**意味を持つ（主窓の `IDM_*` とは別の空間。ホスト窓の
//! `WM_COMMAND` / `TrackPopupMenuEx` の戻り値でしか使わない）。場所の項目は
//! [`ID_LOCATION_BASE`] からの連番で、[`TrayMenuModel::action_for`] が `argument` へ引き戻す。

use crate::domain::jump_list::JumpListCategory;

/// 「開く」——隠れている窓を表示して前面化する。
pub const ID_OPEN: u32 = 1;
/// 「新しいウィンドウ」——最後にアクティブだった窓からカスケードして 1 枚建てる。
pub const ID_NEW_WINDOW: u32 = 2;
/// 「終了」——全窓を閉じてプロセスを終える（トレイ格納中でも隠さず壊す）。
pub const ID_EXIT: u32 = 3;
/// 場所の項目の先頭 id。以降は [`TrayMenuModel::build`] が並べた順の連番。
pub const ID_LOCATION_BASE: u32 = 100;

/// メニューの 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuEntry {
    Item {
        id: u32,
        label: String,
    },
    Separator,
    /// サブメニュー。中身は `Item` だけ（入れ子にしない）。
    Submenu {
        label: String,
        items: Vec<TrayMenuEntry>,
    },
}

/// 選んだ項目が意味する操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    NewWindow,
    Exit,
    /// ジャンプリストと同じ起動引数 1 個（`virtual_path_from_arg` が解釈できる形）。
    OpenLocation(String),
}

/// 組み立て済みのメニュー。`entries` を Win32 のメニューへ写し、戻ってきた id を
/// [`Self::action_for`] で操作へ戻す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuModel {
    pub entries: Vec<TrayMenuEntry>,
    /// 場所の項目の起動引数。添字 + [`ID_LOCATION_BASE`] がその項目の id。
    locations: Vec<String>,
}

impl TrayMenuModel {
    /// ジャンプリストのカテゴリ（空のカテゴリは呼び出し側で落とされている前提だが、
    /// ここでも空なら載せない）からメニューを組む。
    pub fn build(categories: &[JumpListCategory]) -> Self {
        let mut entries = vec![
            TrayMenuEntry::Item {
                id: ID_OPEN,
                label: crate::fl!("tray-menu-open"),
            },
            TrayMenuEntry::Item {
                id: ID_NEW_WINDOW,
                label: crate::fl!("tray-menu-new-window"),
            },
        ];
        let mut locations: Vec<String> = Vec::new();
        let mut submenus = Vec::new();
        for category in categories {
            if category.items.is_empty() {
                continue;
            }
            let items = category
                .items
                .iter()
                .map(|item| {
                    let id = ID_LOCATION_BASE + locations.len() as u32;
                    locations.push(item.argument.clone());
                    TrayMenuEntry::Item {
                        id,
                        label: item.title.clone(),
                    }
                })
                .collect();
            submenus.push(TrayMenuEntry::Submenu {
                label: category.title.clone(),
                items,
            });
        }
        if !submenus.is_empty() {
            entries.push(TrayMenuEntry::Separator);
            entries.extend(submenus);
        }
        entries.push(TrayMenuEntry::Separator);
        entries.push(TrayMenuEntry::Item {
            id: ID_EXIT,
            label: crate::fl!("tray-menu-exit"),
        });
        Self { entries, locations }
    }

    /// `TrackPopupMenuEx` / `WM_COMMAND` の id を操作へ。0（何も選ばなかった）や範囲外は `None`。
    pub fn action_for(&self, id: u32) -> Option<TrayAction> {
        match id {
            ID_OPEN => Some(TrayAction::Open),
            ID_NEW_WINDOW => Some(TrayAction::NewWindow),
            ID_EXIT => Some(TrayAction::Exit),
            id if id >= ID_LOCATION_BASE => self
                .locations
                .get((id - ID_LOCATION_BASE) as usize)
                .cloned()
                .map(TrayAction::OpenLocation),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::jump_list::JumpListItem;

    fn category(title: &str, args: &[&str]) -> JumpListCategory {
        JumpListCategory {
            title: title.to_string(),
            items: args
                .iter()
                .map(|a| JumpListItem {
                    title: format!("title of {a}"),
                    description: a.to_string(),
                    argument: a.to_string(),
                })
                .collect(),
        }
    }

    fn ids(entries: &[TrayMenuEntry]) -> Vec<u32> {
        entries
            .iter()
            .flat_map(|e| match e {
                TrayMenuEntry::Item { id, .. } => vec![*id],
                TrayMenuEntry::Separator => vec![],
                TrayMenuEntry::Submenu { items, .. } => ids(items),
            })
            .collect()
    }

    /// 固定項目は「開く / 新しいウィンドウ」が先頭、「終了」が末尾。場所が無ければ
    /// 区切りは終了の前の 1 本だけ（空のサブメニューや連続する区切りを作らない）。
    #[test]
    fn fixed_items_come_first_and_exit_last() {
        let model = TrayMenuModel::build(&[]);
        assert_eq!(model.entries.len(), 4);
        assert!(matches!(
            model.entries[0],
            TrayMenuEntry::Item { id: ID_OPEN, .. }
        ));
        assert!(matches!(
            model.entries[1],
            TrayMenuEntry::Item {
                id: ID_NEW_WINDOW,
                ..
            }
        ));
        assert_eq!(model.entries[2], TrayMenuEntry::Separator);
        assert!(matches!(
            model.entries[3],
            TrayMenuEntry::Item { id: ID_EXIT, .. }
        ));
        assert_eq!(model.action_for(ID_OPEN), Some(TrayAction::Open));
        assert_eq!(model.action_for(ID_NEW_WINDOW), Some(TrayAction::NewWindow));
        assert_eq!(model.action_for(ID_EXIT), Some(TrayAction::Exit));
        assert_eq!(model.action_for(0), None, "何も選ばなかった");
        assert_eq!(model.action_for(ID_LOCATION_BASE), None, "場所が無い");
    }

    /// カテゴリは中身があるときだけサブメニューになり、固定項目と終了の間に区切りで挟まれる。
    #[test]
    fn categories_become_submenus_only_when_non_empty() {
        let model = TrayMenuModel::build(&[
            category("Pinned", &[r"C:\pin"]),
            category("Empty", &[]),
            category("Recent", &[r"C:\a", r"C:\b"]),
        ]);
        // 開く / 新しい窓 / --- / Pinned ▸ / Recent ▸ / --- / 終了
        assert_eq!(model.entries.len(), 7);
        assert_eq!(model.entries[2], TrayMenuEntry::Separator);
        let TrayMenuEntry::Submenu { label, items } = &model.entries[3] else {
            panic!("3 番目はサブメニュー: {:?}", model.entries[3]);
        };
        assert_eq!(label, "Pinned");
        assert_eq!(items.len(), 1);
        let TrayMenuEntry::Submenu { label, items } = &model.entries[4] else {
            panic!("4 番目はサブメニュー: {:?}", model.entries[4]);
        };
        assert_eq!(label, "Recent");
        assert_eq!(items.len(), 2);
        assert_eq!(model.entries[5], TrayMenuEntry::Separator);
        assert!(matches!(
            model.entries[6],
            TrayMenuEntry::Item { id: ID_EXIT, .. }
        ));
    }

    /// 場所の id はカテゴリをまたいだ連番で、`argument` へ引き戻せる。表示名は `title`。
    #[test]
    fn location_ids_map_back_to_their_argument() {
        let model = TrayMenuModel::build(&[
            category("Pinned", &[r"C:\pin"]),
            category("Recent", &["gdrive://root/abc", r"\\nas\share"]),
        ]);
        assert_eq!(
            model.action_for(ID_LOCATION_BASE),
            Some(TrayAction::OpenLocation(r"C:\pin".into()))
        );
        assert_eq!(
            model.action_for(ID_LOCATION_BASE + 1),
            Some(TrayAction::OpenLocation("gdrive://root/abc".into()))
        );
        assert_eq!(
            model.action_for(ID_LOCATION_BASE + 2),
            Some(TrayAction::OpenLocation(r"\\nas\share".into()))
        );
        assert_eq!(model.action_for(ID_LOCATION_BASE + 3), None);
        let TrayMenuEntry::Submenu { items, .. } = &model.entries[3] else {
            panic!();
        };
        assert_eq!(
            items[0],
            TrayMenuEntry::Item {
                id: ID_LOCATION_BASE,
                label: r"title of C:\pin".into()
            }
        );
    }

    /// 固定項目と場所の id が衝突しない（場所の id は固定項目の帯より上から始まる）。
    #[test]
    fn ids_never_collide() {
        let many: Vec<String> = (0..50).map(|i| format!(r"C:\d{i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let model = TrayMenuModel::build(&[category("Recent", &refs)]);
        let all = ids(&model.entries);
        let mut sorted = all.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(all.len(), sorted.len(), "id が重複している: {all:?}");
        const { assert!(ID_LOCATION_BASE > ID_EXIT) };
    }
}
