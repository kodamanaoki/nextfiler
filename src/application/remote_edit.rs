//! Judgment of a remote file's edit session (#1458).
//!
//! A remote file is fetched into a temporary folder, edited in an external editor, and on every
//! save the user is asked whether to upload it over the original — this module decides only "what
//! to do next" in that flow. **It does no I/O, no Win32, and no time acquisition** (the elapsed
//! time comes in as an argument). Hash computation, watching, dialogs, and uploads are the caller's
//! job (UI layer / infrastructure layer); this is a pure state machine that receives each
//! notification and returns a decision, so it can be tested without a window or a thread.
//!
//! # Rules and their reasons
//!
//! - **A save without changes is not asked about.** An editor saves (changes the modification time)
//!   even when the content is the same. If it asked on every save of content that matches the
//!   remote (`synced`), a confirmation would appear just because the user saved. The baseline is
//!   the content at fetch time, and after a successful upload, that content.
//! - **Declined content is not asked about twice.** Declined content is remembered in `declined`,
//!   and a re-save of the same content does not ask. If the content changes, it asks.
//! - **Content whose write-back failed is not re-asked automatically, but is re-asked when the user
//!   saves again.** Failed content is remembered in `failed`, and it is not asked about in the
//!   follow-up right after completion or in the confirmation at exit (to avoid a confirmation that
//!   keeps appearing while the cause of the failure — permissions, a disconnection — remains). But
//!   when the user explicitly saves, it asks even if the content is the same. Failed content is
//!   treated differently from declined content because a failure is not the user's intention — if
//!   it never asked again for the same content, then after a temporary disconnection the only means
//!   of writing back would be "change the content".
//! - **A save during confirmation or upload is deferred.** The save is only recorded in `latest`,
//!   `Ignore` is returned, and when the confirmation is answered / the upload completes, `latest`
//!   is looked at and asked about again. The dialog is not shown twice, and yet the last save is
//!   not missed.
//! - **The hash of the exit notification picks up the last save.** The save notification (watcher
//!   thread) and the exit notification (wait thread) are posted from different threads, so their
//!   arrival order can be reversed. The content hash at exit is attached and processed by the same
//!   rules as a save, so even if the save notification arrives after the exit notification, the
//!   last save is not lost.
//! - **A handover is told apart by "short time" and "no change".** A single-instance editor hands
//!   over from the launched process to the existing window and ends immediately, so if the process
//!   exit is regarded as the end of editing, the session closes and later saves are not picked up.
//!   But "ended in a short time" alone would also mistake a script-type editor that appends to the
//!   file and exits immediately for a handover. So it also requires that the content is unchanged
//!   (the same as `synced`). For a handover, it does not end and keeps watching.
//! - **An edit that exists only in the temporary copy is not deleted.** If unreflected content
//!   remains at exit, the temporary file is kept (`KeepTemp`). It may be deleted only when it
//!   matches the remote. The "last content" used for the decision is passed by the caller, which
//!   re-reads the actual file just before closing, via [`RemoteEditSession::observe`] — a save
//!   notification is delayed by the coalescing wait, so deciding only from the content observed
//!   through notifications would delete the edit when the window is closed right after a save.
//! - **Only the very content that was confirmed is written back.** A save can happen while waiting
//!   for the answer to the confirmation, so the caller makes a copy of the transfer source and
//!   sends only when its content matches the confirmed content (the hash carried by `Upload`). If
//!   they do not match, it does not send and calls [`RemoteEditSession::on_upload_aborted`] — even
//!   if reading the copy twice gives matching results, that does not rule out a save in progress
//!   (e.g. empty right after truncation), so a "completed save" can be guaranteed only by
//!   **checking against the confirmed content** (PR#2568 review P2). After an abort, if the watcher
//!   has already observed a newer save, it asks again with that content; if not yet, it waits for
//!   the save notification.

use std::time::Duration;

/// SHA-256 of the file content.
pub type ContentHash = [u8; 32];

/// A process that ends within this time of launch without changing the content is regarded as a
/// "handover".
///
/// **A rule-of-thumb value, not one settled by measurement** (as of #1458). A handover is the
/// launched process finding the existing window and passing the path, so it normally takes under 1
/// second, but a margin was taken for the extra time of a cold start (first disk read, update
/// check). The direction of misjudgment is asymmetric, and **the too-short side is dangerous** —
/// mistaking a handover for an "end" closes the session and deletes the temporary copy, and later
/// saves to the file still open in the editor are not written back. The too-long side leaves the
/// session of an ordinary editor that closed immediately without changes until the window is closed
/// (only one watcher remains). So the value is taken on the long side.
pub const HANDOFF_WINDOW: Duration = Duration::from_secs(5);

/// Judgment for a save notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveDecision {
    /// Do nothing (no change / declined content / during confirmation or upload).
    Ignore,
    /// Ask whether to upload this content.
    Ask(ContentHash),
}

/// Judgment for the answer of the confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerDecision {
    /// Upload this content.
    Upload(ContentHash),
    /// The content changed further during the confirmation, so ask again about that content.
    Ask(ContentHash),
    /// Do nothing.
    Idle,
    /// End the session.
    End,
}

/// Judgment for upload completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadFollowUp {
    Idle,
    /// The content changed further during the upload, so ask.
    Ask(ContentHash),
    End,
}

/// Judgment for the end of the editor process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDecision {
    /// Regard it as a handover and keep watching without closing the session.
    KeepWatching,
    /// The content at exit is unreflected, so ask (end after the answer).
    Ask(ContentHash),
    /// Wait for the confirmation / upload to finish (the judgment at completion returns `End`).
    Wait,
    /// End the session.
    End,
}

/// What to do with the temporary file when the session ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndOutcome {
    DeleteTemp,
    /// The user's edit exists only in the temporary copy, so keep it.
    KeepTemp,
}

/// The edit session of one remote file.
#[derive(Debug)]
pub struct RemoteEditSession {
    /// The content that last matched the remote.
    synced: ContentHash,
    /// The content observed last.
    latest: ContentHash,
    /// Declined content (never asked again for the same content).
    declined: Option<ContentHash>,
    /// Content whose write-back failed (not re-asked automatically; asked if the user saves again).
    failed: Option<ContentHash>,
    /// The content for which the confirmation dialog is shown.
    asking: Option<ContentHash>,
    /// The content being uploaded.
    uploading: Option<ContentHash>,
    ending: bool,
}

impl RemoteEditSession {
    /// `baseline` is the hash of the content at fetch time (content that matches the remote).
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

    /// If neither confirming nor uploading, and `latest` is content worth asking about, start
    /// asking.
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

    /// A save was observed (`hash` is the content after the save).
    pub fn on_saved(&mut self, hash: ContentHash) -> SaveDecision {
        self.latest = hash;
        // An explicit save is treated as the user's intention to redo the write-back of failed
        // content.
        self.failed = None;
        match self.start_ask_if_needed() {
            Some(h) => SaveDecision::Ask(h),
            None => SaveDecision::Ignore,
        }
    }

    /// The confirmation dialog was answered.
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

    /// The upload finished (`ok` is success or failure).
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

    /// The editor process ended. `elapsed` is the time since launch, `hash` is the content at exit.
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

    /// Whether the temporary file may be deleted at exit.
    pub fn end_outcome(&self) -> EndOutcome {
        if self.latest == self.synced && !self.busy() {
            EndOutcome::DeleteTemp
        } else {
            EndOutcome::KeepTemp
        }
    }

    /// Aborted before starting the write-back (the copy of the transfer source did not match the
    /// confirmed content — a save had started after the confirmation). It is not treated as a
    /// failure (the same content is asked about at the next save).
    ///
    /// If the watcher **has observed a save of different content** after the confirmation (`latest`
    /// differs from the confirmed content), that is a completed save that went through the
    /// coalescing wait, so ask again with that content. If it has not, the copy read a save in
    /// progress, so do not ask and wait for the notification that arrives when that save ends —
    /// reading the file here and asking would ask with content in the middle of a save.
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

    /// Record only the latest content without asking. Pass the result of re-reading the actual file
    /// just before closing, so that [`end_outcome`](Self::end_outcome) does not overlook the last
    /// save.
    pub fn observe(&mut self, hash: ContentHash) {
        self.latest = hash;
    }

    /// Whether it is in the exit processing because the process ended.
    pub fn is_ending(&self) -> bool {
        self.ending
    }

    /// The content observed last. Used instead when the content at exit could not be read (deleted
    /// / locked).
    pub fn latest(&self) -> ContentHash {
        self.latest
    }

    /// Whether it is waiting for the answer of the confirmation dialog for `hash` (for checking the
    /// consistency of the delivery destination).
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

    /// Fails if Ask is produced by a save of the same content as the baseline.
    #[test]
    fn same_hash_as_synced_is_ignored() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(A), SaveDecision::Ignore);
    }

    /// Fails if Ask is produced twice by a re-save during confirmation.
    #[test]
    fn changed_save_asks_once_and_ignores_repeat_while_asking() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_saved(B), SaveDecision::Ignore);
        assert_eq!(s.on_saved(C), SaveDecision::Ignore);
        // After the answer, ask again about the latest content.
        assert_eq!(s.on_answer(false), AnswerDecision::Ask(C));
    }

    /// Fails if Ask is produced again by a re-save of declined content. Fails if different content
    /// does not produce Ask.
    #[test]
    fn declined_hash_is_not_asked_again() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(false), AnswerDecision::Idle);
        assert_eq!(s.on_saved(B), SaveDecision::Ignore);
        assert_eq!(s.on_saved(C), SaveDecision::Ask(C));
    }

    /// Fails if a save during upload is not Ignore, or if new content is not asked about after
    /// completion.
    #[test]
    fn save_during_upload_is_deferred_then_reasked() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_saved(C), SaveDecision::Ignore);
        assert_eq!(s.on_upload_done(true), UploadFollowUp::Ask(C));
    }

    /// Content whose write-back failed is not re-asked automatically either right after completion
    /// or at exit (fails if asked), but is asked when the user saves again with the same content
    /// (fails if not asked — after a temporary disconnection, the only means of writing back would
    /// be "change the content").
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
            "content that failed is not re-asked automatically at exit"
        );
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
    }

    /// If a save of different content was **completed and observed** after the confirmation, then
    /// at the moment of abort ask again with that content (if it waited, the notification of that
    /// save was already processed during the confirmation and would never come again, so it would
    /// not be written back).
    #[test]
    fn aborted_upload_reasks_a_newer_observed_save() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(
            s.on_saved(C),
            SaveDecision::Ignore,
            "deferred during confirmation"
        );
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_aborted(), UploadFollowUp::Ask(C));
    }

    /// If the copy does not match the confirmed content and the watcher has not observed a new save
    /// either (= it read a save in progress), it is not treated as a failure (the same content is
    /// asked about at the next save), and it does not ask again on the spot (fails if it asks with
    /// content in the middle of a save).
    #[test]
    fn aborted_upload_waits_for_the_next_save() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_aborted(), UploadFollowUp::Idle);
        assert_eq!(s.on_saved(C), SaveDecision::Ask(C));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(C));
        assert_eq!(s.on_upload_aborted(), UploadFollowUp::Idle);
        assert_eq!(
            s.on_saved(C),
            SaveDecision::Ask(C),
            "not treated as a failure"
        );
    }

    /// A save whose notification has not arrived is also picked up by the re-read just before
    /// closing (`observe`), and the temporary copy is kept.
    #[test]
    fn observed_unsynced_content_keeps_temp() {
        let mut s = RemoteEditSession::new(A);
        s.observe(B);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
    }

    /// Fails if a short, unchanged exit (a handover) results in End / ending. Later saves can still
    /// be picked up.
    #[test]
    fn early_unchanged_exit_keeps_watching() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_process_exit(SHORT, A), ExitDecision::KeepWatching);
        assert!(!s.is_ending());
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
    }

    /// Fails if append-and-exit immediately (short elapsed time and changed content) is treated as
    /// a handover.
    #[test]
    fn early_changed_exit_is_a_real_exit() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_process_exit(SHORT, B), ExitDecision::Ask(B));
        assert!(s.is_ending());
        assert_eq!(s.on_answer(false), AnswerDecision::End);
    }

    /// Asks about the last save with the hash at exit, and fails if it does not end after the
    /// answer (upload).
    #[test]
    fn late_exit_with_final_save_asks_then_ends() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_process_exit(LONG, B), ExitDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_upload_done(true), UploadFollowUp::End);
        assert_eq!(s.end_outcome(), EndOutcome::DeleteTemp);
    }

    /// Fails if an exit during an upload goes to End immediately (it waits for completion, and ends
    /// at completion).
    #[test]
    fn exit_during_upload_waits_then_ends() {
        let mut s = RemoteEditSession::new(A);
        assert_eq!(s.on_saved(B), SaveDecision::Ask(B));
        assert_eq!(s.on_answer(true), AnswerDecision::Upload(B));
        assert_eq!(s.on_process_exit(LONG, B), ExitDecision::Wait);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
        assert_eq!(s.on_upload_done(true), UploadFollowUp::End);
    }

    /// Fails if DeleteTemp is returned although there is an unreflected edit.
    #[test]
    fn end_with_unsynced_keeps_temp() {
        let mut s = RemoteEditSession::new(A);
        s.on_saved(B);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
    }

    /// Fails if DeleteTemp is not returned although it is synced.
    #[test]
    fn end_after_sync_deletes_temp() {
        let mut s = RemoteEditSession::new(A);
        s.on_saved(B);
        s.on_answer(true);
        s.on_upload_done(true);
        assert_eq!(s.on_process_exit(LONG, B), ExitDecision::End);
        assert_eq!(s.end_outcome(), EndOutcome::DeleteTemp);
    }

    /// Fails if DeleteTemp is returned while a declined edit remains.
    #[test]
    fn declined_then_end_keeps_temp() {
        let mut s = RemoteEditSession::new(A);
        s.on_saved(B);
        s.on_answer(false);
        assert_eq!(s.on_process_exit(LONG, B), ExitDecision::End);
        assert_eq!(s.end_outcome(), EndOutcome::KeepTemp);
    }
}
