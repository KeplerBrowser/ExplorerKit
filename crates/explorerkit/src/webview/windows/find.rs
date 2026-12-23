//! WebView2's native Find changes the user's selection. Run the SDK matcher
//! in one isolated main-frame world, bound to this controller and document.
use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
};

use explorerkit_embedder::find_session::{Completion, Operation, Session};
use serde_json::{json, Value};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{w, PCWSTR};

use super::devtools::{self, Contexts, Events};
use crate::{webview::find, FindError};

pub(super) type Document = RefCell<Option<Session>>;

const WORLD: &str = "ExplorerKit.Find";

pub(super) fn session(core: ICoreWebView2, contexts: Rc<Contexts>) -> Session {
    let world = Rc::new(World {
        core,
        contexts,
        context: OnceCell::new(),
        events: Cell::new(None),
    });
    Session::new(move |operation, done| {
        if let Some(context) = world.context.get() {
            world.execute(context, operation, done);
        } else if matches!(operation, Operation::Clear) {
            // No operation has reached this document yet.
            done.finish(Ok(0));
        } else {
            world.open(operation, done);
        }
    })
}

struct World {
    core: ICoreWebView2,
    context: OnceCell<String>,
    contexts: Rc<Contexts>,
    events: Cell<Option<Rc<Events>>>,
}

impl World {
    fn open(self: &Rc<Self>, operation: Operation, done: Completion) {
        self.call(w!("Page.getFrameTree"), json!({}), move |world, tree| {
            let Some(frame) = tree.ok().and_then(main_frame) else {
                return done.finish(Err(FindError::Failed));
            };
            let Ok(events) = world.contexts.listen(&world.core) else {
                return done.finish(Err(FindError::Unsupported));
            };
            world.events.set(Some(events));
            world.call(w!("Runtime.enable"), json!({}), move |world, enabled| {
                if enabled.is_err() {
                    world.events.take();
                    return done.finish(Err(FindError::Unsupported));
                }
                let params = json!({"frameId": frame.0, "worldName": WORLD});
                world.call(
                    w!("Page.createIsolatedWorld"),
                    params,
                    move |world, reply| {
                        let id = reply.ok().and_then(|v| v["executionContextId"].as_u64());
                        let Some(id) = id else {
                            world.events.take();
                            return done.finish(Err(FindError::Unsupported));
                        };
                        world.bind(frame, id, operation, done);
                    },
                );
            });
        });
    }

    fn bind(
        self: &Rc<Self>,
        frame: (String, String),
        id: u64,
        operation: Operation,
        done: Completion,
    ) {
        // A frame ID can survive navigation. Verify the loader after creation,
        // then use only the process-independent context ID for script execution.
        self.call(w!("Page.getFrameTree"), json!({}), move |world, tree| {
            let context = world
                .events
                .take()
                .and_then(|events| events.unique(WORLD, &frame.0, id));
            if tree.ok().and_then(main_frame) != Some(frame) {
                return done.finish(Err(FindError::Invalidated));
            }
            let Some(unique) = context else {
                return done.finish(Err(FindError::Unsupported));
            };
            let context = world.context.get_or_init(|| unique);
            if done.is_current() {
                world.execute(context, operation, done);
            }
        });
    }

    fn execute(self: &Rc<Self>, context: &str, operation: Operation, done: Completion) {
        // callFunctionOn requires an explicit target. A runtime that doesn't
        // understand uniqueContextId must never default to the page world.
        let params = json!({
            "uniqueContextId": context,
            "functionDeclaration": format!("() => ({})", find::script(operation)),
            "returnByValue": true,
            "silent": true,
        });
        self.call(w!("Runtime.callFunctionOn"), params, move |_, reply| {
            let result = reply.and_then(|value| {
                if value.get("exceptionDetails").is_some() {
                    return Err(FindError::Failed);
                }
                value["result"]["value"]
                    .as_i64()
                    .ok_or(FindError::Failed)
                    .and_then(find::result)
            });
            done.finish(result);
        });
    }

    fn call(
        self: &Rc<Self>,
        method: PCWSTR,
        params: Value,
        callback: impl FnOnce(&Rc<Self>, Result<Value, FindError>) + 'static,
    ) {
        let world = Rc::downgrade(self);
        devtools::call(&self.core, method, params, move |result| {
            if let Some(world) = world.upgrade() {
                callback(&world, result.ok_or(FindError::Failed));
            }
        });
    }
}

fn main_frame(tree: Value) -> Option<(String, String)> {
    let frame = &tree["frameTree"]["frame"];
    Some((
        frame["id"].as_str()?.into(),
        frame["loaderId"].as_str()?.into(),
    ))
}
