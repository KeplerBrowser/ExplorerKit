//! One ordered Find session per committed desktop document.

use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::{Rc, Weak},
};

use futures_channel::oneshot;

use crate::{FindAction, FindError, FindOutcome, FindRequest};

/// One operation in the document's isolated execution context.
pub enum Operation {
    Clear,
    Prepare(String),
    Reveal(u32),
}

type Result = std::result::Result<FindOutcome, FindError>;
type Reply = oneshot::Sender<Result>;

struct Job {
    action: FindAction,
    reply: Reply,
}

#[derive(Default)]
struct State {
    generation: Rc<()>,
    pending: VecDeque<Job>,
    running: bool,
    position: Option<FindOutcome>,
    // A dismissal must survive a replacement, even if its receiver was dropped.
    must_clear: bool,
}

struct Document {
    dispatch: Box<dyn Fn(Operation, Completion)>,
    state: RefCell<State>,
}

/// Owned by the native view. Drop on document replacement or view destruction.
pub struct Session(Rc<Document>);

impl Session {
    pub fn new(dispatch: impl Fn(Operation, Completion) + 'static) -> Self {
        Self(Rc::new(Document {
            dispatch: Box::new(dispatch),
            state: RefCell::default(),
        }))
    }

    pub fn submit(&self, action: FindAction) -> FindRequest {
        let (reply, result) = oneshot::channel();
        let generation = {
            let mut state = self.0.state.borrow_mut();
            if matches!(action, FindAction::Search(_) | FindAction::Clear) {
                state.must_clear |= matches!(action, FindAction::Clear);
                state.generation = Rc::default();
                state.pending.clear();
                state.position = None;
            }
            state.pending.push_back(Job { action, reply });
            Rc::downgrade(&state.generation)
        };
        self.0.drive();
        Box::pin(async move {
            let outcome = result.await.map_err(|_| FindError::Invalidated)?;
            generation.upgrade().ok_or(FindError::Invalidated)?;
            outcome
        })
    }
}

#[derive(Clone, Copy)]
enum Phase {
    // None resumes the queued search after a mandatory cleanup.
    Clearing(Option<Result>),
    Preparing,
    Revealing { current: u32, total: u32 },
}

/// Return the isolated operation's numeric result once. A released callback
/// invalidates its request, including when the engine loses its process.
pub struct Completion {
    document: Weak<Document>,
    generation: Weak<()>,
    phase: Phase,
}

impl Completion {
    /// Check again after asynchronous context discovery, before sending any script.
    pub fn is_current(&self) -> bool {
        self.generation.strong_count() > 0
    }

    pub fn finish(mut self, value: std::result::Result<u32, FindError>) {
        self.resolve(value);
    }

    fn resolve(&mut self, value: std::result::Result<u32, FindError>) {
        let Some(document) = std::mem::take(&mut self.document).upgrade() else {
            return;
        };
        let mut state = document.state.borrow_mut();
        state.running = false;
        // Only one operation can be in flight. Even a superseded Clear can
        // discharge the cleanup obligation, but cannot deliver a newer result.
        if matches!(self.phase, Phase::Clearing(_)) {
            state.must_clear = value != Ok(0);
        }
        if self.is_current() {
            match (self.phase, value) {
                (Phase::Clearing(outcome), Ok(0)) => {
                    if let Some(result) = outcome {
                        state.complete(result);
                    }
                }
                (Phase::Clearing(_), reply) => {
                    state.complete(Err(reply.err().unwrap_or(FindError::Failed)));
                }
                (Phase::Preparing, Ok(0)) => {
                    drop(state);
                    document.clear_then(Ok(FindOutcome::NoMatches));
                    return;
                }
                (Phase::Preparing, Ok(total)) => {
                    drop(state);
                    document.send(Operation::Reveal(1), Phase::Revealing { current: 1, total });
                    return;
                }
                (Phase::Revealing { current, total }, Ok(actual)) if actual == current => {
                    state.complete(Ok(FindOutcome::Matches { current, total }));
                }
                (_, reply) => {
                    drop(state);
                    document.clear_then(Err(reply.err().unwrap_or(FindError::Failed)));
                    return;
                }
            }
        }
        drop(state);
        document.drive();
    }
}

impl Drop for Completion {
    fn drop(&mut self) {
        self.resolve(Err(FindError::Invalidated));
    }
}

impl State {
    fn complete(&mut self, result: Result) {
        self.position = match result {
            Ok(FindOutcome::Cleared) | Err(_) => None,
            Ok(position) => Some(position),
        };
        let _ = self.pending.pop_front().unwrap().reply.send(result);
    }
}

impl Document {
    // Retire the previous presentation before completing an empty or failed
    // replacement. A failed Clear is reported directly, never retried in a loop.
    fn clear_then(self: &Rc<Self>, result: Result) {
        self.send(Operation::Clear, Phase::Clearing(Some(result)));
    }

    fn drive(self: &Rc<Self>) {
        let mut state = self.state.borrow_mut();
        while !state.running && !state.pending.is_empty() {
            let next = match &state.pending[0].action {
                FindAction::Clear => {
                    drop(state);
                    self.clear_then(Ok(FindOutcome::Cleared));
                    return;
                }
                FindAction::Search(_) if state.must_clear => {
                    (Operation::Clear, Phase::Clearing(None))
                }
                FindAction::Search(_) => {
                    let FindAction::Search(query) = &mut state.pending[0].action else {
                        unreachable!()
                    };
                    (Operation::Prepare(std::mem::take(query)), Phase::Preparing)
                }
                step => match state.position {
                    Some(FindOutcome::Matches { current, total }) => {
                        let current = match step {
                            FindAction::Next => current % total + 1,
                            _ if current == 1 => total,
                            _ => current - 1,
                        };
                        (
                            Operation::Reveal(current),
                            Phase::Revealing { current, total },
                        )
                    }
                    Some(FindOutcome::NoMatches) => {
                        state.complete(Ok(FindOutcome::NoMatches));
                        continue;
                    }
                    _ => {
                        state.complete(Err(FindError::NoSession));
                        continue;
                    }
                },
            };
            drop(state);
            self.send(next.0, next.1);
            return;
        }
    }

    fn send(self: &Rc<Self>, operation: Operation, phase: Phase) {
        let mut state = self.state.borrow_mut();
        state.running = true;
        let completion = Completion {
            document: Rc::downgrade(self),
            generation: Rc::downgrade(&state.generation),
            phase,
        };
        drop(state);
        (self.dispatch)(operation, completion);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FindAction::*, FindOutcome::*};
    use std::task::{Context, Poll, Waker};

    #[derive(Default)]
    struct Engine(Rc<RefCell<VecDeque<(Operation, Completion)>>>);

    impl Engine {
        fn document(&self) -> Session {
            let calls = self.0.clone();
            Session::new(move |op, done| calls.borrow_mut().push_back((op, done)))
        }

        fn take(&self) -> (Operation, Completion) {
            assert_eq!(self.0.borrow().len(), 1);
            self.0.borrow_mut().pop_front().unwrap()
        }

        fn prepared(&self, query: &str, total: u32) {
            let (op, done) = self.take();
            assert!(matches!(op,Operation::Prepare(q) if q == query));
            done.finish(Ok(total));
        }

        fn revealed(&self, index: u32) {
            let (op, done) = self.take();
            assert!(matches!(op,Operation::Reveal(i) if i == index));
            done.finish(Ok(index));
        }

        fn cleared(&self) {
            let (op, done) = self.take();
            assert!(matches!(op, Operation::Clear));
            done.finish(Ok(0));
        }
    }

    fn poll(request: &mut FindRequest) -> Poll<Result> {
        request
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
    }
    fn ready(mut request: FindRequest) -> Result {
        let Poll::Ready(value) = poll(&mut request) else {
            panic!("still pending")
        };
        value
    }

    #[test]
    fn dropped_receivers_preserve_order_and_wrap() {
        let engine = Engine::default();
        let view = engine.document();
        drop(view.submit(Search("one".into())));
        drop(view.submit(Next));
        let third = view.submit(Next);
        engine.prepared("one", 3);
        for i in 1..=3 {
            engine.revealed(i);
        }
        assert_eq!(
            ready(third),
            Ok(Matches {
                current: 3,
                total: 3
            })
        );
        let first = view.submit(Next);
        engine.revealed(1);
        assert_eq!(
            ready(first),
            Ok(Matches {
                current: 1,
                total: 3
            })
        );
        drop(view.submit(Search("one".into())));
        let last = view.submit(Previous);
        engine.prepared("one", 3);
        engine.revealed(1);
        engine.revealed(3);
        assert_eq!(
            ready(last),
            Ok(Matches {
                current: 3,
                total: 3
            })
        );
    }

    #[test]
    fn replacement_skips_unsent_reveals_and_zero_matches_remain_a_session() {
        let engine = Engine::default();
        let view = engine.document();
        let old = view.submit(Search("a".into()));
        let step = view.submit(Next);
        let mid = view.submit(Search("ab".into()));
        let latest = view.submit(Search("abc".into()));
        for request in [old, step, mid] {
            assert_eq!(ready(request), Err(FindError::Invalidated));
        }
        let next = view.submit(Next);
        let prev = view.submit(Previous);
        engine.prepared("a", 1);
        engine.prepared("abc", 0);
        engine.cleared();
        for request in [latest, next, prev] {
            assert_eq!(ready(request), Ok(NoMatches));
        }
        assert!(engine.0.borrow().is_empty());
    }

    #[test]
    fn clear_discarded_during_reveal_orders_cleanup_before_replacement() {
        let engine = Engine::default();
        let view = engine.document();
        let old = view.submit(Search("first".into()));
        engine.prepared("first", 3);
        drop(view.submit(Clear));
        let mut new = view.submit(Search("second".into()));
        assert_eq!(ready(old), Err(FindError::Invalidated));
        engine.revealed(1);
        assert!(poll(&mut new).is_pending());
        engine.cleared();
        engine.prepared("second", 1);
        engine.revealed(1);
        assert_eq!(
            ready(new),
            Ok(Matches {
                current: 1,
                total: 1
            })
        );
        let mut clear = view.submit(Clear);
        assert!(poll(&mut clear).is_pending());
        engine.cleared();
        assert_eq!(ready(clear), Ok(Cleared));
        assert_eq!(ready(view.submit(Next)), Err(FindError::NoSession));
        drop(view.submit(Clear));
        engine.cleared();
    }

    #[test]
    fn refinements_hold_the_last_presentation_until_the_new_result_is_authorized() {
        let engine = Engine::default();
        let view = engine.document();
        let first = view.submit(Search("orch".into()));
        engine.prepared("orch", 3);
        engine.revealed(1);
        assert_eq!(
            ready(first),
            Ok(Matches {
                current: 1,
                total: 3
            })
        );

        // No visible clear between edits, even if a superseded query matched nothing.
        let stale = view.submit(Search("orchx".into()));
        let mut latest = view.submit(Search("orchi".into()));
        engine.prepared("orchx", 0);
        assert_eq!(ready(stale), Err(FindError::Invalidated));
        engine.prepared("orchi", 2);
        assert!(poll(&mut latest).is_pending());
        engine.revealed(1);
        assert_eq!(
            ready(latest),
            Ok(Matches {
                current: 1,
                total: 2
            })
        );

        let mut absent = view.submit(Search("orchx".into()));
        let step = view.submit(Previous);
        engine.prepared("orchx", 0);
        assert!(poll(&mut absent).is_pending());
        engine.cleared();
        assert_eq!(ready(absent), Ok(NoMatches));
        assert_eq!(ready(step), Ok(NoMatches));
    }

    #[test]
    fn failed_replacement_retires_marks_and_failed_cleanup_blocks_the_next_search() {
        let engine = Engine::default();
        let view = engine.document();
        drop(view.submit(Search("first".into())));
        engine.prepared("first", 3);
        engine.revealed(1);
        let mut failed = view.submit(Search("second".into()));
        engine.take().1.finish(Err(FindError::Failed));
        assert!(poll(&mut failed).is_pending());
        engine.cleared();
        assert_eq!(ready(failed), Err(FindError::Failed));
        assert_eq!(ready(view.submit(Next)), Err(FindError::NoSession));

        let empty = view.submit(Search("missing".into()));
        engine.prepared("missing", 0);
        engine.take().1.finish(Err(FindError::Failed));
        assert_eq!(ready(empty), Err(FindError::Failed));
        let restart = view.submit(Search("third".into()));
        engine.cleared();
        engine.prepared("third", 1);
        engine.revealed(1);
        assert_eq!(
            ready(restart),
            Ok(Matches {
                current: 1,
                total: 1
            })
        );
    }

    #[test]
    fn document_teardown_and_replacement_invalidate_even_unpolled_results() {
        let engine = Engine::default();
        let view = engine.document();
        let late = view.submit(Search("first".into()));
        engine.prepared("first", 1);
        engine.revealed(1);
        let pending = view.submit(Next);
        let (op, done) = engine.take();
        assert!(matches!(op, Operation::Reveal(1)));
        drop(view);
        let other = engine.document();
        let fresh = other.submit(Search("first".into()));
        done.finish(Ok(1));
        for req in [late, pending] {
            assert_eq!(ready(req), Err(FindError::Invalidated));
        }
        engine.prepared("first", 0);
        engine.cleared();
        drop(other.submit(Clear));
        assert_eq!(ready(fresh), Err(FindError::Invalidated));
        engine.cleared();
    }

    #[test]
    fn lost_completion_is_not_no_matches() {
        let engine = Engine::default();
        let view = engine.document();
        let request = view.submit(Search("word".into()));
        drop(engine.take());
        engine.cleared();
        assert_eq!(ready(request), Err(FindError::Invalidated));
    }
}
