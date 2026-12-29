//! Semantic state transitions. Terminal states are immutable; the caller
//! must serialize real state changes and record reliable evidence.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionState {
    Accepted,
    Running,
    Exited,
    Cancelled,
    TimedOut,
    SpawnFailed,
    Indeterminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionError {
    pub from: ExecutionState,
    pub to: ExecutionState,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid execution state transition: {:?} -> {:?}",
            self.from, self.to
        )
    }
}

impl std::error::Error for TransitionError {}

impl ExecutionState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Accepted | Self::Running)
    }

    pub fn transition(self, next: Self) -> Result<Self, TransitionError> {
        let permitted = match self {
            Self::Accepted => matches!(
                next,
                Self::Running
                    | Self::Cancelled
                    | Self::TimedOut
                    | Self::SpawnFailed
                    | Self::Indeterminate
            ),
            Self::Running => matches!(
                next,
                Self::Exited | Self::Cancelled | Self::TimedOut | Self::Indeterminate
            ),
            _ => false,
        };
        if permitted {
            Ok(next)
        } else {
            Err(TransitionError {
                from: self,
                to: next,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ExecutionState::*;
    use super::*;

    const STATES: [ExecutionState; 7] = [
        Accepted,
        Running,
        Exited,
        Cancelled,
        TimedOut,
        SpawnFailed,
        Indeterminate,
    ];

    #[test]
    fn exhaustive_transition_matrix() {
        let allowed = [
            (Accepted, Running),
            (Accepted, Cancelled),
            (Accepted, TimedOut),
            (Accepted, SpawnFailed),
            (Accepted, Indeterminate),
            (Running, Exited),
            (Running, Cancelled),
            (Running, TimedOut),
            (Running, Indeterminate),
        ];
        for from in STATES {
            for to in STATES {
                let expected = if allowed.contains(&(from, to)) {
                    Ok(to)
                } else {
                    Err(TransitionError { from, to })
                };
                assert_eq!(from.transition(to), expected, "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn terminal_states_are_immutable() {
        for from in STATES.into_iter().filter(|state| state.is_terminal()) {
            for to in STATES {
                assert!(from.transition(to).is_err());
            }
        }
    }

    #[test]
    fn only_accepted_and_running_are_nonterminal() {
        assert!(!Accepted.is_terminal());
        assert!(!Running.is_terminal());
        assert_eq!(STATES.into_iter().filter(|s| s.is_terminal()).count(), 5);
    }
}
