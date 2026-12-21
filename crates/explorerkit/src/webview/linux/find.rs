use std::{cell::OnceCell, rc::Rc};

use explorerkit_embedder::find_session::{Completion, Operation, Session};
use gtk::prelude::ObjectExt;
use javascriptcore::ValueExt;
use webkit2gtk::{
    gio::Cancellable, glib::GString, UserContentInjectedFrames, UserContentManagerExt, UserScript,
    UserScriptInjectionTime, WebView, WebViewExt,
};

use crate::{webview::find, FindError};

const WORLD: &str = "ExplorerKit.Find";
const DOCUMENT: &str = "globalThis[Symbol.for('ExplorerKit.Find.document')]";

pub(super) fn register(view: &WebView) {
    // Registering a user script keeps the named world alive between evaluations.
    // Give each top-level document its own identity, including same-URL reloads.
    let source = format!("{DOCUMENT} = crypto.getRandomValues(new Uint32Array(4)).join('-')");
    let script = UserScript::for_world(
        &source,
        UserContentInjectedFrames::TopFrame,
        UserScriptInjectionTime::Start,
        WORLD,
        &[],
        &[],
    );
    if let Some(manager) = view.user_content_manager() {
        manager.add_script(&script);
    }
}

pub(super) fn session(view: &WebView) -> Session {
    let view = view.downgrade();
    let identity = Rc::new(OnceCell::<GString>::new());
    Session::new(move |operation, completion| {
        let Some(page) = view.upgrade() else { return };
        if let Some(token) = identity.get() {
            dispatch(&page, token, operation, completion);
            return;
        }
        let view = view.clone();
        let identity = identity.clone();
        page.run_javascript_in_world(DOCUMENT, WORLD, Cancellable::NONE, move |reply| {
            if !completion.is_current() {
                return;
            }
            let Some(page) = view.upgrade() else { return };
            let Some(token) = reply
                .ok()
                .and_then(|result| result.js_value())
                .filter(|value| value.is_string())
                .and_then(|value| value.to_json(0))
            else {
                completion.finish(Err(FindError::Failed));
                return;
            };
            dispatch(&page, identity.get_or_init(|| token), operation, completion);
        });
    })
}

fn dispatch(page: &WebView, token: &str, operation: Operation, completion: Completion) {
    // WebKit executes on the then-current page. Check again inside the renderer
    // before preparing a range, changing the scroll position or clearing a layer.
    let script = format!("{DOCUMENT} === {token} ? {} : -2", find::script(operation));
    page.run_javascript_in_world(&script, WORLD, Cancellable::NONE, move |reply| {
        let result = reply
            .ok()
            .and_then(|result| result.js_value())
            .filter(|value| value.is_number())
            .map(|value| value.to_double())
            .filter(|number| number.fract() == 0.0)
            .ok_or(FindError::Failed)
            .and_then(|number| find::result(number as i64));
        completion.finish(result);
    });
}
