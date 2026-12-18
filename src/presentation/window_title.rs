//! The title of the main window (#3418).
//!
//! A process started with a separate user data folder (`NEXTFILER_USER_DATA_DIR`) shows the
//! folder in the title, so that windows of different data sets cannot be mistaken for each other.

use std::path::Path;

use crate::domain::suspicious_name::display_safe;
use crate::presentation::constants::APP_NAME;

/// The title for a new main window: the product name, or the product name plus the overridden
/// user data folder.
pub fn window_title() -> String {
    let data = crate::infrastructure::app_paths::user_data();
    format_window_title(data.is_overridden().then(|| data.path()))
}

fn format_window_title(overridden: Option<&Path>) -> String {
    match overridden {
        None => APP_NAME.to_string(),
        Some(path) => crate::fl!(
            "window-title-separate-user-data",
            app = APP_NAME,
            path = display_safe(&path.display().to_string()).into_owned()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_title_is_the_product_name_by_default() {
        assert_eq!(format_window_title(None), APP_NAME);
    }

    #[test]
    fn window_title_marks_an_overridden_folder() {
        crate::tests::i18n::init_i18n();
        let title = format_window_title(Some(Path::new(r"C:\data\second")));
        assert!(title.contains(APP_NAME), "{title}");
        assert!(title.contains(r"C:\data\second"), "{title}");
        assert_ne!(title, APP_NAME);
    }
}
