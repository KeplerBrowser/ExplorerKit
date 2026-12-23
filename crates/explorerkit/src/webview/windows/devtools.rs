//! WebView2 shares Runtime event delivery across every world in a controller.
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
};

use serde_json::Value;
use webview2_com::{
    take_pwstr, CallDevToolsProtocolMethodCompletedHandler as Reply,
    DevToolsProtocolEventReceivedEventHandler, Microsoft::Web::WebView2::Win32::*,
};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};

// Never retain the controller in its own completion callback. WebView2 can
// release the handler without invoking it when a renderer goes away.
struct Pending<F: FnOnce(Option<Value>)>(Cell<Option<F>>);

impl<F: FnOnce(Option<Value>)> Drop for Pending<F> {
    fn drop(&mut self) {
        if let Some(callback) = self.0.take() {
            callback(None);
        }
    }
}

pub(super) fn call(
    core: &ICoreWebView2,
    method: PCWSTR,
    params: Value,
    callback: impl FnOnce(Option<Value>) + 'static,
) {
    let pending = Rc::new(Pending(Cell::new(Some(callback))));
    let slot = pending.clone();
    let handler = Reply::create(Box::new(move |status, value| {
        if let Some(callback) = slot.0.take() {
            callback(status.ok().and_then(|_| serde_json::from_str(&value).ok()));
        }
        Ok(())
    }));
    let params = HSTRING::from(params.to_string());
    if unsafe { core.CallDevToolsProtocolMethod(method, &params, &handler) }.is_err() {
        if let Some(callback) = pending.0.take() {
            callback(None);
        }
    }
}

#[derive(Default)]
pub(super) struct Contexts(RefCell<Weak<Events>>);

type Created = HashMap<(String, String), (u64, String)>;

pub(super) struct Events {
    core: ICoreWebView2,
    receiver: ICoreWebView2DevToolsProtocolEventReceiver,
    token: i64,
    created: Rc<RefCell<Created>>,
}

impl Contexts {
    // A second Runtime.enable need not replay already-created contexts.
    // Join an overlapping discovery and keep its listener until both finish.
    pub fn listen(&self, core: &ICoreWebView2) -> windows::core::Result<Rc<Events>> {
        if let Some(events) = self.0.borrow().upgrade() {
            return Ok(events);
        }
        let created = Rc::new(RefCell::new(Created::new()));
        let slot = created.clone();
        let handler =
            DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut raw = PWSTR::null();
                unsafe { args.ParameterObjectAsJson(&mut raw)? };
                if let Ok(event) = serde_json::from_str::<Value>(&take_pwstr(raw)) {
                    let ctx = &event["context"];
                    if ctx["auxData"]["isDefault"] == false {
                        if let (Some(name), Some(frame), Some(id), Some(unique)) = (
                            ctx["name"].as_str(),
                            ctx["auxData"]["frameId"].as_str(),
                            ctx["id"].as_u64(),
                            ctx["uniqueId"].as_str().filter(|value| !value.is_empty()),
                        ) {
                            slot.borrow_mut()
                                .insert((name.into(), frame.into()), (id, unique.into()));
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
        let events = Rc::new(Events {
            core: core.clone(),
            receiver,
            token,
            created,
        });
        self.0.replace(Rc::downgrade(&events));
        Ok(events)
    }
}

impl Events {
    pub fn unique(&self, world: &str, frame: &str, id: u64) -> Option<String> {
        self.created
            .borrow()
            .get(&(world.into(), frame.into()))
            .filter(|(created, _)| *created == id)
            .map(|(_, unique)| unique.clone())
    }
}

impl Drop for Events {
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
