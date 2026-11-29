//! Scoped main-frame script messages on macOS system WebKit.
use super::{HostError, SystemCallbackSink, SystemCallbacks};
use block2::RcBlock;
use objc2::{
    define_class, msg_send,
    rc::{Retained, Weak as NativeWeak},
    runtime::{AnyObject, ProtocolObject},
    DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol, NSString};
use objc2_web_kit::{
    WKContentWorld, WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKWebView,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    future::poll_fn,
    rc::{Rc, Weak},
    sync::atomic::{AtomicU64, Ordering},
    task::{Poll, Waker},
};

const MAX_QUEUE: usize = 32;
const MAX_BYTES: usize = 4096;
const HANDLER: &str = "explorerkitScriptMessage";

/// A local, main-thread script message subscription for one WebKit document and attachment.
/// Dropping it removes its handler and discards unread samples.
pub struct WebKitScriptMessageSubscription(Rc<Registration>);

impl WebKitScriptMessageSubscription {
    /// Waits for the next string in native arrival order on the AppKit thread.
    /// An ended subscription returns a terminal error. Keep pumping AppKit while
    /// awaiting. Only this task wakes on a message or subscription transition.
    pub async fn next(&mut self) -> Result<String, HostError> {
        poll_fn(|cx| {
            if let Some(reason) = self.0.ended.get() {
                self.0.stop(reason);
                return Poll::Ready(Err(HostError::new(reason)));
            }
            if self.0.ready.get() {
                if let Some(text) = self.0.queue.borrow_mut().pop_front() {
                    return Poll::Ready(Ok(text));
                }
            }
            *self.0.waker.borrow_mut() = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    /// Whether the listener completed installation and the subscription is live.
    pub fn is_ready(&self) -> bool {
        self.0.ready.get() && self.0.ended.get().is_none()
    }

    /// Stops this registration and discards unread samples. Repeated calls are safe.
    pub fn cancel(&self) {
        self.0.stop("script message subscription cancelled");
    }
}

impl Drop for WebKitScriptMessageSubscription {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(in crate::webview::macos) struct Registration {
    view: NativeWeak<WKWebView>,
    controller: NativeWeak<WKUserContentController>,
    world: Retained<WKContentWorld>,
    name: Retained<NSString>,
    queue: RefCell<VecDeque<String>>,
    ended: Cell<Option<&'static str>>,
    installed: Cell<bool>,
    ready: Cell<bool>,
    waker: RefCell<Option<Waker>>,
}

impl Registration {
    fn notify(&self) {
        let waker = self.waker.borrow_mut().take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn end(&self, reason: &'static str) {
        if self.ended.get().is_none() {
            self.ended.set(Some(reason));
        }
        self.queue.borrow_mut().clear();
    }

    fn stop(&self, reason: &'static str) {
        self.end(reason);
        if !self.installed.replace(false) {
            self.notify();
            return;
        }
        // First remove the native receiver so the page cannot enqueue during cleanup.
        // The unique world also makes late cleanup harmless to the next registration.
        unsafe {
            if let Some(controller) = self.controller.load() {
                controller.removeScriptMessageHandlerForName_contentWorld(&self.name, &self.world);
            }
            if let Some(view) = self.view.load() {
                view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str("globalThis.__explorerkitStopScriptMessages?.()"),
                    None,
                    &self.world,
                    None,
                );
            }
        }
        self.notify();
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<Registration>]
    struct ScriptMessageHandler;

    unsafe impl NSObjectProtocol for ScriptMessageHandler {}

    unsafe impl WKScriptMessageHandler for ScriptMessageHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn receive(&self, controller: &WKUserContentController, message: &WKScriptMessage) {
            let Some(registration) = self.ivars().upgrade() else { return };
            if registration.ended.get().is_some() ||
                !registration.controller.load().is_some_and(|expected| std::ptr::eq(controller, &*expected)) {
                return;
            }
            let Some(expected) = registration.view.load() else { return };
            let text = unsafe {
                if !message.frameInfo().isMainFrame()
                    || !message.webView().is_some_and(|view| std::ptr::eq(&*view, &*expected))
                    || !std::ptr::eq(&*message.world(), &*registration.world)
                {
                    return;
                }
                let Ok(body) = message.body().downcast::<NSString>() else {
                    self.stop_registration(&registration, "script message must be a bounded string");
                    return;
                };
                body.to_string()
            };
            let full = {
                let mut queue = registration.queue.borrow_mut();
                if queue.len() == MAX_QUEUE || text.len() > MAX_BYTES {
                    true
                } else {
                    queue.push_back(text);
                    false
                }
            };
            if full {
                self.stop_registration(&registration, "script message limit exceeded");
            } else {
                registration.notify();
            }
        }
    }
);

impl ScriptMessageHandler {
    fn stop_registration(&self, registration: &Registration, reason: &'static str) {
        // Unregistering can release WebKit's reference to this receiver. Keep
        // it alive through the native removal and the remainder of this callback.
        let _keep_alive = unsafe { Retained::retain(std::ptr::from_ref(self).cast_mut()) };
        registration.stop(reason);
    }
}

pub(super) fn install(
    sink: &SystemCallbackSink,
    view: &WKWebView,
    listener: &str,
) -> Result<WebKitScriptMessageSubscription, HostError> {
    if listener.trim().is_empty() {
        return Err(HostError::new("script message listener is empty"));
    }
    let mtm = MainThreadMarker::new().expect("automation runs on AppKit");
    {
        let callbacks = sink.callbacks.borrow();
        let state = callbacks
            .views
            .get(&sink.target)
            .ok_or_else(|| HostError::new("script message view is gone"))?;
        if !state.document_ready || !state.automation.attached {
            return Err(HostError::new(
                "script messages need an attached committed document",
            ));
        }
        if state
            .script_messages
            .upgrade()
            .is_some_and(|cue| cue.ended.get().is_none())
        {
            return Err(HostError::new("script message subscription already active"));
        }
    }
    retire(sink, "script message subscription replaced");
    static NEXT_WORLD: AtomicU64 = AtomicU64::new(0);
    let world_id = NEXT_WORLD.fetch_add(1, Ordering::Relaxed);
    let world_name = NSString::from_str(&format!("ExplorerKitScriptMessage-{world_id}"));
    // Main-thread objects. The message handler retains only a weak registration.
    let controller = unsafe { view.configuration().userContentController() };
    let registration = Rc::new(Registration {
        view: NativeWeak::new(view),
        controller: NativeWeak::new(&controller),
        world: unsafe { WKContentWorld::worldWithName(&world_name, mtm) },
        name: NSString::from_str(HANDLER),
        queue: RefCell::new(VecDeque::new()),
        ended: Cell::new(None),
        installed: Cell::new(true),
        ready: Cell::new(false),
        waker: RefCell::new(None),
    });
    sink.callbacks
        .borrow_mut()
        .views
        .get_mut(&sink.target)
        .unwrap()
        .script_messages = Rc::downgrade(&registration);
    let handler = ScriptMessageHandler::alloc(mtm).set_ivars(Rc::downgrade(&registration));
    let handler: Retained<ScriptMessageHandler> = unsafe { msg_send![super(handler), init] };
    let source = NSString::from_str(&format!(
        r#"(() => {{
            let active = true;
            let cleanup;
            function stop() {{
                if (!active) return;
                active = false;
                delete globalThis.__explorerkitStopScriptMessages;
                removeEventListener("pagehide", stop);
                cleanup?.();
            }}
            globalThis.__explorerkitStopScriptMessages = stop;
            addEventListener("pagehide", stop, {{ once: true }});
            const emit = (text) => {{
                if (!active) return;
                const handler = globalThis.webkit?.messageHandlers?.{HANDLER};
                if (!handler) return;
                if (typeof text !== "string" || text.length > {MAX_BYTES}) {{
                    handler.postMessage(null);
                    stop();
                    return;
                }}
                handler.postMessage(text);
            }};
            try {{
                cleanup = ({listener})(emit);
                if (typeof cleanup !== "function") {{
                    cleanup = undefined;
                    throw new TypeError("listener must return a cleanup function");
                }}
                if (!active) cleanup();
            }} catch (error) {{
                stop();
                throw error;
            }}
            return true;
        }})()"#
    ));
    let weak = Rc::downgrade(&registration);
    let complete = RcBlock::new(move |_: *mut AnyObject, error: *mut NSError| {
        if let Some(registration) = weak.upgrade() {
            if registration.ended.get().is_none() {
                if error.is_null() {
                    registration.ready.set(true);
                } else {
                    registration.stop("WebKit could not install script message listener");
                    return;
                }
                registration.notify();
            }
        }
    });
    unsafe {
        controller.addScriptMessageHandler_contentWorld_name(
            ProtocolObject::from_ref(&*handler),
            &registration.world,
            &registration.name,
        );
        view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
            &source,
            None,
            &registration.world,
            Some(&complete),
        );
    }
    Ok(WebKitScriptMessageSubscription(registration))
}

pub(in crate::webview::macos) fn retire(sink: &SystemCallbackSink, reason: &'static str) {
    let registration = sink
        .callbacks
        .borrow_mut()
        .views
        .get_mut(&sink.target)
        .and_then(|state| std::mem::take(&mut state.script_messages).upgrade());
    if let Some(registration) = registration {
        registration.stop(reason);
    }
}

pub(super) fn retire_all(callbacks: &RefCell<SystemCallbacks>) {
    let registrations: Vec<_> = callbacks
        .borrow_mut()
        .views
        .values_mut()
        .filter_map(|view| std::mem::take(&mut view.script_messages).upgrade())
        .collect();
    for registration in registrations {
        registration.stop("script message automation session ended");
    }
}
