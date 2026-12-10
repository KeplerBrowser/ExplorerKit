//! Per-view native UI callbacks: new windows, close, page dialogs, the file
//! open panel and media capture permission.

use std::cell::Cell;

use super::{appkit, dialogs};
use block2::DynBlock;
use objc2::{
    define_class, msg_send, rc::Retained, runtime::ProtocolObject, DefinedClass, MainThreadOnly,
};
#[cfg(feature = "macos-webkit-automation")]
use objc2_foundation::NSRect;
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_web_kit::{
    WKFrameInfo, WKMediaCaptureType, WKNavigationAction, WKOpenPanelParameters,
    WKPermissionDecision, WKSecurityOrigin, WKUIDelegate, WKWebView, WKWebViewConfiguration,
    WKWindowFeatures,
};

use super::SystemNewWebView;

pub(super) struct DelegateState {
    callbacks: SystemNewWebView,
    native_identity: usize,
    depth: Cell<usize>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateState]
    pub(super) struct SystemUiDelegate;

    unsafe impl NSObjectProtocol for SystemUiDelegate {}

    impl SystemUiDelegate {
        #[cfg(feature = "macos-webkit-automation")]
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
            if view as *const WKWebView as usize == self.ivars().native_identity {
                self.ivars()
                    .callbacks
                    .request(view, configuration, action, features)
            } else {
                None
            }
        }

        #[unsafe(method(webViewDidClose:))]
        fn closed(&self, view: &WKWebView) {
            let _callback = self.enter();
            if view as *const WKWebView as usize == self.ivars().native_identity {
                self.ivars().callbacks.closed();
            }
        }

        // Page dialogs wait for the app's resolve_simple_dialog, as on Servo views.
        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(&self, _: &WKWebView, message: &NSString, _: &WKFrameInfo, completion: &DynBlock<dyn Fn()>) {
            let _callback = self.enter();
            dialogs::capture(&self.ivars().callbacks.sink, explorerkit_embedder::SimpleDialogKind::Alert, message.to_string(), None, dialogs::Completion::alert(completion));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(&self, _: &WKWebView, message: &NSString, _: &WKFrameInfo, completion: &DynBlock<dyn Fn(objc2::runtime::Bool)>) {
            let _callback = self.enter();
            dialogs::capture(&self.ivars().callbacks.sink, explorerkit_embedder::SimpleDialogKind::Confirm, message.to_string(), None, dialogs::Completion::confirm(completion));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt(&self, _: &WKWebView, message: &NSString, default_text: Option<&NSString>, _: &WKFrameInfo, completion: &DynBlock<dyn Fn(*mut NSString)>) {
            let _callback = self.enter();
            dialogs::capture(&self.ivars().callbacks.sink, explorerkit_embedder::SimpleDialogKind::Prompt, message.to_string(), default_text.map(ToString::to_string), dialogs::Completion::prompt(completion));
        }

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

pub(super) struct SystemUiDelegateRegistration {
    view: Retained<WKWebView>,
    delegate: Retained<SystemUiDelegate>,
}

impl SystemUiDelegateRegistration {
    pub(super) fn attach(view: Retained<WKWebView>, callbacks: SystemNewWebView) -> Self {
        let delegate = SystemUiDelegate::alloc(view.mtm()).set_ivars(DelegateState {
            callbacks,
            native_identity: Retained::as_ptr(&view) as usize,
            depth: Cell::new(0),
        });
        // SAFETY: NSObject initialization; this registration retains the delegate
        // for the entire lifetime of WebKit's weak property.
        let delegate: Retained<SystemUiDelegate> = unsafe { msg_send![super(delegate), init] };
        unsafe { view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        Self { view, delegate }
    }

    pub(super) fn is_active(&self) -> bool {
        self.delegate.ivars().depth.get() != 0
    }
}

impl Drop for SystemUiDelegateRegistration {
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
