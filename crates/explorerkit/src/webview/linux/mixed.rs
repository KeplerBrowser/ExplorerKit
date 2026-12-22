use std::{cell::RefCell, collections::HashMap, num::NonZeroU32, rc::Rc};

use super::{
    FrameSink, LinuxX11ViewHost, SurfaceParent, ViewUpdate, WaylandDestinationHandler,
    WaylandNewWebViewDestination, X11DestinationHandler, X11NewWebViewDestination,
};
use crate::{
    controls::ContextMenuAction,
    events::PopupRequestPolicy,
    host::{ConfigurableHost, Host, HostError, WebViewRegistrar},
    input::KeyboardEvent,
    runtime::{NewWebViewDecision, NewWebViewRequest, SessionHandle},
    site_data::{SiteDataError, SiteDataErrorKind, SiteDataOperation, WebsiteStoreId},
    surface::{
        SurfaceDelegate, SurfaceError, SurfaceFrame, SurfaceFrameImage, SurfaceHost,
        SurfaceHostOptions,
    },
    webview::{WebViewCommand, WebViewHandle},
    HostEvent, HostInputEvent, HostSurface, SurfaceSize, SurfaceViewport,
};

/// Engine selected when creating a view in a [LinuxViewHost].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LinuxWebViewKind {
    /// Create a Servo view using the app's surface delegate.
    #[default]
    Servo,
    /// Create a WebKitGTK view using the Linux host's presentation mode.
    SystemWebView,
}

/// Create-time options for a Linux mixed-engine view.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LinuxWebViewOptions {
    /// Engine that owns the view for its lifetime.
    pub kind: LinuxWebViewKind,
}

impl LinuxWebViewOptions {
    /// Selects the engine for a new view.
    pub fn new(kind: LinuxWebViewKind) -> Self {
        Self { kind }
    }
}

/// Hosts Servo and WebKitGTK views in the same Linux runtime.
pub struct LinuxViewHost<S> {
    webkit: Option<LinuxX11ViewHost>,
    system_user_agent: crate::webview::UserAgent,
    download_handler: Option<Rc<super::stores::DownloadHandler>>,
    servo: SurfaceHost<S>,
    placement: WebKitPlacement,
    engines: HashMap<WebViewHandle, LinuxWebViewKind>,
    registrar: Option<WebViewRegistrar>,
    x11_destination: Option<Rc<X11DestinationHandler>>,
    wayland_destination: Option<Rc<WaylandDestinationHandler>>,
}

enum WebKitPlacement {
    X11(Rc<SurfaceParent>),
    Wayland(Rc<RefCell<FrameSink>>),
}

impl<S> LinuxViewHost<S> {
    /// Creates a host without initializing either engine.
    ///
    /// Ordinary view creation selects Servo. Creating a WebKitGTK view or clearing a named store
    /// initializes GTK on the calling UI thread and can return an error if GTK
    /// or X11 is unavailable. The resolver and native surface contract are the
    /// same as for [LinuxX11ViewHost].
    pub fn new(
        servo_services: S,
        options: SurfaceHostOptions,
        parent_for_surface: impl Fn(&HostSurface) -> Option<NonZeroU32> + 'static,
    ) -> Self {
        Self::with_placement(
            servo_services,
            options,
            WebKitPlacement::X11(Rc::new(parent_for_surface)),
        )
    }

    /// Creates a mixed host with ordinary WebKitGTK pages composited by the app on Wayland.
    ///
    /// WebKitGTK starts on the calling GTK UI thread when the app first requests
    /// a native view or clears a named store. Use `Runtime::perform_all_updates`
    /// to drive GTK and take frames.
    /// The callback runs on that thread after GTK updates and must not reenter Runtime.
    /// Frames are owned RGBA8 pixels in physical viewport dimensions. The app owns
    /// placement, hit testing and keyboard focus. Send ordered `HostInputEvent` focus,
    /// pointer, wheel, logical key, and IME events. Use view-local physical pointer coordinates.
    /// Discard retained frames on detach or close.
    ///
    /// Use [`Self::with_wayland_new_webview_destination_handler`] to supply destinations for
    /// managed Wayland WebKitGTK children.
    ///
    /// For Servo offscreen readback, keep an app-owned Wayland EGL drawable and
    /// its display alive until its Servo view is detached or destroyed.
    pub fn new_with_wayland_webkit(
        servo_services: S,
        options: SurfaceHostOptions,
        present_frame: impl FnMut(WebViewHandle, &HostSurface, SurfaceViewport, SurfaceFrameImage)
            + 'static,
    ) -> Self {
        Self::with_placement(
            servo_services,
            options,
            WebKitPlacement::Wayland(Rc::new(RefCell::new(present_frame))),
        )
    }

    fn with_placement(
        servo_services: S,
        options: SurfaceHostOptions,
        placement: WebKitPlacement,
    ) -> Self {
        Self {
            webkit: None,
            system_user_agent: Default::default(),
            download_handler: None,
            servo: SurfaceHost::new(servo_services, options),
            placement,
            engines: HashMap::new(),
            registrar: None,
            x11_destination: None,
            wayland_destination: None,
        }
    }

    /// Sets the user agent for WebKitGTK roots and related views on X11 and Wayland.
    /// Servo views keep their own user agent. Invalid values fail at root creation.
    pub fn with_system_user_agent(mut self, value: crate::webview::UserAgent) -> Self {
        self.system_user_agent = value;
        self
    }

    /// Receives WebKitGTK downloads on X11 and Wayland. Servo views are unaffected.
    ///
    /// See [LinuxX11ViewHost::with_download_handler] for the GTK thread,
    /// WebKitGTK 2.40 requirement and how to claim a download before cancellation.
    pub fn with_download_handler(
        mut self,
        handler: impl Fn(&webkit2gtk::Download) + 'static,
    ) -> Self {
        self.download_handler = Some(Rc::new(handler));
        self
    }

    /// Installs the X11 child destination callback for WebKitGTK sources.
    ///
    /// See [LinuxX11ViewHost::with_new_webview_destination_handler] for the
    /// callback and parent lifetime contract.
    pub fn with_new_webview_destination_handler(
        mut self,
        handler: impl Fn(&NewWebViewRequest) -> Result<X11NewWebViewDestination, SurfaceError> + 'static,
    ) -> Self {
        self.x11_destination = Some(Rc::new(handler));
        self
    }

    /// Supplies an app-owned composited destination for each accepted Wayland WebKitGTK child.
    ///
    /// Use with [`Self::new_with_wayland_webkit`]. The callback runs synchronously on the GTK
    /// thread after the source's Runtime handler returns Create. It may reserve the child's
    /// slot but must not reenter Runtime or run a nested event loop.
    ///
    /// Runtime registers the original child with this surface and emits `PopupCreated`.
    /// The frame callback receives the child handle, surface, and viewport when WebKit shows
    /// the child. Track the slot through the existing creation, failure, and close events.
    pub fn with_wayland_new_webview_destination_handler(
        mut self,
        handler: impl Fn(&NewWebViewRequest) -> Result<WaylandNewWebViewDestination, SurfaceError>
            + 'static,
    ) -> Self {
        self.wayland_destination = Some(Rc::new(handler));
        self
    }
}

impl<S> LinuxViewHost<S>
where
    S: for<'a> SurfaceDelegate<Frame<'a> = SurfaceFrame<'a>>,
{
    fn webkit_host(&mut self) -> Result<&mut LinuxX11ViewHost, HostError> {
        if self.webkit.is_none() {
            let mut webkit = match &self.placement {
                WebKitPlacement::X11(parent) => {
                    LinuxX11ViewHost::from_parent_resolver(parent.clone())?
                }
                WebKitPlacement::Wayland(present) => {
                    LinuxX11ViewHost::from_wayland(present.clone())?
                }
            };
            webkit.system_user_agent = self.system_user_agent.clone();
            webkit.stores.download_handler = self.download_handler.clone();
            webkit.registrar = self.registrar.clone();
            webkit.x11_destination = self.x11_destination.clone();
            webkit.wayland_destination = self.wayland_destination.clone();
            self.webkit = Some(webkit);
        }
        Ok(self.webkit.as_mut().expect("initialized WebKitGTK host"))
    }

    fn is_webkit_view(&self, view: WebViewHandle) -> bool {
        self.engines.get(&view) == Some(&LinuxWebViewKind::SystemWebView)
            || self
                .webkit
                .as_ref()
                .is_some_and(|host| host.contains_view(view))
    }

    fn backend(&mut self, view: WebViewHandle) -> Result<&mut dyn Host, HostError> {
        if self.is_webkit_view(view) {
            return Ok(self.webkit.as_mut().expect("registered WebKitGTK host"));
        }
        match self.engines.get(&view) {
            Some(LinuxWebViewKind::Servo) => Ok(&mut self.servo),
            Some(LinuxWebViewKind::SystemWebView) => unreachable!(),
            None => Err(unknown_webview(view)),
        }
    }

    // A page that closed itself has left the WebKitGTK host.
    fn forget_closed_system_views(&mut self) {
        if let Some(webkit) = &self.webkit {
            self.engines.retain(|view, kind| {
                *kind != LinuxWebViewKind::SystemWebView || webkit.contains_view(*view)
            });
        }
    }
}

impl<S> ConfigurableHost for LinuxViewHost<S>
where
    S: for<'a> SurfaceDelegate<Frame<'a> = SurfaceFrame<'a>>,
{
    type WebViewOptions = LinuxWebViewOptions;

    fn create_webview_with_options(
        &mut self,
        session: SessionHandle,
        view: WebViewHandle,
        options: Self::WebViewOptions,
    ) -> Result<(), HostError> {
        self.create_webview_with_options_and_store(session, view, options, None)
    }

    fn create_webview_with_options_and_store(
        &mut self,
        session: SessionHandle,
        view: WebViewHandle,
        options: Self::WebViewOptions,
        store: Option<WebsiteStoreId>,
    ) -> Result<(), HostError> {
        if self.engines.contains_key(&view) {
            return Err(HostError::new(format!(
                "webview {} is already registered",
                view.raw()
            )));
        }
        match options.kind {
            LinuxWebViewKind::Servo => {
                self.servo.create_webview_with_store(session, view, store)?
            }
            LinuxWebViewKind::SystemWebView => {
                self.webkit_host()?
                    .create_webview_with_store(session, view, store)?;
            }
        }
        self.engines.insert(view, options.kind);
        Ok(())
    }
}

impl<S> Host for LinuxViewHost<S>
where
    S: for<'a> SurfaceDelegate<Frame<'a> = SurfaceFrame<'a>>,
{
    fn set_webview_registrar(&mut self, registrar: WebViewRegistrar) {
        self.servo.set_webview_registrar(registrar.clone());
        self.registrar = Some(registrar.clone());
        if let Some(webkit) = &mut self.webkit {
            webkit.set_webview_registrar(registrar);
        }
    }

    fn shutdown(&mut self) -> Result<(), HostError> {
        let webkit = self.webkit.as_mut().map_or(Ok(()), Host::shutdown);
        let servo = self.servo.shutdown();
        self.engines.clear();
        webkit.and(servo)
    }

    fn create_webview(
        &mut self,
        session: SessionHandle,
        view: WebViewHandle,
    ) -> Result<(), HostError> {
        self.create_webview_with_options(session, view, LinuxWebViewOptions::default())
    }

    fn clear_website_data(
        &mut self,
        store: WebsiteStoreId,
    ) -> Result<SiteDataOperation<()>, SiteDataError> {
        self.webkit_host()
            .map_err(|_| SiteDataError::admission(SiteDataErrorKind::Unavailable))?
            .clear_website_data(store)
    }

    fn destroy_webview(&mut self, view: WebViewHandle) -> Result<(), HostError> {
        let destroyed = self.backend(view)?.destroy_webview(view);
        if destroyed
            .as_ref()
            .err()
            .is_none_or(HostError::is_view_released)
        {
            self.engines.remove(&view);
        }
        destroyed
    }

    fn perform_updates(&mut self, view: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        let events = self.backend(view)?.perform_updates(view);
        self.forget_closed_system_views();
        events
    }

    fn perform_all_updates(
        &mut self,
        views: &[WebViewHandle],
    ) -> Result<Vec<ViewUpdate>, HostError> {
        let (servo_views, webkit_views): (Vec<_>, Vec<_>) = views
            .iter()
            .copied()
            .partition(|view| !self.is_webkit_view(*view));

        let servo = self.servo.perform_all_updates(&servo_views);
        let webkit = self.webkit.as_mut().map_or_else(
            || Ok(Vec::new()),
            |host| host.perform_all_updates(&webkit_views),
        );
        self.forget_closed_system_views();
        let mut results: HashMap<_, _> = match (servo, webkit) {
            (Ok(servo), Ok(webkit)) => servo.into_iter().chain(webkit).collect(),
            (Err(error), Ok(sibling)) | (Ok(sibling), Err(error)) => {
                // Runtime cannot return both a host-wide error and tagged results.
                // Keep the other engine's successful events on its usual handles.
                if let Some(registrar) = &self.registrar {
                    for (view, result) in sibling {
                        if let Ok(events) = result {
                            for event in events {
                                registrar.record_event(view, event);
                            }
                        }
                    }
                }
                return Err(error);
            }
            (Err(error), Err(_)) => return Err(error),
        };
        Ok(views
            .iter()
            .map(|&view| {
                let result = results
                    .remove(&view)
                    .unwrap_or_else(|| Err(unknown_webview(view)));
                (view, result)
            })
            .collect())
    }

    fn attach_surface(
        &mut self,
        view: WebViewHandle,
        surface: &HostSurface,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?.attach_surface(view, surface, size)
    }

    fn attach_surface_with_viewport(
        &mut self,
        view: WebViewHandle,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?
            .attach_surface_with_viewport(view, surface, viewport)
    }

    fn resize_surface(
        &mut self,
        view: WebViewHandle,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?.resize_surface(view, size)
    }

    fn set_surface_scale_factor(
        &mut self,
        view: WebViewHandle,
        scale_factor: f32,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?
            .set_surface_scale_factor(view, scale_factor)
    }

    fn update_surface_viewport(
        &mut self,
        view: WebViewHandle,
        viewport: SurfaceViewport,
        previous: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?
            .update_surface_viewport(view, viewport, previous)
    }

    fn detach_surface(&mut self, view: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?.detach_surface(view)
    }

    fn set_popup_policy(
        &mut self,
        view: WebViewHandle,
        policy: PopupRequestPolicy,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?.set_popup_policy(view, policy)
    }

    #[allow(
        clippy::type_complexity,
        reason = "Preserve the Host callback signature."
    )]
    fn set_new_webview_handler(
        &mut self,
        view: WebViewHandle,
        handler: Option<Rc<dyn Fn(&NewWebViewRequest) -> NewWebViewDecision>>,
    ) -> Result<(), HostError> {
        self.backend(view)?.set_new_webview_handler(view, handler)
    }

    fn attach_managed_child_surface(
        &mut self,
        view: WebViewHandle,
        child: &str,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.servo
            .attach_managed_child_surface(view, child, surface, viewport)
    }

    fn dispatch_webview_command(
        &mut self,
        view: WebViewHandle,
        command: &WebViewCommand,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?.dispatch_webview_command(view, command)
    }

    fn system_webview_is_loading(&mut self, view: WebViewHandle) -> Result<bool, HostError> {
        self.backend(view)?.system_webview_is_loading(view)
    }

    fn resolve_navigation_request(
        &mut self,
        view: WebViewHandle,
        navigation_id: &str,
        allow: bool,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?
            .resolve_navigation_request(view, navigation_id, allow)
    }

    fn resolve_simple_dialog(
        &mut self,
        view: WebViewHandle,
        dialog_id: &str,
        confirmed: bool,
        prompt_value: Option<&str>,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?
            .resolve_simple_dialog(view, dialog_id, confirmed, prompt_value)
    }

    fn resolve_context_menu(
        &mut self,
        view: WebViewHandle,
        menu_id: &str,
        action: ContextMenuAction,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?
            .resolve_context_menu(view, menu_id, action)
    }

    fn dismiss_context_menu(
        &mut self,
        view: WebViewHandle,
        menu_id: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?.dismiss_context_menu(view, menu_id)
    }

    #[cfg(feature = "find")]
    fn find(
        &mut self,
        view: WebViewHandle,
        action: crate::FindAction,
    ) -> Result<crate::FindRequest, HostError> {
        self.backend(view)?.find(view, action)
    }

    fn evaluate_javascript(
        &mut self,
        view: WebViewHandle,
        evaluation_id: &str,
        script: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?
            .evaluate_javascript(view, evaluation_id, script)
    }

    fn dispatch_input_event(
        &mut self,
        view: WebViewHandle,
        event: &HostInputEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?.dispatch_input_event(view, event)
    }

    fn dispatch_keyboard_event(
        &mut self,
        view: WebViewHandle,
        event: KeyboardEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.backend(view)?.dispatch_keyboard_event(view, event)
    }

    fn synthesize_webview_command_events(&self) -> bool {
        false
    }

    fn observe_webview_events(
        &mut self,
        view: WebViewHandle,
        events: &[HostEvent],
    ) -> Result<(), HostError> {
        self.backend(view)?.observe_webview_events(view, events)
    }
}

fn unknown_webview(view: WebViewHandle) -> HostError {
    HostError::new(format!("webview {} is not registered", view.raw()))
}
