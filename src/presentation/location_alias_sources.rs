//! 場所入力のエイリアス展開（#1461）へ実機の情報を差し込む供給元。
//!
//! 規則は [`location_alias`](crate::application::location_alias) が持ち、ここは
//! 登録フォルダー・既知フォルダー・ボリューム列挙を [`AliasSources`] の形で渡すだけ。
//! アドレス欄・移動先ダイアログ・宛先ダイアログ（#2706）の確定と、パス補完の親の解決が同じものを使う。

use crate::application::location_alias::{AliasSources, BuiltinFolder, Volume};
use crate::domain::config::RegisteredFolder;

/// 確定 1 回ぶんの供給元。登録フォルダーは作った時点の写しを持つ。
pub(crate) struct AppAliasSources {
    registered: Vec<RegisteredFolder>,
}

impl AppAliasSources {
    pub(crate) fn new(registered: Vec<RegisteredFolder>) -> Self {
        Self { registered }
    }
}

impl AliasSources for AppAliasSources {
    fn registered(&self) -> Vec<RegisteredFolder> {
        self.registered.clone()
    }

    /// 既知フォルダーの実パス。存在は確かめない（NAS へリダイレクトされた既知フォルダーで
    /// 確定が止まらないように。確かめるのは展開後の通常のナビゲーション）。
    fn builtin(&self, folder: BuiltinFolder) -> Option<String> {
        use windows::Win32::UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
            FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Videos,
        };
        let id = match folder {
            BuiltinFolder::Home => &FOLDERID_Profile,
            BuiltinFolder::Desktop => &FOLDERID_Desktop,
            BuiltinFolder::Documents => &FOLDERID_Documents,
            BuiltinFolder::Downloads => &FOLDERID_Downloads,
            BuiltinFolder::Music => &FOLDERID_Music,
            BuiltinFolder::Pictures => &FOLDERID_Pictures,
            BuiltinFolder::Videos => &FOLDERID_Videos,
        };
        crate::infrastructure::known_folder_names::known_folder_path(id)
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn volumes(&self) -> Vec<Volume> {
        crate::infrastructure::volume_labels::local_volumes()
            .into_iter()
            .map(|v| Volume {
                root: v.root,
                label: v.label,
            })
            .collect()
    }
}
