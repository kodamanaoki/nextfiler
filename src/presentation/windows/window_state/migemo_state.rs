//! migemo 辞書の保持と読み込み状態（#864）。
//!
//! 辞書は**ワーカースレッドで読む**。実測で 2.6MB / 89,177 エントリの辞書に 180ms
//! （debug ビルド）かかり、利用者がネットワークドライブへ置けばさらに伸びる。UI スレッドで
//! 待つと最初のキー入力が固まる（`Path::exists()` が SMB を 47 秒ブロックした #1198 と同型）。
//!
//! 読み込みが終わるまでインクリメンタルサーチは従来の ASCII 前方一致で動き、終わった時点から
//! migemo が効く。「まだ読み込み中」を待つ画面は出さない——インクリメンタルサーチは
//! 押した瞬間に反応することが値打ちなので、待たせるくらいなら従来動作で通す。

use crate::application::migemo::MigemoDictionary;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// 辞書の読み込み状態。設定ダイアログの表示にも使う。
#[derive(Debug, Clone)]
pub enum MigemoStatus {
    /// 設定で無効、または辞書のパスが未設定。
    Disabled,
    /// 読み込み中。
    Loading,
    /// 使用可能。`usize` は登録された読みの数。
    Ready(usize),
    /// 読み込みに失敗した。文字列は理由（設定ダイアログに出す）。
    Failed(String),
}

/// 世代付きの辞書スロット。
///
/// 設定ダイアログでパスを変えると読み込みをやり直す。古い読み込みが後から完了しても
/// 上書きしないよう、要求ごとに世代を進めて**自分が最新のときだけ**書き込む。
/// 世代を持たずに「最後に書いた者勝ち」にすると、遅い辞書 → 速い辞書の順に切り替えたとき、
/// 表示は新しい辞書なのに中身が古い辞書という食い違いが残る。
#[derive(Debug)]
struct Slot {
    generation: u64,
    /// 現在読み込んでいる（読み込もうとしている）辞書のパス。無効・未設定は `None`。
    /// 設定ダイアログは中身を変えずに OK されることも多いので、同じ辞書の読み直しを避ける。
    source: Option<PathBuf>,
    status: MigemoStatus,
    dictionary: Option<Arc<MigemoDictionary>>,
}

impl Default for Slot {
    fn default() -> Self {
        Self {
            generation: 0,
            source: None,
            status: MigemoStatus::Disabled,
            dictionary: None,
        }
    }
}

/// migemo 辞書の保持者。`UIState` が 1 つだけ持つ。
#[derive(Debug, Clone, Default)]
pub struct MigemoState {
    slot: Arc<RwLock<Slot>>,
    /// 読み込み完了を知らせる先のメインウィンドウ。`HWND` は `Send` でないので
    /// `isize` で持ち、投函の直前に組み直す（`main.rs` の IPC / 更新チェックと同じ流儀）。
    ///
    /// 起動時の `apply_config` はウィンドウ生成より前に走るため、宛先は後から
    /// [`set_notify_target`](Self::set_notify_target) で入る。それまでに読み込みが終わった
    /// 場合は通知が飛ばないが、そのときはまだ誰も検索を始められていない。
    notify_target: Arc<RwLock<Option<isize>>>,
}

impl MigemoState {
    /// 設定を反映する。
    ///
    /// 有効かつパスがあれば読み込みを開始し、そうでなければ [`MigemoStatus::Disabled`] にする。
    /// 起動時と、設定ダイアログで設定を保存したとき（`AppMessage::SettingsChanged`）に呼ぶ。
    ///
    /// 同じ辞書を指したまま呼ばれても読み直さない——設定ダイアログは migemo と無関係な変更でも
    /// OK されるので、そのたびに数 MB を読み直すのは無駄。ただし**前回失敗していれば読み直す**
    /// （辞書を置き直して OK した利用者が、設定を変えずに再試行できる必要がある）。
    pub fn apply_config(&self, enabled: bool, dict_path: Option<&Path>) {
        let requested = match (enabled, dict_path) {
            (true, Some(path)) if !path.as_os_str().is_empty() => Some(path.to_path_buf()),
            _ => None,
        };

        let Some(path) = requested else {
            self.replace(|slot| {
                slot.generation += 1;
                slot.source = None;
                slot.status = MigemoStatus::Disabled;
                slot.dictionary = None;
            });
            return;
        };

        let generation = self.replace(|slot| {
            let unchanged = slot.source.as_deref() == Some(path.as_path())
                && !matches!(slot.status, MigemoStatus::Failed(_));
            if unchanged {
                return None;
            }
            slot.generation += 1;
            slot.source = Some(path.clone());
            slot.status = MigemoStatus::Loading;
            slot.dictionary = None;
            Some(slot.generation)
        });

        if let Some(generation) = generation {
            self.spawn_load(path, generation);
        }
    }

    /// 読み込み完了の通知先を確定させる（`WM_CREATE`）。
    pub fn set_notify_target(&self, hwnd: windows::Win32::Foundation::HWND) {
        if let Ok(mut target) = self.notify_target.write() {
            *target = Some(hwnd.0 as isize);
        }
    }

    /// 使用可能な辞書。読み込み前・失敗時・無効時は `None`。
    ///
    /// `Arc` を複製して返すので、呼び出し側は `UIState` の他のフィールドを同時に
    /// 可変借用できる（検索クエリの更新と辞書引きは同じ `state.ui` の中で起きる）。
    pub fn dictionary(&self) -> Option<Arc<MigemoDictionary>> {
        self.slot.read().ok()?.dictionary.clone()
    }

    /// 読み込み状態。
    pub fn status(&self) -> MigemoStatus {
        self.slot
            .read()
            .map(|slot| slot.status.clone())
            .unwrap_or(MigemoStatus::Disabled)
    }

    /// 辞書ファイルをワーカースレッドで読む。
    ///
    /// `thread::spawn` は生成に失敗すると panic する。ここは UI スレッド（設定適用）から
    /// 呼ばれるためプロセスごと落ちてしまうので `Builder` で受ける。スレッドを起こせなければ
    /// migemo を諦める（インクリメンタルサーチ自体は従来動作で動き続ける）。
    fn spawn_load(&self, path: PathBuf, generation: u64) {
        let slot = Arc::clone(&self.slot);
        let notify_target = Arc::clone(&self.notify_target);
        let spawned = std::thread::Builder::new()
            .name("nf-migemo-dict".to_string())
            .spawn(move || {
                let loaded = crate::infrastructure::migemo_dict_loader::load(&path);

                let ready = {
                    let Ok(mut slot) = slot.write() else {
                        return;
                    };
                    if slot.generation != generation {
                        // 後から新しい読み込みが要求されている。この結果は捨てる。
                        return;
                    }
                    match loaded {
                        Ok(dict) => {
                            slot.status = MigemoStatus::Ready(dict.len());
                            slot.dictionary = Some(Arc::new(dict));
                            true
                        }
                        Err(err) => {
                            log::warn!("migemo dictionary load failed: {err}");
                            slot.status = MigemoStatus::Failed(err.to_string());
                            slot.dictionary = None;
                            false
                        }
                    }
                };

                // 検索中に辞書が届いたら、その場で検索をやり直させる（#864）。読み込みは
                // 数百 ms かかることがあり、その間に打ち終えた利用者は「打ったのに何も
                // 起きない」まま待つことになる。**ロックを手放してから**投函する。
                if ready
                    && let Ok(target) = notify_target.read()
                    && let Some(hwnd_val) = *target
                {
                    let hwnd =
                        windows::Win32::Foundation::HWND(hwnd_val as *mut std::ffi::c_void);
                    crate::presentation::windows::main_window::app_message::post_app_message(
                        hwnd,
                        crate::presentation::windows::main_window::app_message::AppMessage::MigemoDictionaryLoaded,
                    );
                }
            })
            .is_ok();

        if !spawned {
            self.replace(|slot| {
                if slot.generation == generation {
                    slot.status = MigemoStatus::Failed("failed to start loader thread".to_string());
                }
            });
        }
    }

    /// 読み込み済みの辞書を直接据える（テスト用）。
    ///
    /// 読み込み経路そのものは [`apply_config`](Self::apply_config) のテストが見ている。
    /// インクリメンタルサーチ側の配線テストは「辞書があるとき何が起きるか」だけを見たいので、
    /// 一時ファイルとワーカースレッドの待ちを挟まずに据えられる口を用意する。
    #[cfg(test)]
    pub(crate) fn set_dictionary_for_test(&self, dict: MigemoDictionary) {
        if let Ok(mut slot) = self.slot.write() {
            slot.generation += 1;
            slot.status = MigemoStatus::Ready(dict.len());
            slot.dictionary = Some(Arc::new(dict));
        }
    }

    /// 読み込み中の状態を作る（テスト用）。
    ///
    /// 実際の [`apply_config`](Self::apply_config) はワーカーを起こしてすぐ決着してしまうため、
    /// 「読み込み中に打ち始める」経路を再現するには状態だけを置ける口が要る。
    #[cfg(test)]
    pub(crate) fn set_loading_for_test(&self) {
        if let Ok(mut slot) = self.slot.write() {
            slot.generation += 1;
            slot.status = MigemoStatus::Loading;
            slot.dictionary = None;
        }
    }

    /// 読み込み中の辞書パス（テスト用）。
    #[cfg(test)]
    fn source(&self) -> Option<PathBuf> {
        self.slot.read().ok()?.source.clone()
    }

    fn replace<R>(&self, f: impl FnOnce(&mut Slot) -> R) -> R
    where
        R: Default,
    {
        match self.slot.write() {
            Ok(mut slot) => f(&mut slot),
            Err(_) => R::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_dict(contents: &str) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        file.write_all(contents.as_bytes()).expect("write");
        file.flush().expect("flush");
        file
    }

    /// 読み込みはワーカースレッドなので、固定 sleep ではなく状態そのものを観測点にする
    /// （#1076 / #1143 の型）。
    fn wait_until_settled(state: &MigemoState) -> MigemoStatus {
        for _ in 0..600 {
            match state.status() {
                MigemoStatus::Loading => std::thread::sleep(std::time::Duration::from_millis(5)),
                settled => return settled,
            }
        }
        panic!("読み込みが終わらない");
    }

    #[test]
    fn loads_dictionary_in_the_background() {
        let file = write_dict("けっさん\t決算\n");
        let state = MigemoState::default();
        assert!(matches!(state.status(), MigemoStatus::Disabled));
        assert!(state.dictionary().is_none());

        state.apply_config(true, Some(file.path()));

        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Ready(1)),
            "読みが 1 件の辞書として読み込まれる"
        );
        assert!(state.dictionary().is_some());
    }

    #[test]
    fn disabled_config_clears_the_dictionary() {
        let file = write_dict("けっさん\t決算\n");
        let state = MigemoState::default();
        state.apply_config(true, Some(file.path()));
        wait_until_settled(&state);
        assert!(state.dictionary().is_some(), "前提: 読み込めている");

        state.apply_config(false, Some(file.path()));

        assert!(matches!(state.status(), MigemoStatus::Disabled));
        assert!(
            state.dictionary().is_none(),
            "無効化したら辞書を手放す（有効に見えないのに引き続き当たる状態を作らない）"
        );
    }

    #[test]
    fn empty_path_is_disabled() {
        let state = MigemoState::default();
        state.apply_config(true, Some(Path::new("")));
        assert!(matches!(state.status(), MigemoStatus::Disabled));
    }

    #[test]
    fn missing_path_is_disabled() {
        let state = MigemoState::default();
        state.apply_config(true, None);
        assert!(matches!(state.status(), MigemoStatus::Disabled));
    }

    #[test]
    fn reports_failure_for_unreadable_dictionary() {
        let state = MigemoState::default();
        state.apply_config(true, Some(Path::new("C:\\nonexistent\\migemo-dict")));

        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Failed(_)),
            "読めない辞書は失敗として残す（黙って無効にすると原因が分からない）"
        );
        assert!(state.dictionary().is_none());
    }

    #[test]
    fn unchanged_path_is_not_reloaded() {
        // 設定ダイアログは migemo と無関係な変更でも OK される。同じ辞書のまま呼ばれても
        // 読み直さない（読み直すと `Loading` に戻り、その間 migemo が効かなくなる）。
        let file = write_dict("けっさん\t決算\n");
        let state = MigemoState::default();
        state.apply_config(true, Some(file.path()));
        wait_until_settled(&state);
        let dict = state.dictionary().expect("前提: 読み込めている");

        state.apply_config(true, Some(file.path()));

        assert!(
            matches!(state.status(), MigemoStatus::Ready(_)),
            "`Loading` へ戻していない"
        );
        assert!(
            Arc::ptr_eq(&dict, &state.dictionary().unwrap()),
            "同じ辞書の実体を使い続けている（読み直していない）"
        );
    }

    #[test]
    fn failed_load_is_retried_on_the_same_path() {
        // 辞書を置き直して設定ダイアログで OK した利用者が、パスを変えずに再試行できること。
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("migemo-dict");

        let state = MigemoState::default();
        state.apply_config(true, Some(&path));
        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Failed(_)),
            "前提: まだ辞書が無いので失敗している"
        );

        std::fs::write(&path, "けっさん\t決算\n").expect("write");
        state.apply_config(true, Some(&path));

        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Ready(1)),
            "同じパスでも失敗後なら読み直す"
        );
    }

    #[test]
    fn disabling_clears_the_source_so_reenabling_reloads() {
        let file = write_dict("けっさん\t決算\n");
        let state = MigemoState::default();
        state.apply_config(true, Some(file.path()));
        wait_until_settled(&state);

        state.apply_config(false, Some(file.path()));
        assert_eq!(state.source(), None, "無効化で読み込み元を手放す");

        state.apply_config(true, Some(file.path()));
        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Ready(1)),
            "再度有効にしたら読み直す"
        );
    }

    #[test]
    fn newer_request_wins_over_older_one() {
        // 古い読み込みが後から完了しても、新しい要求の結果を上書きしない。
        let old = write_dict("あ\t亜\nい\t以\n");
        let new = write_dict("けっさん\t決算\n");

        let state = MigemoState::default();
        state.apply_config(true, Some(old.path()));
        state.apply_config(true, Some(new.path()));

        let settled = wait_until_settled(&state);
        assert!(
            matches!(settled, MigemoStatus::Ready(1)),
            "後から要求した 1 件の辞書が残る: {settled:?}"
        );
    }
}
