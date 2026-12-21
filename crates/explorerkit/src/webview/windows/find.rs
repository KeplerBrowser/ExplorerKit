//! WebView2's native Find changes the user's selection. Run the SDK matcher
//! in one isolated main-frame world, bound to this controller and document.
use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
};

use explorerkit_embedder::find_session::{Completion, Operation, Session};
use serde_json::{json, Value};
use webview2_com::{
    take_pwstr, CallDevToolsProtocolMethodCompletedHandler as Reply,
    DevToolsProtocolEventReceivedEventHandler, Microsoft::Web::WebView2::Win32::*,
};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};

use crate::{webview::find, FindError};

pub(super) type Document = RefCell<Option<Session>>;

const WORLD: &str = "ExplorerKit.Find";

pub(super) fn session(core: ICoreWebView2) -> Session {
    let world = Rc::new(World {
        core,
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
    events: Cell<Option<ContextEvents>>,
}

impl World {
    fn open(self: &Rc<Self>, operation: Operation, done: Completion) {
        self.call(w!("Page.getFrameTree"), json!({}), move |world, tree| {
            let Some(frame) = tree.ok().and_then(main_frame) else {
                return done.finish(Err(FindError::Failed));
            };
            let Ok(events) = ContextEvents::listen(&world.core, frame.0.clone()) else {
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
            let context = world.events.take().and_then(|events| events.context.take());
            if tree.ok().and_then(main_frame) != Some(frame) {
                return done.finish(Err(FindError::Invalidated));
            }
            let Some((_, unique)) = context.filter(|(created, _)| *created == id) else {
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
        let pending = Rc::new(Cell::new(Some(callback)));
        let slot = pending.clone();
        let handler = Reply::create(Box::new(move |status, value| {
            if let (Some(world), Some(callback)) = (world.upgrade(), slot.take()) {
                let reply = status
                    .map_err(|_| FindError::Failed)
                    .and_then(|_| serde_json::from_str(&value).map_err(|_| FindError::Failed));
                callback(&world, reply);
            }
            Ok(())
        }));
        let params = HSTRING::from(params.to_string());
        // All calls and callbacks stay on the WebView2 UI thread.
        if unsafe {
            self.core
                .CallDevToolsProtocolMethod(method, &params, &handler)
        }
        .is_err()
        {
            if let Some(callback) = pending.take() {
                callback(self, Err(FindError::Failed));
            }
        }
    }
}

fn main_frame(tree: Value) -> Option<(String, String)> {
    let frame = &tree["frameTree"]["frame"];
    Some((
        frame["id"].as_str()?.into(),
        frame["loaderId"].as_str()?.into(),
    ))
}

// Keep the receiver on the document, never in a callback retained by the core.
// Only context discovery needs Runtime events.
struct ContextEvents {
    core: ICoreWebView2,
    receiver: ICoreWebView2DevToolsProtocolEventReceiver,
    token: i64,
    context: Rc<Cell<Option<(u64, String)>>>,
}

impl ContextEvents {
    fn listen(core: &ICoreWebView2, frame: String) -> windows::core::Result<Self> {
        let context = Rc::new(Cell::new(None));
        let slot = context.clone();
        let handler =
            DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut raw = PWSTR::null();
                unsafe { args.ParameterObjectAsJson(&mut raw)? };
                if let Ok(event) = serde_json::from_str::<Value>(&take_pwstr(raw)) {
                    let ctx = &event["context"];
                    if ctx["name"] == WORLD
                        && ctx["auxData"]["isDefault"] == false
                        && ctx["auxData"]["frameId"] == frame
                    {
                        if let (Some(id), Some(unique)) =
                            (ctx["id"].as_u64(), ctx["uniqueId"].as_str())
                        {
                            slot.set(Some((id, unique.to_owned())));
                        }
                    }
                }
                Ok(())
            }));
        let mut token = 0;
        let receiver = unsafe {
            let receiver =
                core.GetDevToolsProtocolEventReceiver(w!("Runtime.executionContextCreated"))?;
            receiver.add_DevToolsProtocolEventReceived(&handler, &mut token)?;
            receiver
        };
        Ok(Self {
            core: core.clone(),
            receiver,
            token,
            context,
        })
    }
}

impl Drop for ContextEvents {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .receiver
                .remove_DevToolsProtocolEventReceived(self.token);
            let _ = self.core.CallDevToolsProtocolMethod(
                w!("Runtime.disable"),
                w!("{}"),
                &Reply::create(Box::new(|_, _| Ok(()))),
            );
        }
    }
}
