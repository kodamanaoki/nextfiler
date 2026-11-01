//! Updates the taskbar jump list (#799).
//!
//! Collects "Recent" (the visit history) and "Pinned", passes them to
//! [`build_categories`](crate::application::jump_list::build_categories), and, if the content
//! differs from last time, hands it to
//! [`JumpListPublisher`](crate::domain::jump_list::JumpListPublisher).
//!
//! There are three call sites. Each is a "moment when the content to list may change", and nothing
//! else calls it.
//!
//! - Right after startup (once, with the history and pins of the previous exit restored)
//! - When a new navigation completes (right after `NavKind::Push` pushes onto the history, and
//!   right after `NavKind::Settle`, i.e. the first listing of a new tab or background tab replaced
//!   the staged single entry; #2013 / #2054)
//! - Right after a pin is added or removed
//!
//! A settings change (`on_settings_changed`) can also change whether "Recent" is enabled, so that
//! path updates the flag first and then calls this.

use super::state::WindowState;

pub struct JumpListController;

impl JumpListController {
    /// Builds the jump list from the current history and the list of pins, and publishes it **only
    /// when it differs from last time**.
    ///
    /// It is called on every navigation, but when the same folder is listed again or the move
    /// leaves the head of the history unchanged, the built result is identical, so nothing is sent
    /// to the shell.
    pub fn refresh(state: &mut WindowState) {
        let pinned = state
            .services
            .cloud_fs
            .pinned_folder_manager()
            .map(|manager| manager.get())
            .unwrap_or_default();
        // The visit history (newest first). If the lock is broken, continue without "Recent".
        let recent = state
            .services
            .history_manager
            .get_history()
            .unwrap_or_default();

        let categories = crate::application::jump_list::build_categories(
            &pinned,
            &recent,
            state.services.jump_list_recent_enabled,
        );
        if state.services.published_jump_list.as_ref() == Some(&categories) {
            return;
        }
        state.services.published_jump_list = Some(categories.clone());
        state.services.jump_list_publisher.publish(categories);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::jump_list::JumpListCategory;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
    use crate::tests::mocks::MockFileSystem;
    use std::sync::{Arc, Mutex};

    /// A [`JumpListPublisher`] that only records what was published.
    #[derive(Default)]
    struct RecordingPublisher {
        published: Mutex<Vec<Vec<JumpListCategory>>>,
    }

    impl RecordingPublisher {
        fn count(&self) -> usize {
            self.published.lock().unwrap().len()
        }

        fn last(&self) -> Vec<JumpListCategory> {
            self.published.lock().unwrap().last().cloned().unwrap()
        }
    }

    impl crate::domain::jump_list::JumpListPublisher for RecordingPublisher {
        fn publish(&self, categories: Vec<JumpListCategory>) {
            self.published.lock().unwrap().push(categories);
        }
    }

    /// Builds a test state with the recording publisher and the pin manager installed.
    fn state_with_recorder() -> (WindowState, Arc<RecordingPublisher>) {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        let recorder = Arc::new(RecordingPublisher::default());
        state.services.jump_list_publisher = recorder.clone();
        // In production `WindowState::new` injects the pin manager (#657). The test state has an
        // empty `CloudFileSystems`, so it is installed here.
        state.services.cloud_fs.set_pinned_folder_manager(Arc::new(
            crate::application::pinned_folder_manager::PinnedFolderManager::new(),
        ));
        (state, recorder)
    }

    fn arguments(categories: &[JumpListCategory]) -> Vec<Vec<String>> {
        categories
            .iter()
            .map(|c| c.items.iter().map(|i| i.argument.clone()).collect())
            .collect()
    }

    /// It is published when the history has entries.
    #[test]
    fn publishes_recent_history() {
        let (mut state, recorder) = state_with_recorder();
        state
            .services
            .history_manager
            .add_history("file:///C:/a".to_string())
            .unwrap();

        JumpListController::refresh(&mut state);

        assert_eq!(recorder.count(), 1);
        assert_eq!(arguments(&recorder.last()), vec![vec![r"C:\a".to_string()]]);
    }

    /// **A repeated call with unchanged content does not publish** (a diff check so that the shell
    /// is not round-tripped on every navigation; if it stops working, the same content is sent
    /// over and over).
    #[test]
    fn skips_publishing_when_nothing_changed() {
        let (mut state, recorder) = state_with_recorder();
        state
            .services
            .history_manager
            .add_history("file:///C:/a".to_string())
            .unwrap();

        JumpListController::refresh(&mut state);
        JumpListController::refresh(&mut state);

        assert_eq!(
            recorder.count(),
            1,
            "the same content must not be published twice"
        );
    }

    /// It is published again when the content changes.
    #[test]
    fn publishes_again_after_the_content_changed() {
        let (mut state, recorder) = state_with_recorder();
        state
            .services
            .history_manager
            .add_history("file:///C:/a".to_string())
            .unwrap();
        JumpListController::refresh(&mut state);

        state
            .services
            .history_manager
            .add_history("file:///C:/b".to_string())
            .unwrap();
        JumpListController::refresh(&mut state);

        assert_eq!(recorder.count(), 2);
        assert_eq!(
            arguments(&recorder.last()),
            vec![vec![r"C:\b".to_string(), r"C:\a".to_string()]],
            "the history is newest first"
        );
    }

    /// Pins are listed even when "Recent" is turned off. Conversely, the history is not listed
    /// (privacy setting, #799).
    #[test]
    fn honors_the_recent_privacy_setting() {
        let (mut state, recorder) = state_with_recorder();
        state.services.jump_list_recent_enabled = false;
        state
            .services
            .history_manager
            .add_history("file:///C:/recent".to_string())
            .unwrap();
        state
            .services
            .cloud_fs
            .pinned_folder_manager()
            .expect("the test state has a pin manager")
            .add("file:///C:/pin".to_string());

        JumpListController::refresh(&mut state);

        assert_eq!(
            arguments(&recorder.last()),
            vec![vec![r"C:\pin".to_string()]],
            "pins remain even when \"Recent\" is turned off"
        );
    }

    /// With nothing to list, an empty list is published (publishing itself still happens, to clear
    /// the previous content).
    #[test]
    fn publishes_an_empty_list_to_clear_previous_entries() {
        let (mut state, recorder) = state_with_recorder();
        state
            .services
            .history_manager
            .add_history("file:///C:/a".to_string())
            .unwrap();
        JumpListController::refresh(&mut state);

        state.services.jump_list_recent_enabled = false;
        JumpListController::refresh(&mut state);

        assert_eq!(recorder.count(), 2);
        assert!(
            recorder.last().is_empty(),
            "an empty list should be sent to clear the published history"
        );
    }
}
