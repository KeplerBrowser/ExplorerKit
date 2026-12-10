//! Page dialogs (alert, confirm, prompt) on system views, asked of the app as
//! on Servo views. One Rust pending entry, Servo's, is shared by Runtime
//! answers and native automation. Native blocks are held separately and invoked
//! only after all registry borrows end.
use super::{HostError, HostEvent, SystemCallbackSink};
use block2::{DynBlock, RcBlock};
use explorerkit_embedder::{SimpleDialogKind, SimpleDialogRequest};
use objc2_foundation::NSString;

pub(in crate::webview) enum Completion {
    Alert(RcBlock<dyn Fn()>),
    Confirm(RcBlock<dyn Fn(objc2::runtime::Bool)>),
    Prompt(RcBlock<dyn Fn(*mut NSString)>),
}
impl Completion {
    pub(in crate::webview) fn alert(block: &DynBlock<dyn Fn()>) -> Self {
        Self::Alert(block.copy())
    }
    pub(in crate::webview) fn confirm(block: &DynBlock<dyn Fn(objc2::runtime::Bool)>) -> Self {
        Self::Confirm(block.copy())
    }
    pub(in crate::webview) fn prompt(block: &DynBlock<dyn Fn(*mut NSString)>) -> Self {
        Self::Prompt(block.copy())
    }
    fn finish(self, confirmed: bool, value: Option<&str>) {
        match self {
            Self::Alert(block) => block.call(()),
            Self::Confirm(block) => block.call((objc2::runtime::Bool::new(confirmed),)),
            Self::Prompt(block) => {
                let value = value.map(NSString::from_str);
                block.call((value
                    .as_ref()
                    .map(|s| objc2::rc::Retained::as_ptr(s).cast_mut())
                    .unwrap_or(std::ptr::null_mut()),));
            }
        }
    }
}
pub(in crate::webview) struct PendingDialog {
    id: String,
    completion: Option<Completion>,
}
impl PendingDialog {
    fn take(mut self) -> Completion {
        self.completion
            .take()
            .expect("a pending dialog keeps its completion")
    }
}
impl Drop for PendingDialog {
    fn drop(&mut self) {
        // Last resort only: WebKit raises if a completion is released uncalled.
        // Retirement paths finish dialogs explicitly, outside registry borrows.
        if let Some(completion) = self.completion.take() {
            completion.finish(false, None);
        }
    }
}
pub(in crate::webview) fn capture(
    sink: &SystemCallbackSink,
    kind: SimpleDialogKind,
    message: String,
    default_value: Option<String>,
    completion: Completion,
) {
    // WebKit serializes modal dialogs for a page. Terminal native defaults settle
    // any replaced/retired completion before publishing its successor.
    retire(sink);
    let mut completion = Some(completion);
    let mut replaced = None;
    sink.publish(|state| {
        // Normally empty after retire; never dropped under this borrow.
        if let Some(previous) = state.dialog.take() {
            state.prompts.hide_embedder_control(&previous.id);
            replaced = Some(previous.take());
        }
        state.next_dialog += 1;
        let id = format!(
            "webkit-dialog-{}-{}-{}",
            sink.target.0, sink.target.1, state.next_dialog
        );
        state.prompts.show_simple_dialog(SimpleDialogRequest {
            dialog_id: id.clone(),
            kind,
            message,
            default_value: default_value.clone(),
        });
        state.dialog = Some(PendingDialog {
            id,
            completion: completion.take(),
        });
        true
    });
    if let Some(previous) = replaced {
        previous.finish(false, None);
    }
    if let Some(completion) = completion {
        completion.finish(false, None);
    }
    flush(sink);
}
fn flush(sink: &SystemCallbackSink) {
    sink.publish(|state| {
        state.events.extend(state.prompts.drain_events());
        true
    });
}
// The automation session's dialog queries read the same pending entry.
#[cfg(any(test, all(target_os = "macos", feature = "macos-webkit-automation")))]
pub(in crate::webview) fn pending(sink: &SystemCallbackSink) -> Option<SimpleDialogRequest> {
    let registry = sink.callbacks.borrow();
    let state = registry.views.get(&sink.target)?;
    state
        .prompts
        .pending_simple_dialog(&state.dialog.as_ref()?.id)
        .cloned()
}
#[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
pub(in crate::webview) fn current_input(sink: &SystemCallbackSink) -> Option<String> {
    let registry = sink.callbacks.borrow();
    let state = registry.views.get(&sink.target)?;
    state
        .prompts
        .simple_dialog_value(&state.dialog.as_ref()?.id)
        .map(str::to_owned)
}
#[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
pub(in crate::webview) fn set_input(sink: &SystemCallbackSink, input: String) {
    let mut registry = sink.callbacks.borrow_mut();
    if let Some(state) = registry.views.get_mut(&sink.target) {
        if let Some(dialog) = &state.dialog {
            let _ = state.prompts.set_simple_dialog_value(&dialog.id, input);
        }
    }
}
/// Who answered a dialog. The app learns of its own answer from its call, so
/// only a WebDriver answer is reported back as `SimpleDialogDismissed`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::webview) enum Answerer {
    App,
    #[cfg_attr(
        not(all(target_os = "macos", feature = "macos-webkit-automation")),
        allow(dead_code)
    )]
    Driver,
}
pub(in crate::webview) fn resolve(
    sink: &SystemCallbackSink,
    id: &str,
    confirmed: bool,
    value: Option<&str>,
    answerer: Answerer,
) -> Result<(), HostError> {
    let (completion, value) = {
        let mut registry = sink.callbacks.borrow_mut();
        // Servo's error for an id this view is not waiting on.
        let stale = || HostError::new(format!("simple dialog {id} is no longer pending"));
        let state = registry.views.get_mut(&sink.target).ok_or_else(stale)?;
        if state.dialog.as_ref().is_none_or(|d| d.id != id) {
            return Err(stale());
        }
        // As on Servo views, a value given for an alert or confirm is ignored.
        let is_prompt = state
            .prompts
            .pending_simple_dialog(id)
            .is_some_and(|dialog| dialog.kind == SimpleDialogKind::Prompt);
        let value = state
            .prompts
            .answer_simple_dialog(id, confirmed, value.filter(|_| is_prompt))
            .map_err(HostError::new)?;
        let completion = state.dialog.take().unwrap().take();
        let mut events = state.prompts.drain_events();
        if answerer == Answerer::App {
            events.retain(|event| {
                !matches!(event, HostEvent::SimpleDialogDismissed { dialog_id } if dialog_id == id)
            });
        }
        state.events.extend(events);
        (completion, value)
    };
    completion.finish(confirmed, value.as_deref());
    sink.wake();
    Ok(())
}
/// Settles the pending dialog without the app's answer, with the answers
/// ExplorerKit's Servo path gives a gone view's dialog (Servo's dismiss): alert
/// acknowledged, confirm and prompt cancelled. Used at teardown, process
/// termination and before a newer dialog. A request the app has not drained
/// yet is withdrawn with its dismissal, so it never sees an unanswerable id.
pub(in crate::webview) fn retire(sink: &SystemCallbackSink) {
    let completion = {
        let mut registry = sink.callbacks.borrow_mut();
        let Some(state) = registry.views.get_mut(&sink.target) else {
            return;
        };
        let Some(dialog) = state.dialog.take() else {
            return;
        };
        let queued = state.events.iter().position(|event| {
            matches!(event, HostEvent::SimpleDialogRequested { dialog_id, .. } if *dialog_id == dialog.id)
        });
        state.prompts.hide_embedder_control(&dialog.id);
        let mut events = state.prompts.drain_events();
        if let Some(queued) = queued {
            state.events.remove(queued);
            events.retain(|event| {
                !matches!(event, HostEvent::SimpleDialogDismissed { dialog_id } if *dialog_id == dialog.id)
            });
        }
        state.events.extend(events);
        dialog.take()
    };
    completion.finish(false, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
        sync::Arc,
    };
    fn sink() -> SystemCallbackSink {
        SystemCallbackSink::register_raw(
            Rc::new(RefCell::new(super::super::SystemCallbacks::new(Arc::new(
                || {},
            )))),
            1,
            1,
        )
    }
    #[test]
    fn process_death_settles_native_confirmation_once_and_retires_shared_prompt() {
        let sink = sink();
        let calls = Rc::new(Cell::new(0));
        let observed = calls.clone();
        let block = RcBlock::new(move |answer: objc2::runtime::Bool| {
            assert!(!answer.as_bool());
            observed.set(observed.get() + 1);
        });
        capture(
            &sink,
            SimpleDialogKind::Confirm,
            "question".into(),
            None,
            Completion::confirm(&block),
        );
        let id = pending(&sink).unwrap().dialog_id;
        sink.process_terminated();
        assert!(pending(&sink).is_none());
        assert!(resolve(&sink, &id, true, None, Answerer::App).is_err());
        sink.invalidate();
        assert_eq!(calls.get(), 1);
    }
    #[test]
    fn native_prompt_is_not_answered_until_host_reply_or_terminal_retirement() {
        let sink = sink();
        let calls = Rc::new(Cell::new(0));
        let observed = calls.clone();
        let block = RcBlock::new(move |answer: *mut NSString| {
            assert!(answer.is_null());
            observed.set(observed.get() + 1);
        });
        capture(
            &sink,
            SimpleDialogKind::Prompt,
            "question".into(),
            Some("default".into()),
            Completion::prompt(&block),
        );
        assert_eq!(calls.get(), 0);
        sink.drain(); // The app has read the request.
        retire(&sink);
        retire(&sink);
        assert_eq!(calls.get(), 1);
        assert_eq!(
            sink.drain()
                .iter()
                .filter(|event| matches!(
                    event,
                    explorerkit_embedder::HostEvent::SimpleDialogDismissed { .. }
                ))
                .count(),
            1
        );
    }

    type Answers<T> = Rc<RefCell<Vec<T>>>;

    fn alert(sink: &SystemCallbackSink) -> (String, Answers<()>) {
        let answers: Answers<()> = Rc::default();
        let observed = answers.clone();
        let block = RcBlock::new(move || observed.borrow_mut().push(()));
        capture(
            sink,
            SimpleDialogKind::Alert,
            "hi".into(),
            None,
            Completion::alert(&block),
        );
        (pending(sink).unwrap().dialog_id, answers)
    }

    fn confirm(sink: &SystemCallbackSink) -> (String, Answers<bool>) {
        let answers: Answers<bool> = Rc::default();
        let observed = answers.clone();
        let block = RcBlock::new(move |answer: objc2::runtime::Bool| {
            observed.borrow_mut().push(answer.as_bool())
        });
        capture(
            sink,
            SimpleDialogKind::Confirm,
            "ok?".into(),
            None,
            Completion::confirm(&block),
        );
        (pending(sink).unwrap().dialog_id, answers)
    }

    fn prompt(sink: &SystemCallbackSink) -> (String, Answers<Option<String>>) {
        let answers: Answers<Option<String>> = Rc::default();
        let observed = answers.clone();
        let block = RcBlock::new(move |answer: *mut NSString| {
            // SAFETY: WebKit's prompt completion receives nil or a live string.
            observed
                .borrow_mut()
                .push(unsafe { answer.as_ref() }.map(ToString::to_string));
        });
        capture(
            sink,
            SimpleDialogKind::Prompt,
            "name?".into(),
            Some("default".into()),
            Completion::prompt(&block),
        );
        (pending(sink).unwrap().dialog_id, answers)
    }

    fn requested_and_dismissed(sink: &SystemCallbackSink) -> (usize, usize) {
        let events = sink.drain();
        let count = |f: fn(&HostEvent) -> bool| events.iter().filter(|e| f(e)).count();
        (
            count(|e| matches!(e, HostEvent::SimpleDialogRequested { .. })),
            count(|e| matches!(e, HostEvent::SimpleDialogDismissed { .. })),
        )
    }

    #[test]
    fn the_apps_answers_reach_webkit_once() {
        let sink = sink();
        let (id, answers) = alert(&sink);
        assert_eq!(requested_and_dismissed(&sink), (1, 0));
        resolve(&sink, &id, true, None, Answerer::App).unwrap();
        assert_eq!(answers.borrow().len(), 1);
        // The app knows its own answer: no dismissal, as on Servo views.
        assert_eq!(requested_and_dismissed(&sink), (0, 0));

        for confirmed in [true, false] {
            let (id, answers) = confirm(&sink);
            resolve(&sink, &id, confirmed, None, Answerer::App).unwrap();
            assert_eq!(*answers.borrow(), [confirmed]);
        }

        let (id, answers) = prompt(&sink);
        resolve(&sink, &id, true, Some("typed"), Answerer::App).unwrap();
        let (default, default_answers) = prompt(&sink);
        resolve(&sink, &default, true, None, Answerer::App).unwrap();
        let (cancelled, cancelled_answers) = prompt(&sink);
        resolve(&sink, &cancelled, false, None, Answerer::App).unwrap();
        assert_eq!(*answers.borrow(), [Some("typed".to_owned())]);
        assert_eq!(*default_answers.borrow(), [Some("default".to_owned())]);
        assert_eq!(*cancelled_answers.borrow(), [None]);

        let stale = resolve(&sink, &id, true, None, Answerer::App).unwrap_err();
        assert_eq!(
            stale.to_string(),
            format!("simple dialog {id} is no longer pending")
        );
        sink.invalidate();
        assert_eq!(answers.borrow().len(), 1);
    }

    #[test]
    fn a_wrong_view_or_invalid_answer_changes_nothing() {
        let registry = Rc::new(RefCell::new(super::super::SystemCallbacks::new(Arc::new(
            || {},
        ))));
        let first = SystemCallbackSink::register_raw(registry.clone(), 1, 1);
        let second = SystemCallbackSink::register_raw(registry, 2, 1);
        let (id, answers) = confirm(&first);
        let (other, _) = confirm(&second);
        assert_ne!(id, other);
        assert!(resolve(&second, &id, true, None, Answerer::App).is_err());
        assert!(resolve(&first, "webkit-dialog-unknown", true, None, Answerer::App).is_err());
        assert!(answers.borrow().is_empty());
        // As on Servo views, a value for a confirm is ignored, not rejected.
        resolve(&first, &id, true, Some("text"), Answerer::App).unwrap();
        assert_eq!(*answers.borrow(), [true]);
    }

    #[test]
    fn teardown_gives_servos_answers_and_withdraws_unread_requests() {
        let registry = Rc::new(RefCell::new(super::super::SystemCallbacks::new(Arc::new(
            || {},
        ))));
        let alerted = SystemCallbackSink::register_raw(registry.clone(), 1, 1);
        let (_, alert_answers) = alert(&alerted);
        alerted.invalidate();
        assert_eq!(alert_answers.borrow().len(), 1);

        let confirmed = SystemCallbackSink::register_raw(registry.clone(), 2, 1);
        let (_, confirm_answers) = confirm(&confirmed);
        confirmed.invalidate();
        assert_eq!(*confirm_answers.borrow(), [false]);

        let prompted = SystemCallbackSink::register_raw(registry, 3, 1);
        let (id, prompt_answers) = prompt(&prompted);
        prompted.process_terminated();
        assert_eq!(*prompt_answers.borrow(), [None]);
        // The app never read the request, so neither it nor its dismissal arrives.
        assert_eq!(requested_and_dismissed(&prompted), (0, 0));
        assert!(resolve(&prompted, &id, false, None, Answerer::App).is_err());

        // A request the app already read gets its dismissal.
        let (_, answers) = alert(&prompted);
        assert_eq!(requested_and_dismissed(&prompted), (1, 0));
        prompted.process_terminated();
        assert_eq!(requested_and_dismissed(&prompted), (0, 1));
        assert_eq!(answers.borrow().len(), 1);
    }

    #[test]
    fn a_driver_answer_is_reported_to_the_app() {
        let sink = sink();
        let (id, answers) = prompt(&sink);
        sink.drain();
        resolve(&sink, &id, true, Some("driver"), Answerer::Driver).unwrap();
        assert_eq!(*answers.borrow(), [Some("driver".to_owned())]);
        assert_eq!(requested_and_dismissed(&sink), (0, 1));
    }

    #[test]
    fn a_new_dialog_retires_the_pending_one_with_the_default_answer() {
        let sink = sink();
        let (first, first_answers) = confirm(&sink);
        sink.drain();
        let (second, second_answers) = alert(&sink);
        assert_eq!(*first_answers.borrow(), [false]);
        assert!(resolve(&sink, &first, true, None, Answerer::App).is_err());
        assert_eq!(requested_and_dismissed(&sink), (1, 1));
        resolve(&sink, &second, true, None, Answerer::App).unwrap();
        assert_eq!(second_answers.borrow().len(), 1);
    }

    #[test]
    fn a_torn_down_view_cannot_ask_and_gets_the_default_answer() {
        let sink = sink();
        sink.invalidate();
        let answers: Answers<bool> = Rc::default();
        let observed = answers.clone();
        let block = RcBlock::new(move |answer: objc2::runtime::Bool| {
            observed.borrow_mut().push(answer.as_bool())
        });
        capture(
            &sink,
            SimpleDialogKind::Confirm,
            "late".into(),
            None,
            Completion::confirm(&block),
        );
        assert_eq!(*answers.borrow(), [false]);
        assert!(sink.drain().is_empty());
    }

    #[test]
    fn dropping_a_pending_dialog_still_answers_webkit_once() {
        let answers: Answers<Option<String>> = Rc::default();
        let observed = answers.clone();
        let block = RcBlock::new(move |answer: *mut NSString| {
            // SAFETY: WebKit's prompt completion receives nil or a live string.
            observed
                .borrow_mut()
                .push(unsafe { answer.as_ref() }.map(ToString::to_string));
        });
        drop(PendingDialog {
            id: "dropped".into(),
            completion: Some(Completion::prompt(&block)),
        });
        assert_eq!(*answers.borrow(), [None]);
    }
}
