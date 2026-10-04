//! 自動更新（ディレクトリ監視）の効き方を決める 1 か所（#1375）。
//!
//! 監視を張る側は一覧（[`DirWatcherController::reattach_watcher`]）とツリー
//! （`TreeController::desired_tree_watch_paths`）の 2 つで、どちらもここの
//! [`WatchState::allows`] だけを見る。装着の**入口**はナビゲーション・タブ切替・ペイン増減・
//! 展開/折りたたみと多いが、判定をこの 1 か所に集めておけば入口が増えても取りこぼさない
//! （入口ごとにガードを書くと入口を足すたびに再発する, #1274）。
//!
//! 取り外し中のドライブ（#1495）配下もここで除く。NextFiler 自身が握る監視ハンドルが
//! 「使用中」で取り外しを拒否させるため、取り外し要求の前に全窓で監視方針を張り直す。
//!
//! # 一時停止は保存しない
//!
//! [`paused`](WatchState::is_paused) はセッション限りの状態で、config へ書かない。大量の
//! バッチ処理の間だけ止める使い方を想定しており、保存すると「止めたまま再起動 → 一覧が黙って
//! 古いまま」という、外から気付けない壊れ方を作ってしまう。止まっていることはステータスバーの
//! セグメントと表示メニューのチェックで見えるようにしてある。
//!
//! [`DirWatcherController::reattach_watcher`]: super::DirWatcherController::reattach_watcher

use crate::application::watch_tuning::WatchTuning;
use crate::domain::config::AppConfig;
use std::path::Path;
use std::time::Duration;

/// 自動更新の一時停止状態と、設定から解決したチューニング。
#[derive(Debug, Default, Clone)]
pub struct WatchState {
    tuning: WatchTuning,
    /// 自動更新を一時停止中か。真の間は監視も存在確認タイマーも動かさない。
    paused: bool,
}

impl WatchState {
    /// 起動時の設定から作る。一時停止は常に解除状態から始まる（保存しないため）。
    pub fn new(config: &AppConfig) -> Self {
        Self {
            tuning: WatchTuning::from_config(config),
            paused: false,
        }
    }

    /// 自動更新を一時停止中か。
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// 一時停止を切り替え、切り替え**後**の状態を返す。
    pub fn toggle_paused(&mut self) -> bool {
        self.paused = !self.paused;
        self.paused
    }

    /// 監視スレッドへ渡すデバウンス窓。
    pub fn debounce(&self) -> Duration {
        self.tuning.debounce()
    }

    /// `path` に監視を張ってよいか。
    ///
    /// 一時停止が最優先で、次に取り外し中のドライブ配下を除き（#1495。NextFiler 自身の監視ハンドルが
    /// 取り外しを拒否させないため）、以下は設定（除外パターン → 項目数閾値）に委ねる。`item_count` は
    /// **分かっている場合だけ** `Some` を渡す（一覧は表示中モデルの件数を知っているが、
    /// ツリーのノードは知らない）。
    pub fn allows(&self, path: &Path, item_count: Option<usize>) -> bool {
        !self.paused
            && !crate::application::removable_drives::is_ejecting_path(path)
            && self.tuning.allows(path, item_count)
    }

    /// 設定を取り込む。**監視を張り直す必要があるなら `true`**。
    ///
    /// デバウンス窓は監視スレッド生成時に渡し切りなので、変わったのに張り直さないと次の
    /// ナビゲーションまで古い窓のままになる。除外・閾値も同じで、既に張ってある監視は
    /// 張り直さない限り新しい方針に従わない。
    pub fn apply_config(&mut self, config: &AppConfig) -> bool {
        let next = WatchTuning::from_config(config);
        if next == self.tuning {
            return false;
        }
        self.tuning = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::WatchConfig;

    fn config_with(watch: WatchConfig) -> AppConfig {
        AppConfig {
            watch: Some(watch),
            ..Default::default()
        }
    }

    /// 一時停止中はどのパスにも監視を張らない——除外にも閾値にも掛からないパスでも。
    #[test]
    fn pausing_blocks_every_path() {
        let mut state = WatchState::new(&AppConfig::default());
        assert!(state.allows(Path::new(r"C:\work"), Some(0)));
        assert!(state.toggle_paused());
        assert!(!state.allows(Path::new(r"C:\work"), Some(0)));
        assert!(!state.toggle_paused());
        assert!(state.allows(Path::new(r"C:\work"), Some(0)));
    }

    /// 取り外し中のドライブ配下には監視を張らず、解放すれば張れる。グローバル状態を使うので
    /// 他テストと衝突しないドライブ文字（Q）を使う。
    #[test]
    fn ejecting_drive_blocks_watch_until_released() {
        use crate::application::removable_drives::{begin_ejecting, end_ejecting};
        let state = WatchState::new(&AppConfig::default());
        assert!(begin_ejecting('Q').is_some());
        let blocked = !state.allows(Path::new(r"Q:\a"), Some(0));
        let others_ok = state.allows(Path::new(r"C:\a"), Some(0));
        end_ejecting(&['Q']);
        assert!(blocked, "取り外し中のドライブ配下は監視しない");
        assert!(others_ok, "他のドライブは巻き込まない");
        assert!(state.allows(Path::new(r"Q:\a"), Some(0)));
    }

    /// 設定は起動時から効く（`new` が解決済みのチューニングを持つ）。
    #[test]
    fn config_applies_from_startup() {
        let state = WatchState::new(&config_with(WatchConfig {
            excludes: Some(vec![r"Z:\*".to_string()]),
            ..Default::default()
        }));
        assert!(!state.allows(Path::new(r"Z:\work"), None));
        assert!(state.allows(Path::new(r"C:\work"), None));
    }

    /// 設定変更は「変わったときだけ」張り直しを要求する。毎回真を返すと、テーマ変更のような
    /// 無関係な OK でも全ペインの監視が落ちて張り直る。
    #[test]
    fn reattach_is_requested_only_when_the_tuning_changed() {
        let mut state = WatchState::new(&AppConfig::default());
        assert!(!state.apply_config(&AppConfig::default()));
        assert!(state.apply_config(&config_with(WatchConfig {
            debounce_ms: Some(400),
            ..Default::default()
        })));
        assert_eq!(state.debounce(), Duration::from_millis(400));
        assert!(!state.apply_config(&config_with(WatchConfig {
            debounce_ms: Some(400),
            ..Default::default()
        })));
    }

    /// 設定変更は一時停止を巻き込まない。設定ダイアログの OK で自動更新が黙って再開すると、
    /// 止めた理由（大量バッチ処理中）がまだ続いている最中にイベント嵐が戻る。
    #[test]
    fn applying_config_keeps_the_pause() {
        let mut state = WatchState::new(&AppConfig::default());
        state.toggle_paused();
        state.apply_config(&config_with(WatchConfig {
            debounce_ms: Some(400),
            ..Default::default()
        }));
        assert!(state.is_paused());
    }
}
