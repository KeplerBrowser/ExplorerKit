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

pub(super) type DestinationHandler =
    dyn Fn(&NewWebViewRequest) -> Result<X11NewWebViewDestination, SurfaceError>;
pub(super) type NewWebViewHandler = dyn Fn(&NewWebViewRequest) -> NewWebViewDecision;
pub(super) type PendingChildren = RefCell<HashMap<WebViewHandle, NativeView>>;

pub(super) struct ChildRequests {
    pub(super) source: WebViewHandle,
    pub(super) registrar: Option<WebViewRegistrar>,
    pub(super) handler: Rc<RefCell<Option<Rc<NewWebViewHandler>>>>,
    destination: Option<Rc<DestinationHandler>>,
    parent_for_surface: Rc<SurfaceParent>,
    pending: Weak<PendingChildren>,
    connection: Rc<RustConnection>,
    display: gdk::Display,
    sequence: Cell<u64>,
}

impl ChildRequests {
    pub(super) fn new(host: &LinuxX11ViewHost, source: WebViewHandle) -> Self {
        Self {
            source,
            registrar: host.registrar.clone(),
            handler: Rc::default(),
            destination: host.destination_handler.clone(),
            parent_for_surface: host.parent_for_surface.clone(),
            pending: Rc::downgrade(&host.pending_children),
            connection: host.connection.clone(),
            display: host.display.clone(),
            sequence: Cell::new(0),
        }
    }

    pub(super) fn request(
        &self,
        url: String,
        opener: &webkit2gtk::WebView,
        events: &RefCell<Vec<HostEvent>>,
    ) -> NewWindowResponse {
        let Some(sequence) = self.sequence.get().checked_add(1) else {
            return NewWindowResponse::Deny;
        };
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
                Ok(webview) => return NewWindowResponse::Create { webview },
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
        NewWindowResponse::Deny
    }

    fn create(
        &self,
        request: &NewWebViewRequest,
        opener: &webkit2gtk::WebView,
        parent_webview_id: String,
        handler: Rc<NewWebViewHandler>,
    ) -> Result<webkit2gtk::WebView, HostError> {
        let pending = self
            .pending
            .upgrade()
            .ok_or_else(|| host_error("host has closed"))?;
        let registrar = self
            .registrar
            .as_ref()
            .ok_or_else(|| host_error("missing Runtime registrar"))?;
        let registration = registrar.reserve_child(self.source, request.request_id.clone())?;
        let destination = self
            .destination
            .as_ref()
            .ok_or_else(|| host_error("missing X11 child destination handler"))?(
            request
        )
        .map_err(host_error)?;
        let parent = (self.parent_for_surface)(&destination.surface)
            .ok_or_else(|| host_error("surface has no X11 parent"))?;
        let child = registration.webview();
        let slot = X11Slot::new(self.connection.clone(), self.display.clone())?;
        let requests = Self {
            source: child,
            registrar: self.registrar.clone(),
            handler: Rc::new(RefCell::new(Some(handler))),
            destination: self.destination.clone(),
            parent_for_surface: self.parent_for_surface.clone(),
            pending: self.pending.clone(),
            connection: self.connection.clone(),
            display: self.display.clone(),
            sequence: Cell::new(0),
        };
        // WebKit loads the original request after returning the related view.
        let mut view = NativeView::new(
            WebViewBuilder::new().with_related_view(opener.clone()),
            slot,
            requests,
            true,
        )?;
        view.attach(parent, destination.viewport)?;
        let native = view.page.webview();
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
        registration.commit_with_surface(created, destination.surface, destination.viewport);
        Ok(native)
    }
}
