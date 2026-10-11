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
//! - **断った内容では二度尋ねない。** 断った内容は `declined` に覚え、同じ内容の再保存では
//!   尋ねない。内容が変われば尋ねる。
//! - **書き戻しに失敗した内容は、自動では尋ね直さず、利用者が保存し直したら尋ね直す。**
//!   失敗した内容は `failed` に覚え、完了直後の追い直しや終了時の確認では尋ねない（失敗の
//!   原因——権限・切断——が残ったまま確認が出続けるのを避ける）。ただし利用者が明示的に
//!   保存したら、内容が同じでも尋ねる。断った内容と扱いを分けるのは、失敗は利用者の意思
//!   ではないから——同じ内容で二度と尋ねないと、一時的な切断のあと書き戻す手段が
//!   「内容を変える」しか無くなる。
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
//!   判断に使う「最後の内容」は、締める直前に呼び出し側が実ファイルを読み直して
//!   [`RemoteEditSession::observe`] で渡す——保存の通知はまとめ待ちの分だけ遅れるので、
//!   通知で観測した内容だけで決めると、保存の直後に窓を閉じたときに編集を消す。
//! - **書き戻すのは、確認した内容そのものだけ。** 確認に答えるまでの間にも保存は起きうる
//!   ので、呼び出し側は転送元の写しを作り、その内容が確認した内容（`Upload` が運ぶハッシュ）と
//!   一致するときだけ送る。一致しなければ送らずに [`RemoteEditSession::on_upload_aborted`] を
//!   呼ぶ——写しを 2 回読んで一致しても、それが保存途中の内容（切り詰めた直後の空など）で
//!   ないとは言えないので、**確認した内容との照合**でしか「完成した保存」を保証できない
//!   （PR#2568 レビュー P2）。取りやめた後は、監視が既に新しい保存を観測していればその内容で
//!   尋ね直し、まだなら保存の通知を待つ。

use std::time::Duration;

/// ファイル内容の SHA-256。
pub type ContentHash = [u8; 32];

/// 起動からこの時間内に、内容を変えずに終わったプロセスは「引き渡し」とみなす。
///
/// **実測で詰めた値ではなく目安**（#1458 の時点）。引き渡しは起動したプロセスが既存の窓を
/// 見つけてパスを渡すだけなので通常は 1 秒に満たないが、冷えた起動（初回のディスク読み・
/// 更新確認）で延びる分の余裕を取った。誤判定の向きは非対称で、**短すぎる側が危ない**——
/// 引き渡しを「終了」と取り違えるとセッションを締めて一時コピーを消し、エディターに開いた
/// ままのファイルへの以後の保存は書き戻されない。長すぎる側は、無変更ですぐ閉じた普通の
/// エディターのセッションが窓を閉じるまで残る（監視が 1 本残るだけ）。だから長めに取る。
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
    /// 断った内容（同じ内容では二度と尋ねない）。
    declined: Option<ContentHash>,
    /// 書き戻しに失敗した内容（自動では尋ね直さない。利用者が保存し直せば尋ねる）。
    failed: Option<ContentHash>,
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
            failed: None,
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
        if h == self.synced || Some(h) == self.declined || Some(h) == self.failed {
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
        // 明示的な保存は、失敗した内容の書き戻しをやり直す意思表示として扱う。
        self.failed = None;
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
                self.failed = Some(h);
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

    /// 書き戻しを始める前に取りやめた（転送元の写しが、確認した内容と一致しなかった——確認の
    /// 後に保存が始まっていた）。失敗とは扱わない（同じ内容でも次の保存で尋ねる）。
    ///
    /// 監視が確認の後に**別の内容の保存を観測していれば**（`latest` が確認した内容と違う）、
    /// それはまとめ待ちを経た完成した保存なので、その内容で尋ね直す。観測していなければ、
    /// 写しが読んだのは保存の途中なので尋ねず、その保存が終わって届く通知を待つ——ここで
    /// ファイルを読んで尋ねると、保存途中の内容で尋ねることになる。
    pub fn on_upload_aborted(&mut self) -> UploadFollowUp {
        let Some(asked) = self.uploading.take() else {
            return UploadFollowUp::Idle;
        };
        if self.latest != asked
            && let Some(h) = self.start_ask_if_needed()
        {
            return UploadFollowUp::Ask(h);
        }
        if self.ending && !self.busy() {
            UploadFollowUp::End
        } else {
            UploadFollowUp::Idle
        }
    }

    /// 尋ねずに最新の内容だけを記録する。締める直前に実ファイルを読み直した結果を渡し、
    /// [`end_outcome`](Self::end_outcome) が最後の保存を見落とさないようにする。
    pub fn observe(&mut self, hash: ContentHash) {
        self.latest = hash;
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

    /// 書き戻しに失敗した内容は、完了直後にも終了時にも自動では尋ね直さない（尋ねたら
    /// 落ちる）が、利用者が同じ内容で保存し直したら尋ねる（尋ねなければ落ちる——一時的な
    /// 切断のあと、書き戻す手段が「内容を変える」しか無くなる）。
    #[test]
    fn failed_upload_is_reasked_only_on_an_explicit_save() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_done(false), UploadFollowUp::Idle);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_done(false), UploadFollowUp::Idle);
        assert_eq!(
            s.on_process_exit(LONG, B),
            ExitDecision::End,
            "終了時に失敗した内容を自動で尋ね直さない"
        );
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
    }

    /// 確認の後に別の内容の保存が**完成して観測されていれば**、取りやめた時点でその内容で
    /// 尋ね直す（待つと、その保存の通知は確認中に処理済みなので二度と来ず、書き戻されない）。
    #[test]
    fn aborted_upload_reasks_a_newer_observed_save() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_saved(C), SaveDecision::Ignore, "確認中は後回し");
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_aborted(), UploadFollowUp::Ask(C));
    }

    /// 写しが確認した内容と一致せず、監視も新しい保存を観測していなければ（＝保存の途中を
    /// 読んだ）、失敗扱いにせず（同じ内容でも次の保存で尋ねる）、その場では尋ね直さない
    /// （保存途中の内容で尋ねたら落ちる）。
    #[test]
    fn aborted_upload_waits_for_the_next_save() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_aborted(), UploadFollowUp::Idle);
        assert_eq!(s.on_saved(C), SaveDecision::Ask(C));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(C));
        assert_eq!(s.on_upload_aborted(), UploadFollowUp::Idle);
        assert_eq!(s.on_saved(C), SaveDecision::Ask(C), "失敗扱いにしない");
    }

    /// 通知の届いていない保存も、締める直前の読み直し（`observe`）で拾って一時コピーを残す。
    #[test]
    fn observed_unsynced_content_keeps_temp() {
        let mut s = RemoteEditSession::new(A);
        s.observe(B);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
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
