//! ExplorerKit's own WebKit navigation delegate and title observer for one view.
//!
//! Imports no AppKit types, only WebKit and Foundation; it reports through the
//! system view's callback sink.
//!
//! Navigation policy follows Servo's: a navigation the page starts is reported
//! as `NavigationRequested` and waits for the app's answer. Native decision
//! handlers are held separately and called only after all registry borrows end.

use std::{cell::Cell, collections::VecDeque, ffi::c_void};

use block2::{DynBlock, RcBlock};
use objc2::{
    define_class, msg_send,
    rc::{Retained, Weak},
    runtime::{AnyObject, ProtocolObject},
    sel, DefinedClass, MainThreadOnly,
};
use objc2_foundation::{
    NSDictionary, NSError, NSKeyValueChangeKey, NSKeyValueObservingOptions, NSObject,
    NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSString, NSURL,
};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationResponse, WKNavigationResponsePolicy, WKNavigationType,
};

use super::{HistorySnapshot, HostError, SystemCallbackSink, WKWebView};

#[cfg(target_os = "macos")]
pub(super) struct DocumentLoad {
    // Keep the native object alive. A later navigation can reuse the same URL.
    navigation: Retained<NSObject>,
    committed_url: Option<String>,
    http_status: Option<u16>,
}

#[cfg(target_os = "macos")]
impl SystemCallbackSink {
    fn start_document(&self, navigation: Option<&NSObject>) {
        use objc2::Message;
        if let Some(state) = self.callbacks.borrow_mut().views.get_mut(&self.target) {
            #[cfg(all(
                target_os = "macos",
                feature = "password-autosave",
                feature = "private-api"
            ))]
            if let Some(session) = &mut state.password_save {
                session.start(navigation);
            }
            state.document_load = navigation.map(|navigation| DocumentLoad {
                navigation: navigation.retain(),
                committed_url: None,
                http_status: None,
            });
        }
    }

    fn update_document(&self, navigation: &NSObject, update: impl FnOnce(&mut DocumentLoad)) {
        let mut registry = self.callbacks.borrow_mut();
        if let Some(document) = registry
            .views
            .get_mut(&self.target)
            .and_then(|state| state.document_load.as_mut())
            .filter(|load| std::ptr::eq(&*load.navigation, navigation))
        {
            update(document);
        }
    }

    fn document_response(&self, response: &WKNavigationResponse) {
        // SAFETY: WebKit lends the response on the main thread. macOS 27
        // added the nullable mainFrameNavigation property. Older versions
        // cannot associate a response with a specific navigation.
        if !unsafe { response.isForMainFrame() }
            || !response.respondsToSelector(sel!(mainFrameNavigation))
        {
            return;
        }
        let navigation: Option<Retained<WKNavigation>> =
            unsafe { msg_send![response, mainFrameNavigation] };
        let Some(navigation) = navigation else { return };
        let status = unsafe { response.response() }
            .downcast::<objc2_foundation::NSHTTPURLResponse>()
            .ok()
            .and_then(|response| u16::try_from(response.statusCode()).ok());
        self.update_document(&navigation, |load| load.http_status = status);
    }

    fn end_document(&self, navigation: Option<&NSObject>, finished: bool) {
        let Some(navigation) = navigation else { return };
        self.publish(|state| {
            let Some(load) = state
                .document_load
                .take_if(|load| std::ptr::eq(&*load.navigation, navigation))
            else {
                return false;
            };
            #[cfg(all(
                target_os = "macos",
                feature = "password-autosave",
                feature = "private-api"
            ))]
            if let Some(session) = &mut state.password_save {
                session.finish(
                    navigation,
                    finished && load.http_status.is_some_and(|s| (200..300).contains(&s)),
                );
            }
            if !finished {
                return false;
            }
            let Some(event) = load
                .committed_url
                .and_then(|url| super::super::document_loaded(url, load.http_status))
            else {
                return false;
            };
            state.events.push_back(event);
            true
        });
    }
}

pub(in crate::webview) struct NavigationState {
    sink: SystemCallbackSink,
    // WebKit can retain delegates; this object never owns the view.
    view: Weak<WKWebView>,
    depth: Cell<usize>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = NavigationState]
    pub(in crate::webview) struct SystemNavigationDelegate;

    unsafe impl NSObjectProtocol for SystemNavigationDelegate {}

    impl SystemNavigationDelegate {
        #[cfg(all(target_os = "macos", feature = "password-autosave", feature = "private-api"))]
        #[unsafe(method(webView:willSubmitForm:submissionHandler:))]
        fn submit_form(&self, view: &WKWebView, info: &NSObject, resume: &DynBlock<dyn Fn()>) {
            let _callback = self.enter();
            self.ivars().sink.submit_login(view, info, resume);
        }

        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_title(
            &self,
            _key: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            let _callback = self.enter();
            let state = self.ivars();
            let Some(view) = state.view.load() else { return; };
            // SAFETY: WKWebView's title is KVO compliant and read on its main thread.
            let title = unsafe { view.title() }
                .map(|title| title.to_string())
                .filter(|title| !title.is_empty());
            state.sink.push(super::HostEvent::PageTitleChanged { title });
        }
    }

    unsafe impl WKNavigationDelegate for SystemNavigationDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_action(
            &self,
            _view: &WKWebView,
            action: &objc2_web_kit::WKNavigationAction,
            handler: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let _callback = self.enter();
            // SAFETY: WebKit lends the action for this callback. The selector is
            // checked because it was added in macOS 11.3.
            let download = action.respondsToSelector(sel!(shouldPerformDownload))
                && unsafe { action.shouldPerformDownload() };
            if download {
                // Downloads are denied; the host has no download machinery yet.
                handler.call((WKNavigationActionPolicy::Cancel,));
                return;
            }
            let sink = &self.ivars().sink;
            // A child frame loading on the result page cannot replace the
            // document associated with a pending main-frame review.
            // SAFETY: WebKit lends the target frame for this action.
            if unsafe { action.targetFrame().is_some_and(|frame| frame.isMainFrame()) } {
                sink.navigation_requested();
                #[cfg(all(target_os = "macos", feature = "password-autosave", feature = "private-api"))]
                sink.save_action(_view, action);
            } else {
                sink.frame_navigation_requested();
            }
            // SAFETY: WebKit lends the action's request for this callback.
            let url = unsafe { action.request().URL() }
                .and_then(|url| url.absoluteString())
                .map(|url| url.to_string())
                .unwrap_or_default();
            if !asks_app(sink, action, &url) {
                handler.call((WKNavigationActionPolicy::Allow,));
                return;
            }
            ask(sink, url, Decision(Some(handler.copy())));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response(
            &self,
            _view: &WKWebView,
            response: &WKNavigationResponse,
            handler: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let _callback = self.enter();
            // SAFETY: WebKit lends the response for this callback.
            let policy = if unsafe { response.canShowMIMEType() } {
                #[cfg(target_os = "macos")]
                self.ivars().sink.document_response(response);
                WKNavigationResponsePolicy::Allow
            } else {
                // A response WebKit cannot show would become a download.
                WKNavigationResponsePolicy::Cancel
            };
            handler.call((policy,));
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn started(&self, view: &WKWebView, _navigation: Option<&WKNavigation>) {
            let _callback = self.enter();
            let sink = &self.ivars().sink;
            #[cfg(target_os = "macos")]
            sink.start_document(_navigation.map(|navigation| &**navigation));
            sink.load_started();
            sink.history_observed(history(view));
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn committed(&self, view: &WKWebView, navigation: Option<&WKNavigation>) {
            let _callback = self.enter();
            let sink = &self.ivars().sink;
            app_navigation_ended(sink, navigation.map(|navigation| &**navigation));
            #[cfg(target_os = "macos")]
            if let Some(navigation) = navigation {
                // SAFETY: Capture the view URL at this main-frame commit,
                // before a later navigation or a same-document URL change.
                let url = unsafe { view.URL() }
                    .and_then(|url| url.absoluteString())
                    .map(|url| url.to_string());
                sink.update_document(navigation, |load| load.committed_url = url);
            }
            sink.document_committed();
            #[cfg(all(target_os = "macos", feature = "password-autosave", feature = "private-api"))]
            sink.observe_login(view);
            sink.history_observed(history(view));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, view: &WKWebView, _navigation: Option<&WKNavigation>) {
            let _callback = self.enter();
            let sink = &self.ivars().sink;
            #[cfg(target_os = "macos")]
            sink.end_document(_navigation.map(|navigation| &**navigation), true);
            sink.load_completed();
            sink.history_observed(history(view));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn provisional_failed(
            &self,
            view: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            let _callback = self.enter();
            let sink = &self.ivars().sink;
            app_navigation_ended(sink, navigation.map(|navigation| &**navigation));
            #[cfg(target_os = "macos")]
            sink.end_document(navigation.map(|navigation| &**navigation), false);
            if let Some((url, code, message)) = load_error(error) {
                sink.load_failed(url, code, message);
            }
            sink.history_observed(history(view));
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed(&self, view: &WKWebView, _navigation: Option<&WKNavigation>, _error: &NSError) {
            let _callback = self.enter();
            #[cfg(target_os = "macos")]
            self.ivars().sink.end_document(_navigation.map(|navigation| &**navigation), false);
            self.ivars().sink.history_observed(history(view));
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn terminated(&self, _view: &WKWebView) {
            let _callback = self.enter();
            self.ivars().sink.process_terminated();
        }
    }
);

impl SystemNavigationDelegate {
    fn enter(&self) -> CallbackGuard {
        // SAFETY: A native message is currently executing on this live object.
        let delegate = unsafe { Retained::retain(self as *const Self as *mut Self) }
            .expect("the active navigation delegate is live");
        self.ivars().depth.set(self.ivars().depth.get() + 1);
        CallbackGuard(delegate)
    }
}

struct CallbackGuard(Retained<SystemNavigationDelegate>);

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        self.0.ivars().depth.set(self.0.ivars().depth.get() - 1);
    }
}

/// Whether the app is asked, following Servo: navigations the page starts, in
/// any frame. The app's own loads, history traversals, new-window requests
/// (popup policy decides those) and a frame's first load are not asked. Unlike
/// Servo, a redirect's target is asked: WebKit reports it as a new navigation.
fn asks_app(sink: &SystemCallbackSink, action: &WKNavigationAction, url: &str) -> bool {
    // SAFETY: WebKit lends the action and its frame for this callback.
    let (kind, frame) = unsafe { (action.navigationType(), action.targetFrame()) };
    let Some(frame) = frame else {
        return false;
    };
    if !unsafe { frame.isMainFrame() } {
        // WebKit gives a frame's first load and a script's location change in it
        // the same type, so only link clicks and form submissions are asked.
        return matches!(
            kind,
            WKNavigationType::LinkActivated
                | WKNavigationType::FormSubmitted
                | WKNavigationType::FormResubmitted
        );
    }
    if kind == WKNavigationType::BackForward {
        return false;
    }
    let mut registry = sink.callbacks.borrow_mut();
    let Some(state) = registry.views.get_mut(&sink.target) else {
        return true;
    };
    !app_started(&mut state.app_navigations, kind, url)
}

/// A main-frame load the app started with `load_url` or `reload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::webview) enum AppNavigation {
    /// The URL as WebKit will report it in the navigation action.
    Load(String),
    Reload,
}

/// The app's queued loads and reloads, oldest first, each with the navigation
/// object WebKit returned for it. Only that object's identity is used, to
/// recognise the navigation when it commits or fails.
pub(in crate::webview) type AppNavigations = VecDeque<(AppNavigation, Retained<NSObject>)>;

/// Records a load or reload the app started, with the navigation WebKit
/// returned for it, so its decision is not asked. WebKit asks for that
/// decision only after the call returns. Without a navigation WebKit started
/// none, and nothing is recorded.
pub(in crate::webview) fn expect_app_navigation(
    sink: &SystemCallbackSink,
    expected: AppNavigation,
    started: Option<Retained<NSObject>>,
) {
    let Some(started) = started else {
        return;
    };
    if let Some(state) = sink.callbacks.borrow_mut().views.get_mut(&sink.target) {
        state.app_navigations.push_back((expected, started));
    }
}

/// Retires the app's loads up to `navigation`, which committed or failed. The
/// loads the app queued after it still wait for their decisions. A navigation
/// the app did not queue, or whose decision already matched, retires nothing.
fn app_navigation_ended(sink: &SystemCallbackSink, navigation: Option<&NSObject>) {
    let Some(navigation) = navigation else {
        return;
    };
    if let Some(state) = sink.callbacks.borrow_mut().views.get_mut(&sink.target) {
        drain_through(&mut state.app_navigations, |_, started| {
            std::ptr::eq(started, navigation)
        });
    }
}

/// Whether a main-frame decision is for a load the app queued. A match removes
/// it and every older entry, which WebKit superseded without asking. Anything
/// else is the page's, so a mismatch asks the app.
fn app_started(queue: &mut AppNavigations, kind: WKNavigationType, url: &str) -> bool {
    match kind {
        WKNavigationType::Other => drain_through(
            queue,
            |expected, _| matches!(expected, AppNavigation::Load(load) if load == url),
        ),
        // WebKit reports a reload of a POST result as a form resubmission.
        WKNavigationType::Reload | WKNavigationType::FormResubmitted => {
            drain_through(queue, |expected, _| *expected == AppNavigation::Reload)
        }
        _ => false,
    }
}

/// Removes the oldest entry that `matches` and every entry before it, and
/// returns whether one matched.
fn drain_through(
    queue: &mut AppNavigations,
    matches: impl Fn(&AppNavigation, &NSObject) -> bool,
) -> bool {
    queue
        .iter()
        .position(|(expected, started)| matches(expected, started))
        .map(|position| queue.drain(..=position))
        .is_some()
}

/// WebKit's handler for one navigation; WebKit requires exactly one call.
pub(in crate::webview) struct Decision(Option<RcBlock<dyn Fn(WKNavigationActionPolicy)>>);

impl Decision {
    fn finish(mut self, allow: bool) {
        if let Some(handler) = self.0.take() {
            handler.call((if allow {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }
    }
}

impl Drop for Decision {
    fn drop(&mut self) {
        // Last resort only: WebKit raises if a handler is released uncalled.
        // Retirement paths finish decisions explicitly, outside registry borrows.
        if let Some(handler) = self.0.take() {
            handler.call((WKNavigationActionPolicy::Allow,));
        }
    }
}

fn ask(sink: &SystemCallbackSink, url: String, decision: Decision) {
    let mut decision = Some(decision);
    sink.publish(|state| {
        state.next_navigation += 1;
        let id = format!(
            "navigation-{}-{}-{}",
            sink.target.0, sink.target.1, state.next_navigation
        );
        state.prompts.request_navigation_with_id(id.clone(), url);
        state.events.extend(state.prompts.drain_events());
        state
            .navigation_decisions
            .insert(id, decision.take().unwrap());
        true
    });
    // A torn-down view cannot ask; cancel, as teardown does.
    if let Some(decision) = decision {
        decision.finish(false);
    }
}

/// Answers a pending navigation with Servo's checks and errors.
pub(in crate::webview) fn resolve(
    sink: &SystemCallbackSink,
    id: &str,
    allow: bool,
) -> Result<(), HostError> {
    let decision = {
        let mut registry = sink.callbacks.borrow_mut();
        let state = registry.views.get_mut(&sink.target).ok_or_else(|| {
            HostError::new(format!("navigation request {id} is no longer pending"))
        })?;
        state
            .prompts
            .resolve_navigation_request(id)
            .map_err(HostError::new)?;
        state
            .navigation_decisions
            .remove(id)
            .expect("a pending navigation keeps its decision")
    };
    decision.finish(allow);
    Ok(())
}

/// Settles every pending navigation without the app's answer. Teardown
/// (destroy, replacement, popup close, host shutdown) cancels, as ExplorerKit's
/// Servo path denies a gone view's requests. Process termination allows, as
/// WebKit does for a request nobody handles; the page is gone either way.
/// Requests still queued for the app are withdrawn so it never sees an id
/// whose answer can only fail.
pub(in crate::webview) fn retire(sink: &SystemCallbackSink, allow: bool) {
    let decisions: Vec<Decision> = {
        let mut registry = sink.callbacks.borrow_mut();
        let Some(state) = registry.views.get_mut(&sink.target) else {
            return;
        };
        state.app_navigations.clear();
        #[cfg(target_os = "macos")]
        {
            state.document_load = None;
        }
        let prompts = &mut state.prompts;
        let decisions: Vec<_> = state
            .navigation_decisions
            .drain()
            .map(|(id, decision)| {
                let _ = prompts.resolve_navigation_request(&id);
                (id, decision)
            })
            .collect();
        state.events.retain(|event| {
            !matches!(event, super::HostEvent::NavigationRequested { navigation_id, .. }
                if decisions.iter().any(|(id, _)| id == navigation_id))
        });
        decisions
            .into_iter()
            .map(|(_, decision)| decision)
            .collect()
    };
    for decision in decisions {
        decision.finish(allow);
    }
}

/// Reads the back-forward list the way the iOS adapter reports it.
pub(in crate::webview) fn history(view: &WKWebView) -> HistorySnapshot {
    let url = |url: Retained<NSURL>| {
        url.absoluteString()
            .map(|url| url.to_string())
            .unwrap_or_default()
    };
    // SAFETY: WebKit's back-forward list is read on the view's main thread.
    unsafe {
        let list = view.backForwardList();
        let mut entries: Vec<String> = list.backList().iter().map(|item| url(item.URL())).collect();
        let current = entries.len();
        let current_url = list
            .currentItem()
            .map(|item| item.URL())
            .or_else(|| view.URL())
            .map(url)
            .unwrap_or_default();
        if !current_url.is_empty() {
            entries.push(current_url);
        }
        entries.extend(list.forwardList().iter().map(|item| url(item.URL())));
        HistorySnapshot {
            entries,
            current,
            can_go_back: view.canGoBack(),
            can_go_forward: view.canGoForward(),
        }
    }
}

/// Whether a provisional failure only means the load was cancelled: superseded,
/// stopped, or a response this delegate declined (WebKit's frame load interrupted).
fn is_cancellation(domain: &str, code: isize) -> bool {
    matches!(
        (domain, code),
        ("NSURLErrorDomain", -999) | ("WebKitErrorDomain", 102)
    )
}

/// The failing URL, the native code, and a message that names the code's domain,
/// or `None` for a cancellation.
fn load_error(error: &NSError) -> Option<(Option<String>, i32, String)> {
    if is_cancellation(&error.domain().to_string(), error.code()) {
        return None;
    }
    let url = error
        .userInfo()
        .objectForKey(&NSString::from_str("NSErrorFailingURLKey"))
        .and_then(|url| url.downcast::<NSURL>().ok())
        .and_then(|url| url.absoluteString())
        .map(|url| url.to_string());
    let code = i32::try_from(error.code()).unwrap_or(i32::MIN);
    let message = format!(
        "{} {}: {}",
        error.domain(),
        error.code(),
        error.localizedDescription()
    );
    Some((url, code, message))
}

pub(in crate::webview) struct Registration {
    view: Retained<WKWebView>,
    delegate: Retained<SystemNavigationDelegate>,
}

impl Registration {
    /// Replaces the view's navigation delegate before its first navigation.
    pub(in crate::webview) fn attach(view: Retained<WKWebView>, sink: SystemCallbackSink) -> Self {
        let delegate = SystemNavigationDelegate::alloc(view.mtm()).set_ivars(NavigationState {
            sink,
            view: Weak::new(&view),
            depth: Cell::new(0),
        });
        // SAFETY: NSObject initialization; this registration retains the delegate
        // for the entire lifetime of WebKit's weak property and the observation.
        let delegate: Retained<SystemNavigationDelegate> =
            unsafe { msg_send![super(delegate), init] };
        unsafe {
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.addObserver_forKeyPath_options_context(
                &delegate,
                &NSString::from_str("title"),
                NSKeyValueObservingOptions::New,
                std::ptr::null_mut(),
            );
        }
        Self { view, delegate }
    }

    pub(in crate::webview) fn is_active(&self) -> bool {
        self.delegate.ivars().depth.get() != 0
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: Remove our observation and clear only our weak property while
        // the retained native view is live, before the host releases the view.
        unsafe {
            self.view
                .removeObserver_forKeyPath(&self.delegate, &NSString::from_str("title"));
            if self.view.navigationDelegate().is_some_and(|current| {
                Retained::as_ptr(&current).cast::<()>()
                    == Retained::as_ptr(&self.delegate).cast::<()>()
            }) {
                self.view.setNavigationDelegate(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use explorerkit_embedder::HostEvent;

    fn registry() -> Rc<RefCell<super::super::SystemCallbacks>> {
        Rc::new(RefCell::new(super::super::SystemCallbacks::new(Arc::new(
            || {},
        ))))
    }

    /// Asks once and returns the request id and every policy WebKit received.
    fn ask_recorded(sink: &SystemCallbackSink) -> (String, Rc<RefCell<Vec<isize>>>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let observed = calls.clone();
        let handler: RcBlock<dyn Fn(WKNavigationActionPolicy)> =
            RcBlock::new(move |policy: WKNavigationActionPolicy| {
                observed.borrow_mut().push(policy.0)
            });
        ask(
            sink,
            "https://example.com/next".into(),
            Decision(Some(handler)),
        );
        let id = sink
            .drain()
            .into_iter()
            .find_map(|event| match event {
                HostEvent::NavigationRequested { navigation_id, url } => {
                    assert_eq!(url, "https://example.com/next");
                    Some(navigation_id)
                }
                _ => None,
            })
            .expect("the app is asked");
        (id, calls)
    }

    const ALLOW: isize = WKNavigationActionPolicy::Allow.0;
    const CANCEL: isize = WKNavigationActionPolicy::Cancel.0;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_same_url_replacement_owns_its_status_and_finishes_once() {
        let sink = SystemCallbackSink::register_raw(registry(), 1, 1);
        let url = "https://example.test/land";
        let [old, new] = [(); 2].map(|_| NSObject::new());
        for navigation in [&old, &new] {
            sink.start_document(Some(navigation));
            sink.update_document(navigation, |load| load.committed_url = Some(url.into()));
        }
        sink.update_document(&new, |load| load.http_status = Some(404));
        sink.update_document(&old, |load| load.http_status = Some(200));
        sink.end_document(Some(&old), false);
        sink.end_document(Some(&old), true);
        sink.end_document(Some(&new), true);
        sink.end_document(Some(&new), true);
        assert_eq!(
            sink.drain(),
            [HostEvent::DocumentLoaded {
                url: url.into(),
                http_status: Some(404)
            }]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failure_discards_the_commit_and_the_next_load_needs_no_status() {
        let sink = SystemCallbackSink::register_raw(registry(), 1, 1);
        let failed = NSObject::new();
        sink.start_document(Some(&failed));
        sink.update_document(&failed, |load| {
            load.committed_url = Some("https://example.test/failed".into());
            load.http_status = Some(200);
        });
        sink.end_document(Some(&failed), false);
        sink.end_document(Some(&failed), true);

        let next = NSObject::new();
        sink.start_document(Some(&next));
        sink.update_document(&next, |load| {
            load.committed_url = Some("https://example.test/".into())
        });
        sink.end_document(Some(&next), true);
        assert_eq!(
            sink.drain(),
            [HostEvent::DocumentLoaded {
                url: "https://example.test/".into(),
                http_status: None
            }]
        );
    }

    #[test]
    fn the_apps_answer_is_given_to_webkit_once() {
        let sink = SystemCallbackSink::register_raw(registry(), 1, 1);
        let (allowed, allowed_calls) = ask_recorded(&sink);
        let (denied, denied_calls) = ask_recorded(&sink);
        resolve(&sink, &allowed, true).unwrap();
        resolve(&sink, &denied, false).unwrap();
        let stale = resolve(&sink, &allowed, false).unwrap_err();
        assert_eq!(
            stale.to_string(),
            format!("navigation request {allowed} is no longer pending")
        );
        assert!(resolve(&sink, "navigation-unknown", true).is_err());
        sink.invalidate();
        assert_eq!(*allowed_calls.borrow(), [ALLOW]);
        assert_eq!(*denied_calls.borrow(), [CANCEL]);
    }

    #[test]
    fn teardown_cancels_and_process_termination_allows_each_handler_once() {
        let registry = registry();
        let terminated = SystemCallbackSink::register_raw(registry.clone(), 1, 1);
        let (id, calls) = ask_recorded(&terminated);
        terminated.process_terminated();
        assert_eq!(*calls.borrow(), [ALLOW]);
        assert!(resolve(&terminated, &id, false).is_err());
        terminated.invalidate();
        assert_eq!(*calls.borrow(), [ALLOW]);

        let destroyed = SystemCallbackSink::register_raw(registry, 2, 1);
        let (id, calls) = ask_recorded(&destroyed);
        destroyed.invalidate();
        assert_eq!(*calls.borrow(), [CANCEL]);
        assert!(resolve(&destroyed, &id, true).is_err());
        assert_eq!(*calls.borrow(), [CANCEL]);
    }

    #[test]
    fn retired_requests_are_withdrawn_from_the_apps_queue() {
        let sink = SystemCallbackSink::register_raw(registry(), 1, 1);
        let calls = Rc::new(RefCell::new(Vec::new()));
        let observed = calls.clone();
        let handler: RcBlock<dyn Fn(WKNavigationActionPolicy)> =
            RcBlock::new(move |policy: WKNavigationActionPolicy| {
                observed.borrow_mut().push(policy.0)
            });
        ask(
            &sink,
            "https://example.com/".into(),
            Decision(Some(handler)),
        );
        sink.push(HostEvent::PageTitleChanged { title: None });
        sink.process_terminated();
        let events = sink.drain();
        assert!(!events
            .iter()
            .any(|event| matches!(event, HostEvent::NavigationRequested { .. })));
        assert!(events.contains(&HostEvent::PageTitleChanged { title: None }));
        assert_eq!(*calls.borrow(), [ALLOW]);
    }

    fn load(url: &str) -> AppNavigation {
        AppNavigation::Load(url.to_owned())
    }

    /// The app's loads, each with a navigation of its own.
    fn queue<const N: usize>(loads: [AppNavigation; N]) -> AppNavigations {
        loads
            .into_iter()
            .map(|expected| (expected, NSObject::new()))
            .collect()
    }

    fn expected(queue: &AppNavigations) -> Vec<AppNavigation> {
        queue.iter().map(|(expected, _)| expected.clone()).collect()
    }

    #[test]
    fn app_loads_are_not_asked_and_a_mismatch_asks() {
        use WKNavigationType as Kind;
        // Two app loads in a row: WebKit may skip the first one's decision.
        let mut loads = queue([load("https://a.test/"), load("https://b.test/")]);
        assert!(app_started(&mut loads, Kind::Other, "https://b.test/"));
        assert!(loads.is_empty());

        // An app load, then a reload.
        let mut loads = queue([load("https://a.test/"), AppNavigation::Reload]);
        assert!(app_started(&mut loads, Kind::Other, "https://a.test/"));
        assert!(app_started(&mut loads, Kind::Reload, "https://a.test/"));
        assert!(loads.is_empty());

        // WebKit reports a reload of a POST result as a form resubmission.
        let mut loads = queue([AppNavigation::Reload]);
        assert!(app_started(
            &mut loads,
            Kind::FormResubmitted,
            "https://a.test/post"
        ));
        assert!(loads.is_empty());

        // A page navigation while an app load to another URL is queued.
        let mut loads = queue([load("https://a.test/")]);
        assert!(!app_started(&mut loads, Kind::Other, "https://page.test/"));
        assert!(!app_started(
            &mut loads,
            Kind::LinkActivated,
            "https://a.test/"
        ));
        assert_eq!(expected(&loads), [load("https://a.test/")]);

        // A page reload or resubmission with nothing queued is asked.
        assert!(!app_started(
            &mut queue([]),
            Kind::Reload,
            "https://a.test/"
        ));
        assert!(!app_started(
            &mut queue([]),
            Kind::FormResubmitted,
            "https://a.test/post"
        ));
    }

    #[test]
    fn an_ended_navigation_retires_only_the_app_loads_up_to_it() {
        let sink = SystemCallbackSink::register_raw(registry(), 1, 1);
        let queued = |sink: &SystemCallbackSink| {
            expected(&sink.callbacks.borrow().views[&sink.target].app_navigations)
        };
        let decided = |sink: &SystemCallbackSink, kind, url| {
            let mut registry = sink.callbacks.borrow_mut();
            let state = registry.views.get_mut(&sink.target).unwrap();
            app_started(&mut state.app_navigations, kind, url)
        };
        let [blank, reload, a, b] = [(); 4].map(|_| NSObject::new());
        expect_app_navigation(&sink, load("about:blank"), Some(blank.clone()));
        expect_app_navigation(&sink, AppNavigation::Reload, Some(reload.clone()));
        expect_app_navigation(&sink, load("https://a.test/"), Some(a.clone()));
        expect_app_navigation(&sink, load("https://b.test/"), Some(b.clone()));
        // WebKit started no navigation, so there is nothing to expect.
        expect_app_navigation(&sink, load("https://c.test/"), None);
        let after_blank = [
            AppNavigation::Reload,
            load("https://a.test/"),
            load("https://b.test/"),
        ];

        // A first attach's about:blank commits after the app's next commands.
        assert!(decided(&sink, WKNavigationType::Other, "about:blank"));
        app_navigation_ended(&sink, Some(&blank));
        assert_eq!(queued(&sink), after_blank);

        // A navigation the app did not queue retires nothing.
        app_navigation_ended(&sink, Some(&NSObject::new()));
        app_navigation_ended(&sink, None);
        assert_eq!(queued(&sink), after_blank);

        // A load whose decision was skipped retires at its end with every
        // older entry.
        app_navigation_ended(&sink, Some(&a));
        assert_eq!(queued(&sink), [load("https://b.test/")]);

        // Process termination retires the rest.
        sink.process_terminated();
        assert!(queued(&sink).is_empty());
    }

    #[test]
    fn ids_are_independent_across_views_and_generations() {
        let registry = registry();
        let first = SystemCallbackSink::register_raw(registry.clone(), 1, 1);
        let other_view = SystemCallbackSink::register_raw(registry.clone(), 2, 1);
        let (first_id, first_calls) = ask_recorded(&first);
        let (other_id, _) = ask_recorded(&other_view);
        assert_ne!(first_id, other_id);
        assert!(resolve(&other_view, &first_id, false).is_err());
        assert!(first_calls.borrow().is_empty());

        first.invalidate();
        let next_generation = SystemCallbackSink::register_raw(registry, 1, 2);
        let (next_id, _) = ask_recorded(&next_generation);
        assert_ne!(first_id, next_id);
        assert!(resolve(&next_generation, &first_id, true).is_err());
    }

    #[test]
    fn a_torn_down_view_cannot_ask_and_is_cancelled() {
        let registry = registry();
        let sink = SystemCallbackSink::register_raw(registry, 1, 1);
        sink.invalidate();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let observed = calls.clone();
        let handler: RcBlock<dyn Fn(WKNavigationActionPolicy)> =
            RcBlock::new(move |policy: WKNavigationActionPolicy| {
                observed.borrow_mut().push(policy.0)
            });
        ask(
            &sink,
            "https://example.com/".into(),
            Decision(Some(handler)),
        );
        assert_eq!(*calls.borrow(), [CANCEL]);
    }

    #[test]
    fn load_error_keeps_the_native_code_and_names_its_domain() {
        // SAFETY: Plain Foundation construction with a nil user info dictionary.
        let error = unsafe {
            NSError::errorWithDomain_code_userInfo(
                &NSString::from_str("NSURLErrorDomain"),
                -1003,
                None,
            )
        };
        let (url, code, message) = load_error(&error).unwrap();
        assert_eq!(url, None);
        assert_eq!(code, -1003);
        assert!(message.starts_with("NSURLErrorDomain -1003: "), "{message}");
    }

    #[test]
    fn load_error_reports_the_failing_url() {
        let key = NSString::from_str("NSErrorFailingURLKey");
        let url = NSURL::URLWithString(&NSString::from_str("https://missing.invalid/")).unwrap();
        let info = NSDictionary::<NSString, AnyObject>::from_retained_objects(
            &[&*key],
            &[url.into_super().into_super()],
        );
        // SAFETY: Plain Foundation construction with a string-keyed dictionary.
        let error = unsafe {
            NSError::errorWithDomain_code_userInfo(
                &NSString::from_str("NSURLErrorDomain"),
                -1003,
                Some(&info),
            )
        };
        let (url, _, _) = load_error(&error).unwrap();
        assert_eq!(url.as_deref(), Some("https://missing.invalid/"));
    }

    #[test]
    fn cancellations_are_not_load_errors() {
        assert!(is_cancellation("NSURLErrorDomain", -999));
        assert!(is_cancellation("WebKitErrorDomain", 102));
        assert!(!is_cancellation("NSURLErrorDomain", -1003));
        assert!(!is_cancellation("NSURLErrorDomain", 102));
        assert!(!is_cancellation("WebKitErrorDomain", -999));
        // SAFETY: Plain Foundation construction with a nil user info dictionary.
        let cancelled = unsafe {
            NSError::errorWithDomain_code_userInfo(
                &NSString::from_str("NSURLErrorDomain"),
                -999,
                None,
            )
        };
        assert_eq!(load_error(&cancelled), None);
    }
}
