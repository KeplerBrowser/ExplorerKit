//! Desktop Find actions and their per-request results.

use std::{fmt, future::Future, pin::Pin};

use thiserror::Error;

/// An action on the current document's private Find session.
#[derive(Clone, PartialEq, Eq)]
pub enum FindAction {
    /// Replace the query and start at its first match. An empty string clears Find.
    Search(String),
    /// Advance one match, wrapping to the first.
    Next,
    /// Go back one match, wrapping to the last.
    Previous,
    /// End the session and remove its highlights. Safe to repeat.
    Clear,
}

impl fmt::Debug for FindAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Search(_) => "Search(<redacted>)",
            Self::Next => "Next",
            Self::Previous => "Previous",
            Self::Clear => "Clear",
        })
    }
}

/// The result of a Find action, without the query or matched text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindOutcome {
    /// The document has matches and one is active.
    Matches {
        /// One-based position of the active match in document order.
        current: u32,
        /// Number of matches in the document.
        total: u32,
    },
    /// The current query has no matches. Stepping still yields this outcome.
    NoMatches,
    /// The session has ended and its highlights are gone.
    Cleared,
}

/// Why a submitted Find action could not return an outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum FindError {
    /// The engine or document format does not support private Find.
    #[error("Find is unsupported for this view or document")]
    Unsupported,
    /// The view has no committed document.
    #[error("Find requires a committed document")]
    NotReady,
    /// A step was requested before a search or after clearing it.
    #[error("Find has no active query")]
    NoSession,
    /// The query or document changed, the view closed, or the completion was lost.
    #[error("Find request was invalidated")]
    Invalidated,
    /// The engine failed to execute the action.
    #[error("Find execution failed")]
    Failed,
}

/// An owned result for one action already submitted by [`crate::Runtime::find`].
/// Dropping it discards the result. Use [`FindAction::Clear`] to dismiss Find.
pub type FindRequest = Pin<Box<dyn Future<Output = Result<FindOutcome, FindError>>>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_diagnostics_keep_queries_private() {
        let action = FindAction::Search("private phrase".into());
        assert!(!format!("{action:?}").contains("private phrase"));
        assert!(!format!("{action:#?}").contains("private phrase"));
    }
}
