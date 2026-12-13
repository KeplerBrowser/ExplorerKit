//! The UIKit side of a system view: the `WKWebView` in the app's `UIView`,
//! its frame there, and first responder.
//!
//! The view keeps WebKit's default settings.

use objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
use objc2_core_foundation::CGRect;
use objc2_ui_kit::UIView;
use objc2_web_kit::WKWebViewConfiguration;
use raw_window_handle::{RawWindowHandle, WindowHandle};

use crate::{
    host::HostError,
    webview::apple::{frame, NativeView, WKWebView},
    SurfaceViewport,
};

pub(super) struct SystemView(Retained<WKWebView>);

impl SystemView {
    /// Creates the view at `viewport` inside `parent`.
    pub(super) fn new(
        parent: &UIView,
        viewport: SurfaceViewport,
        configuration: &WKWebViewConfiguration,
        main_thread: MainThreadMarker,
    ) -> Self {
        // SAFETY: WKWebView's designated initializer, on the main thread.
        let view = unsafe {
            WKWebView::initWithFrame_configuration(
                WKWebView::alloc(main_thread),
                frame_in(viewport),
                configuration,
            )
        };
        parent.addSubview(&view);
        Self(view)
    }

    pub(super) fn attach(&self, parent: &UIView, viewport: SurfaceViewport) {
        self.0.setFrame(frame_in(viewport));
        parent.addSubview(&self.0);
    }

    pub(super) fn set_frame(&self, viewport: SurfaceViewport) -> Result<(), HostError> {
        self.0
            .superview()
            .ok_or_else(|| HostError::new("system webview has no parent view"))?;
        self.0.setFrame(frame_in(viewport));
        Ok(())
    }

    pub(super) fn detach(&self) {
        self.0.removeFromSuperview();
    }
}

impl NativeView for SystemView {
    fn webview(&self) -> Retained<WKWebView> {
        self.0.clone()
    }

    fn focus(&self) -> Result<(), HostError> {
        if self.0.window().is_none() {
            return Err(HostError::new("system webview is not in a window"));
        }
        if !self.0.becomeFirstResponder() {
            return Err(HostError::new(
                "system webview did not take first responder",
            ));
        }
        Ok(())
    }

    fn blur(&self) -> Result<(), HostError> {
        // Resigning is a request; UIKit may keep the view first responder.
        self.0.resignFirstResponder();
        Ok(())
    }
}

impl Drop for SystemView {
    fn drop(&mut self) {
        self.0.removeFromSuperview();
    }
}

/// The app's `UIView` behind a surface's UIKit window handle.
pub(super) fn parent_view<'a>(handle: &'a WindowHandle<'_>) -> Result<&'a UIView, HostError> {
    match handle.as_raw() {
        // SAFETY: A UIKit handle names a live UIView, which the app keeps alive
        // while the handle is borrowed.
        RawWindowHandle::UiKit(handle) => Ok(unsafe { handle.ui_view.cast::<UIView>().as_ref() }),
        _ => Err(HostError::new("surface parent is not a UIKit view")),
    }
}

/// Logical points at the viewport's scale, from the parent's top-left corner.
/// Not the parent's `contentScaleFactor`: a view that draws nothing keeps 1.0
/// on any screen.
fn frame_in(viewport: SurfaceViewport) -> CGRect {
    frame(0.0, true, f64::from(viewport.scale_factor), viewport)
}
