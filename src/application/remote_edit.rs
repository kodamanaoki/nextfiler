//! リモートファイルの編集セッションの判定（#1458）。
//!
//! リモートのファイルを一時フォルダーへ取得し、外部エディターで編集し、保存のたびに
//! 上書きアップロードするかを利用者へ尋ねる——その流れの「次に何をするか」だけを決める。
//! **I/O・Win32・時刻取得は一切しない**（経過時間は引数で受ける）。ハッシュの計算、監視、
//! ダイアログ、アップロードは呼び出し側（UI 層・インフラ層）の仕事で、ここは各通知を
//! 受けて判定を返す純粋な状態機械なので、窓もスレッドも無しにテストできる。
//!
//! # 規則とその理由
//!
//! - **無変更の保存は尋ねない。** エディターは内容が同じでも保存（更新時刻の変更）を
//!   する。リモートと一致している内容（`synced`）への保存で毎回尋ねると、ただ保存した
//!   だけで確認が出てしまう。基準は取得時の内容、アップロード成功後はその内容。
//! - **同じ内容では二度尋ねない。** 断った内容、アップロードに失敗した内容は
//!   `declined` に覚え、同じ内容の再保存では尋ねない。内容が変われば尋ねる。
//!   失敗を自動で再試行しないのは、失敗の原因（権限・切断）が残ったまま確認が
//!   無限に出続けるのを避けるため。
//! - **確認中・アップロード中の保存は後回し。** 保存は `latest` に記録するだけで
//!   `Ignore` を返し、確認の回答／アップロード完了の時点で `latest` を見て追い直す。
//!   二重にダイアログを出さず、しかも最後の保存を取りこぼさない。
//! - **終了通知のハッシュで最後の保存を拾う。** 保存の通知（監視スレッド）と終了の通知
//!   （待機スレッド）は別スレッドから投函されるので、到着順が逆転しうる。終了時点の
//!   内容のハッシュを添えてもらい、保存と同じ規則で処理することで、保存通知が
//!   終了通知より後に着いても最後の保存を失わない。
//! - **引き渡しは「短時間」かつ「無変更」で見分ける。** 単一インスタンス型のエディター
//!   は、起動したプロセスが既存ウィンドウへ引き渡してすぐ終わるので、プロセス終了を
//!   編集の終わりとみなすとセッションが閉じて以後の保存を拾えない。ただし「短時間で
//!   終わった」だけでは、ファイルへ追記して即終了するスクリプト型のエディターまで
//!   引き渡しと誤認してしまう。そこで内容が変わっていない（`synced` と同じ）ことも
//!   条件にする。引き渡しなら終了とせず監視を続ける。
//! - **一時コピーにしか無い編集は消さない。** 終了時に未反映の内容が残っているなら
//!   一時ファイルを残す（`KeepTemp`）。消してよいのはリモートと一致しているときだけ。

use std::time::Duration;

/// ファイル内容の SHA-256。
pub type ContentHash = [u8; 32];

/// 起動からこの時間内に、内容を変えずに終わったプロセスは「引き渡し」とみなす。
pub const HANDOFF_WINDOW: Duration = Duration::from_secs(5);

/// 保存通知に対する判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveDecision {
    /// 何もしない（無変更・断った内容・確認中／アップロード中）。
    Ignore,
    /// この内容をアップロードするか尋ねる。
    Ask(ContentHash),
}

/// 確認ダイアログの回答に対する判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerDecision {
    /// この内容をアップロードする。
    Upload(ContentHash),
    /// 確認中に内容が更に変わっていたので、その内容を尋ね直す。
    Ask(ContentHash),
    /// 何もしない。
    Idle,
    /// セッションを終える。
    End,
}

/// アップロード完了に対する判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadFollowUp {
    Idle,
    /// アップロード中に内容が更に変わっていたので尋ねる。
    Ask(ContentHash),
    End,
}

/// エディタープロセスの終了に対する判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDecision {
    /// 引き渡しとみなし、セッションを閉じず監視を続ける。
    KeepWatching,
    /// 終了時の内容が未反映なので尋ねる（回答後に終了）。
    Ask(ContentHash),
    /// 確認／アップロードの完了を待つ（完了時の判定が `End` を返す）。
    Wait,
    /// セッションを終える。
    End,
}

/// セッション終了時の一時ファイルの扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndOutcome {
    DeleteTemp,
    /// 利用者の編集が一時コピーにしか無いので残す。
    KeepTemp,
}

/// 1 つのリモートファイルの編集セッション。
#[derive(Debug)]
pub struct RemoteEditSession {
    /// 最後にリモートと一致した内容。
    synced: ContentHash,
    /// 最後に観測した内容。
    latest: ContentHash,
    /// 断った／アップロードに失敗した内容。
    declined: Option<ContentHash>,
    /// 確認ダイアログを出している内容。
    asking: Option<ContentHash>,
    /// アップロード中の内容。
    uploading: Option<ContentHash>,
    ending: bool,
}

impl RemoteEditSession {
    /// `baseline` は取得時の内容のハッシュ（リモートと一致している内容）。
    pub fn new(baseline: ContentHash) -> Self {
        Self {
            synced: baseline,
            latest: baseline,
            declined: None,
            asking: None,
            uploading: None,
            ending: false,
        }
    }

    /// 確認中でもアップロード中でもなく、`latest` が尋ねる価値のある内容なら尋ね始める。
    fn start_ask_if_needed(&mut self) -> Option<ContentHash> {
        if self.busy() {
            return None;
        }
        let h = self.latest;
        if h == self.synced || Some(h) == self.declined {
            return None;
        }
        self.asking = Some(h);
        Some(h)
    }

    fn busy(&self) -> bool {
        self.asking.is_some() || self.uploading.is_some()
    }

    /// 保存を観測した（`hash` は保存後の内容）。
    pub fn on_saved(&mut self, hash: ContentHash) -> SaveDecision {
        self.latest = hash;
        match self.start_ask_if_needed() {
            Some(h) => SaveDecision::Ask(h),
            None => SaveDecision::Ignore,
        }
    }

    /// 確認ダイアログに答えた。
    pub fn on_answer(&mut self, upload: bool) -> AnswerDecision {
        let Some(asked) = self.asking.take() else {
            return AnswerDecision::Idle;
        };
        if upload {
            self.uploading = Some(asked);
            return AnswerDecision::Upload(asked);
        }
        self.declined = Some(asked);
        if let Some(h) = self.start_ask_if_needed() {
            AnswerDecision::Ask(h)
        } else if self.ending {
            AnswerDecision::End
        } else {
            AnswerDecision::Idle
        }
    }

    /// アップロードが終わった（`ok` は成否）。
    pub fn on_upload_done(&mut self, ok: bool) -> UploadFollowUp {
        if let Some(h) = self.uploading.take() {
            if ok {
                self.synced = h;
            } else {
                self.declined = Some(h);
            }
        }
        if let Some(h) = self.start_ask_if_needed() {
            UploadFollowUp::Ask(h)
        } else if self.ending && !self.busy() {
            UploadFollowUp::End
        } else {
            UploadFollowUp::Idle
        }
    }

    /// エディタープロセスが終わった。`elapsed` は起動からの経過、`hash` は終了時点の内容。
    pub fn on_process_exit(&mut self, elapsed: Duration, hash: ContentHash) -> ExitDecision {
        if elapsed < HANDOFF_WINDOW && hash == self.synced && !self.busy() {
            self.latest = hash;
            return ExitDecision::KeepWatching;
        }
        self.ending = true;
        self.latest = hash;
        if self.busy() {
            return ExitDecision::Wait;
        }
        match self.start_ask_if_needed() {
            Some(h) => ExitDecision::Ask(h),
            None => ExitDecision::End,
        }
    }

    /// 終了時に一時ファイルを消してよいか。
    pub fn end_outcome(&self) -> EndOutcome {
        if self.latest == self.synced && !self.busy() {
            EndOutcome::DeleteTemp
        } else {
            EndOutcome::KeepTemp
        }
    }

    /// プロセス終了により終了処理に入っているか。
    pub fn is_ending(&self) -> bool {
        self.ending
    }

    /// 最後に観測した内容。終了時点の内容を読めなかった（消された・ロック中）ときの代わりに使う。
    pub fn latest(&self) -> ContentHash {
        self.latest
    }

    /// `hash` について確認ダイアログの答えを待っているか（配送先の整合の検査用）。
    pub fn is_asking(&self, hash: ContentHash) -> bool {
        self.asking == Some(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: ContentHash = [1; 32];
    const B: ContentHash = [2; 32];
    const C: ContentHash = [3; 32];
    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(300);

    /// baseline と同じ内容の保存で Ask が出たら落ちる。
    #[test]
    fn same_hash_as_synced_is_ignored() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(A), SaveDecision::Ignore);
    }

    /// 確認中の再保存で二重に Ask したら落ちる。
    #[test]
    fn changed_save_asks_once_and_ignores_repeat_while_asking() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_saved(B), SaveDecision::Ignore);
        assert_eq!(s.on_saved(C), SaveDecision::Ignore);
        // 回答後は最新の内容を尋ね直す。
        assert_eq!(s.on_answer(false), AnswerDecision::Ask(C));
    }

    /// 断った内容の再保存で再度 Ask したら落ちる。別内容なら Ask しないと落ちる。
    #[test]
    fn declined_hash_is_not_asked_again() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(false), AnswerDecision::Idle);
        assert_eq!(s.on_saved(B), SaveDecision::Ignore);
        assert_eq!(s.on_saved(C), SaveDecision::Ask(C));
    }

    /// アップロード中の保存が Ignore でなければ、または完了後に新内容を尋ねなければ落ちる。
    #[test]
    fn save_during_upload_is_deferred_then_reasked() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_saved(C), SaveDecision::Ignore);
        assert_eq!(s.on_upload_done(true), UploadFollowUp::Ask(C));
    }

    /// 失敗した内容を同じ内容の再保存で自動的に尋ね直したら落ちる（別内容は尋ねる）。
    #[test]
    fn failed_upload_is_not_retried_for_same_content() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_done(false), UploadFollowUp::Idle);
        assert_eq!(s.on_saved(B), SaveDecision::Ignore);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
        assert_eq!(s.on_saved(C), SaveDecision::Ask(C));
    }

    /// 短時間・無変更の終了（引き渡し）で End／ending になったら落ちる。以後の保存も拾える。
    #[test]
    fn early_unchanged_exit_keeps_watching() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_process_exit(SHORT, A), ExitDecision::KeepWatching);
        assert!(!s.is_ending());
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
    }

    /// 追記して即終了（経過が短く内容が変化）を引き渡し扱いしたら落ちる。
    #[test]
    fn early_changed_exit_is_a_real_exit() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_process_exit(SHORT, B), ExitDecision::Ask(B));
        assert!(s.is_ending());
        assert_eq!(s.on_answer(false), AnswerDecision::End);
    }

    /// 終了時のハッシュで最後の保存を尋ね、回答（アップロード）後に終わらなければ落ちる。
    #[test]
    fn late_exit_with_final_save_asks_then_ends() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_process_exit(LONG, B), ExitDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_done(true), UploadFollowUp::End);
        assert_eq!(s.end_outcome(), EndOutcome::DeleteTemp);
    }

    /// アップロード中の終了で即 End にしたら落ちる（完了を待ち、完了で End）。
    #[test]
    fn exit_during_upload_waits_then_ends() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_process_exit(LONG, B), ExitDecision::Wait);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
        assert_eq!(s.on_upload_done(true), UploadFollowUp::End);
    }

    /// 未反映の編集があるのに DeleteTemp を返したら落ちる。
    #[test]
    fn end_with_unsynced_keeps_temp() {
        let mut s = RemoteEditSession::new(A);
        s.on_saved(B);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
    }

    /// 同期済みなのに DeleteTemp を返さなければ落ちる。
    #[test]
    fn end_after_sync_deletes_temp() {
        let mut s = RemoteEditSession::new(A);
        s.on_saved(B);
        s.on_answer(true);
        s.on_upload_done(true);
        assert_eq!(s.on_process_exit(LONG, B), ExitDecision::End);
        assert_eq!(s.end_outcome(), EndOutcome::DeleteTemp);
    }

    /// 断った編集を残したまま DeleteTemp を返したら落ちる。
    #[test]
    fn declined_then_end_keeps_temp() {
        let mut s = RemoteEditSession::new(A);
        s.on_saved(B);
        s.on_answer(false);
        assert_eq!(s.on_process_exit(LONG, B), ExitDecision::End);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
    }
}
