//! The source that plugs real-machine information into the alias expansion of location input
//! (#1461).
//!
//! The rules are held by [`location_alias`](crate::application::location_alias); this only hands
//! over the bookmarks, the known folders and the volume enumeration in the form of
//! [`AliasSources`]. The confirmation of the address bar, the go-to dialog and the destination
//! dialog (#2706), and the resolution of the parent for path completion, use the same one.

use crate::application::location_alias::{AliasSources, BuiltinFolder, Volume};
use crate::domain::config::RegisteredFolder;

/// The source for one confirmation. It holds a snapshot of the bookmarks as of its creation.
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

    /// The real path of a known folder. Existence is not checked (so that the confirmation does not
    /// stall on a known folder redirected to a NAS; what checks is the ordinary navigation after
    /// expansion).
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
