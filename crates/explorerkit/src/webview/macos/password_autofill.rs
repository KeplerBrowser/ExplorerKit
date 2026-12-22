//! One native reply to the invocation that found the fields. No second evaluation
//! can accidentally send credentials to a newly loaded document.
use std::{
    cell::{Cell, RefCell},
    future::{poll_fn, ready},
    ptr,
    rc::{Rc, Weak},
    task::{Poll, Waker},
};

use block2::{DynBlock, RcBlock};
use explorerkit_embedder::password_autofill::WriteFuture;
use objc2::{
    define_class, msg_send,
    rc::{Retained, Weak as NativeWeak},
    runtime::{AnyClass, AnyObject, ProtocolObject},
    ClassType, DefinedClass, MainThreadOnly, Message,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_web_kit::{
    WKContentWorld, WKScriptMessage, WKScriptMessageHandlerWithReply, WKUserContentController,
    WKWebView,
};
use url::Url;

use super::SystemCallbackSink;
use crate::{
    PasswordAutofillError as Error, PasswordAutofillFuture,
    PasswordAutofillWriteError as WriteError, WebViewHandle,
};

const NAME: &str = "explorerkitPasswordAutofill";
type Reply = RcBlock<dyn Fn(*mut AnyObject, *mut NSString)>;

enum Phase {
    Inspecting,
    Offered(String, Reply),
    Writing,
    NoMatch,
    Rejected(Error),
    Done(Result<(), WriteError>),
}

struct Operation {
    view: NativeWeak<WKWebView>,
    world: Retained<WKContentWorld>,
    phase: RefCell<Phase>,
    waker: Cell<Option<Waker>>,
    #[cfg(feature = "webkit-automation")]
    credentials_released: Rc<Cell<bool>>,
}

impl Operation {
    fn transition(&self, next: Phase) {
        // WebKit owns the handler. Remove it as soon as the operation ends,
        // even if the host retains a stale choice or never makes another request.
        let finished = !matches!(next, Phase::Offered(..));
        let previous = self.phase.replace(next);
        if finished {
            if let Some(view) = self.view.load() {
                // SAFETY: This operation owns the only registration in this world.
                unsafe {
                    view.configuration()
                        .userContentController()
                        .removeScriptMessageHandlerForName_contentWorld(
                            &NSString::from_str(NAME),
                            &self.world,
                        );
                }
            }
        }
        if let Phase::Offered(_, reply) = previous {
            reply.call((ptr::null_mut(), ptr::null_mut()));
        }
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }

    fn retire(&self) {
        let next = match *self.phase.borrow() {
            Phase::Inspecting | Phase::Offered(..) => Phase::Rejected(Error::Invalidated),
            Phase::Writing => Phase::Done(Err(WriteError::Unknown)),
            _ => return,
        };
        self.transition(next);
    }

    fn complete(&self, result: Option<&str>) {
        let next = match *self.phase.borrow() {
            Phase::Inspecting if result == Some("none") => Phase::NoMatch,
            Phase::Inspecting | Phase::Offered(..) => Phase::Rejected(Error::Failed),
            Phase::Writing => Phase::Done(match result {
                Some("filled") => Ok(()),
                Some("stale") => Err(WriteError::Stale),
                Some("partial") => Err(WriteError::Partial),
                _ => Err(WriteError::Unknown),
            }),
            _ => return,
        };
        self.transition(next);
    }

    fn origin(&self, message: &WKScriptMessage) -> Option<String> {
        let view = self.view.load()?;
        // SAFETY: WebKit lends this message and the originating frame on AppKit.
        let (security, body) = unsafe {
            let frame = message.frameInfo();
            if !frame.isMainFrame()
                || !ptr::eq(&*message.webView()?, &*view)
                || !ptr::eq(&*frame.webView()?, &*view)
                || !ptr::eq(&*message.world(), &*self.world)
            {
                return None;
            }
            (
                frame.securityOrigin(),
                message.body().downcast::<NSString>().ok()?,
            )
        };
        let origin = current_origin(&view)?;
        let url = Url::parse(&origin).ok()?;
        // WebKit uses zero for an omitted port. The URL supplies the canonical
        // serialization only after the native security origin agrees.
        let matches = unsafe {
            security.protocol().to_string() == "https"
                && security.host().to_string() == url.host_str()?
                && match security.port() {
                    0 => url.port().is_none(),
                    port => u16::try_from(port).ok() == url.port_or_known_default(),
                }
        };
        (matches && body.to_string() == origin).then_some(origin)
    }
}

fn current_origin(view: &WKWebView) -> Option<String> {
    // SAFETY: The caller holds a live view on AppKit.
    let url = unsafe { view.URL()? }.absoluteString()?;
    let url = Url::parse(&url.to_string()).ok()?;
    (url.scheme() == "https" && url.has_host()).then(|| url.origin().ascii_serialization())
}

// The view owns the session even if the caller discards a submitted result.
// An outstanding choice cannot keep the native view alive.
pub(in crate::webview) struct Session(Rc<Operation>);

#[cfg(feature = "webkit-automation")]
impl Session {
    pub(super) fn pending_choice(&self) -> bool {
        matches!(
            *self.0.phase.borrow(),
            Phase::Inspecting | Phase::Offered(..)
        )
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.0.retire();
    }
}

impl SystemCallbackSink {
    pub(in crate::webview) fn retire_password_autofill(&self) {
        let session = self
            .callbacks
            .borrow_mut()
            .views
            .get_mut(&self.target)
            .and_then(|state| state.password_autofill.take());
        // Reply and wake outside the registry borrow.
        drop(session);
    }
}

// Moves from the recognition future into the one-use choice.
struct Pending(Rc<Operation>);

impl Drop for Pending {
    fn drop(&mut self) {
        if matches!(
            *self.0.phase.borrow(),
            Phase::Inspecting | Phase::Offered(..)
        ) {
            self.0.retire();
        }
    }
}

impl Pending {
    fn fill(self, username: &str, password: &str) -> WriteFuture {
        let op = self.0.clone();
        let valid = op.view.load().is_some_and(|view| {
            matches!(&*op.phase.borrow(), Phase::Offered(origin, _) if current_origin(&view).as_ref() == Some(origin))
                && !view.isHiddenOrHasHiddenAncestor()
                && !unsafe { view.isLoading() }
        });
        if !valid {
            return Box::pin(ready(Err(WriteError::Stale)));
        }
        let Phase::Offered(_, reply) = op.phase.replace(Phase::Writing) else {
            unreachable!("the main-thread choice was just checked");
        };
        let values = NSArray::from_slice(&[
            &*NSString::from_str(username),
            &*NSString::from_str(password),
        ]);
        #[cfg(feature = "webkit-automation")]
        op.credentials_released.set(true);
        reply.call((Retained::as_ptr(&values).cast_mut().cast(), ptr::null_mut()));
        Box::pin(poll_fn(move |cx| match *op.phase.borrow() {
            Phase::Done(result) => Poll::Ready(result),
            _ => {
                op.waker.set(Some(cx.waker().clone()));
                Poll::Pending
            }
        }))
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<Operation>]
    struct PasswordAutofillHandler;

    unsafe impl NSObjectProtocol for PasswordAutofillHandler {}

    unsafe impl WKScriptMessageHandlerWithReply for PasswordAutofillHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:replyHandler:))]
        fn receive(&self, _: &WKUserContentController, message: &WKScriptMessage,
                   reply: &DynBlock<dyn Fn(*mut AnyObject, *mut NSString)>) {
            // A transition can unregister this handler before the callback returns.
            let _handler = self.retain();
            if let Some(op) = self.ivars().upgrade() {
                if matches!(*op.phase.borrow(), Phase::Inspecting) {
                    if let Some(origin) = op.origin(message) {
                        op.transition(Phase::Offered(origin, reply.copy()));
                        return;
                    }
                    op.transition(Phase::NoMatch);
                }
            }
            reply.call((ptr::null_mut(), ptr::null_mut()));
        }
    }
);

pub(super) fn unavailable(error: Error) -> PasswordAutofillFuture {
    Box::pin(ready(Err(error)))
}

pub(super) fn request(
    handle: WebViewHandle,
    view: &WKWebView,
    sink: &SystemCallbackSink,
) -> PasswordAutofillFuture {
    {
        let callbacks = sink.callbacks.borrow();
        let state = &callbacks.views[&sink.target];
        if state
            .password_autofill
            .as_ref()
            .is_some_and(|session| matches!(*session.0.phase.borrow(), Phase::Writing))
        {
            return unavailable(Error::Busy);
        }
        if !state.document_ready {
            return unavailable(Error::NotReady);
        }
    }
    sink.retire_password_autofill();
    if view.isHiddenOrHasHiddenAncestor() || unsafe { view.isLoading() } {
        return unavailable(Error::NotReady);
    }
    if current_origin(view).is_none() {
        return Box::pin(ready(Ok(None)));
    }
    // The SDK's objc2 bindings predate the public macOS 27 world factory.
    let Some(class) = AnyClass::get(c"WKContentWorldConfiguration") else {
        return unavailable(Error::Unsupported);
    };
    // SAFETY: macOS 27 was checked before admission. These public selectors
    // create a fresh unnameable application world. No page-world capabilities.
    let world: Retained<WKContentWorld> = unsafe {
        let config: Retained<NSObject> = msg_send![class, new];
        let _: () = msg_send![&*config, setInspectable: false];
        msg_send![WKContentWorld::class(), worldWithConfiguration: &*config]
    };
    let op = Rc::new(Operation {
        view: NativeWeak::new(view),
        world,
        phase: RefCell::new(Phase::Inspecting),
        waker: Cell::default(),
        #[cfg(feature = "webkit-automation")]
        credentials_released: sink.callbacks.borrow().views[&sink.target]
            .automation
            .credentials_released
            .clone(),
    });
    let handler = PasswordAutofillHandler::alloc(view.mtm()).set_ivars(Rc::downgrade(&op));
    // SAFETY: Initialize the just-allocated main-thread handler.
    let handler: Retained<PasswordAutofillHandler> = unsafe { msg_send![super(handler), init] };
    let weak = Rc::downgrade(&op);
    let completion = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
        if let Some(op) = weak.upgrade() {
            // SAFETY: WebKit lends its result for this callback. Ignore all
            // error text and only accept the script's fixed status strings.
            let status = if error.is_null() {
                unsafe { value.as_ref() }
                    .and_then(|v| v.downcast_ref::<NSString>())
                    .map(|s| s.to_string())
            } else {
                None
            };
            op.complete(status.as_deref());
        }
    });
    sink.callbacks
        .borrow_mut()
        .views
        .get_mut(&sink.target)
        .unwrap()
        .password_autofill = Some(Session(op.clone()));
    // SAFETY: AppKit owns the live view. WebKit retains the handler and copies
    // the completion. A nil frame addresses only the main document.
    unsafe {
        view.configuration()
            .userContentController()
            .addScriptMessageHandlerWithReply_contentWorld_name(
                ProtocolObject::from_ref(&*handler),
                &op.world,
                &NSString::from_str(NAME),
            );
        view.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &NSString::from_str(concat!(
                "\"use strict\";\n",
                include_str!("login_form.js"),
                include_str!("password_autofill.js")
            )),
            None,
            None,
            &op.world,
            Some(&completion),
        );
    }
    let pending = Pending(op);
    Box::pin(async move {
        let origin = poll_fn(|cx| match &*pending.0.phase.borrow() {
            Phase::Offered(origin, _) => Poll::Ready(Ok(Some(origin.clone()))),
            Phase::NoMatch => Poll::Ready(Ok(None)),
            Phase::Rejected(error) => Poll::Ready(Err(*error)),
            _ => {
                pending.0.waker.set(Some(cx.waker().clone()));
                Poll::Pending
            }
        })
        .await?;
        Ok(origin.map(|origin| {
            explorerkit_embedder::password_autofill::choice(handle, origin, move |user, pass| {
                pending.fill(user, pass)
            })
        }))
    })
}
