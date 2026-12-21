use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};

use block2::RcBlock;
use explorerkit_embedder::find_session::{Completion, Operation, Session};
use objc2::{
    rc::{Retained, Weak},
    runtime::AnyObject,
    sel, MainThreadOnly,
};
use objc2_foundation::{NSError, NSNumber, NSObjectProtocol, NSString};
use objc2_web_kit::{WKContentWorld, WKWebView};

use crate::webview::{apple::SystemCallbackState, find};
use crate::{FindAction, FindError, FindRequest};

pub(super) fn submit(
    state: &mut SystemCallbackState,
    view: &WKWebView,
    action: FindAction,
) -> FindRequest {
    if !view.respondsToSelector(sel!(evaluateJavaScript:inFrame:inContentWorld:completionHandler:))
    {
        return Box::pin(std::future::ready(Err(FindError::Unsupported)));
    }
    state
        .find
        .get_or_insert_with(|| session(view))
        .submit(action)
}

struct World {
    view: Weak<WKWebView>,
    world: Retained<WKContentWorld>,
    document: OnceCell<String>,
}

const DOCUMENT: &str = "globalThis[Symbol.for('ExplorerKit.Find.document')]";

fn session(view: &WKWebView) -> Session {
    // SAFETY: The selector above and named worlds are available from macOS 11.
    let world = unsafe {
        WKContentWorld::worldWithName(&NSString::from_str("ExplorerKit.Find"), view.mtm())
    };
    let context = Rc::new(World {
        view: Weak::new(view),
        world,
        document: OnceCell::new(),
    });
    Session::new(move |operation, completion| {
        if let Some(id) = context.document.get() {
            context.dispatch(id, operation, completion);
            return;
        }
        // Establish identity without sending the query. The main frame can
        // change between queueing an evaluation and executing it in WebKit.
        let next = context.clone();
        let bind = format!("{DOCUMENT} = crypto.getRandomValues(new Uint32Array(4)).join('-')");
        context.evaluate(&bind, move |value| {
            if !completion.is_current() {
                return;
            }
            let Some(id) = value.and_then(|v| v.downcast_ref::<NSString>()) else {
                return completion.finish(Err(FindError::Failed));
            };
            next.dispatch(
                next.document.get_or_init(|| id.to_string()),
                operation,
                completion,
            );
        });
    })
}

impl World {
    fn dispatch(&self, id: &str, operation: Operation, completion: Completion) {
        let script = format!("{DOCUMENT} === '{id}' ? {} : -2", find::script(operation));
        self.evaluate(&script, move |value| {
            let result = value
                .and_then(|v| v.downcast_ref::<NSNumber>())
                .ok_or(FindError::Failed)
                .and_then(|number| find::result(number.as_i64()));
            completion.finish(result);
        });
    }

    fn evaluate(&self, script: &str, callback: impl FnOnce(Option<&AnyObject>) + 'static) {
        let Some(view) = self.view.load() else { return };
        let pending = Cell::new(Some(callback));
        let done = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            if let Some(callback) = pending.take() {
                // SAFETY: WebKit lends the result to this main-thread callback.
                callback(if error.is_null() {
                    unsafe { value.as_ref() }
                } else {
                    None
                });
            }
        });
        // SAFETY: The host submits on AppKit's main thread. WebKit copies the block.
        unsafe {
            view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(script),
                None,
                &self.world,
                Some(&done),
            );
        }
    }
}
