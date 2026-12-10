//! Per-view native UI callbacks: new windows, close, page dialogs and media
//! capture permission, through public WebKit API. On macOS the same delegate
//! also runs the file open panel and, with automation, answers a private
//! window-frame query.

use std::{cell::Cell, rc::Rc};

use block2::DynBlock;
use explorerkit_embedder::{
    HostEvent, NewWebViewRequest, PopupRequestPolicy, SimpleDialogKind, WebViewHandle,
    WebViewRegistrar,
};
use objc2::{
    define_class, msg_send, rc::Retained, runtime::ProtocolObject, DefinedClass, MainThreadOnly,
};
#[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
use objc2_foundation::NSRect;
#[cfg(target_os = "macos")]
use objc2_foundation::{NSArray, NSURL};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
#[cfg(target_os = "macos")]
use objc2_web_kit::WKOpenPanelParameters;
use objc2_web_kit::{
    WKFrameInfo, WKMediaCaptureType, WKNavigationAction, WKPermissionDecision, WKSecurityOrigin,
    WKUIDelegate, WKWebViewConfiguration, WKWindowFeatures,
};

use super::{dialogs, navigation, SystemCallbackSink, WKWebView};
#[cfg(target_os = "macos")]
use crate::webview::macos::{appkit, SystemNewWebView};

/// The Runtime view a UI delegate reports to.
pub(in crate::webview) struct DelegateView {
    pub(in crate::webview) source: WebViewHandle,
    pub(in crate::webview) sink: SystemCallbackSink,
    pub(in crate::webview) registrar: Option<WebViewRegistrar>,
    pub(in crate::webview) next_request: Rc<Cell<u64>>,
}

impl DelegateView {
    /// The page's new-window request as the app sees it, or `None` once the
    /// view is gone.
    pub(in crate::webview) fn new_window_request(
        &self,
        opener: &WKWebView,
        action: &WKNavigationAction,
        features: &WKWindowFeatures,
        wants_popup: impl FnOnce(&WKWindowFeatures) -> Option<bool>,
    ) -> Option<NewWebViewRequest> {
        if !self.sink.is_live() {
            return None;
        }
        let sequence = self.next_request.get().checked_add(1)?;
        self.next_request.set(sequence);
        // SAFETY: WebKit supplies live native objects on its main thread.
        let parent_url = unsafe { opener.URL() }
            .and_then(|url| url.absoluteString())
            .map(|url| url.to_string());
        Some(NewWebViewRequest {
            source: self.source,
            request_id: format!("{}:{}:{sequence}", self.source.raw(), self.sink.target.1),
            parent_url,
            target_url: unsafe { action.request().URL() }
                .and_then(|url| url.absoluteString())
                .map(|url| url.to_string()),
            window_features: window_features(features),
            wants_popup: wants_popup(features),
        })
    }

    /// Reports a request nothing will create, with the default denial.
    pub(in crate::webview) fn deny(&self, opener: &WKWebView, request: NewWebViewRequest) {
        self.sink.push(HostEvent::PopupRequested {
            request_id: request.request_id,
            parent_webview_id: format!("{:p}", opener as *const WKWebView),
            parent_url: request.parent_url,
            target_url: request.target_url,
            window_features: request.window_features,
            wants_popup: request.wants_popup,
            policy: PopupRequestPolicy::DefaultDeny,
        });
    }

    /// The page closed its own view.
    pub(in crate::webview) fn closed(&self) {
        if !self.sink.is_live() {
            return;
        }
        navigation::retire(&self.sink, false);
        dialogs::retire(&self.sink);
        let events = self.sink.drain();
        self.sink.invalidate();
        if let Some(registrar) = &self.registrar {
            for event in events {
                registrar.record_event(self.source, event);
            }
            registrar.retire_webview(self.source);
            self.sink.wake();
        }
    }
}

pub(in crate::webview) struct DelegateState {
    view: DelegateView,
    #[cfg(target_os = "macos")]
    children: SystemNewWebView,
    native_identity: usize,
    depth: Cell<usize>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateState]
    pub(in crate::webview) struct SystemUiDelegate;

    unsafe impl NSObjectProtocol for SystemUiDelegate {}

    impl SystemUiDelegate {
        #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
        #[unsafe(method(_webView:getWindowFrameWithCompletionHandler:))]
        fn window_frame(&self, view: &WKWebView, completion: &DynBlock<dyn Fn(NSRect)>) {
            let _callback = self.enter();
            completion.call((view.window().map(|window| window.frame()).unwrap_or_default(),));
        }
    }

    unsafe impl WKUIDelegate for SystemUiDelegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create(
            &self,
            view: &WKWebView,
            configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            let _callback = self.enter();
            let state = self.ivars();
            if view as *const WKWebView as usize != state.native_identity {
                None
            } else {
                #[cfg(target_os = "macos")]
                {
                    state
                        .children
                        .request(&state.view, view, configuration, action, features)
                }
                // Only macOS has a destination for a page-created view.
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = configuration;
                    state
                        .view
                        .new_window_request(view, action, features, |_| None)
                        .and_then(|request| {
                            state.view.deny(view, request);
                            None
                        })
                }
            }
        }

        #[unsafe(method(webViewDidClose:))]
        fn closed(&self, view: &WKWebView) {
            let _callback = self.enter();
            if view as *const WKWebView as usize == self.ivars().native_identity {
                self.ivars().view.closed();
            }
        }

        // Page dialogs wait for the app's resolve_simple_dialog, as on Servo views.
        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(&self, _: &WKWebView, message: &NSString, _: &WKFrameInfo, completion: &DynBlock<dyn Fn()>) {
            let _callback = self.enter();
            dialogs::capture(&self.ivars().view.sink, SimpleDialogKind::Alert, message.to_string(), None, dialogs::Completion::alert(completion));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(&self, _: &WKWebView, message: &NSString, _: &WKFrameInfo, completion: &DynBlock<dyn Fn(objc2::runtime::Bool)>) {
            let _callback = self.enter();
            dialogs::capture(&self.ivars().view.sink, SimpleDialogKind::Confirm, message.to_string(), None, dialogs::Completion::confirm(completion));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt(&self, _: &WKWebView, message: &NSString, default_text: Option<&NSString>, _: &WKFrameInfo, completion: &DynBlock<dyn Fn(*mut NSString)>) {
            let _callback = self.enter();
            dialogs::capture(&self.ivars().view.sink, SimpleDialogKind::Prompt, message.to_string(), default_text.map(ToString::to_string), dialogs::Completion::prompt(completion));
        }

        #[cfg(target_os = "macos")]
        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn open_panel(
            &self,
            _: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _: &WKFrameInfo,
            completion: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let _callback = self.enter();
            appkit::run_open_panel(parameters, completion);
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn media_permission(
            &self,
            _: &WKWebView,
            _: &WKSecurityOrigin,
            _: &WKFrameInfo,
            _: WKMediaCaptureType,
            completion: &DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            let _callback = self.enter();
            // WebKit shows its own camera and microphone prompt.
            completion.call((WKPermissionDecision::Prompt,));
        }
    }
);

impl SystemUiDelegate {
    fn enter(&self) -> CallbackGuard {
        // SAFETY: A native message is currently executing on this live object.
        let delegate = unsafe { Retained::retain(self as *const Self as *mut Self) }
            .expect("the active UI delegate is live");
        self.ivars().depth.set(self.ivars().depth.get() + 1);
        CallbackGuard(delegate)
    }
}

struct CallbackGuard(Retained<SystemUiDelegate>);

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        self.0.ivars().depth.set(self.0.ivars().depth.get() - 1);
    }
}

pub(in crate::webview) struct Registration {
    view: Retained<WKWebView>,
    delegate: Retained<SystemUiDelegate>,
}

impl Registration {
    pub(in crate::webview) fn attach(
        view: Retained<WKWebView>,
        target: DelegateView,
        #[cfg(target_os = "macos")] children: SystemNewWebView,
    ) -> Self {
        let delegate = SystemUiDelegate::alloc(view.mtm()).set_ivars(DelegateState {
            view: target,
            #[cfg(target_os = "macos")]
            children,
            native_identity: Retained::as_ptr(&view) as usize,
            depth: Cell::new(0),
        });
        // SAFETY: NSObject initialization; this registration retains the delegate
        // for the entire lifetime of WebKit's weak property.
        let delegate: Retained<SystemUiDelegate> = unsafe { msg_send![super(delegate), init] };
        unsafe { view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        Self { view, delegate }
    }

    pub(in crate::webview) fn is_active(&self) -> bool {
        self.delegate.ivars().depth.get() != 0
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: Clear only our weak property while the retained native view is
        // live; the view's owner is dropped after this registration.
        unsafe {
            if self.view.UIDelegate().is_some_and(|current| {
                Retained::as_ptr(&current).cast::<()>()
                    == Retained::as_ptr(&self.delegate).cast::<()>()
            }) {
                self.view.setUIDelegate(None);
            }
        }
    }
}

fn window_features(features: &WKWindowFeatures) -> Option<String> {
    let mut values = Vec::new();
    // SAFETY: WebKit lends these feature hints for the creation callback.
    unsafe {
        if let (Some(width), Some(height)) = (features.width(), features.height()) {
            values.extend([
                format!("width={}", width.doubleValue()),
                format!("height={}", height.doubleValue()),
            ]);
        }
        if let (Some(x), Some(y)) = (features.x(), features.y()) {
            values.extend([
                format!("left={}", x.doubleValue()),
                format!("top={}", y.doubleValue()),
            ]);
        }
    }
    (!values.is_empty()).then(|| values.join(","))
}
