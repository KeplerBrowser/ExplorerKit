use std::cell::Cell;
use std::rc::Weak;

use explorerkit_embedder::PopupCreated;

use super::*;

/// An app-owned X11 surface and initial viewport for a native WebKitGTK child.
pub struct X11NewWebViewDestination {
    surface: HostSurface,
    viewport: SurfaceViewport,
}

impl X11NewWebViewDestination {
    /// Supplies the surface identity and its parent-relative physical viewport.
    pub fn new(surface: HostSurface, viewport: SurfaceViewport) -> Self {
        Self { surface, viewport }
    }
}

/// An app-owned composited surface and initial viewport for a native Wayland WebKitGTK child.
#[cfg(all(feature = "servo", feature = "system-webview"))]
pub struct WaylandNewWebViewDestination {
    surface: HostSurface,
    viewport: SurfaceViewport,
}

#[cfg(all(feature = "servo", feature = "system-webview"))]
impl WaylandNewWebViewDestination {
    /// Supplies the surface identity and physical viewport used by the frame callback.
    pub fn new(surface: HostSurface, viewport: SurfaceViewport) -> Self {
        Self { surface, viewport }
    }
}

pub(super) type X11DestinationHandler =
    dyn Fn(&NewWebViewRequest) -> Result<X11NewWebViewDestination, SurfaceError>;
#[cfg(all(feature = "servo", feature = "system-webview"))]
pub(super) type WaylandDestinationHandler =
    dyn Fn(&NewWebViewRequest) -> Result<WaylandNewWebViewDestination, SurfaceError>;
pub(super) type NewWebViewHandler = dyn Fn(&NewWebViewRequest) -> NewWebViewDecision;
pub(super) type PendingChildren = RefCell<HashMap<WebViewHandle, NativeView>>;

pub(super) struct ChildRequests {
    source: WebViewHandle,
    pub(super) settings: Option<webkit2gtk::Settings>,
    registrar: Option<WebViewRegistrar>,
    pub(super) handler: Rc<RefCell<Option<Rc<NewWebViewHandler>>>>,
    pending: Weak<PendingChildren>,
    placement: Rc<ChildPlacement>,
    sequence: Cell<u64>,
}

enum ChildPlacement {
    X11 {
        destination: Option<Rc<X11DestinationHandler>>,
        parent_for_surface: Rc<SurfaceParent>,
        connection: Rc<RustConnection>,
        display: gdk::Display,
    },
    #[cfg(all(feature = "servo", feature = "system-webview"))]
    Wayland(Option<Rc<WaylandDestinationHandler>>),
}

impl ChildRequests {
    pub(super) fn new(
        host: &LinuxX11ViewHost,
        source: WebViewHandle,
        settings: Option<webkit2gtk::Settings>,
    ) -> Self {
        let placement = match &host.placement {
            Placement::X11(x11) => ChildPlacement::X11 {
                destination: host.x11_destination.clone(),
                parent_for_surface: x11.parent_for_surface.clone(),
                connection: x11.connection.clone(),
                display: x11.display.clone(),
            },
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            Placement::Wayland(_) => ChildPlacement::Wayland(host.wayland_destination.clone()),
        };
        Self {
            source,
            settings,
            registrar: host.registrar.clone(),
            handler: Rc::default(),
            pending: Rc::downgrade(&host.pending_children),
            placement: Rc::new(placement),
            sequence: Cell::new(0),
        }
    }

    pub(super) fn request(
        &self,
        url: String,
        opener: &WebView,
        events: &RefCell<Vec<HostEvent>>,
    ) -> Option<WebView> {
        let sequence = self.sequence.get().checked_add(1)?;
        self.sequence.set(sequence);
        let request = NewWebViewRequest {
            source: self.source,
            request_id: format!("{}:{sequence}", self.source.raw()),
            parent_url: opener.uri().map(Into::into),
            target_url: Some(url),
            window_features: None,
            wants_popup: None,
        };
        let parent_webview_id = format!("{:p}", opener.as_ptr());
        let handler = self.handler.borrow().clone();
        if let Some(handler) =
            handler.filter(|handler| handler(&request) == NewWebViewDecision::Create)
        {
            match self.create(&request, opener, parent_webview_id, handler) {
                Ok(webview) => return Some(webview),
                Err(error) => events.borrow_mut().push(HostEvent::PopupCreationFailed {
                    request_id: request.request_id,
                    error_message: error.to_string(),
                }),
            }
        } else {
            events.borrow_mut().push(HostEvent::PopupRequested {
                request_id: request.request_id,
                parent_webview_id,
                parent_url: request.parent_url,
                target_url: request.target_url,
                window_features: None,
                wants_popup: None,
                policy: PopupRequestPolicy::DefaultDeny,
            });
        }
        None
    }

    fn create(
        &self,
        request: &NewWebViewRequest,
        opener: &WebView,
        parent_webview_id: String,
        handler: Rc<NewWebViewHandler>,
    ) -> Result<WebView, HostError> {
        let pending = self
            .pending
            .upgrade()
            .ok_or_else(|| host_error("host has closed"))?;
        let registrar = self
            .registrar
            .as_ref()
            .ok_or_else(|| host_error("missing Runtime registrar"))?;
        let registration = registrar.reserve_child(self.source, request.request_id.clone())?;
        let child = registration.webview();
        let requests = Self {
            source: child,
            // A related view needs the opener's settings as well as its context.
            settings: self.settings.clone(),
            registrar: self.registrar.clone(),
            handler: Rc::new(RefCell::new(Some(handler))),
            pending: self.pending.clone(),
            placement: self.placement.clone(),
            sequence: Cell::new(0),
        };
        // WebKit loads the original request after returning the related view.
        let make_view = |slot| {
            NativeView::new(
                WebView::builder().related_view(opener),
                slot,
                child,
                self.registrar.clone(),
                requests,
                true,
            )
        };
        let (view, surface, viewport) = match &*self.placement {
            ChildPlacement::X11 {
                destination,
                parent_for_surface,
                connection,
                display,
            } => {
                let destination = destination
                    .as_ref()
                    .ok_or_else(|| host_error("missing X11 child destination handler"))?(
                    request
                )
                .map_err(host_error)?;
                let parent = parent_for_surface(&destination.surface)
                    .ok_or_else(|| host_error("surface has no X11 parent"))?;
                let slot = X11Slot::new(connection.clone(), display.clone())?;
                let mut view = make_view(ViewSlot::X11(slot));
                view.attach_x11(parent, destination.viewport)?;
                (view, destination.surface, destination.viewport)
            }
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            ChildPlacement::Wayland(destination) => {
                let destination = destination
                    .as_ref()
                    .ok_or_else(|| wayland::error("missing child destination handler"))?(
                    request
                )
                .map_err(wayland::error)?;
                let mut view = make_view(ViewSlot::Wayland(WaylandSlot::new()));
                view.attach_wayland(&destination.surface, destination.viewport)?;
                (view, destination.surface, destination.viewport)
            }
        };
        let native = view.page.clone();
        let created = PopupCreated {
            request_id: request.request_id.clone(),
            parent_webview_id,
            child_webview_id: format!("{:p}", native.as_ptr()),
            parent_url: request.parent_url.clone(),
            target_url: request.target_url.clone(),
            window_features: None,
            wants_popup: None,
        };
        pending.borrow_mut().insert(child, view);
        registration.commit_with_surface(created, surface, viewport);
        Ok(native)
    }
}
