//! ExplorerKit's own WebKit navigation delegate and title observer for one view.
//!
//! Imports no AppKit types, only WebKit and Foundation; it still reports
//! through the macOS host's callback sink.

use std::{cell::Cell, ffi::c_void};

use block2::DynBlock;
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
    WKNavigation, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKWebView,
};

use super::{HistorySnapshot, SystemCallbackSink};

pub(super) struct NavigationState {
    sink: SystemCallbackSink,
    // WebKit can retain delegates; this object never owns the view.
    view: Weak<WKWebView>,
    depth: Cell<usize>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = NavigationState]
    pub(super) struct SystemNavigationDelegate;

    unsafe impl NSObjectProtocol for SystemNavigationDelegate {}

    impl SystemNavigationDelegate {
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
            self.ivars().sink.navigation_requested();
            // System views have no app navigation policy yet; WebKit's default
            // applies, as it does to a request nobody handles.
            handler.call((WKNavigationActionPolicy::Allow,));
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
            sink.load_started();
            sink.history_observed(history(view));
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn committed(&self, view: &WKWebView, _navigation: Option<&WKNavigation>) {
            let _callback = self.enter();
            let sink = &self.ivars().sink;
            sink.document_committed();
            sink.history_observed(history(view));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, view: &WKWebView, _navigation: Option<&WKNavigation>) {
            let _callback = self.enter();
            let sink = &self.ivars().sink;
            sink.load_completed();
            sink.history_observed(history(view));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn provisional_failed(
            &self,
            view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            let _callback = self.enter();
            let sink = &self.ivars().sink;
            if let Some((url, code, message)) = load_error(error) {
                sink.load_failed(url, code, message);
            }
            sink.history_observed(history(view));
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed(&self, view: &WKWebView, _navigation: Option<&WKNavigation>, _error: &NSError) {
            let _callback = self.enter();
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

/// Reads the back-forward list the way the iOS adapter reports it.
pub(super) fn history(view: &WKWebView) -> HistorySnapshot {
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

pub(super) struct Registration {
    view: Retained<WKWebView>,
    delegate: Retained<SystemNavigationDelegate>,
}

impl Registration {
    /// Replaces the view's navigation delegate before its first navigation.
    pub(super) fn attach(view: Retained<WKWebView>, sink: SystemCallbackSink) -> Self {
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

    pub(super) fn is_active(&self) -> bool {
        self.delegate.ivars().depth.get() != 0
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: Remove our observation and clear only our weak property while
        // the retained native view is live, before the host releases Wry's owner.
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
