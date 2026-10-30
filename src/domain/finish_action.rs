//! The action on job completion (#1460).
//!
//! A power operation that is reserved in the progress dialog and executed only once, when **all
//! file operation jobs in the process have finished**. The reservation is one-shot and is not left
//! in config (it is chosen again for each overnight transfer).

/// The power operation performed when all jobs complete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FinishAction {
    /// Do nothing (the default).
    #[default]
    None,
    /// Sleep (S3 / Modern Standby).
    Sleep,
    /// Hibernate (S4).
    Hibernate,
    /// Shut down (power off).
    Shutdown,
}

impl FinishAction {
    /// The order of the choices (the item order of the combo in the progress dialog).
    pub const ALL: [FinishAction; 4] = [
        FinishAction::None,
        FinishAction::Sleep,
        FinishAction::Hibernate,
        FinishAction::Shutdown,
    ];

    /// The position in [`Self::ALL`].
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|a| *a == self)
            .expect("ALL covers every variant")
    }

    /// Looks up from a position in [`Self::ALL`]. `None` when out of range.
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// Whether it is reserved (anything other than `None`).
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
