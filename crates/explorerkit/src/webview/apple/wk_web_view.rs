//! The `WKWebView` type the core names on every Apple target.
//!
//! macOS uses objc2-web-kit's binding. objc2-web-kit 0.3.2 binds `WKWebView`
//! only for AppKit, so on iOS this file declares the class and only the
//! methods ExplorerKit calls, each copied from objc2-web-kit 0.3.2's macOS
//! declaration in `src/generated/WKWebView.rs`. Delete the iOS declaration
//! and re-export objc2-web-kit's type once it binds `WKWebView` for UIKit.

#[cfg(target_os = "macos")]
pub(in crate::webview) use objc2_web_kit::WKWebView;

#[cfg(target_os = "ios")]
pub(in crate::webview) use uikit::WKWebView;

#[cfg(target_os = "ios")]
#[allow(
    non_snake_case,
    reason = "method names follow Objective-C, as objc2-web-kit's do"
)]
mod uikit {
    use block2::DynBlock;
    use objc2::{
        extern_class, extern_methods,
        rc::{Allocated, Retained},
        runtime::{AnyObject, ProtocolObject},
        MainThreadOnly,
    };
    use objc2_core_foundation::CGRect;
    use objc2_foundation::{NSError, NSObject, NSString, NSURLRequest, NSURL};
    use objc2_ui_kit::{UIResponder, UIView};
    use objc2_web_kit::{
        WKBackForwardList, WKNavigation, WKNavigationDelegate, WKUIDelegate, WKWebViewConfiguration,
    };

    extern_class!(
        /// WebKit's `WKWebView` on UIKit.
        #[unsafe(super(UIView, UIResponder, NSObject))]
        #[thread_kind = MainThreadOnly]
        #[derive(Debug, PartialEq, Eq, Hash)]
        pub struct WKWebView;
    );

    impl WKWebView {
        extern_methods!(
            #[unsafe(method(configuration))]
            #[unsafe(method_family = none)]
            pub unsafe fn configuration(&self) -> Retained<WKWebViewConfiguration>;
            #[unsafe(method(setCustomUserAgent:))]
            #[unsafe(method_family = none)]
            pub unsafe fn setCustomUserAgent(&self, custom_user_agent: Option<&NSString>);
            #[unsafe(method(navigationDelegate))]
            #[unsafe(method_family = none)]
            pub unsafe fn navigationDelegate(
                &self,
            ) -> Option<Retained<ProtocolObject<dyn WKNavigationDelegate>>>;
            #[unsafe(method(setNavigationDelegate:))]
            #[unsafe(method_family = none)]
            pub unsafe fn setNavigationDelegate(
                &self,
                navigation_delegate: Option<&ProtocolObject<dyn WKNavigationDelegate>>,
            );
            #[unsafe(method(UIDelegate))]
            #[unsafe(method_family = none)]
            pub unsafe fn UIDelegate(&self) -> Option<Retained<ProtocolObject<dyn WKUIDelegate>>>;
            #[unsafe(method(setUIDelegate:))]
            #[unsafe(method_family = none)]
            pub unsafe fn setUIDelegate(
                &self,
                ui_delegate: Option<&ProtocolObject<dyn WKUIDelegate>>,
            );
            #[unsafe(method(backForwardList))]
            #[unsafe(method_family = none)]
            pub unsafe fn backForwardList(&self) -> Retained<WKBackForwardList>;
            #[unsafe(method(loadRequest:))]
            #[unsafe(method_family = none)]
            pub unsafe fn loadRequest(
                &self,
                request: &NSURLRequest,
            ) -> Option<Retained<WKNavigation>>;
            #[unsafe(method(initWithFrame:configuration:))]
            #[unsafe(method_family = init)]
            pub unsafe fn initWithFrame_configuration(
                this: Allocated<Self>,
                frame: CGRect,
                configuration: &WKWebViewConfiguration,
            ) -> Retained<Self>;
            #[unsafe(method(title))]
            #[unsafe(method_family = none)]
            pub unsafe fn title(&self) -> Option<Retained<NSString>>;
            #[unsafe(method(URL))]
            #[unsafe(method_family = none)]
            pub unsafe fn URL(&self) -> Option<Retained<NSURL>>;
            #[unsafe(method(isLoading))]
            #[unsafe(method_family = none)]
            pub unsafe fn isLoading(&self) -> bool;
            #[unsafe(method(canGoBack))]
            #[unsafe(method_family = none)]
            pub unsafe fn canGoBack(&self) -> bool;
            #[unsafe(method(canGoForward))]
            #[unsafe(method_family = none)]
            pub unsafe fn canGoForward(&self) -> bool;
            #[unsafe(method(goBack))]
            #[unsafe(method_family = none)]
            pub unsafe fn goBack(&self) -> Option<Retained<WKNavigation>>;
            #[unsafe(method(goForward))]
            #[unsafe(method_family = none)]
            pub unsafe fn goForward(&self) -> Option<Retained<WKNavigation>>;
            #[unsafe(method(reload))]
            #[unsafe(method_family = none)]
            pub unsafe fn reload(&self) -> Option<Retained<WKNavigation>>;
            #[unsafe(method(stopLoading))]
            #[unsafe(method_family = none)]
            pub unsafe fn stopLoading(&self);
            #[unsafe(method(evaluateJavaScript:completionHandler:))]
            #[unsafe(method_family = none)]
            pub unsafe fn evaluateJavaScript_completionHandler(
                &self,
                java_script_string: &NSString,
                completion_handler: Option<&DynBlock<dyn Fn(*mut AnyObject, *mut NSError)>>,
            );
        );
    }
}
