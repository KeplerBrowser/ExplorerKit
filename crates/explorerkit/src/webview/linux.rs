use std::{cell::RefCell, collections::HashMap, fmt::Display, num::NonZeroU32, rc::Rc};

use gtk::{gdk, prelude::*};
use raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, WindowHandle, XlibWindowHandle,
};
use webkit2gtk::{LoadEvent, WebViewExt};
use wry_linux::{
    NewWindowResponse, PermissionResponse, Rect, WebView, WebViewBuilder, WebViewExtUnix,
};
use x11rb::{
    connection::Connection,
    protocol::xproto::{ConfigureWindowAux, ConnectionExt, CreateWindowAux, Window, WindowClass},
    rust_connection::RustConnection,
    COPY_DEPTH_FROM_PARENT,
};

use crate::{
    events::PopupRequestPolicy,
    host::{Host, HostError},
    input::HostInputEvent,
    runtime::SessionHandle,
    webview::{WebViewCommand, WebViewHandle},
    HostEvent, HostSurface, LoadStatusKind, SurfaceSize, SurfaceViewport,
};

type SurfaceParent = dyn Fn(&HostSurface) -> Option<NonZeroU32>;
type ViewUpdate = (WebViewHandle, Result<Vec<HostEvent>, HostError>);

/// A WebKitGTK runtime host for app-owned X11 windows.
pub struct LinuxX11ViewHost {
    parent_for_surface: Box<SurfaceParent>,
    display: gdk::Display,
    connection: Rc<RustConnection>,
    root: Window,
    views: HashMap<WebViewHandle, NativeView>,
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
    pub fn new(
        parent_for_surface: impl Fn(&HostSurface) -> Option<NonZeroU32> + 'static,
    ) -> Result<Self, HostError> {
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
            parent_for_surface: Box::new(parent_for_surface),
            display,
            connection: Rc::new(connection),
            root,
            views: HashMap::new(),
        })
    }

    fn view(&mut self, webview: WebViewHandle) -> Result<&mut NativeView, HostError> {
        self.views
            .get_mut(&webview)
            .ok_or_else(|| host_error("unknown webview"))
    }
}

impl Host for LinuxX11ViewHost {
    fn shutdown(&mut self) -> Result<(), HostError> {
        self.views.clear();
        pump_gtk();
        Ok(())
    }

    fn create_webview(
        &mut self,
        _session: SessionHandle,
        webview: WebViewHandle,
    ) -> Result<(), HostError> {
        let slot = X11Slot::new(self.connection.clone(), self.display.clone(), self.root)?;
        let events = Rc::new(RefCell::new(Vec::new()));

        let page = WebViewBuilder::new()
            .with_bounds(page_bounds(1, 1))
            .with_focused(false)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_permission_handler(|_| PermissionResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .build_as_child(&slot)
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

        self.views.insert(
            webview,
            NativeView {
                page,
                slot,
                events,
                viewport: None,
            },
        );
        Ok(())
    }

    fn destroy_webview(&mut self, webview: WebViewHandle) -> Result<(), HostError> {
        self.view(webview)?;
        self.views.remove(&webview);
        Ok(())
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
        let bounds = X11Bounds::try_from(viewport)?;
        view.resize(bounds)?;
        view.slot.reparent(parent.get(), bounds.x, bounds.y)?;
        view.slot.set_mapped(true)?;
        view.viewport = Some(viewport);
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
            .ok_or_else(|| host_error("webview has no attached X11 surface"))?
            .with_size(size);
        view.resize(X11Bounds::try_from(viewport)?)?;
        view.viewport = Some(viewport);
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
        view.viewport = Some(viewport);
        Ok(Vec::new())
    }

    fn detach_surface(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        let root = self.root;
        let view = self.view(webview)?;
        view.slot.set_mapped(false)?;
        view.slot.reparent(root, 0, 0)?;
        view.viewport = None;
        Ok(Vec::new())
    }

    fn set_popup_policy(
        &mut self,
        _webview: WebViewHandle,
        popup_policy: PopupRequestPolicy,
    ) -> Result<Vec<HostEvent>, HostError> {
        match popup_policy {
            PopupRequestPolicy::DefaultDeny => Ok(Vec::new()),
            PopupRequestPolicy::ManagedChild => Err(host_error(
                "this host does not support registered native children",
            )),
        }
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
            _ => {
                return Err(host_error(format!(
                    "{command:?} is unsupported by this host"
                )))
            }
        }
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
        let view = self.view(webview)?;
        pump_gtk();
        Ok(view.drain_events())
    }

    fn perform_all_updates(
        &mut self,
        webviews: &[WebViewHandle],
    ) -> Result<Vec<ViewUpdate>, HostError> {
        pump_gtk();
        Ok(webviews
            .iter()
            .map(|&webview| (webview, self.view(webview).map(|view| view.drain_events())))
            .collect())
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
    // Wry must destroy its GTK and X11 child before we destroy its parent slot.
    page: WebView,
    slot: X11Slot,
    events: Rc<RefCell<Vec<HostEvent>>>,
    viewport: Option<SurfaceViewport>,
}

impl NativeView {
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
            .map_err(host_error)?;
        self.page
            .set_bounds(page_bounds(bounds.width, bounds.height))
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

fn page_bounds(width: u16, height: u16) -> Rect {
    Rect {
        position: wry_linux::dpi::PhysicalPosition::new(0, 0).into(),
        size: wry_linux::dpi::PhysicalSize::new(u32::from(width), u32::from(height)).into(),
    }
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

// Wry 0.57 can create an X11 child but cannot reparent it between X11 windows.
// Reparenting this slot keeps the same WebKit view and page alive across attaches.
struct X11Slot {
    id: Window,
    connection: Rc<RustConnection>,
    display: gdk::Display,
}

impl X11Slot {
    fn new(
        connection: Rc<RustConnection>,
        display: gdk::Display,
        root: Window,
    ) -> Result<Self, HostError> {
        let id = connection.generate_id().map_err(host_error)?;
        connection
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                id,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                // The slot is briefly a child of the root, but is never WM-managed.
                &CreateWindowAux::new().override_redirect(1),
            )
            .map_err(host_error)?
            .check()
            .map_err(host_error)?;
        Ok(Self {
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

    fn set_mapped(&self, mapped: bool) -> Result<(), HostError> {
        let cookie = if mapped {
            self.connection.map_window(self.id)
        } else {
            self.connection.unmap_window(self.id)
        };
        cookie.map_err(host_error)?.check().map_err(host_error)
    }
}

impl HasWindowHandle for X11Slot {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // Wry expects the Xlib form of the XID and gets the display from GTK.
        let raw = RawWindowHandle::Xlib(XlibWindowHandle::new(self.id.into()));
        // The slot owns this window for the lifetime of the borrowed handle.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl Drop for X11Slot {
    fn drop(&mut self) {
        // Finish Wry's queued child destruction on GDK's separate X11 connection.
        self.display.sync();
        if let Ok(cookie) = self.connection.destroy_window(self.id) {
            let _ = cookie.check();
        }
    }
}

fn host_error(error: impl Display) -> HostError {
    HostError::new(format!("Linux X11 WebKitGTK: {error}"))
}
