use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[cfg(feature = "find")]
use explorerkit_embedder::find_session::Session;
use explorerkit_embedder::{HostEvent, JavaScriptEvaluationErrorKind as ErrorKind};
#[cfg(feature = "find")]
use gtk::prelude::WidgetExt;
use javascriptcore::{Value as JavaScriptValue, ValueExt};
use serde_json::{json, Value};
use webkit2gtk::{
    gio::{prelude::CancellableExt, Cancellable},
    glib, JavascriptError, LoadEvent, WebView, WebViewExt,
};

use crate::host::HostError;
#[cfg(feature = "find")]
use crate::{FindAction, FindError, FindRequest};

pub(super) struct Evaluations {
    state: Rc<RefCell<State>>,
    events: Rc<RefCell<Vec<HostEvent>>>,
}

#[derive(Default)]
struct State {
    document_ready: bool,
    #[cfg(feature = "find")]
    find: Option<Session>,
    pending: HashMap<String, Cancellable>,
}

#[cfg(feature = "find")]
impl State {
    fn dismiss_find(&self) {
        if let Some(session) = &self.find {
            drop(session.submit(FindAction::Clear));
        }
    }
}

impl Evaluations {
    pub(super) fn new(view: &WebView, events: Rc<RefCell<Vec<HostEvent>>>) -> Self {
        #[cfg(feature = "find")]
        super::find::register(view);
        let state = Rc::new(RefCell::new(State::default()));
        let committed = Rc::downgrade(&state);
        let commit_events = events.clone();
        view.connect_load_changed(move |_, event| {
            let Some(state) = committed.upgrade() else {
                return;
            };
            #[cfg(feature = "find")]
            if let LoadEvent::Started = event {
                state.borrow().dismiss_find();
            }
            if let LoadEvent::Committed = event {
                state.borrow_mut().document_ready = true;
                retire(&state, &commit_events, ErrorKind::DocumentNotFound);
            }
        });
        let terminated = Rc::downgrade(&state);
        let terminate_events = events.clone();
        view.connect_web_process_terminated(move |_, _| {
            if let Some(state) = terminated.upgrade() {
                state.borrow_mut().document_ready = false;
                retire(&state, &terminate_events, ErrorKind::InternalError);
            }
        });
        #[cfg(feature = "find")]
        {
            let destroyed = Rc::downgrade(&state);
            view.connect_destroy(move |_| {
                if let Some(state) = destroyed.upgrade() {
                    state.borrow_mut().find = None;
                }
            });
        }
        Self { state, events }
    }

    #[cfg(feature = "find")]
    pub(super) fn find(&self, view: &WebView, action: FindAction) -> FindRequest {
        let mut state = self.state.borrow_mut();
        if !state.document_ready {
            return Box::pin(std::future::ready(Err(FindError::NotReady)));
        }
        state
            .find
            .get_or_insert_with(|| super::find::session(view))
            .submit(action)
    }

    #[cfg(feature = "find")]
    pub(super) fn dismiss_find(&self) {
        self.state.borrow().dismiss_find();
    }

    pub(super) fn submit(&self, view: &WebView, id: &str, script: &str) -> Result<(), HostError> {
        let cancellable = {
            let mut state = self.state.borrow_mut();
            if state.pending.contains_key(id) {
                return Err(HostError::new(format!(
                    "JavaScript evaluation {id} is already pending in this webview"
                )));
            }
            if !state.document_ready {
                self.events
                    .borrow_mut()
                    .push(evaluation_event(id.into(), Err(ErrorKind::WebViewNotReady)));
                return Ok(());
            }
            if script.contains('\0') {
                self.events.borrow_mut().push(evaluation_event(
                    id.into(),
                    Err(ErrorKind::CompilationFailure),
                ));
                return Ok(());
            }
            let request = Cancellable::new();
            state.pending.insert(id.into(), request.clone());
            request
        };

        let state = Rc::downgrade(&self.state);
        let events = self.events.clone();
        let id = id.to_owned();
        let token = cancellable.clone();
        // `evaluate_javascript` needs WebKitGTK 2.40. This host builds against 2.38.
        view.run_javascript(script, Some(&cancellable), move |result| {
            let Some(state) = state.upgrade() else { return };
            {
                let mut state = state.borrow_mut();
                if state.pending.get(&id) != Some(&token) {
                    return;
                }
                state.pending.remove(&id);
            }
            let result = result
                .map_err(native_error)
                .and_then(|result| result.js_value().ok_or(ErrorKind::SerializationError))
                .and_then(serialize);
            events.borrow_mut().push(evaluation_event(id, result));
        });
        Ok(())
    }
}

impl Drop for Evaluations {
    fn drop(&mut self) {
        let pending = std::mem::take(&mut self.state.borrow_mut().pending);
        for request in pending.into_values() {
            request.cancel();
        }
    }
}

fn retire(state: &RefCell<State>, events: &RefCell<Vec<HostEvent>>, error: ErrorKind) {
    #[cfg(feature = "find")]
    state.borrow_mut().find.take();
    let pending = std::mem::take(&mut state.borrow_mut().pending);
    for (id, request) in pending {
        events.borrow_mut().push(evaluation_event(id, Err(error)));
        request.cancel();
    }
}

fn native_error(error: glib::Error) -> ErrorKind {
    match error.kind::<JavascriptError>() {
        Some(JavascriptError::ScriptFailed) => ErrorKind::EvaluationFailure,
        Some(JavascriptError::InvalidResult) => ErrorKind::SerializationError,
        Some(JavascriptError::InvalidParameter) => ErrorKind::CompilationFailure,
        _ => ErrorKind::InternalError,
    }
}

fn serialize(value: JavaScriptValue) -> Result<String, ErrorKind> {
    let tagged = if value.is_undefined() {
        json!({"type": "undefined"})
    } else {
        if value.is_number() && !value.to_double().is_finite() {
            return Err(ErrorKind::SerializationError);
        }
        let json = value.to_json(0).ok_or(ErrorKind::SerializationError)?;
        let json = serde_json::from_str(&json).map_err(|_| ErrorKind::SerializationError)?;
        tagged_json(json)
    };
    Ok(tagged.to_string())
}

fn tagged_json(value: Value) -> Value {
    match value {
        Value::Null => json!({"type": "null"}),
        Value::Bool(value) => json!({"type": "boolean", "value": value}),
        Value::Number(value) => json!({"type": "number", "value": value}),
        Value::String(value) => json!({"type": "string", "value": value}),
        Value::Array(values) => json!({"type": "array", "value":
            values.into_iter().map(tagged_json).collect::<Vec<_>>()
        }),
        Value::Object(values) => json!({"type": "object", "value":
            values.into_iter().map(|(key, value)| (key, tagged_json(value))).collect::<serde_json::Map<_, _>>()
        }),
    }
}

fn evaluation_event(evaluation_id: String, result: Result<String, ErrorKind>) -> HostEvent {
    let (ok, value_json, error_type) = match result {
        Ok(value) => (true, Some(value), None),
        Err(error) => (false, None, Some(error)),
    };
    HostEvent::JavaScriptEvaluationResult {
        evaluation_id,
        ok,
        value_json,
        error_type,
    }
}
