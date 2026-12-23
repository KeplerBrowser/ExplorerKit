//! Password-manager offers for an explicitly enabled system view.
//! Only a qualifying native submission can create a review. A response is
//! useful for timing that review but cannot establish authentication.
use std::{ptr, rc::Rc};

use block2::{DynBlock, RcBlock};
use explorerkit_embedder::password_save::{offer, Revocation};
use objc2::{
    msg_send,
    rc::{Retained, Weak},
    runtime::{AnyClass, AnyObject},
    sel, ClassType, Message,
};
use objc2_foundation::{NSDictionary, NSError, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_web_kit::{
    WKContentWorld, WKFrameInfo, WKNavigation, WKNavigationAction, WKNavigationType, WKWebView,
};
use url::Url;

use super::SystemCallbackSink;
use crate::{PasswordSaveDelegate, PasswordSaveError as Error, PasswordSaveRequest, WebViewHandle};

const PREPARE: &str = concat!(
    "(() => {\n\"use strict\";\n",
    include_str!("login_form.js"),
    include_str!("password_save.js"),
    "\n})()"
);

/// A form submission can survive its own navigation, even on a same-URL POST.
/// Another navigation before it finishes retires the attempt.
struct Attempt {
    navigation: Retained<WKNavigation>,
    origin: String,
    destination: Url,
    review: Option<PasswordSaveRequest>,
    revoke: Option<Revocation>,
    finished: bool,
}

pub(in crate::webview) struct Session {
    handle: WebViewHandle,
    view: Weak<WKWebView>,
    delegate: Rc<dyn PasswordSaveDelegate>,
    world: Retained<WKContentWorld>,
    input: Retained<NSObject>,
    attempt: Option<Attempt>,
    /// The last review the host received, and its origin. Other pages of that origin leave
    /// it answerable. Leaving the origin retires it, as does a form POST from any page with
    /// a password field: the person may be correcting the password under review.
    delivered: Option<(String, Revocation)>,
}

fn same_origin(origin: &str, location: &str) -> bool {
    Url::parse(location).is_ok_and(|url| url.origin().ascii_serialization() == origin)
}

fn url(value: &NSURL) -> Option<Url> {
    let parsed = Url::parse(&value.absoluteString()?.to_string()).ok()?;
    (parsed.scheme() == "https"
        && parsed.has_host()
        && parsed.username().is_empty()
        && parsed.password().is_none())
    .then_some(parsed)
}

fn main_frame_matches(view: &WKWebView, frame: &WKFrameInfo, site: &Url) -> bool {
    // SAFETY: These are the view and frame WebKit lends on the main thread.
    unsafe {
        let origin = frame.securityOrigin();
        frame.isMainFrame()
            && frame.webView().is_some_and(|v| ptr::eq(&*v, view))
            && origin.protocol().to_string() == "https"
            && Some(origin.host().to_string().as_str()) == site.host_str()
            && match origin.port() {
                0 => site.port().is_none(),
                port => u16::try_from(port).ok() == site.port_or_known_default(),
            }
    }
}

fn input_delegate(view: &WKWebView) -> Option<Retained<NSObject>> {
    // SAFETY: Availability checked before registration. Never replace another owner.
    unsafe { msg_send![view, _inputDelegate] }
}

impl Session {
    fn owns(&self, view: &WKWebView) -> bool {
        self.view.load().is_some_and(|v| ptr::eq(&*v, view))
            && input_delegate(view).is_some_and(|d| ptr::eq(&*d, &*self.input))
    }

    fn observe(&self, view: &WKWebView) {
        // SAFETY: Use only the main document and this registration's isolated
        // world. Reinstall after commit, including on a restored document.
        unsafe {
            if self.owns(view) && view.URL().and_then(|u| url(&u)).is_some() {
                view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(PREPARE),
                    None,
                    &self.world,
                    None,
                );
            }
        }
    }

    /// Retire an attempt that is still loading. A finished one ends by delivery or by
    /// leaving its origin.
    pub(in crate::webview) fn reset(&mut self) {
        self.attempt.take_if(|a| !a.finished);
    }

    pub(in crate::webview) fn location_changed(&mut self, location: &str) {
        self.attempt
            .take_if(|a| a.finished && !same_origin(&a.origin, location));
        self.delivered
            .take_if(|(origin, _)| !same_origin(origin, location));
    }

    pub(in crate::webview) fn start(&mut self, navigation: Option<&NSObject>) {
        if self
            .attempt
            .as_ref()
            .is_some_and(|a| !navigation.is_some_and(|n| ptr::eq(n, &**a.navigation)))
        {
            self.reset();
        }
    }

    /// `loaded` is the URL a successful document committed. Anything but the submission's
    /// own destination is a redirect, whose result says nothing about the login.
    pub(in crate::webview) fn finish(&mut self, navigation: &NSObject, loaded: Option<&str>) {
        if let Some(a) = self
            .attempt
            .as_mut()
            .filter(|a| ptr::eq(navigation, &**a.navigation))
        {
            if a.review.is_some() && loaded == Some(a.destination.as_str()) {
                a.finished = true;
            } else {
                self.reset();
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.attempt = None;
        self.delivered = None;
        if let Some(view) = self.view.load() {
            // SAFETY: Remove only our own delegate. Releasing a weak delegate
            // alone leaves WebKit's form notifications enabled on macOS 27.
            unsafe {
                if self.owns(&view) {
                    let _: () = msg_send![&*view, _setInputDelegate: ptr::null::<NSObject>()];
                }
                view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str("globalThis.stopReview?.()"),
                    None,
                    &self.world,
                    None,
                );
            }
        }
    }
}

pub(super) fn enable(
    sink: &SystemCallbackSink,
    handle: WebViewHandle,
    view: &WKWebView,
    delegate: Rc<dyn PasswordSaveDelegate>,
) -> Result<(), Error> {
    let class = AnyClass::get(c"WKContentWorldConfiguration").ok_or(Error::Unsupported)?;
    if !view.respondsToSelector(sel!(_inputDelegate))
        || !view.respondsToSelector(sel!(_setInputDelegate:))
    {
        return Err(Error::Unsupported);
    }
    sink.disable_password_save();
    if input_delegate(view).is_some() {
        return Err(Error::Busy);
    }
    let input = NSObject::new();
    // SAFETY: macOS 27+ on the main thread. The private slot is weak. The
    // retained object has no callbacks. Only WKNavigationDelegate receives
    // submission notifications. The world is fresh, unnamed and noninspectable.
    let world = unsafe {
        let config: Retained<NSObject> = msg_send![class, new];
        let _: () = msg_send![&*config, setInspectable: false];
        let world: Retained<WKContentWorld> =
            msg_send![WKContentWorld::class(), worldWithConfiguration: &*config];
        let _: () = msg_send![view, _setInputDelegate: &*input];
        world
    };
    let session = Session {
        handle,
        delegate,
        input,
        world,
        view: Weak::new(view),
        attempt: None,
        delivered: None,
    };
    if !session.owns(view) {
        return Err(Error::Unsupported);
    }
    session.observe(view);
    let mut callbacks = sink.callbacks.borrow_mut();
    let state = callbacks
        .views
        .get_mut(&sink.target)
        .ok_or(Error::UnknownWebView)?;
    state.password_save = Some(session);
    Ok(())
}

impl SystemCallbackSink {
    pub(in crate::webview) fn disable_password_save(&self) {
        let session = self
            .callbacks
            .borrow_mut()
            .views
            .get_mut(&self.target)
            .and_then(|s| s.password_save.take());
        drop(session);
    }

    fn with_save<T>(&self, f: impl FnOnce(&mut Session) -> Option<T>) -> Option<T> {
        self.callbacks
            .borrow_mut()
            .views
            .get_mut(&self.target)?
            .password_save
            .as_mut()
            .and_then(f)
    }

    pub(in crate::webview) fn observe_login(&self, view: &WKWebView) {
        self.with_save(|s| {
            s.observe(view);
            Some(())
        });
    }

    pub(in crate::webview) fn save_action(&self, view: &WKWebView, action: &WKNavigationAction) {
        self.with_save(|s| {
            // SAFETY: The action is borrowed during native navigation policy.
            // mainFrameNavigation is public on macOS 27 and nil for subframes.
            unsafe {
                if action.navigationType() != WKNavigationType::FormSubmitted
                    || !s.owns(view)
                    || view.isHiddenOrHasHiddenAncestor()
                {
                    return None;
                }
                let request = action.request();
                let destination = url(&*request.URL()?)?;
                if request.HTTPMethod()?.to_string() != "POST"
                    || !main_frame_matches(view, &*action.sourceFrame()?, &destination)
                    || !main_frame_matches(view, &*action.targetFrame()?, &destination)
                    || url(&*view.URL()?)?.origin() != destination.origin()
                {
                    return None;
                }
                let navigation: Option<Retained<WKNavigation>> =
                    msg_send![action, mainFrameNavigation];
                s.attempt = Some(Attempt {
                    navigation: navigation?,
                    origin: destination.origin().ascii_serialization(),
                    destination,
                    review: None,
                    revoke: None,
                    finished: false,
                });
                Some(())
            }
        });
    }

    pub(in crate::webview) fn submit_login(
        &self,
        view: &WKWebView,
        info: &NSObject,
        resume: &DynBlock<dyn Fn()>,
    ) {
        let Some((world, navigation)) = self.with_save(|s| {
            let a = s.attempt.as_ref()?;
            if a.review.is_some() || !s.owns(view) || view.isHiddenOrHasHiddenAncestor() {
                return None;
            }
            // SAFETY: WKFormInfo's public properties, available since macOS 27.
            let (source, target, destination, method): (
                Retained<WKFrameInfo>,
                Retained<WKFrameInfo>,
                Retained<NSURL>,
                Retained<NSString>,
            ) = unsafe {
                (
                    msg_send![info, sourceFrame],
                    msg_send![info, targetFrame],
                    msg_send![info, submissionURL],
                    msg_send![info, httpMethod],
                )
            };
            (main_frame_matches(view, &source, &a.destination)
                && main_frame_matches(view, &target, &a.destination)
                && method.to_string() == "POST"
                && url(&destination)? == a.destination)
                .then(|| (s.world.clone(), a.navigation.clone()))
        }) else {
            resume.call(());
            return;
        };

        let sink = self.clone();
        let info = info.retain();
        let resume = resume.copy();
        let reply = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            // SAFETY: WebKit lends the isolated world's result during completion.
            let reply = unsafe { value.as_ref() }
                .and_then(|v| v.downcast_ref::<NSString>())
                .map(|v| v.to_string());
            // Only a page that answered and holds no password leaves the last review alone.
            if !error.is_null() || reply.is_some() {
                sink.with_save(|s| s.delivered.take());
            }
            if error.is_null() {
                let metadata =
                    reply.and_then(|reply| serde_json::from_str::<[String; 4]>(&reply).ok());
                if let Some([origin, destination, username, password]) = metadata {
                    sink.with_save(|s| {
                        let view = s.view.load()?;
                        if !s.owns(&view) || view.isHiddenOrHasHiddenAncestor() {
                            return None;
                        }
                        let a = s.attempt.as_mut()?;
                        if !ptr::eq(&*navigation, &*a.navigation)
                            || a.review.is_some()
                            || origin != a.origin
                            || destination != a.destination.as_str()
                            || username.is_empty()
                            || password.is_empty()
                            || username == password
                        {
                            return None;
                        }
                        // SAFETY: Only these two named roles from the same native submission
                        // are eligible. Never enumerate, retain or serialize the form map.
                        let values: Retained<NSDictionary<NSString, NSString>> =
                            unsafe { msg_send![&*info, formValues] };
                        let user = values.objectForKey(&NSString::from_str(&username))?;
                        let pass = values.objectForKey(&NSString::from_str(&password))?;
                        if user.length() == 0 || pass.length() == 0 {
                            return None;
                        }
                        let (request, revoke) =
                            offer(s.handle, origin, user.to_string(), pass.to_string());
                        a.review = Some(request);
                        a.revoke = Some(revoke);
                        Some(())
                    });
                }
            }
            // Never hold up submission for an account decision.
            resume.call(());
        });
        // SAFETY: Main thread, main frame, no secrets or page data in source.
        unsafe {
            view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                &NSString::from_str("globalThis.review?.()"),
                None,
                &world,
                Some(&reply),
            );
        }
    }

    pub(super) fn deliver_review(&self) {
        let delivery = self.with_save(|s| {
            if !s.attempt.as_ref()?.finished {
                return None;
            }
            let view = s.view.load()?;
            let attempt = s.attempt.take()?;
            if !s.owns(&view) || view.isHiddenOrHasHiddenAncestor() {
                return None;
            }
            // SAFETY: Only the original, still-attached view may offer, and only at the
            // origin that received the login.
            if !unsafe { view.URL() }
                .and_then(|v| url(&v))
                .is_some_and(|v| same_origin(&attempt.origin, v.as_str()))
            {
                return None;
            }
            s.delivered = Some((attempt.origin, attempt.revoke?));
            Some((s.delegate.clone(), attempt.review?))
        });
        if let Some((delegate, request)) = delivery {
            delegate.request_password_save(request);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::same_origin;

    #[test]
    fn a_review_stays_with_its_exact_origin() {
        let origin = "https://login.fixture.invalid";
        for page in ["/", "/account?tab=1#top"] {
            assert!(same_origin(origin, &format!("{origin}{page}")));
        }
        assert!(same_origin(origin, "https://login.fixture.invalid:443/"));
        for elsewhere in [
            "https://fixture.invalid/",
            "https://login.fixture.invalid:8443/",
            "http://login.fixture.invalid/",
            "about:blank",
            "",
        ] {
            assert!(!same_origin(origin, elsewhere), "{elsewhere}");
        }
    }
}
