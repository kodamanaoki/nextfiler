//! ジョブ完了時アクション（#1460）。
//!
//! 進捗ダイアログで予約し、**プロセス内の全ファイル操作ジョブが終わった**ときに 1 回だけ
//! 実行する電源操作。予約は 1 回きりで config には残さない（夜間の転送のたびに選び直す）。

/// 全ジョブ完了時に行う電源操作。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FinishAction {
    /// 何もしない（既定）。
    #[default]
    None,
    /// スリープ（S3 / モダンスタンバイ）。
    Sleep,
    /// 休止状態（S4）。
    Hibernate,
    /// シャットダウン（電源断）。
    Shutdown,
}

impl FinishAction {
    /// 選択肢の並び（進捗ダイアログのコンボの項目順）。
    pub const ALL: [FinishAction; 4] = [
        FinishAction::None,
        FinishAction::Sleep,
        FinishAction::Hibernate,
        FinishAction::Shutdown,
    ];

    /// [`Self::ALL`] での位置。
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|a| *a == self)
            .expect("ALL covers every variant")
    }

    /// [`Self::ALL`] の位置から引く。範囲外は `None`。
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// 予約されているか（`None` 以外）。
    pub fn is_reserved(self) -> bool {
        self != FinishAction::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_round_trips_for_every_variant() {
        for action in FinishAction::ALL {
            assert_eq!(FinishAction::from_index(action.index()), Some(action));
        }
        assert_eq!(FinishAction::from_index(FinishAction::ALL.len()), None);
    }

    #[test]
    fn only_none_is_unreserved() {
        assert!(!FinishAction::None.is_reserved());
        assert!(FinishAction::Sleep.is_reserved());
        assert!(FinishAction::Hibernate.is_reserved());
        assert!(FinishAction::Shutdown.is_reserved());
    }
}
