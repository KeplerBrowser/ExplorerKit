use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt::Display,
    num::NonZeroU32,
    rc::Rc,
};

use gtk::{gdk, glib::Propagation, prelude::*};
use webkit2gtk::{
    AutoplayPolicy, BackForwardList, BackForwardListExt, BackForwardListItemExt, LoadEvent,
    PermissionRequestExt, SettingsExt, URIRequestExt, URIResponseExt, WebResource, WebResourceExt,
    WebView, WebViewBuilder, WebViewExt, WebsitePolicies,
};
use x11rb::{
    connection::Connection,
    protocol::xproto::{ConfigureWindowAux, ConnectionExt, Window},
    rust_connection::RustConnection,
};

use crate::{
    events::PopupRequestPolicy,
    host::{Host, HostError, WebViewRegistrar},
    input::HostInputEvent,
    runtime::{NewWebViewDecision, NewWebViewRequest, SessionHandle},
    site_data::{SiteDataError, SiteDataOperation, WebsiteStoreId},
    surface::SurfaceError,
    webview::{WebViewCommand, WebViewHandle},
    HostEvent, HostSurface, LoadStatusKind, SurfaceSize, SurfaceViewport,
};

mod children;
#[cfg(feature = "find")]
mod find;
mod javascript;
mod stores;
#[cfg(all(feature = "servo", feature = "system-webview"))]
mod wayland;
#[cfg(all(feature = "servo", feature = "system-webview"))]
use wayland::{FrameSink, WaylandSlot};

#[cfg(all(feature = "servo", feature = "system-webview"))]
use children::WaylandDestinationHandler;
#[cfg(all(feature = "servo", feature = "system-webview"))]
pub use children::WaylandNewWebViewDestination;
pub use children::X11NewWebViewDestination;
use children::{ChildRequests, NewWebViewHandler, PendingChildren, X11DestinationHandler};

type SurfaceParent = dyn Fn(&HostSurface) -> Option<NonZeroU32>;
type ViewUpdate = (WebViewHandle, Result<Vec<HostEvent>, HostError>);

// X11 numbers the extra mouse buttons after the four scroll directions.
const BACK_BUTTON: u32 = 8;
const FORWARD_BUTTON: u32 = 9;

#[cfg(all(feature = "servo", feature = "system-webview"))]
mod mixed;
#[cfg(all(feature = "servo", feature = "system-webview"))]
pub use mixed::{LinuxViewHost, LinuxWebViewKind, LinuxWebViewOptions};

/// A WebKitGTK runtime host for app-owned X11 windows.
pub struct LinuxX11ViewHost {
    placement: Placement,
    system_user_agent: super::UserAgent,
    views: HashMap<WebViewHandle, NativeView>,
    stores: stores::Stores,
    pending_children: Rc<PendingChildren>,
    registrar: Option<WebViewRegistrar>,
    x11_destination: Option<Rc<X11DestinationHandler>>,
    #[cfg(all(feature = "servo", feature = "system-webview"))]
    wayland_destination: Option<Rc<WaylandDestinationHandler>>,
}

enum Placement {
    X11(X11Placement),
    #[cfg(all(feature = "servo", feature = "system-webview"))]
    Wayland(Rc<RefCell<FrameSink>>),
}

struct X11Placement {
    parent_for_surface: Rc<SurfaceParent>,
    display: gdk::Display,
    connection: Rc<RustConnection>,
    root: Window,
}

impl LinuxX11ViewHost {
    /// Creates a host on the app's GTK UI thread.
    ///
    /// GTK must use X11. The resolver receives the surface being attached and
    /// returns its app-owned parent window ID on GTK's X11 display and screen.
    /// An XCB window ID can be used directly. Keep the parent alive until the
    /// view is detached or destroyed.
    ///
    /// Use this host with `Runtime::new`. Call `Runtime::perform_updates` or
    /// `Runtime::perform_all_updates` regularly on the same thread to service
    /// GTK. Pass parent-relative physical pixels in the surface viewport and
    /// let X11 deliver input to the native child.
    ///
    /// Views in the host share a WebKitGTK browsing context per website store.
    /// Persistent cookies use the program's XDG data directory.
    pub fn new(
        parent_for_surface: impl Fn(&HostSurface) -> Option<NonZeroU32> + 'static,
    ) -> Result<Self, HostError> {
        Self::from_parent_resolver(Rc::new(parent_for_surface))
    }

    fn from_parent_resolver(parent_for_surface: Rc<SurfaceParent>) -> Result<Self, HostError> {
        let display = gtk_display(gdk::Backend::X11)?;
        let (connection, screen) =
            x11rb::connect(Some(display.name().as_str())).map_err(host_error)?;
        let root = connection.setup().roots[screen].root;
        Ok(Self::with_placement(Placement::X11(X11Placement {
            parent_for_surface,
            display,
            connection: Rc::new(connection),
            root,
        })))
    }

    #[cfg(all(feature = "servo", feature = "system-webview"))]
    fn from_wayland(present: Rc<RefCell<FrameSink>>) -> Result<Self, HostError> {
        gtk_display(gdk::Backend::Wayland)?;
        Ok(Self::with_placement(Placement::Wayland(present)))
    }

    fn with_placement(placement: Placement) -> Self {
        Self {
            placement,
            system_user_agent: Default::default(),
            views: HashMap::new(),
            stores: stores::Stores::default(),
            pending_children: Rc::default(),
            registrar: None,
            x11_destination: None,
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            wayland_destination: None,
        }
    }

    /// Sets the user agent for WebKitGTK roots and related views.
    /// Invalid values fail at root creation.
    pub fn with_system_user_agent(mut self, value: super::UserAgent) -> Self {
        self.system_user_agent = value;
        self
    }

    /// Receives each original WebKitGTK download on the GTK thread, including
    /// downloads from related views in any website store. Do not reenter Runtime.
    /// Without a handler or on WebKitGTK before 2.40, downloads are cancelled.
    ///
    /// Read the source URI from the request. Connect `decide-destination` before
    /// returning to receive the suggested filename. Return `true` from that
    /// signal to claim the download or ExplorerKit cancels it. To decide later,
    /// clone the download and call `set_destination` or `cancel` on the GTK thread.
    /// Use a new path in a private staging directory. WebKitGTK can remove an
    /// existing file on failure even when overwriting is disabled.
    /// Settle pending decisions and release your handlers when done.
    ///
    /// Track progress on the download itself. WebKitGTK emits `finished` even
    /// after `failed`, so observe both signals to distinguish success.
    pub fn with_download_handler(
        mut self,
        handler: impl Fn(&webkit2gtk::Download) + 'static,
    ) -> Self {
        self.stores.download_handler = Some(Rc::new(handler));
        self
    }

    /// Supplies an app-owned X11 surface for each accepted child request.
    ///
    /// This runs synchronously on the GTK thread, after the source's Runtime
    /// handler returns Create. Return a surface whose X11 parent is available
    /// from the host's resolver. Keep that parent alive until detach or destroy.
    /// The callback may prepare the destination but must not reenter Runtime
    /// or run a nested event loop.
    pub fn with_new_webview_destination_handler(
        mut self,
        handler: impl Fn(&NewWebViewRequest) -> Result<X11NewWebViewDestination, SurfaceError> + 'static,
    ) -> Self {
        self.x11_destination = Some(Rc::new(handler));
        self
    }

    #[cfg(all(feature = "servo", feature = "system-webview"))]
    fn contains_view(&self, webview: WebViewHandle) -> bool {
        self.views.contains_key(&webview) || self.pending_children.borrow().contains_key(&webview)
    }

    fn collect_children(&mut self) {
        let pending = std::mem::take(&mut *self.pending_children.borrow_mut());
        self.views.extend(pending);
        self.views.retain(|_, view| !view.closed.get());
    }

    fn view(&mut self, webview: WebViewHandle) -> Result<&mut NativeView, HostError> {
        self.collect_children();
        self.views
            .get_mut(&webview)
            .ok_or_else(|| host_error("unknown webview"))
    }

    fn drain_updates(&mut self, webviews: &[WebViewHandle]) -> Vec<ViewUpdate> {
        // A native close during this GTK iteration has already retired its Runtime handle.
        let results = webviews
            .iter()
            .map(|&handle| {
                let result = self
                    .views
                    .get_mut(&handle)
                    .map(|view| {
                        if view.closed.get() {
                            Vec::new()
                        } else {
                            #[cfg(all(feature = "servo", feature = "system-webview"))]
                            if let (true, Placement::Wayland(sink), ViewSlot::Wayland(slot)) =
                                (view.ready.get(), &self.placement, &view.slot)
                            {
                                slot.present(handle, sink);
                            }
                            view.drain_events()
                        }
                    })
                    .ok_or_else(|| host_error("unknown webview"));
                (handle, result)
            })
            .collect();
        self.collect_children();
        results
    }
}

impl Host for LinuxX11ViewHost {
    fn set_webview_registrar(&mut self, registrar: WebViewRegistrar) {
        self.registrar = Some(registrar);
    }

    fn shutdown(&mut self) -> Result<(), HostError> {
        let pending = std::mem::take(&mut *self.pending_children.borrow_mut());
        drop(pending);
        self.views.clear();
        self.stores = stores::Stores::default();
        pump_gtk();
        Ok(())
    }

    fn clear_website_data(
        &mut self,
        store: WebsiteStoreId,
    ) -> Result<SiteDataOperation<()>, SiteDataError> {
        self.collect_children();
        self.stores.clear(store, self.views.values())
    }

    fn create_webview(
        &mut self,
        session: SessionHandle,
        webview: WebViewHandle,
    ) -> Result<(), HostError> {
        self.create_webview_with_store(session, webview, None)
    }

    fn create_webview_with_store(
        &mut self,
        _session: SessionHandle,
        webview: WebViewHandle,
        store: Option<WebsiteStoreId>,
    ) -> Result<(), HostError> {
        let slot = match &self.placement {
            Placement::X11(x11) => {
                ViewSlot::X11(X11Slot::new(x11.connection.clone(), x11.display.clone())?)
            }
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            Placement::Wayland(_) => ViewSlot::Wayland(WaylandSlot::new()),
        };
        let settings = if self.system_user_agent == Default::default() {
            None
        } else {
            let settings = webkit2gtk::Settings::new();
            let native = settings
                .user_agent()
                .ok_or_else(|| host_error("missing WebKitGTK user agent"))?;
            let value = self.system_user_agent.resolve(&native)?;
            settings.set_user_agent(Some(&value));
            // WebKitGTK's setter can reject invalid products without an error.
            if settings.user_agent().as_deref() != Some(value.as_str()) {
                return Err(host_error("WebKitGTK rejected the user agent"));
            }
            Some(settings)
        };
        let requests = ChildRequests::new(self, webview, settings);
        let page = WebView::builder().web_context(self.stores.context(store)?);
        self.views.insert(
            webview,
            NativeView::new(page, slot, webview, self.registrar.clone(), requests, false),
        );
        Ok(())
    }

    fn destroy_webview(&mut self, webview: WebViewHandle) -> Result<(), HostError> {
        self.collect_children();
        self.views
            .remove(&webview)
            .map(drop)
            .ok_or_else(|| host_error("unknown webview"))
    }

    fn attach_surface(
        &mut self,
        webview: WebViewHandle,
        surface: &HostSurface,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.attach_surface_with_viewport(webview, surface, SurfaceViewport::new(size, 1.0))
    }

    fn attach_surface_with_viewport(
        &mut self,
        webview: WebViewHandle,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        match &self.placement {
            Placement::X11(x11) => {
                let parent = (x11.parent_for_surface)(surface)
                    .ok_or_else(|| host_error("surface has no X11 parent"))?;
                self.view(webview)?.attach_x11(parent, viewport)?;
            }
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            Placement::Wayland(_) => self.view(webview)?.attach_wayland(surface, viewport)?,
        }
        Ok(Vec::new())
    }

    fn resize_surface(
        &mut self,
        webview: WebViewHandle,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        let view = self.view(webview)?;
        let viewport = view
            .viewport
            .get()
            .ok_or_else(|| host_error("webview has no attached surface"))?;
        view.set_viewport(viewport.with_size(size), None)?;
        Ok(Vec::new())
    }

    #[cfg(all(feature = "servo", feature = "system-webview"))]
    fn set_surface_scale_factor(
        &mut self,
        webview: WebViewHandle,
        scale_factor: f32,
    ) -> Result<Vec<HostEvent>, HostError> {
        if matches!(self.placement, Placement::Wayland(_)) {
            let view = self.view(webview)?;
            let viewport = view
                .viewport
                .get()
                .ok_or_else(|| wayland::error("no attached surface"))?;
            view.set_viewport(viewport.with_scale_factor(scale_factor), Some(viewport))?;
        }
        Ok(Vec::new())
    }

    fn update_surface_viewport(
        &mut self,
        webview: WebViewHandle,
        viewport: SurfaceViewport,
        previous_viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.view(webview)?
            .set_viewport(viewport, Some(previous_viewport))?;
        Ok(Vec::new())
    }

    fn detach_surface(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        match &self.placement {
            Placement::X11(x11) => {
                let root = x11.root;
                let view = self.view(webview)?;
                let slot = view.slot.x11();
                slot.widget.hide();
                slot.display.sync();
                slot.reparent(root, 0, 0)?;
                view.viewport.set(None);
            }
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            Placement::Wayland(_) => {
                let view = self.view(webview)?;
                view.slot.wayland_mut().detach(&view.page);
                view.viewport.set(None);
            }
        }
        Ok(Vec::new())
    }

    fn set_popup_policy(
        &mut self,
        webview: WebViewHandle,
        popup_policy: PopupRequestPolicy,
    ) -> Result<Vec<HostEvent>, HostError> {
        match popup_policy {
            PopupRequestPolicy::DefaultDeny => {
                self.set_new_webview_handler(webview, None)?;
                Ok(Vec::new())
            }
            PopupRequestPolicy::ManagedChild => Err(host_error(
                "use the per-view new webview handler for WebKitGTK children",
            )),
        }
    }

    fn set_new_webview_handler(
        &mut self,
        webview: WebViewHandle,
        handler: Option<Rc<NewWebViewHandler>>,
    ) -> Result<(), HostError> {
        if handler.is_some() {
            match &self.placement {
                Placement::X11(_) if self.x11_destination.is_none() => {
                    return Err(host_error("no X11 child destination handler is installed"));
                }
                #[cfg(all(feature = "servo", feature = "system-webview"))]
                Placement::Wayland(_) if self.wayland_destination.is_none() => {
                    return Err(wayland::error("no child destination handler is installed"));
                }
                _ => {}
            }
        }
        let previous = self.view(webview)?.handler.replace(handler);
        drop(previous);
        Ok(())
    }

    fn dispatch_webview_command(
        &mut self,
        webview: WebViewHandle,
        command: &WebViewCommand,
    ) -> Result<Vec<HostEvent>, HostError> {
        let view = self.view(webview)?;
        #[cfg(feature = "find")]
        if super::find::navigates(command) {
            view.evaluations.dismiss_find();
        }
        match command {
            WebViewCommand::LoadUrl(request) => view.page.load_uri(&request.url),
            WebViewCommand::GoBack => view.page.go_back(),
            WebViewCommand::GoForward => view.page.go_forward(),
            WebViewCommand::Reload => view.page.reload(),
            WebViewCommand::StopLoading => {
                view.document.set(DocumentLoad::Idle);
                view.page.stop_loading();
            }
            WebViewCommand::Focus | WebViewCommand::Blur => {
                return Err(host_error(format!(
                    "{command:?} is unsupported by this host"
                )))
            }
        }
        Ok(Vec::new())
    }

    fn system_webview_is_loading(&mut self, webview: WebViewHandle) -> Result<bool, HostError> {
        Ok(self.view(webview)?.page.is_loading())
    }

    #[cfg(feature = "find")]
    fn find(
        &mut self,
        webview: WebViewHandle,
        action: crate::FindAction,
    ) -> Result<crate::FindRequest, HostError> {
        let view = self.view(webview)?;
        Ok(view.evaluations.find(&view.page, action))
    }

    fn evaluate_javascript(
        &mut self,
        webview: WebViewHandle,
        evaluation_id: &str,
        script: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        let view = self.view(webview)?;
        view.evaluations.submit(&view.page, evaluation_id, script)?;
        Ok(Vec::new())
    }

    fn dispatch_input_event(
        &mut self,
        webview: WebViewHandle,
        event: &HostInputEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        #[cfg(all(feature = "servo", feature = "system-webview"))]
        if matches!(self.placement, Placement::Wayland(_)) {
            let view = self.view(webview)?;
            view.slot.wayland_mut().dispatch(&view.page, event)?;
            return Ok(Vec::new());
        }
        let _ = (webview, event);
        Err(host_error("synthetic input is unsupported by this host"))
    }

    fn synthesize_webview_command_events(&self) -> bool {
        false
    }

    fn perform_updates(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        self.view(webview)?;
        pump_gtk();
        self.drain_updates(&[webview]).remove(0).1
    }

    fn perform_all_updates(
        &mut self,
        webviews: &[WebViewHandle],
    ) -> Result<Vec<ViewUpdate>, HostError> {
        self.collect_children();
        pump_gtk();
        Ok(self.drain_updates(webviews))
    }

    fn observe_webview_events(
        &mut self,
        _webview: WebViewHandle,
        _events: &[HostEvent],
    ) -> Result<(), HostError> {
        Ok(())
    }
}

#[derive(Default)]
enum DocumentLoad {
    #[default]
    Idle,
    Started,
    Committed(WebResource),
}

impl DocumentLoad {
    fn finish(self, view: &WebView) -> Option<HostEvent> {
        let Self::Committed(resource) = self else {
            return None;
        };
        if resource != view.main_resource()? {
            return None;
        }
        // WebKit can run a second load cycle for its own error page at the
        // failed URL. Only the site's main resource has an HTTP response.
        let response = resource.response()?;
        response.http_headers()?;
        let status = u16::try_from(response.status_code()).ok()?;
        super::document_loaded(resource.uri()?.into(), Some(status))
    }
}

struct NativeView {
    // Dropped before `slot`, so destroying a page along with its slot reports no close.
    closed: Rc<Cell<bool>>,
    document: Rc<Cell<DocumentLoad>>,
    evaluations: javascript::Evaluations,
    page: WebView,
    slot: ViewSlot,
    events: Rc<RefCell<Vec<HostEvent>>>,
    viewport: Rc<Cell<Option<SurfaceViewport>>>,
    ready: Rc<Cell<bool>>,
    handler: Rc<RefCell<Option<Rc<NewWebViewHandler>>>>,
}

impl NativeView {
    fn new(
        builder: WebViewBuilder,
        slot: ViewSlot,
        source: WebViewHandle,
        registrar: Option<WebViewRegistrar>,
        requests: ChildRequests,
        child: bool,
    ) -> Self {
        let events = Rc::new(RefCell::new(Vec::new()));
        let handler = requests.handler.clone();
        // Media may start without a user gesture.
        let autoplay = WebsitePolicies::builder()
            .autoplay(AutoplayPolicy::Allow)
            .build();
        let mut builder = builder.website_policies(&autoplay);
        if let Some(settings) = &requests.settings {
            builder = builder.settings(settings);
        }
        let page = builder.build();
        // Debug builds offer the Web Inspector from the page's context menu.
        if let Some(settings) = WebViewExt::settings(&page) {
            settings.set_enable_developer_extras(cfg!(debug_assertions));
        }
        let request_events = events.clone();
        page.connect_create(move |opener, action| {
            let url = action.request().and_then(|request| request.uri())?;
            requests
                .request(url.into(), opener, &request_events)
                .map(Cast::upcast)
        });
        #[cfg(all(feature = "servo", feature = "system-webview"))]
        if matches!(slot, ViewSlot::Wayland(_)) {
            if let Some(settings) = WebViewExt::settings(&page) {
                settings.set_hardware_acceleration_policy(
                    webkit2gtk::HardwareAccelerationPolicy::Never,
                );
            }
        }
        page.connect_permission_request(|_, request| {
            request.deny();
            true
        });
        // WebKit only asks for the page to close. Destroying it retires the view below.
        page.connect_close(|page| unsafe { page.destroy() });
        // WebKitGTK hands the page the back and forward mouse buttons as unnamed clicks.
        // Take them and move through history instead.
        page.connect_button_press_event(|_, event| match event.button() {
            BACK_BUTTON | FORWARD_BUTTON => Propagation::Stop,
            _ => Propagation::Proceed,
        });
        page.connect_button_release_event(|page, event| {
            match event.button() {
                BACK_BUTTON => page.go_back(),
                FORWARD_BUTTON => page.go_forward(),
                _ => return Propagation::Proceed,
            }
            Propagation::Stop
        });
        match &slot {
            ViewSlot::X11(slot) => slot.widget.add(&page),
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            ViewSlot::Wayland(slot) => slot.widget.add(&page),
        }
        let document = Rc::new(Cell::new(DocumentLoad::Idle));
        let failed = document.clone();
        page.connect_load_failed(move |_, _, _, _| {
            // FINISHED follows failures, including cancellation. Leave WebKit's
            // normal error handling in place.
            failed.set(DocumentLoad::Idle);
            false
        });
        let terminated = document.clone();
        page.connect_web_process_terminated(move |_, _| terminated.set(DocumentLoad::Idle));
        let load = document.clone();
        let load_events = events.clone();
        page.connect_load_changed(move |view, event| {
            let status = match event {
                LoadEvent::Started => {
                    load.set(DocumentLoad::Started);
                    LoadStatusKind::Started
                }
                LoadEvent::Committed => {
                    if matches!(load.take(), DocumentLoad::Started) {
                        if let Some(resource) = view.main_resource() {
                            load.set(DocumentLoad::Committed(resource));
                        }
                    }
                    return;
                }
                LoadEvent::Finished => {
                    if let Some(event) = load.take().finish(view) {
                        load_events.borrow_mut().push(event);
                    }
                    LoadStatusKind::Complete
                }
                _ => return,
            };
            load_events
                .borrow_mut()
                .push(HostEvent::LoadStatusChanged { status });
        });
        if let Some(history) = page.back_forward_list() {
            let history_events = events.clone();
            // The typed binding omits this signal because the removed-items argument is a pointer.
            history.connect_local("changed", false, move |args| {
                let history = args[0]
                    .get::<BackForwardList>()
                    .expect("back-forward-list changed signal emitter");
                record_history(&history, &mut history_events.borrow_mut());
                None
            });
        }
        let url_events = events.clone();
        page.connect_uri_notify(move |view| {
            if let Some(uri) = view.uri() {
                url_events.borrow_mut().push(HostEvent::UrlChanged {
                    url: uri.to_string(),
                });
            }
        });
        let title_events = events.clone();
        page.connect_title_notify(move |view| {
            title_events.borrow_mut().push(HostEvent::PageTitleChanged {
                title: view.title().map(|title| title.to_string()),
            });
        });

        let viewport = Rc::new(Cell::new(None::<SurfaceViewport>));
        let ready = Rc::new(Cell::new(!child));
        let closed = Rc::new(Cell::new(false));
        if child {
            let x11_widget = match &slot {
                ViewSlot::X11(slot) => Some(slot.widget.downgrade()),
                #[cfg(all(feature = "servo", feature = "system-webview"))]
                ViewSlot::Wayland(_) => None,
            };
            let ready_to_show = ready.clone();
            let surface = viewport.clone();
            let live = Rc::downgrade(&closed);
            page.connect_ready_to_show(move |_| {
                ready_to_show.set(true);
                let Some(widget) = x11_widget.as_ref().and_then(|widget| widget.upgrade()) else {
                    return;
                };
                if live.upgrade().is_some_and(|closed| !closed.get()) && surface.get().is_some() {
                    widget.show_all();
                }
            });
        }

        // Keep the Rust owner and native slot of a destroyed page until GTK
        // returns to the host update loop.
        let live = Rc::downgrade(&closed);
        let close_events = events.clone();
        page.connect_destroy(move |_| {
            let Some(live) = live.upgrade() else { return };
            if live.replace(true) {
                return;
            }
            if let Some(registrar) = &registrar {
                let events = std::mem::take(&mut *close_events.borrow_mut());
                for event in events {
                    registrar.record_event(source, event);
                }
                registrar.retire_webview(source);
            }
        });

        Self {
            closed,
            document,
            evaluations: javascript::Evaluations::new(&page, events.clone()),
            page,
            slot,
            events,
            viewport,
            ready,
            handler,
        }
    }

    fn attach_x11(
        &mut self,
        parent: NonZeroU32,
        viewport: SurfaceViewport,
    ) -> Result<(), HostError> {
        let bounds = X11Bounds::try_from(viewport)?;
        let slot = self.slot.x11();
        slot.reparent(parent.get(), bounds.x, bounds.y)?;
        if self.ready.get() {
            slot.widget.show_all();
            slot.display.sync();
        }
        slot.resize(bounds)?;
        self.viewport.set(Some(viewport));
        Ok(())
    }

    #[cfg(all(feature = "servo", feature = "system-webview"))]
    fn attach_wayland(
        &mut self,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<(), HostError> {
        self.slot
            .wayland_mut()
            .attach(&self.page, surface, viewport)?;
        self.viewport.set(Some(viewport));
        Ok(())
    }

    fn drain_events(&self) -> Vec<HostEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    fn set_viewport(
        &mut self,
        viewport: SurfaceViewport,
        previous: Option<SurfaceViewport>,
    ) -> Result<(), HostError> {
        match &mut self.slot {
            ViewSlot::X11(slot) => {
                if previous.is_none_or(|previous| {
                    viewport.origin != previous.origin || viewport.size != previous.size
                }) {
                    slot.resize(X11Bounds::try_from(viewport)?)?;
                }
            }
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            ViewSlot::Wayland(slot) => slot.resize(&self.page, viewport)?,
        }
        self.viewport.set(Some(viewport));
        Ok(())
    }
}

enum ViewSlot {
    X11(X11Slot),
    #[cfg(all(feature = "servo", feature = "system-webview"))]
    Wayland(WaylandSlot),
}

impl ViewSlot {
    fn x11(&self) -> &X11Slot {
        match self {
            Self::X11(slot) => slot,
            #[cfg(all(feature = "servo", feature = "system-webview"))]
            Self::Wayland(_) => unreachable!("only X11 views have X11 slots"),
        }
    }

    #[cfg(all(feature = "servo", feature = "system-webview"))]
    fn wayland_mut(&mut self) -> &mut WaylandSlot {
        match self {
            Self::Wayland(slot) => slot,
            Self::X11(_) => unreachable!("only Wayland views have Wayland slots"),
        }
    }
}

#[derive(Clone, Copy)]
struct X11Bounds {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

impl TryFrom<SurfaceViewport> for X11Bounds {
    type Error = HostError;

    fn try_from(viewport: SurfaceViewport) -> Result<Self, Self::Error> {
        let x = i16::try_from(viewport.origin.x).map_err(host_error)?;
        let y = i16::try_from(viewport.origin.y).map_err(host_error)?;
        let width = u16::try_from(viewport.size.width).map_err(host_error)?;
        let height = u16::try_from(viewport.size.height).map_err(host_error)?;
        if width == 0 || height == 0 {
            return Err(host_error("X11 viewport dimensions must be nonzero"));
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

fn record_history(history: &BackForwardList, events: &mut Vec<HostEvent>) {
    let Some(uri) = history.current_item().and_then(|item| item.uri()) else {
        return;
    };
    let mut entries: Vec<_> = (1..)
        .map_while(|offset| history.nth_item(-offset))
        .filter_map(|item| item.uri().map(Into::into))
        .collect();
    entries.reverse();
    let current = entries.len();
    entries.push(uri.into());
    entries.extend(
        (1..)
            .map_while(|offset| history.nth_item(offset))
            .filter_map(|item| item.uri().map(String::from)),
    );

    let can_go_back = history.back_item().is_some();
    let can_go_forward = history.forward_item().is_some();
    events.push(HostEvent::HistoryChanged {
        entries,
        current,
        can_go_back,
        can_go_forward,
    });
    events.push(HostEvent::NavigationStateChanged {
        can_go_back,
        can_go_forward,
    });
}

fn gtk_display(backend: gdk::Backend) -> Result<gdk::Display, HostError> {
    if gtk::is_initialized() && !gtk::is_initialized_main_thread() {
        return Err(host_error("the host must run on the GTK UI thread"));
    }
    gtk::init().map_err(host_error)?;
    gdk::Display::default()
        .filter(|display| display.backend() == backend)
        .ok_or_else(|| match backend {
            gdk::Backend::X11 => host_error("an X11 display is required"),
            _ => HostError::new("Linux Wayland WebKitGTK: a Wayland display is required"),
        })
}

fn pump_gtk() {
    // Give the app's event loop time even when GTK keeps finding more work.
    for _ in 0..32 {
        if !gtk::events_pending() {
            break;
        }
        gtk::main_iteration_do(false);
    }
}

// Keep GTK's own window and frame clock while X11 moves it between app parents.
struct X11Slot {
    widget: gtk::Window,
    id: Window,
    connection: Rc<RustConnection>,
    display: gdk::Display,
}

impl X11Slot {
    fn new(connection: Rc<RustConnection>, display: gdk::Display) -> Result<Self, HostError> {
        let widget = gtk::Window::new(gtk::WindowType::Popup);
        widget.realize();
        let native = widget
            .window()
            .and_then(|window| window.downcast::<gdkx11::X11Window>().ok())
            .ok_or_else(|| host_error("could not realize an X11 window"))?;
        let id = u32::try_from(native.xid()).map_err(host_error)?;
        display.sync();
        Ok(Self {
            widget,
            id,
            connection,
            display,
        })
    }

    fn resize(&self, bounds: X11Bounds) -> Result<(), HostError> {
        self.connection
            .configure_window(
                self.id,
                &ConfigureWindowAux::new()
                    .x(i32::from(bounds.x))
                    .y(i32::from(bounds.y))
                    .width(u32::from(bounds.width))
                    .height(u32::from(bounds.height)),
            )
            .map_err(host_error)?
            .check()
            .map_err(host_error)
    }

    fn reparent(&self, parent: Window, x: i16, y: i16) -> Result<(), HostError> {
        self.connection
            .reparent_window(self.id, parent, x, y)
            .map_err(host_error)?
            .check()
            .map_err(host_error)
    }
}

impl Drop for X11Slot {
    fn drop(&mut self) {
        // The slot owns this window and the page inside it.
        unsafe { self.widget.destroy() };
        self.display.sync();
    }
}

fn host_error(error: impl Display) -> HostError {
    HostError::new(format!("Linux X11 WebKitGTK: {error}"))
}
