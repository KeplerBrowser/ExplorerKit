use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt::Display,
    fs::DirBuilder,
    num::NonZeroU32,
    os::unix::fs::DirBuilderExt,
    path::Path,
    rc::Rc,
};

use gtk::{gdk, prelude::*};
use webkit2gtk::{
    BackForwardList, BackForwardListExt, BackForwardListItemExt, CookieManagerExt,
    CookiePersistentStorage, DownloadExt, LoadEvent, WebContextExt, WebViewExt,
};
use wry::{
    NewWindowResponse, PermissionResponse, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtUnix, WebViewExtUnix,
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
    surface::SurfaceError,
    webview::{WebViewCommand, WebViewHandle},
    HostEvent, HostSurface, LoadStatusKind, SurfaceSize, SurfaceViewport,
};

mod children;
mod javascript;

pub use children::X11NewWebViewDestination;
use children::{ChildRequests, DestinationHandler, NewWebViewHandler, PendingChildren};

type SurfaceParent = dyn Fn(&HostSurface) -> Option<NonZeroU32>;
type ViewUpdate = (WebViewHandle, Result<Vec<HostEvent>, HostError>);

#[cfg(feature = "linux-system-webview")]
mod mixed;
#[cfg(feature = "linux-system-webview")]
pub use mixed::{LinuxViewHost, LinuxWebViewKind, LinuxWebViewOptions};

/// A WebKitGTK runtime host for app-owned X11 windows.
pub struct LinuxX11ViewHost {
    parent_for_surface: Rc<SurfaceParent>,
    display: gdk::Display,
    connection: Rc<RustConnection>,
    root: Window,
    views: HashMap<WebViewHandle, NativeView>,
    web_context: Option<WebContext>,
    pending_children: Rc<PendingChildren>,
    registrar: Option<WebViewRegistrar>,
    destination_handler: Option<Rc<DestinationHandler>>,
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
    /// Ordinary views in the host share a WebKitGTK browsing context.
    /// Persistent cookies use the program's XDG data directory.
    pub fn new(
        parent_for_surface: impl Fn(&HostSurface) -> Option<NonZeroU32> + 'static,
    ) -> Result<Self, HostError> {
        Self::from_parent_resolver(Rc::new(parent_for_surface))
    }

    fn from_parent_resolver(parent_for_surface: Rc<SurfaceParent>) -> Result<Self, HostError> {
        if gtk::is_initialized() && !gtk::is_initialized_main_thread() {
            return Err(host_error("the host must run on the GTK UI thread"));
        }
        gtk::init().map_err(host_error)?;
        let display = gdk::Display::default()
            .filter(|display| display.backend().is_x11())
            .ok_or_else(|| host_error("an X11 display is required"))?;
        let (connection, screen) =
            x11rb::connect(Some(display.name().as_str())).map_err(host_error)?;
        let root = connection.setup().roots[screen].root;
        Ok(Self {
            parent_for_surface,
            display,
            connection: Rc::new(connection),
            root,
            views: HashMap::new(),
            web_context: None,
            pending_children: Rc::default(),
            registrar: None,
            destination_handler: None,
        })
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
        self.destination_handler = Some(Rc::new(handler));
        self
    }

    #[cfg(feature = "linux-system-webview")]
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
        self.web_context = None;
        pump_gtk();
        Ok(())
    }

    fn create_webview(
        &mut self,
        _session: SessionHandle,
        webview: WebViewHandle,
    ) -> Result<(), HostError> {
        let slot = X11Slot::new(self.connection.clone(), self.display.clone())?;
        let requests = ChildRequests::new(self, webview);
        let mut new_context = self.web_context.is_none().then(WebContext::default);
        let context = self
            .web_context
            .as_mut()
            .or(new_context.as_mut())
            .expect("existing or newly created WebKitGTK context");
        let view = NativeView::new(
            WebViewBuilder::new_with_web_context(context),
            slot,
            requests,
            false,
        )?;

        if let Some(context) = new_context {
            configure_browsing_context(&view.page.webview())?;
            self.web_context = Some(context);
        }
        self.views.insert(webview, view);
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
        let parent = (self.parent_for_surface)(surface)
            .ok_or_else(|| host_error("surface has no X11 parent"))?;
        let view = self.view(webview)?;
        view.attach(parent, viewport)?;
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
            .ok_or_else(|| host_error("webview has no attached X11 surface"))?
            .with_size(size);
        view.resize(X11Bounds::try_from(viewport)?)?;
        view.viewport.set(Some(viewport));
        Ok(Vec::new())
    }

    fn update_surface_viewport(
        &mut self,
        webview: WebViewHandle,
        viewport: SurfaceViewport,
        previous_viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        let view = self.view(webview)?;
        if viewport.origin != previous_viewport.origin || viewport.size != previous_viewport.size {
            view.resize(X11Bounds::try_from(viewport)?)?;
        }
        view.viewport.set(Some(viewport));
        Ok(Vec::new())
    }

    fn detach_surface(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        let root = self.root;
        let view = self.view(webview)?;
        view.slot.widget.hide();
        view.slot.display.sync();
        view.slot.reparent(root, 0, 0)?;
        view.viewport.set(None);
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
        if handler.is_some() && self.destination_handler.is_none() {
            return Err(host_error("no X11 child destination handler is installed"));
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
        match command {
            WebViewCommand::LoadUrl(request) => {
                view.page.load_url(&request.url).map_err(host_error)?
            }
            WebViewCommand::GoBack => view.page.webview().go_back(),
            WebViewCommand::GoForward => view.page.webview().go_forward(),
            WebViewCommand::Reload => view.page.webview().reload(),
            WebViewCommand::StopLoading => view.page.webview().stop_loading(),
            WebViewCommand::Focus | WebViewCommand::Blur => {
                return Err(host_error(format!(
                    "{command:?} is unsupported by this host"
                )))
            }
        }
        Ok(Vec::new())
    }

    fn system_webview_is_loading(&mut self, webview: WebViewHandle) -> Result<bool, HostError> {
        Ok(self.view(webview)?.page.webview().is_loading())
    }

    fn evaluate_javascript(
        &mut self,
        webview: WebViewHandle,
        evaluation_id: &str,
        script: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        let view = self.view(webview)?;
        view.evaluations
            .submit(&view.page.webview(), evaluation_id, script)?;
        Ok(Vec::new())
    }

    fn dispatch_input_event(
        &mut self,
        _webview: WebViewHandle,
        _event: &HostInputEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        Err(host_error("synthetic input is unsupported by this host"))
    }

    fn synthesize_webview_command_events(&self) -> bool {
        false
    }

    fn perform_updates(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        self.view(webview)?;
        pump_gtk();
        let view = self
            .views
            .get_mut(&webview)
            .expect("view was present before GTK");
        let events = if view.closed.get() {
            Vec::new()
        } else {
            view.drain_events()
        };
        self.collect_children();
        Ok(events)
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

struct NativeView {
    closed: Rc<Cell<bool>>,
    evaluations: javascript::Evaluations,
    // Drop Wry's webview before destroying the GTK window that contains it.
    page: WebView,
    slot: X11Slot,
    events: Rc<RefCell<Vec<HostEvent>>>,
    viewport: Rc<Cell<Option<SurfaceViewport>>>,
    ready: Rc<Cell<bool>>,
    handler: Rc<RefCell<Option<Rc<NewWebViewHandler>>>>,
}

impl NativeView {
    fn new(
        builder: WebViewBuilder<'_>,
        slot: X11Slot,
        requests: ChildRequests,
        child: bool,
    ) -> Result<Self, HostError> {
        let events = Rc::new(RefCell::new(Vec::new()));
        let handler = requests.handler.clone();
        let registrar = requests.registrar.clone();
        let source = requests.source;
        let request_events = events.clone();
        let page = builder
            .with_visible(!child)
            .with_focused(false)
            .with_new_window_req_handler(move |url, features| {
                requests.request(url, &features.opener.webview, &request_events)
            })
            .with_permission_handler(|_| PermissionResponse::Deny)
            .build_gtk(&slot.widget)
            .map_err(host_error)?;
        let native = page.webview();
        let load_events = events.clone();
        native.connect_load_changed(move |_, event| {
            let status = match event {
                LoadEvent::Started => LoadStatusKind::Started,
                LoadEvent::Finished => LoadStatusKind::Complete,
                _ => return,
            };
            load_events
                .borrow_mut()
                .push(HostEvent::LoadStatusChanged { status });
        });
        if let Some(history) = native.back_forward_list() {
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
        native.connect_uri_notify(move |view| {
            if let Some(uri) = view.uri() {
                url_events.borrow_mut().push(HostEvent::UrlChanged {
                    url: uri.to_string(),
                });
            }
        });
        let title_events = events.clone();
        native.connect_title_notify(move |view| {
            title_events.borrow_mut().push(HostEvent::PageTitleChanged {
                title: view.title().map(|title| title.to_string()),
            });
        });

        let viewport = Rc::new(Cell::new(None::<SurfaceViewport>));
        let ready = Rc::new(Cell::new(!child));
        let closed = Rc::new(Cell::new(false));
        if child {
            let widget = slot.widget.downgrade();
            let ready_to_show = ready.clone();
            let surface = viewport.clone();
            let live = Rc::downgrade(&closed);
            native.connect_ready_to_show(move |_| {
                ready_to_show.set(true);
                if live.upgrade().is_some_and(|closed| !closed.get()) && surface.get().is_some() {
                    if let Some(widget) = widget.upgrade() {
                        widget.show_all();
                    }
                }
            });

            // Wry destroys the widget from WebKit's close signal. Keep the Rust
            // owner and X11 slot until GTK returns to the host update loop.
            let live = Rc::downgrade(&closed);
            let close_events = events.clone();
            native.connect_destroy(move |_| {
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
        }

        Ok(Self {
            closed,
            evaluations: javascript::Evaluations::new(&native, events.clone()),
            page,
            slot,
            events,
            viewport,
            ready,
            handler,
        })
    }

    fn attach(&mut self, parent: NonZeroU32, viewport: SurfaceViewport) -> Result<(), HostError> {
        let bounds = X11Bounds::try_from(viewport)?;
        self.slot.reparent(parent.get(), bounds.x, bounds.y)?;
        if self.ready.get() {
            self.slot.widget.show_all();
            self.slot.display.sync();
        }
        self.resize(bounds)?;
        self.viewport.set(Some(viewport));
        Ok(())
    }

    fn drain_events(&self) -> Vec<HostEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    fn resize(&self, bounds: X11Bounds) -> Result<(), HostError> {
        self.slot
            .connection
            .configure_window(
                self.slot.id,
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

fn configure_browsing_context(view: &webkit2gtk::WebView) -> Result<(), HostError> {
    let native_context = view
        .context()
        .ok_or_else(|| host_error("missing WebKitGTK context"))?;
    let cookie_manager = native_context
        .cookie_manager()
        .ok_or_else(|| host_error("missing WebKitGTK cookie manager"))?;

    let program = gtk::glib::prgname().ok_or_else(|| host_error("missing GTK program name"))?;
    let program = Path::new(program.as_str())
        .file_name()
        .ok_or_else(|| host_error("invalid GTK program name"))?;
    let directory = gtk::glib::user_data_dir().join(program).join("explorerkit");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .map_err(host_error)?;
    let cookie_path = directory.join("cookies.sqlite");
    let cookie_path = cookie_path
        .to_str()
        .ok_or_else(|| host_error("WebKitGTK cookie path must be UTF-8"))?;

    // Enable cookies on the native default context without moving its other website data.
    cookie_manager.set_persistent_storage(cookie_path, CookiePersistentStorage::Sqlite);
    native_context.connect_download_started(|_, download| download.cancel());
    Ok(())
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
        // Wry's child has been dropped and no caller can access this widget.
        unsafe { self.widget.destroy() };
        self.display.sync();
    }
}

fn host_error(error: impl Display) -> HostError {
    HostError::new(format!("Linux X11 WebKitGTK: {error}"))
}
