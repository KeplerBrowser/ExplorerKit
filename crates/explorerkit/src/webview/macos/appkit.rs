//! The AppKit side of a system view: ExplorerKit's `WKWebView` subclass, its
//! frame and visibility in the app's view tree, and the file open panel.
//!
//! The behaviour below is what Wry applied before ExplorerKit created these
//! views itself. Each choice is one explicit line; none is yet decided as
//! ExplorerKit policy.

use std::{cell::RefCell, ptr::null_mut};

use block2::DynBlock;
use explorerkit_embedder::HostError;
use explorerkit_host::SurfaceViewport;
use objc2::{
    define_class, msg_send, rc::Retained, runtime::Bool, sel, DefinedClass, MainThreadMarker,
    MainThreadOnly,
};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSEvent, NSModalResponseOK, NSOpenPanel, NSResponder, NSView,
};
use objc2_foundation::{NSArray, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL};
use objc2_web_kit::{
    WKAudiovisualMediaTypes, WKOpenPanelParameters, WKWebView, WKWebViewConfiguration,
};

use crate::webview::apple::NativeView;

/// `NSEvent.buttonNumber` of the back and forward mouse buttons.
const BACK_BUTTON: isize = 3;
const FORWARD_BUTTON: isize = 4;

/// Runs before a history step the mouse starts, as the host's own back and
/// forward commands do first. Cleared when the view's owner drops it.
#[derive(Default)]
pub(super) struct HistoryHook(RefCell<Option<Box<dyn Fn()>>>);

define_class!(
    #[unsafe(super(WKWebView))]
    #[ivars = HistoryHook]
    pub(super) struct SystemWebView;

    unsafe impl NSObjectProtocol for SystemWebView {}

    impl SystemWebView {
        // Cmd-key shortcuts go to the app's menu, not the page.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, _event: &NSEvent) -> Bool {
            Bool::NO
        }

        // The first click into an inactive window also reaches the page.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> Bool {
            Bool::YES
        }

        // The back and forward buttons move through history on release; the
        // page sees no event for them. Other extra buttons go through
        // mouseDown: and mouseUp:, as Wry sent them; WebKit still reports
        // them to the page as the button they are.
        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            if !matches!(event.buttonNumber(), BACK_BUTTON | FORWARD_BUTTON) {
                self.as_responder().mouseDown(event);
            }
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            let button = event.buttonNumber();
            if !matches!(button, BACK_BUTTON | FORWARD_BUTTON) {
                self.as_responder().mouseUp(event);
                return;
            }
            if let Some(hook) = &*self.ivars().0.borrow() {
                hook();
            }
            // SAFETY: AppKit delivers mouse events on the main thread to a live view.
            unsafe {
                if button == BACK_BUTTON {
                    drop(self.goBack());
                } else {
                    drop(self.goForward());
                }
            }
        }
    }
);

impl SystemWebView {
    fn as_responder(&self) -> &NSResponder {
        self
    }
}

/// A system view ExplorerKit created inside its container. Dropping it removes
/// the view from the container.
pub(super) struct SystemView(Retained<SystemWebView>);

impl SystemView {
    /// Creates the view at `viewport` inside `container`, applying the shared
    /// page settings to `configuration` first.
    pub(super) fn new(
        container: &NSView,
        viewport: SurfaceViewport,
        configuration: &WKWebViewConfiguration,
    ) -> Result<Self, HostError> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| HostError::new("system webview must be created on the main thread"))?;
        configure(configuration);
        let frame = frame_in(container, viewport)?;
        let view = SystemWebView::alloc(mtm).set_ivars(HistoryHook::default());
        // SAFETY: WKWebView's designated initializer, on the main thread.
        let view: Retained<SystemWebView> =
            unsafe { msg_send![super(view), initWithFrame: frame, configuration: configuration] };
        // The view keeps its distance from the container's top when it resizes.
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        // SAFETY: Public WKWebView properties, set on the main thread.
        unsafe {
            view.setAllowsBackForwardNavigationGestures(false);
            view.setAllowsLinkPreview(true);
            // Safari's Web Inspector can attach in debug builds only.
            #[cfg(debug_assertions)]
            if view.respondsToSelector(sel!(setInspectable:)) {
                view.setInspectable(true);
            }
        }
        container.addSubview(&view);
        Ok(Self(view))
    }

    /// Sets what runs before a mouse back or forward step.
    pub(super) fn set_history_hook(&self, hook: impl Fn() + 'static) {
        *self.0.ivars().0.borrow_mut() = Some(Box::new(hook));
    }

    pub(super) fn set_bounds(&self, viewport: SurfaceViewport) -> Result<(), HostError> {
        // SAFETY: The retained view is used on its AppKit thread.
        let container = unsafe { self.0.superview() }
            .ok_or_else(|| HostError::new("system webview has no container"))?;
        self.0.setFrame(frame_in(&container, viewport)?);
        Ok(())
    }

    pub(super) fn set_visible(&self, visible: bool) {
        self.0.setHidden(!visible);
    }
}

impl NativeView for SystemView {
    fn webview(&self) -> Retained<WKWebView> {
        Retained::into_super(self.0.clone())
    }

    fn focus(&self) -> Result<(), HostError> {
        let window = self
            .0
            .window()
            .ok_or_else(|| HostError::new("system webview is not in a window"))?;
        window.makeFirstResponder(Some(&self.0));
        Ok(())
    }

    fn blur(&self) -> Result<(), HostError> {
        // SAFETY: The WKWebView's ExplorerKit-owned container is retained, and an
        // attached container's superview is the current app-owned parent.
        let container = unsafe { self.0.superview() };
        let parent = container
            .as_ref()
            .and_then(|container| unsafe { container.superview() });
        let Some(window) = parent.as_ref().and_then(|parent| parent.window()) else {
            // Outside a window the view holds no focus.
            return Ok(());
        };
        if !window.makeFirstResponder(parent.as_deref().map(|view| &**view)) {
            window.makeFirstResponder(None);
        }
        Ok(())
    }
}

impl Drop for SystemView {
    fn drop(&mut self) {
        self.0.ivars().0.borrow_mut().take();
        self.0.removeFromSuperview();
    }
}

/// Page settings every system view gets.
fn configure(configuration: &WKWebViewConfiguration) {
    // SAFETY: Public WKWebViewConfiguration and WKPreferences properties, set
    // before the view is created; the private key is checked by WebKit's KVC.
    unsafe {
        // Media, audible included, may play without a user gesture.
        configuration.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::None);
        let preferences = configuration.preferences();
        // Elements may enter fullscreen (public since macOS 12.3).
        if preferences.respondsToSelector(sel!(setElementFullscreenEnabled:)) {
            preferences.setElementFullscreenEnabled(true);
        }
        // Tab also moves focus to links (public since macOS 10.12.4).
        preferences.setTabFocusesLinks(true);
        // Web Inspector's in-page tools in debug builds only (private key).
        #[cfg(debug_assertions)]
        {
            let yes = objc2_foundation::NSNumber::numberWithBool(true);
            let _: () = msg_send![
                &*preferences,
                setValue: &*yes,
                forKey: &*NSString::from_str("developerExtrasEnabled")
            ];
        }
    }
}

/// The view's frame in `container` for a physical-pixel `viewport`.
fn frame_in(container: &NSView, viewport: SurfaceViewport) -> Result<NSRect, HostError> {
    let scale = container
        .window()
        .ok_or_else(|| HostError::new("system webview container is not in a window"))?
        .backingScaleFactor();
    Ok(frame(
        container.frame().size.height,
        container.isFlipped(),
        scale,
        viewport,
    ))
}

/// Logical points at the window's scale, rounded, measured from the top of a
/// container `height` points tall.
fn frame(height: f64, flipped: bool, scale: f64, viewport: SurfaceViewport) -> NSRect {
    let logical = |pixels: f64| (pixels / scale).round();
    let (x, y) = (
        logical(f64::from(viewport.origin.x)),
        logical(f64::from(viewport.origin.y)),
    );
    let size = NSSize::new(
        logical(f64::from(viewport.size.width)),
        logical(f64::from(viewport.size.height)),
    );
    let y = if flipped { y } else { height - y - size.height };
    NSRect::new(NSPoint::new(x, y), size)
}

/// A file input's chooser: a modal open panel honouring the page's multiple
/// and directory choices. Cancelling answers nil.
pub(super) fn run_open_panel(
    parameters: &WKOpenPanelParameters,
    completion: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        completion.call((null_mut(),));
        return;
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    // SAFETY: WebKit's parameters are live for this callback.
    unsafe {
        panel.setAllowsMultipleSelection(parameters.allowsMultipleSelection());
        panel.setCanChooseDirectories(parameters.allowsDirectories());
    }
    if panel.runModal() == NSModalResponseOK {
        let urls = panel.URLs();
        completion.call((Retained::as_ptr(&urls).cast_mut(),));
    } else {
        completion.call((null_mut(),));
    }
}

#[cfg(test)]
mod tests {
    use explorerkit_host::{SurfacePoint, SurfaceSize};

    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    #[test]
    fn frames_are_rounded_logical_points_from_the_top() {
        let viewport = |x, y, width, height| {
            SurfaceViewport::with_origin(
                SurfacePoint::new(x, y),
                SurfaceSize::new(width, height),
                1.0,
            )
        };
        // Unflipped containers measure from the bottom.
        assert_eq!(
            frame(300.0, false, 2.0, viewport(20, 30, 300, 200)),
            rect(10.0, 185.0, 150.0, 100.0)
        );
        // 5 / 2 rounds to 3, as Wry's conversion did.
        assert_eq!(
            frame(300.0, false, 2.0, viewport(10, 5, 250, 150)),
            rect(5.0, 222.0, 125.0, 75.0)
        );
        assert_eq!(
            frame(300.0, true, 2.0, viewport(10, 5, 250, 150)),
            rect(5.0, 3.0, 125.0, 75.0)
        );
        assert_eq!(
            frame(300.0, false, 1.0, viewport(20, 30, 300, 200)),
            rect(20.0, 70.0, 300.0, 200.0)
        );
        assert_eq!(
            frame(300.0, true, 1.0, viewport(20, 30, 300, 200)),
            rect(20.0, 30.0, 300.0, 200.0)
        );
    }
}
