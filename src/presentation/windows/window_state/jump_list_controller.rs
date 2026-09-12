//! タスクバーのジャンプリストの更新（#799）。
//!
//! 「最近」（訪問履歴）と「ピン留め」を集めて
//! [`build_categories`](crate::application::jump_list::build_categories) へ渡し、内容が前回と
//! 変わっていれば [`JumpListPublisher`](crate::domain::jump_list::JumpListPublisher) へ流す。
//!
//! 呼び出し箇所は 3 つ。どれも「載せる内容が変わりうる瞬間」で、それ以外では呼ばない。
//!
//! - 起動直後（前回終了時の履歴とピンを復元した状態で 1 回）
//! - 新規ナビゲーション完了時（`NavKind::Push` で履歴へ積んだ直後、および `NavKind::Settle`
//!   ＝新規タブ・背景タブの初回列挙で仮置きの 1 件を置き換えた直後。#2013 / #2054）
//! - ピン留めの追加/解除の直後
//!
//! 設定変更（`on_settings_changed`）でも「最近」の可否が変わりうるので、そちらは可否を
//! 更新してからこれを呼ぶ。

use super::state::WindowState;

pub struct JumpListController;

impl JumpListController {
    /// 現在の履歴とピン一覧からジャンプリストを組み立て、**前回と違うときだけ**公開する。
    ///
    /// ナビゲーションのたびに呼ばれるが、同じフォルダーの再列挙や履歴先頭が変わらない移動では
    /// 組み立て結果が一致するため、シェルへは何も送らない。
    pub fn refresh(state: &mut WindowState) {
        let pinned = state
            .services
            .cloud_fs
            .pinned_folder_manager()
            .map(|manager| manager.get())
            .unwrap_or_default();
        // 訪問履歴（新しい順）。ロックが壊れている場合は「最近」なしで続行する。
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

    /// 公開された内容を記録するだけの [`JumpListPublisher`]。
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

    /// 記録用パブリッシャーとピン管理を据えたテスト用の状態を作る。
    fn state_with_recorder() -> (WindowState, Arc<RecordingPublisher>) {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        let recorder = Arc::new(RecordingPublisher::default());
        state.services.jump_list_publisher = recorder.clone();
        // ピン管理は本番では `WindowState::new` が投入する（#657）。テスト用の状態は
        // 空の `CloudFileSystems` なので、ここで据える。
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

    /// 履歴が積まれていれば公開される。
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

    /// **内容が変わらない再呼び出しでは公開しない**（ナビゲーションのたびにシェルへ往復
    /// しないための差分判定。これが効いていないと同じ内容を送り続ける）。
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

        assert_eq!(recorder.count(), 1, "同じ内容を 2 度公開してはいけない");
    }

    /// 内容が変われば改めて公開する。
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
            "履歴は新しい順"
        );
    }

    /// ピン留めは「最近」を止めていても載る。逆に履歴は載らない（プライバシー設定、#799）。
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
            .expect("テスト状態にはピン管理がある")
            .add("file:///C:/pin".to_string());

        JumpListController::refresh(&mut state);

        assert_eq!(
            arguments(&recorder.last()),
            vec![vec![r"C:\pin".to_string()]],
            "「最近」を止めてもピン留めは残る"
        );
    }

    /// 載せるものが無ければ空のリストを公開する（前回の内容を消すため、公開自体は行う）。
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
            "公開済みの履歴を消すために空リストを送るべき"
        );
    }
}
