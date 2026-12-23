//! Manual Fill on a single attached WebView2. No page-world fallback.
use std::{
    cell::{Cell, RefCell},
    future::{poll_fn, ready},
    rc::{Rc, Weak},
    sync::Arc,
    task::{Poll, Waker},
};

use explorerkit_embedder::password_autofill::{choice, WriteFuture};
use serde_json::{json, Value};
use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::*};
use windows::{
    core::{w, Interface, BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GetAncestor, GetForegroundWindow, IsIconic, IsWindowVisible, GA_ROOT,
        },
    },
};

use super::{
    devtools::{self, Contexts, Events},
    WindowsPasswordManager,
};
use crate::{
    site_data::SiteDataOrigin, webview::WebViewCommand, PasswordAutofillError as Error,
    PasswordAutofillFuture, PasswordAutofillWriteError as WriteError, WebViewHandle,
};
#[cfg(feature = "password-autosave")]
use crate::{PasswordSaveDelegate, PasswordSaveRequest};
#[cfg(feature = "password-autosave")]
use explorerkit_embedder::password_save::{offer, Revocation};

const WORLD: &str = "ExplorerKit.PasswordAutofill";
const RECOGNIZE: &str = concat!(
    "(source, expected) => {\n\"use strict\";\n",
    include_str!("../macos/login_form.js"),
    include_str!("password.js"),
    "\n}"
);

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Document {
    #[default]
    NotReady,
    Ready,
    NavigationQueued,
    // A ready document remains active until ContentLoading replaces it.
    Navigating,
}

pub(super) struct Session {
    handle: WebViewHandle,
    controller: ICoreWebView2Controller,
    parent: HWND,
    core: ICoreWebView2,
    contexts: Rc<Contexts>,
    document: Cell<Document>,
    operation: RefCell<Option<Rc<Operation>>>,
    #[cfg(feature = "password-autosave")]
    delegate: RefCell<Option<Rc<dyn PasswordSaveDelegate>>>,
}

impl Session {
    pub fn new(
        handle: WebViewHandle,
        controller: &ICoreWebView2Controller,
        parent: HWND,
        core: &ICoreWebView2,
        contexts: Rc<Contexts>,
    ) -> Rc<Self> {
        Rc::new(Self {
            handle,
            controller: controller.clone(),
            parent,
            core: core.clone(),
            contexts,
            document: Cell::default(),
            operation: RefCell::default(),
            #[cfg(feature = "password-autosave")]
            delegate: RefCell::default(),
        })
    }

    fn source(&self) -> Option<String> {
        if self.document.get() != Document::Ready {
            return None;
        }
        let mut visible = BOOL::default();
        let mut parent = HWND::default();
        let mut source = PWSTR::null();
        // The controller's profile is fixed at creation, but its policy is
        // shared and can change while the host is showing its account UI.
        unsafe {
            self.controller.IsVisible(&mut visible).ok()?;
            self.controller.ParentWindow(&mut parent).ok()?;
            if parent != self.parent
                || !visible.as_bool()
                || !IsWindowVisible(parent).as_bool()
                || IsIconic(GetAncestor(parent, GA_ROOT)).as_bool()
            {
                return None;
            }
            let profile = self.core.cast::<ICoreWebView2_13>().ok()?.Profile().ok()?;
            WindowsPasswordManager::Host
                .verify(&profile.cast().ok()?, &self.core)
                .ok()?;
            self.core.Source(&mut source).ok()?;
        }
        Some(take_pwstr(source))
    }

    pub fn retire(&self) {
        let operation = self.operation.take();
        if let Some(op) = operation {
            op.retire();
        }
    }

    pub fn reset(&self) {
        self.document.set(Document::NotReady);
        self.retire();
    }

    pub fn navigation_started(&self) {
        if self.document.get() != Document::NotReady {
            self.document.set(Document::Navigating);
        }
        self.retire();
    }

    pub fn navigation_finished(&self, loaded: bool) {
        // Only the matching completion reaches here. ContentLoading, even
        // for an error page, and loss of the main renderer both call reset().
        if loaded || self.document.get() == Document::Navigating {
            self.document.set(Document::Ready);
        }
    }

    // A fragment or a history entry can change without NavigationStarting.
    // Reopen admission only if a previously ready document is still current.
    pub fn source_changed(&self) {
        self.retire();
        if self.document.get() == Document::NavigationQueued {
            self.document.set(Document::Ready);
        }
    }

    pub fn before_command(&self, command: &WebViewCommand) -> bool {
        if matches!(command, WebViewCommand::Focus | WebViewCommand::Blur) {
            return false;
        }
        self.retire();
        if self.document.get() != Document::Ready {
            return false;
        }
        let mut available = BOOL::default();
        match command {
            WebViewCommand::GoBack => {
                unsafe { self.core.CanGoBack(&mut available) }.is_err() || available.as_bool()
            }
            WebViewCommand::GoForward => {
                unsafe { self.core.CanGoForward(&mut available) }.is_err() || available.as_bool()
            }
            WebViewCommand::LoadUrl(_) | WebViewCommand::Reload => true,
            _ => false,
        }
    }

    pub fn navigation_queued(&self) {
        if self.document.get() == Document::Ready {
            self.document.set(Document::NavigationQueued);
        }
    }

    #[cfg(feature = "password-autosave")]
    pub fn set_delegate(&self, delegate: Option<Rc<dyn PasswordSaveDelegate>>) {
        if let Some(op) = self.operation.borrow().as_ref() {
            op.revoke();
        }
        self.delegate.replace(delegate);
    }

    pub fn update(&self) {
        let Some(op) = self.operation.borrow().clone() else {
            return;
        };
        if !op.pending() || !op.active() {
            self.retire();
        } else {
            #[cfg(feature = "password-autosave")]
            if matches!(*op.phase.borrow(), Phase::Done(Ok(()))) {
                let delegate = self.delegate.borrow().clone();
                if let (Some(delegate), Some(review)) = (delegate, op.review.take()) {
                    delegate.request_password_save(review);
                }
            }
        }
    }

    pub(super) fn pending_choice(&self) -> Option<std::sync::Weak<()>> {
        let op = self.operation.borrow().clone()?;
        if !op.active() {
            return None;
        }
        if !op.vault_window_active(self) {
            op.retire();
            return None;
        }
        let phase = op.phase.borrow();
        match &*phase {
            Phase::Offered(target) => Some(Arc::downgrade(&target.live)),
            _ => None,
        }
    }

    pub fn request(self: &Rc<Self>, vault_window: Option<HWND>) -> PasswordAutofillFuture {
        if self.operation.borrow().as_ref().is_some_and(|operation| {
            matches!(
                *operation.phase.borrow(),
                Phase::Checking(..) | Phase::Writing
            )
        }) {
            return Box::pin(ready(Err(Error::Busy)));
        }
        self.retire();
        let Some(source) = self.source() else {
            return Box::pin(ready(Err(Error::NotReady)));
        };
        let Some(origin) = SiteDataOrigin::parse(&source)
            .ok()
            .map(|origin| origin.serialize())
            .filter(|origin| origin.starts_with("https://"))
        else {
            return Box::pin(ready(Ok(None)));
        };
        let op = Rc::new(Operation {
            session: Rc::downgrade(self),
            vault_window,
            source,
            origin,
            events: Cell::default(),
            phase: RefCell::new(Phase::Inspecting),
            waker: Cell::default(),
            #[cfg(feature = "password-autosave")]
            eligible: Cell::new(self.delegate.borrow().is_some()),
            #[cfg(feature = "password-autosave")]
            review: Cell::default(),
            #[cfg(feature = "password-autosave")]
            revocation: RefCell::default(),
        });
        self.operation.replace(Some(op.clone()));
        op.inspect();
        let pending = Pending(op);
        let handle = self.handle;
        Box::pin(async move {
            let origin = poll_fn(|cx| match &*pending.0.phase.borrow() {
                Phase::Offered(_) => Poll::Ready(Ok(Some(pending.0.origin.clone()))),
                Phase::NoMatch => Poll::Ready(Ok(None)),
                Phase::Rejected(error) => Poll::Ready(Err(*error)),
                _ => {
                    pending.0.waker.set(Some(cx.waker().clone()));
                    Poll::Pending
                }
            })
            .await?;
            Ok(origin
                .map(|origin| choice(handle, origin, move |user, pass| pending.fill(user, pass))))
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.retire();
    }
}

#[derive(PartialEq)]
struct Frame {
    id: String,
    loader: String,
}

// This remote function closes over the original form and input nodes. The
// page cannot name it. Dismissal and completion both release the reference.
struct Target {
    // Storage workers can observe retirement without accessing the WebView.
    live: Arc<()>,
    session: Weak<Session>,
    frame: Frame,
    context: String,
    object: String,
}

impl Drop for Target {
    fn drop(&mut self) {
        if let Some(session) = self.session.upgrade() {
            devtools::call(
                &session.core,
                w!("Runtime.releaseObject"),
                json!({"objectId": self.object}),
                |_| {},
            );
        }
    }
}

enum Phase {
    Inspecting,
    Offered(Target),
    NoMatch,
    Rejected(Error),
    Checking(Target, String, String),
    Writing,
    Done(Result<(), WriteError>),
}

struct Operation {
    session: Weak<Session>,
    vault_window: Option<HWND>,
    source: String,
    origin: String,
    events: Cell<Option<Rc<Events>>>,
    phase: RefCell<Phase>,
    waker: Cell<Option<Waker>>,
    #[cfg(feature = "password-autosave")]
    eligible: Cell<bool>,
    #[cfg(feature = "password-autosave")]
    review: Cell<Option<PasswordSaveRequest>>,
    #[cfg(feature = "password-autosave")]
    revocation: RefCell<Option<Revocation>>,
}

impl Operation {
    fn pending(&self) -> bool {
        match *self.phase.borrow() {
            #[cfg(feature = "password-autosave")]
            Phase::Done(Ok(())) => self
                .revocation
                .borrow()
                .as_ref()
                .is_some_and(Revocation::is_pending),
            Phase::NoMatch | Phase::Rejected(_) | Phase::Done(_) => false,
            _ => true,
        }
    }

    fn active(&self) -> bool {
        self.session
            .upgrade()
            .and_then(|session| session.source())
            .as_ref()
            == Some(&self.source)
    }

    // A visible view can lose the foreground after the storage worker
    // returns. Check at release, not during the system's own prompt.
    fn vault_window_active(&self, session: &Session) -> bool {
        let Some(window) = self.vault_window else {
            return true;
        };
        // SAFETY: Both queries only return window handles. A missing root
        // or a reparented view must not inherit the original authorization.
        let root = unsafe { GetAncestor(session.parent, GA_ROOT) };
        let foreground = unsafe { GetForegroundWindow() };
        #[cfg(all(test, feature = "password-autosave"))]
        let foreground = super::password_tests::FOREGROUND
            .get()
            .unwrap_or(foreground);
        !window.0.is_null() && root == window && foreground == window
    }

    fn transition(&self, phase: Phase) {
        self.events.take();
        self.phase.replace(phase);
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }

    #[cfg(feature = "password-autosave")]
    fn revoke(&self) {
        self.eligible.set(false);
        self.revocation.take();
        self.review.take();
    }

    fn retire(&self) {
        #[cfg(feature = "password-autosave")]
        self.revoke();
        let next = match *self.phase.borrow() {
            Phase::Inspecting | Phase::Offered(_) => Phase::Rejected(Error::Invalidated),
            Phase::Checking(..) => Phase::Done(Err(WriteError::Stale)),
            Phase::Writing => Phase::Done(Err(WriteError::Unknown)),
            _ => return,
        };
        self.transition(next);
    }

    fn frame(&self, tree: &Value) -> Option<Frame> {
        let frame = &tree["frameTree"]["frame"];
        let url = frame["url"].as_str()?;
        let fragment = frame["urlFragment"].as_str().unwrap_or_default();
        if frame.get("parentId").is_some()
            || frame["securityOrigin"] != self.origin
            || self.source.strip_prefix(url) != Some(fragment)
        {
            return None;
        }
        Some(Frame {
            id: frame["id"].as_str().filter(|s| !s.is_empty())?.into(),
            loader: frame["loaderId"].as_str().filter(|s| !s.is_empty())?.into(),
        })
    }

    fn discover(
        self: &Rc<Self>,
        method: PCWSTR,
        params: Value,
        callback: impl FnOnce(&Rc<Self>, &Rc<Session>, Value) + 'static,
    ) {
        let Some(session) = self.session.upgrade() else {
            return self.retire();
        };
        let weak = Rc::downgrade(self);
        devtools::call(&session.core, method, params, move |reply| {
            let Some(op) = weak.upgrade() else { return };
            if !matches!(*op.phase.borrow(), Phase::Inspecting) {
                return;
            }
            let Some(session) = op.session.upgrade().filter(|_| op.active()) else {
                return op.retire();
            };
            match reply {
                Some(value) => callback(&op, &session, value),
                None => op.transition(Phase::Rejected(Error::Unsupported)),
            }
        });
    }

    fn inspect(self: &Rc<Self>) {
        self.discover(w!("Page.getFrameTree"), json!({}), |op, session, tree| {
            let Some(frame) = op.frame(&tree) else {
                return op.retire();
            };
            let Ok(events) = session.contexts.listen(&session.core) else {
                return op.transition(Phase::Rejected(Error::Unsupported));
            };
            op.events.set(Some(events));
            op.discover(w!("Runtime.enable"), json!({}), move |op, _, _| {
                let params = json!({"frameId": frame.id, "worldName": WORLD});
                op.discover(
                    w!("Page.createIsolatedWorld"),
                    params,
                    move |op, _, result| {
                        let Some(id) = result["executionContextId"].as_u64() else {
                            return op.transition(Phase::Rejected(Error::Unsupported));
                        };
                        op.bind(frame, id);
                    },
                );
            });
        });
    }

    fn bind(self: &Rc<Self>, frame: Frame, id: u64) {
        self.discover(
            w!("Page.getFrameTree"),
            json!({}),
            move |op, session, tree| {
                if op.frame(&tree).as_ref() != Some(&frame) {
                    return op.retire();
                }
                let Some(context) = op
                    .events
                    .take()
                    .and_then(|e| e.unique(WORLD, &frame.id, id))
                else {
                    return op.transition(Phase::Rejected(Error::Unsupported));
                };
                let params = json!({
                    "uniqueContextId": context, "functionDeclaration": RECOGNIZE, "silent": true,
                    "arguments": [{"value": op.source}, {"value": op.origin}]
                });
                let weak = Rc::downgrade(op);
                let owner = op.session.clone();
                devtools::call(
                    &session.core,
                    w!("Runtime.callFunctionOn"),
                    params,
                    move |reply| {
                        let value = reply.unwrap_or_default();
                        let result = &value["result"];
                        let target =
                            result["objectId"]
                                .as_str()
                                .filter(|id| !id.is_empty())
                                .map(|id| Target {
                                    live: Arc::new(()),
                                    session: owner,
                                    context,
                                    frame,
                                    object: id.into(),
                                });
                        let Some(op) = weak.upgrade() else { return };
                        if !matches!(*op.phase.borrow(), Phase::Inspecting) {
                            return;
                        }
                        if !op.active() {
                            return op.retire();
                        }
                        let phase = match target {
                            _ if value.get("exceptionDetails").is_some() => {
                                Phase::Rejected(Error::Failed)
                            }
                            Some(target) if result["type"] == "function" => Phase::Offered(target),
                            None if result["value"] == "none" => Phase::NoMatch,
                            _ => Phase::Rejected(Error::Failed),
                        };
                        op.transition(phase);
                    },
                );
            },
        );
    }

    fn write(self: &Rc<Self>, tree: Option<Value>) {
        if !matches!(*self.phase.borrow(), Phase::Checking(..)) {
            return;
        }
        let Some(session) = self.session.upgrade().filter(|_| self.active()) else {
            return self.retire();
        };
        let Phase::Checking(target, user, pass) = self.phase.replace(Phase::Writing) else {
            return;
        };
        if tree.as_ref().and_then(|tree| self.frame(tree)).as_ref() != Some(&target.frame)
            || !self.vault_window_active(&session)
        {
            return self.transition(Phase::Done(Err(WriteError::Stale)));
        }
        let params = json!({
            "uniqueContextId": target.context,
            "functionDeclaration": "(write, u, p) => write(u, p)",
            "arguments": [{"objectId": target.object}, {"value": user}, {"value": pass}],
            "silent": true, "returnByValue": true
        });
        // Move only the app's original pair into a revocable review. It stays
        // private until a complete write and a separate Runtime update.
        #[cfg(feature = "password-autosave")]
        if self.eligible.get() {
            let (review, revoke) = offer(session.handle, self.origin.clone(), user, pass);
            self.review.set(Some(review));
            self.revocation.replace(Some(revoke));
        }
        let weak = Rc::downgrade(self);
        devtools::call(
            &session.core,
            w!("Runtime.callFunctionOn"),
            params,
            move |reply| {
                drop(target);
                let Some(op) = weak.upgrade() else { return };
                if !matches!(*op.phase.borrow(), Phase::Writing) {
                    return;
                }
                if !op.active() {
                    return op.retire();
                }
                let status = reply
                    .as_ref()
                    .filter(|v| v.get("exceptionDetails").is_none())
                    .and_then(|v| v["result"]["value"].as_str());
                let result = match status {
                    Some("filled") => Ok(()),
                    Some("partial") => Err(WriteError::Partial),
                    Some("stale") => Err(WriteError::Stale),
                    _ => Err(WriteError::Unknown),
                };
                #[cfg(feature = "password-autosave")]
                if result.is_err() {
                    op.revoke()
                }
                op.transition(Phase::Done(result));
            },
        );
    }
}

// Moves from recognition to the one-use choice. Once fill() has been called,
// the view owns the write even when the caller discards the result.
struct Pending(Rc<Operation>);

impl Drop for Pending {
    fn drop(&mut self) {
        if matches!(
            *self.0.phase.borrow(),
            Phase::Inspecting | Phase::Offered(_)
        ) {
            self.0.retire();
        }
    }
}

impl Pending {
    fn fill(self, user: &str, pass: &str) -> WriteFuture {
        let op = self.0.clone();
        let Some(session) = op.session.upgrade().filter(|_| op.active()) else {
            return Box::pin(ready(Err(WriteError::Stale)));
        };
        if !matches!(*op.phase.borrow(), Phase::Offered(_)) {
            return Box::pin(ready(Err(WriteError::Stale)));
        }
        let Phase::Offered(target) = op.phase.replace(Phase::Inspecting) else {
            unreachable!("the main-thread choice was just checked");
        };
        op.phase
            .replace(Phase::Checking(target, user.into(), pass.into()));
        let weak = Rc::downgrade(&op);
        devtools::call(
            &session.core,
            w!("Page.getFrameTree"),
            json!({}),
            move |tree| {
                if let Some(op) = weak.upgrade() {
                    op.write(tree);
                }
            },
        );
        Box::pin(poll_fn(move |cx| match *op.phase.borrow() {
            Phase::Done(result) => Poll::Ready(result),
            _ => {
                op.waker.set(Some(cx.waker().clone()));
                Poll::Pending
            }
        }))
    }
}
