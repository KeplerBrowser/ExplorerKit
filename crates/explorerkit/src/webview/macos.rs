//! macOS host adapter for create-time Servo or system-WebView selection.

#[cfg(all(test, feature = "system-webview"))]
use std::cell::Cell;
#[cfg(feature = "system-webview")]
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
#[cfg(feature = "system-webview")]
use std::rc::Weak;

use explorerkit_embedder::site_data::{
    SiteDataError, SiteDataErrorKind, SiteDataOperation, SiteDataScope, SiteDataSelection,
    SiteDataSnapshot, SiteDataWriteSummary, WebsiteStoreId,
};
#[cfg(feature = "system-webview")]
use explorerkit_embedder::PopupCreated;
use explorerkit_embedder::{
    ConfigurableHost, ContextMenuAction, Host, HostError, HostEvent, HostInputEvent,
    NewWebViewDecision, NewWebViewRequest, PopupRequestPolicy, SessionHandle, WebViewCommand,
    WebViewHandle, WebViewRegistrar,
};
use explorerkit_host::{
    HostSurface, NativeSurface, SurfaceDelegate, SurfaceError, SurfaceSize, SurfaceViewport,
};
#[cfg(all(feature = "system-webview", feature = "private-api"))]
use objc2::{msg_send, sel};
#[cfg(feature = "system-webview")]
use objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
#[cfg(feature = "system-webview")]
use objc2_app_kit::{NSAutoresizingMaskOptions, NSView};
#[cfg(all(feature = "system-webview", feature = "private-api"))]
use objc2_foundation::NSObjectProtocol;
#[cfg(feature = "system-webview")]
use objc2_foundation::{NSObject, NSProcessInfo};
use raw_window_handle::HasWindowHandle;
#[cfg(feature = "system-webview")]
use raw_window_handle::{HandleError, RawWindowHandle, WindowHandle};

use crate::surface::{SurfaceFrame, SurfaceHostOptions};
#[cfg(feature = "servo")]
use crate::{input::KeyboardEvent, surface::SurfaceHost};

#[cfg(feature = "system-webview")]
pub(in crate::webview) mod appkit;
#[cfg(all(
    feature = "system-webview",
    feature = "favicon",
    feature = "private-api"
))]
pub(in crate::webview) mod favicon;
#[cfg(all(feature = "system-webview", feature = "find"))]
mod find;
#[cfg(all(feature = "system-webview", feature = "password-autofill"))]
pub(in crate::webview) mod password_autofill;
#[cfg(all(
    feature = "system-webview",
    feature = "password-autosave",
    feature = "private-api"
))]
pub(in crate::webview) mod password_save;
#[cfg(feature = "system-webview")]
mod snapshot;

#[cfg(feature = "system-webview")]
pub use explorerkit_embedder::webkit_snapshot::{WebKitSnapshot, WebKitSnapshotRequest};

// macOS-only: WebDriver automation drives private WebKit interfaces.
#[cfg(feature = "webkit-automation")]
pub mod automation;

#[cfg(feature = "system-webview")]
use super::apple::ui_delegate::{self, DelegateView};
#[cfg(feature = "system-webview")]
use super::apple::{
    self, configuration, configuration::SystemWebViewContext, dialogs, navigation, observation,
    site_data, NativeView, SystemCallbackSink, SystemCallbacks,
};
#[cfg(feature = "system-webview")]
use objc2_web_kit::{
    WKInactiveSchedulingPolicy, WKNavigationAction, WKWebView, WKWebViewConfiguration,
    WKWindowFeatures,
};

pub use super::data_store::{WebKitDataStore, WebKitDataStoreIdentifier};

/// macOS engine view selected when a runtime view is created.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum MacOsWebViewKind {
    /// Create the existing Servo-backed view.
    #[default]
    Servo,
    /// Create a child WKWebView owned by ExplorerKit.
    SystemWebView,
}

/// Returns the engine integrations compiled into this macOS facade build.
///
/// The order is Servo followed by the system WebView when both are compiled.
/// This does not initialize or probe an engine, promise successful startup, or
/// report engine capabilities or live engine processes. It does not inventory
/// engine libraries elsewhere in the application. macOS supplies the system
/// WebKit engine itself.
/// Runtime view selection must still choose one of these compiled integrations.
pub fn compiled_engines() -> &'static [MacOsWebViewKind] {
    &[
        #[cfg(feature = "servo")]
        MacOsWebViewKind::Servo,
        #[cfg(feature = "system-webview")]
        MacOsWebViewKind::SystemWebView,
    ]
}

/// How WebKit schedules tasks for an inactive system view on macOS 14 or later.
///
/// WebKit applies the policy when it considers the view inactive and outside
/// a window. Loading, media playback, and capture can keep the view active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebKitInactiveSchedulingPolicy {
    /// Selects WebKit's native `None` policy.
    None,
    /// Asks WebKit to throttle tasks while the view is inactive.
    Throttle,
    /// Asks WebKit to suspend tasks when the inactive view becomes eligible.
    Suspend,
}

/// Create-time options for [`MacOsViewHost`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MacOsWebViewOptions {
    /// Selects the concrete engine view for this handle.
    pub kind: MacOsWebViewKind,
    /// Opts this system view into the macOS native automation and prompt paths.
    /// Requires `webkit-automation`; unsupported for Servo views.
    pub webkit_automation: bool,
    /// Selects the native inactive policy. An unset option uses WebKit's default.
    pub webkit_inactive_scheduling_policy: Option<WebKitInactiveSchedulingPolicy>,
}

impl MacOsWebViewOptions {
    /// Creates options for one concrete macOS engine view.
    pub fn new(kind: MacOsWebViewKind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    /// Chooses native WebKit automation eligibility before native allocation.
    pub fn with_webkit_automation(mut self, enabled: bool) -> Self {
        self.webkit_automation = enabled;
        self
    }

    /// Sets the policy before native allocation for a macOS 14+ system view.
    ///
    /// Native popups inherit the policy through WebKit's configuration.
    pub fn with_webkit_inactive_scheduling_policy(
        mut self,
        policy: WebKitInactiveSchedulingPolicy,
    ) -> Self {
        self.webkit_inactive_scheduling_policy = Some(policy);
        self
    }
}

/// Construction options for [`MacOsViewHost`].
pub struct MacOsViewHostOptions {
    surface_host: SurfaceHostOptions,
    webkit_data_store: WebKitDataStore,
    #[cfg(feature = "system-webview")]
    system_user_agent: super::UserAgent,
    new_webview_destination_handler: Option<Rc<NewWebViewDestinationHandler>>,
    #[cfg(feature = "webkit-automation")]
    automation_selection: Option<Rc<dyn Fn(WebViewHandle)>>,
}

type NewWebViewDestinationHandler =
    dyn Fn(&NewWebViewRequest) -> Result<AppKitNewWebViewDestination, SurfaceError>;
#[cfg(feature = "system-webview")]
type NewWebViewHandler = dyn Fn(&NewWebViewRequest) -> NewWebViewDecision;
#[cfg(feature = "system-webview")]
type SystemChildViews = RefCell<HashMap<WebViewHandle, Box<SystemWebViewState>>>;

/// An already mounted app-owned destination for an original native child.
///
/// The retained parent must own its AppKit view and keep its containing window
/// valid until successful detach or destruction. ExplorerKit owns only the
/// native webview and its inner container, not the app window or layout policy.
#[cfg_attr(not(feature = "system-webview"), allow(dead_code))]
pub struct AppKitNewWebViewDestination {
    surface: HostSurface,
    viewport: SurfaceViewport,
    parent: Rc<dyn HasWindowHandle>,
}

impl AppKitNewWebViewDestination {
    /// Supplies the surface identity, physical viewport and retained native parent.
    pub fn new(
        surface: HostSurface,
        viewport: SurfaceViewport,
        parent: Rc<dyn HasWindowHandle>,
    ) -> Self {
        Self {
            surface,
            viewport,
            parent,
        }
    }
}

impl MacOsViewHostOptions {
    /// Combines the Servo surface-host inputs with the website-data store for
    /// system views. Servo views ignore the store. A
    /// [`WebKitDataStoreIdentifier`] can be passed directly for a named store.
    pub fn new(
        surface_host: SurfaceHostOptions,
        webkit_data_store: impl Into<WebKitDataStore>,
    ) -> Self {
        Self {
            surface_host,
            webkit_data_store: webkit_data_store.into(),
            #[cfg(feature = "system-webview")]
            system_user_agent: Default::default(),
            new_webview_destination_handler: None,
            #[cfg(feature = "webkit-automation")]
            automation_selection: None,
        }
    }

    /// Sets the user agent for this host's WebKit roots and native children.
    /// Servo views keep their own user agent. Invalid values fail on first attachment.
    #[cfg(feature = "system-webview")]
    pub fn with_system_user_agent(mut self, value: super::UserAgent) -> Self {
        self.system_user_agent = value;
        self
    }

    /// Supplies an attached AppKit destination after a native request is allowed.
    ///
    /// The handler runs synchronously on the AppKit thread. It may mount a slot
    /// using independently retained native parents and placement data, but must
    /// not reenter Runtime/GUI state, wait for rendering, or run a nested event
    /// loop. Dropping its returned parent releases a failed provisional slot.
    ///
    /// A SystemWebView creation handler also needs to be installed on the source.
    /// Native children keep WebKit's original configuration and request.
    #[allow(
        clippy::type_complexity,
        reason = "Keep the native destination callback explicit."
    )]
    pub fn with_new_webview_destination_handler(
        mut self,
        handler: Rc<
            dyn Fn(&NewWebViewRequest) -> Result<AppKitNewWebViewDestination, SurfaceError>,
        >,
    ) -> Self {
        self.new_webview_destination_handler = Some(handler);
        self
    }
}

/// Supplies the app-owned AppKit parent view used by a system-WebView attachment.
///
/// The returned [`NativeSurface`] is borrowed from the host. ExplorerKit creates a
/// WKWebView child inside it and never takes ownership of the app window.
pub trait AppKitViewDelegate: SurfaceDelegate {
    /// Returns the live AppKit parent for this app-owned surface slot.
    fn appkit_parent(
        &mut self,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<NativeSurface<'_>, SurfaceError>;
}

enum MacOsView {
    #[cfg(feature = "servo")]
    Servo,
    #[cfg(feature = "system-webview")]
    System(Box<SystemWebViewState>),
}

/// A system view's state: the AppKit shell's own, around the shared core.
#[cfg(feature = "system-webview")]
struct SystemWebViewState {
    data_store: WebKitDataStore,
    inactive_scheduling_policy: Option<WebKitInactiveSchedulingPolicy>,
    ui_registration: Option<ui_delegate::Registration>,
    #[cfg(test)]
    test_callback_depth: Cell<usize>,
    #[cfg(all(feature = "favicon", feature = "private-api"))]
    icon_registration: Option<favicon::IconRegistration>,
    core: apple::SystemViewState<appkit::SystemView>,
    container: Option<AppKitContainer>,
    destination_parent: Option<Rc<dyn HasWindowHandle>>,
    handler: Rc<RefCell<Option<Rc<NewWebViewHandler>>>>,
}

#[cfg(feature = "system-webview")]
impl Drop for SystemWebViewState {
    fn drop(&mut self) {
        // Tear down as one struct did before the core moved out: every native
        // delegate goes before the view, and the view before its container.
        drop(self.ui_registration.take());
        drop(self.core.navigation.take());
        #[cfg(all(feature = "favicon", feature = "private-api"))]
        drop(self.icon_registration.take());
        drop(self.core.observation.take());
        drop(self.core.webview.take());
        drop(self.container.take());
        drop(self.destination_parent.take());
    }
}

#[cfg(feature = "system-webview")]
impl SystemWebViewState {
    fn new(generation: u64, data_store: WebKitDataStore) -> Self {
        Self {
            data_store,
            inactive_scheduling_policy: None,
            ui_registration: None,
            #[cfg(test)]
            test_callback_depth: Cell::new(0),
            #[cfg(all(feature = "favicon", feature = "private-api"))]
            icon_registration: None,
            core: apple::SystemViewState::new(generation),
            container: None,
            destination_parent: None,
            handler: Rc::default(),
        }
    }

    fn native_callback_is_active(&self) -> bool {
        #[cfg(test)]
        if self.test_callback_depth.get() != 0 {
            return true;
        }
        self.ui_registration
            .as_ref()
            .is_some_and(|ui| ui.is_active())
            || self
                .core
                .navigation
                .as_ref()
                .is_some_and(navigation::Registration::is_active)
    }
}

/// Where a page-created view goes: the app's handlers and the staging map.
#[derive(Clone)]
#[cfg(feature = "system-webview")]
pub(in crate::webview) struct SystemNewWebView {
    data_store: WebKitDataStore,
    pending: Weak<SystemChildViews>,
    destination: Option<Rc<NewWebViewDestinationHandler>>,
    handler: Rc<RefCell<Option<Rc<NewWebViewHandler>>>>,
}

#[cfg(feature = "system-webview")]
impl SystemNewWebView {
    pub(in crate::webview) fn request(
        &self,
        view: &DelegateView,
        opener: &WKWebView,
        configuration: &WKWebViewConfiguration,
        action: &WKNavigationAction,
        features: &WKWindowFeatures,
    ) -> Option<Retained<WKWebView>> {
        let request =
            view.new_window_request(opener, action, features, |features| wants_popup(features))?;
        let handler = self.handler.borrow().clone();
        if handler.as_ref().map(|handler| handler(&request)) != Some(NewWebViewDecision::Create) {
            view.deny(opener, request);
            return None;
        }
        match self.create(
            view,
            &request,
            opener,
            configuration,
            handler.expect("Create has a handler"),
        ) {
            Ok(native) => Some(native),
            Err(error) => {
                view.sink.push(HostEvent::PopupCreationFailed {
                    request_id: request.request_id,
                    error_message: error.to_string(),
                });
                None
            }
        }
    }

    fn create(
        &self,
        view: &DelegateView,
        request: &NewWebViewRequest,
        opener: &WKWebView,
        configuration: &WKWebViewConfiguration,
        handler: Rc<NewWebViewHandler>,
    ) -> Result<Retained<objc2_web_kit::WKWebView>, HostError> {
        let pending = self
            .pending
            .upgrade()
            .ok_or_else(|| HostError::new("native host has closed"))?;
        let registrar = view
            .registrar
            .as_ref()
            .ok_or_else(|| HostError::new("native host has no Runtime registrar"))?;
        if configuration::named_stores_available() {
            // SAFETY: WebKit supplies this configuration on the main thread.
            let identifier = unsafe { configuration.websiteDataStore().identifier() };
            if identifier.as_ref().map(|id| id.as_bytes()) != self.data_store.native_identifier() {
                return Err(HostError::new(
                    "WebKit supplied a different website store for the child",
                ));
            }
        }
        let registration = registrar.reserve_child(view.source, request.request_id.clone())?;
        let destination =
            self.destination.as_ref().ok_or_else(|| {
                HostError::new("no AppKit child destination handler is installed")
            })?(request)
            .map_err(|error| HostError::new(error.to_string()))?;
        validate_destination(&destination)?;
        let child = registration.webview();
        let sink = SystemCallbackSink::register(view.sink.callbacks.clone(), child, 1);
        #[cfg(feature = "webkit-automation")]
        let automation = view
            .sink
            .callbacks
            .borrow()
            .views
            .get(&view.sink.target)
            .map(|state| (state.automation.owner.clone(), state.automation.eligible));
        #[cfg(feature = "webkit-automation")]
        if let Some((owner, enabled)) = &automation {
            if let Some(owner) = owner.upgrade() {
                owner.initialize_view(&sink, *enabled);
            }
            if *enabled {
                automation::native::configure(configuration, true);
            }
        }
        let mut state = Box::new(SystemWebViewState::new(1, self.data_store));
        *state.handler.borrow_mut() = Some(handler);
        let target = DelegateView {
            source: child,
            sink: sink.clone(),
            registrar: view.registrar.clone(),
            next_request: Rc::default(),
        };
        let children = Self {
            data_store: self.data_store,
            pending: self.pending.clone(),
            destination: self.destination.clone(),
            handler: state.handler.clone(),
        };
        let built = (|| {
            let container = AppKitContainer::new(&destination.parent)?;
            // WebKit requires the child to use the configuration it supplies.
            let native =
                appkit::SystemView::new(&container.0, destination.viewport, configuration)?;
            // The supplied configuration carries the application name. A full
            // override lives on the opener and must precede WebKit's child load.
            // SAFETY: Both views belong to this main-thread delegate callback.
            unsafe {
                if let Some(custom) = opener.customUserAgent().filter(|ua| !ua.is_empty()) {
                    native.webview().setCustomUserAgent(Some(&custom));
                }
            }
            let hook = sink.clone();
            native.set_history_hook(move || hook.navigation_requested());
            let ui = ui_delegate::Registration::attach(native.webview(), target, children);
            let navigation = navigation::Registration::attach(native.webview(), sink.clone());
            Ok::<_, HostError>((ui, navigation, native, container))
        })();
        let (ui, navigation, native, container) = match built {
            Ok(built) => built,
            Err(error) => {
                sink.invalidate();
                return Err(error);
            }
        };
        let native_view = native.webview();
        #[cfg(feature = "webkit-automation")]
        if let Some((owner, _)) = automation {
            if let Some(owner) = owner.upgrade() {
                owner.attached(&sink, child, &native_view);
            }
        }
        let created = PopupCreated {
            request_id: request.request_id.clone(),
            parent_webview_id: format!("{:p}", opener as *const WKWebView),
            child_webview_id: format!("{:p}", Retained::as_ptr(&native_view)),
            parent_url: request.parent_url.clone(),
            target_url: request.target_url.clone(),
            window_features: request.window_features.clone(),
            wants_popup: request.wants_popup,
        };
        state.ui_registration = Some(ui);
        state.core.navigation = Some(navigation);
        #[cfg(all(feature = "favicon", feature = "private-api"))]
        {
            state.icon_registration =
                favicon::IconRegistration::attach(native.webview(), sink.clone());
        }
        state.core.observation = Some(observation::Registration::attach(native.webview(), sink));
        state.core.webview = Some(native);
        state.container = Some(container);
        state.destination_parent = Some(destination.parent);
        state.core.viewport = Some(destination.viewport);
        // No native call or last-owner drop occurs under this short staging borrow.
        let previous = pending.borrow_mut().insert(child, state);
        debug_assert!(previous.is_none(), "reserved child handles are unique");
        drop(previous);
        registration.commit_with_surface(created, destination.surface, destination.viewport);
        view.sink.wake();
        Ok(native_view)
    }
}

#[cfg(feature = "system-webview")]
fn validate_destination(destination: &AppKitNewWebViewDestination) -> Result<(), HostError> {
    MainThreadMarker::new()
        .ok_or_else(|| HostError::new("native child must be created on the AppKit main thread"))?;
    let viewport = destination.viewport;
    if viewport.size.width == 0
        || viewport.size.height == 0
        || !viewport.scale_factor.is_finite()
        || viewport.scale_factor <= 0.0
    {
        return Err(HostError::new(
            "native child destination needs a positive viewport and scale factor",
        ));
    }
    let parent = appkit_parent_view(&destination.parent)?;
    if parent.window().and_then(|window| window.screen()).is_none() {
        return Err(HostError::new(
            "native child destination is not attached to a window and screen",
        ));
    }
    Ok(())
}

// Without `private-api` the hint is unknown, as it is for a Servo view.
#[cfg(all(feature = "system-webview", not(feature = "private-api")))]
fn wants_popup(_features: &NSObject) -> Option<bool> {
    None
}

// WebKit's private computed preference, never the optional explicit `_popup` token.
#[cfg(all(feature = "system-webview", feature = "private-api"))]
fn wants_popup(features: &NSObject) -> Option<bool> {
    if !features.respondsToSelector(sel!(_wantsPopup)) {
        return None;
    }
    // SAFETY: The guarded WebKit getter returns Objective-C BOOL. objc2 maps bool
    // to that ABI; no OS-version annotation is used as proof of availability.
    Some(unsafe { msg_send![features, _wantsPopup] })
}

/// One macOS runtime host that owns view lifetimes for the compiled Servo
/// and/or system WKWebView integrations.
///
/// The application still owns its top-level window, layout slot, chrome, tabs,
/// and engine-selection policy. Each [`WebViewHandle`] identifies exactly one
/// concrete engine-view lifetime.
pub struct MacOsViewHost<S> {
    #[cfg(feature = "servo")]
    servo: SurfaceHost<S>,
    #[cfg(not(feature = "servo"))]
    services: S,
    #[cfg(feature = "system-webview")]
    webkit_data_store: WebKitDataStore,
    #[cfg(feature = "system-webview")]
    system_user_agent: super::UserAgent,
    views: HashMap<WebViewHandle, MacOsView>,
    #[cfg(feature = "system-webview")]
    system_context: Option<SystemWebViewContext>,
    #[cfg(feature = "system-webview")]
    callbacks: Rc<RefCell<SystemCallbacks>>,
    #[cfg(feature = "system-webview")]
    registrar: Option<WebViewRegistrar>,
    #[cfg(feature = "system-webview")]
    next_generation: u64,
    #[cfg(feature = "system-webview")]
    pending_children: Rc<SystemChildViews>,
    #[cfg(feature = "system-webview")]
    new_webview_destination_handler: Option<Rc<NewWebViewDestinationHandler>>,
    #[cfg(feature = "webkit-automation")]
    automation: Rc<automation::State>,
}

impl<S> MacOsViewHost<S> {
    /// Creates the macOS host with existing Servo surface services and a default WebKit store.
    pub fn new(services: S, options: MacOsViewHostOptions) -> Self {
        #[cfg(feature = "system-webview")]
        let wake = options.surface_host.event_loop_waker().clone();
        #[cfg(feature = "servo")]
        let servo = {
            let mut servo = SurfaceHost::new(services, options.surface_host);
            servo.set_navigation_state_events();
            servo
        };
        #[cfg(not(feature = "system-webview"))]
        let _ = (
            options.webkit_data_store,
            options.new_webview_destination_handler,
        );
        #[cfg(feature = "system-webview")]
        let callbacks = Rc::new(RefCell::new(SystemCallbacks::new(wake)));
        #[cfg(feature = "webkit-automation")]
        let automation = automation::State::new(callbacks.clone(), options.automation_selection);
        Self {
            #[cfg(feature = "webkit-automation")]
            automation,
            #[cfg(feature = "servo")]
            servo,
            #[cfg(not(feature = "servo"))]
            services,
            #[cfg(feature = "system-webview")]
            webkit_data_store: options.webkit_data_store,
            #[cfg(feature = "system-webview")]
            system_user_agent: options.system_user_agent,
            views: HashMap::new(),
            #[cfg(feature = "system-webview")]
            system_context: None,
            #[cfg(feature = "system-webview")]
            callbacks,
            #[cfg(feature = "system-webview")]
            registrar: None,
            #[cfg(feature = "system-webview")]
            next_generation: 0,
            #[cfg(feature = "system-webview")]
            pending_children: Rc::default(),
            #[cfg(feature = "system-webview")]
            new_webview_destination_handler: options.new_webview_destination_handler,
        }
    }

    /// Borrows the app-provided surface and AppKit-parent delegate.
    pub fn services(&self) -> &S {
        #[cfg(feature = "servo")]
        {
            self.servo.services()
        }
        #[cfg(not(feature = "servo"))]
        {
            &self.services
        }
    }

    /// Mutably borrows the app-provided surface and AppKit-parent delegate.
    pub fn services_mut(&mut self) -> &mut S {
        #[cfg(feature = "servo")]
        {
            self.servo.services_mut()
        }
        #[cfg(not(feature = "servo"))]
        {
            &mut self.services
        }
    }

    #[allow(
        clippy::type_complexity,
        reason = "Preserve the host batch-update result shape."
    )]
    #[cfg(all(feature = "servo", feature = "system-webview"))]
    fn finish_servo_pump(
        &self,
        _webviews: &[WebViewHandle],
        result: Result<Vec<(WebViewHandle, Result<Vec<HostEvent>, HostError>)>, HostError>,
    ) -> Result<Vec<(WebViewHandle, Result<Vec<HostEvent>, HostError>)>, HostError> {
        #[cfg(feature = "system-webview")]
        if result.is_err() {
            if let Some(registrar) = &self.registrar {
                for &webview in _webviews {
                    if let Some(MacOsView::System(state)) = self.views.get(&webview) {
                        for event in self.system_sink(webview, state.core.generation).drain() {
                            registrar.record_event(webview, event);
                        }
                    }
                }
            }
        }
        result
    }

    #[cfg(feature = "system-webview")]
    fn next_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    fn sync_views(&mut self) {
        // Callbacks stage complete owners without borrowing this host. End the
        // staging guard before transfer or destruction can call native code.
        #[cfg(feature = "system-webview")]
        {
            let children = std::mem::take(&mut *self.pending_children.borrow_mut());
            for (handle, state) in children {
                if self.system_sink(handle, state.core.generation).is_live()
                    || state.native_callback_is_active()
                {
                    self.views.insert(handle, MacOsView::System(state));
                }
            }
            let retired: Vec<_> = self
                .views
                .iter()
                .filter_map(|(&handle, view)| match view {
                    MacOsView::System(state)
                        if !self.system_sink(handle, state.core.generation).is_live()
                            && !state.native_callback_is_active() =>
                    {
                        Some(handle)
                    }
                    _ => None,
                })
                .collect();
            let retired: Vec<_> = retired
                .into_iter()
                .filter_map(|handle| self.views.remove(&handle))
                .collect();
            drop(retired);
            #[cfg(feature = "webkit-automation")]
            if self.automation.retirement_pending.get() {
                // Destruction above can itself stage callbacks. Do not release
                // the barrier while any retired owner or UI callback survives.
                let blocked = self
                    .pending_children
                    .borrow()
                    .iter()
                    .any(|(&handle, state)| {
                        !self.system_sink(handle, state.core.generation).is_live()
                            || state.native_callback_is_active()
                    })
                    || self.views.iter().any(|(&handle, view)| match view {
                        MacOsView::System(state) => {
                            !self.system_sink(handle, state.core.generation).is_live()
                                || state.native_callback_is_active()
                        }
                        #[cfg(feature = "servo")]
                        MacOsView::Servo => false,
                    });
                if !blocked {
                    self.automation.retirement_pending.set(false);
                    // Re-arm queued work after the ownership boundary, once.
                    self.automation.wake();
                }
            }
        }
        #[cfg(feature = "servo")]
        {
            let live = self.servo.native_view_handles();
            self.views
                .retain(|handle, view| !matches!(view, MacOsView::Servo) || live.contains(handle));
            for handle in live {
                self.views.entry(handle).or_insert(MacOsView::Servo);
            }
        }
    }

    fn view_is_servo(&mut self, webview: WebViewHandle) -> Result<bool, HostError> {
        self.sync_views();
        match self.views.get(&webview) {
            #[cfg(feature = "servo")]
            Some(MacOsView::Servo) => Ok(true),
            #[cfg(feature = "system-webview")]
            Some(MacOsView::System(_)) => Ok(false),
            None => Err(unknown_webview(webview)),
        }
    }

    #[cfg(feature = "system-webview")]
    fn system_sink(&self, webview: WebViewHandle, generation: u64) -> SystemCallbackSink {
        SystemCallbackSink {
            target: (webview.raw(), generation),
            callbacks: self.callbacks.clone(),
        }
    }

    #[cfg(feature = "system-webview")]
    fn reset_system_generation(&mut self, webview: WebViewHandle) {
        let old_generation = match self.views.get(&webview) {
            Some(MacOsView::System(state)) => state.core.generation,
            _ => return,
        };
        #[cfg(feature = "webkit-automation")]
        let saved_automation = self
            .callbacks
            .borrow_mut()
            .views
            .get_mut(&(webview.raw(), old_generation))
            .map(|state| std::mem::take(&mut state.automation));
        self.system_sink(webview, old_generation).invalidate();
        let generation = self.next_generation();
        SystemCallbackSink::register(self.callbacks.clone(), webview, generation);
        #[cfg(feature = "webkit-automation")]
        if let Some(mut saved) = saved_automation {
            saved.native = None;
            saved.attached = false;
            saved.context = None;
            self.callbacks
                .borrow_mut()
                .views
                .get_mut(&(webview.raw(), generation))
                .unwrap()
                .automation = saved;
        }
        if let Some(MacOsView::System(state)) = self.views.get_mut(&webview) {
            state.core.generation = generation;
            state.core.last_url = None;
            state.core.last_navigation_state = None;
        }
    }
}

impl<S> Drop for MacOsViewHost<S> {
    fn drop(&mut self) {
        #[cfg(feature = "webkit-automation")]
        self.automation.disconnect(None);
        #[cfg(feature = "system-webview")]
        {
            let pending = std::mem::take(&mut *self.pending_children.borrow_mut());
            for (&webview, state) in &pending {
                self.system_sink(webview, state.core.generation)
                    .invalidate();
            }
            for (&webview, view) in &self.views {
                #[allow(irrefutable_let_patterns)]
                if let MacOsView::System(state) = view {
                    self.system_sink(webview, state.core.generation)
                        .invalidate();
                }
            }
            // Each WKWebView is removed from its AppKit superview on drop. Do that
            // while the delegate owning those parent views is still alive.
            self.views.clear();
            drop(pending);
        }
    }
}

impl<S> ConfigurableHost for MacOsViewHost<S>
where
    S: AppKitViewDelegate + for<'a> SurfaceDelegate<Frame<'a> = SurfaceFrame<'a>>,
{
    type WebViewOptions = MacOsWebViewOptions;

    fn create_webview_with_options(
        &mut self,
        session: SessionHandle,
        webview: WebViewHandle,
        options: Self::WebViewOptions,
    ) -> Result<(), HostError> {
        self.create_webview_with_options_and_store(session, webview, options, None)
    }

    fn create_webview_with_options_and_store(
        &mut self,
        session: SessionHandle,
        webview: WebViewHandle,
        options: Self::WebViewOptions,
        store: Option<WebsiteStoreId>,
    ) -> Result<(), HostError> {
        if store.is_some()
            && (options.kind != MacOsWebViewKind::SystemWebView
                || !cfg!(feature = "system-webview"))
        {
            return Err(HostError::site_data(SiteDataErrorKind::Unavailable));
        }
        if options.webkit_inactive_scheduling_policy.is_some()
            && options.kind == MacOsWebViewKind::Servo
        {
            return Err(HostError::new(
                "WebKit inactive scheduling policy is unavailable for Servo views",
            ));
        }
        if options.webkit_automation {
            if options.kind != MacOsWebViewKind::SystemWebView {
                return Err(HostError::new(
                    "WebKit automation is unavailable for Servo views",
                ));
            }
            #[cfg(not(feature = "webkit-automation"))]
            return Err(HostError::new("webkit-automation is not compiled"));
            #[cfg(feature = "webkit-automation")]
            automation::native::check_available()?;
        }
        match options.kind {
            MacOsWebViewKind::Servo => self.create_webview(session, webview),
            MacOsWebViewKind::SystemWebView => {
                #[cfg(not(feature = "system-webview"))]
                {
                    Err(system_not_compiled())
                }
                #[cfg(feature = "system-webview")]
                {
                    if options.webkit_inactive_scheduling_policy.is_some()
                        && NSProcessInfo::processInfo()
                            .operatingSystemVersion()
                            .majorVersion
                            < 14
                    {
                        return Err(HostError::new(
                            "WebKit inactive scheduling policy requires macOS 14 or later",
                        ));
                    }
                    if self.views.contains_key(&webview) {
                        return Err(duplicate_webview(webview));
                    }
                    if store.is_some() && !configuration::named_stores_available() {
                        return Err(HostError::site_data(SiteDataErrorKind::Unavailable));
                    }
                    let data_store = store
                        .map(|id| WebKitDataStoreIdentifier(id.into_bytes()).into())
                        .unwrap_or(self.webkit_data_store);
                    let generation = self.next_generation();
                    let sink =
                        SystemCallbackSink::register(self.callbacks.clone(), webview, generation);
                    #[cfg(feature = "webkit-automation")]
                    self.automation
                        .initialize_view(&sink, options.webkit_automation);
                    #[cfg(not(feature = "webkit-automation"))]
                    let _ = sink;
                    let mut state = SystemWebViewState::new(generation, data_store);
                    state.inactive_scheduling_policy = options.webkit_inactive_scheduling_policy;
                    self.views
                        .insert(webview, MacOsView::System(Box::new(state)));
                    Ok(())
                }
            }
        }
    }
}

#[cfg_attr(
    not(all(feature = "servo", feature = "system-webview")),
    allow(unused_variables)
)]
impl<S> Host for MacOsViewHost<S>
where
    S: AppKitViewDelegate + for<'a> SurfaceDelegate<Frame<'a> = SurfaceFrame<'a>>,
{
    fn site_data_scope(&mut self, view: WebViewHandle) -> Result<SiteDataScope, SiteDataError> {
        self.sync_views();
        match self.views.get(&view) {
            #[cfg(feature = "servo")]
            Some(MacOsView::Servo) => self.servo.site_data_scope(view),
            #[cfg(feature = "system-webview")]
            Some(MacOsView::System(state))
                if configuration::named_stores_available()
                    && state.data_store.native_identifier().is_some() =>
            {
                Ok(SiteDataScope::HostStore)
            }
            #[cfg(feature = "system-webview")]
            Some(MacOsView::System(_)) => {
                Err(SiteDataError::admission(SiteDataErrorKind::Unavailable))
            }
            None => Err(SiteDataError::admission(SiteDataErrorKind::UnknownView)),
        }
    }

    fn capture_site_data(
        &mut self,
        source: WebViewHandle,
        selection: SiteDataSelection,
    ) -> Result<SiteDataOperation<SiteDataSnapshot>, SiteDataError> {
        #[cfg(feature = "system-webview")]
        {
            self.sync_views();
            if !configuration::named_stores_available() {
                return Err(SiteDataError::admission(SiteDataErrorKind::Unavailable));
            }
            let state = match self.views.get_mut(&source) {
                Some(MacOsView::System(state)) => state,
                #[cfg(feature = "servo")]
                Some(MacOsView::Servo) => {
                    return Err(SiteDataError::admission(SiteDataErrorKind::WrongEngine))
                }
                None => return Err(SiteDataError::admission(SiteDataErrorKind::UnknownView)),
            };
            if state.core.capture.is_some() {
                return Err(SiteDataError::admission(SiteDataErrorKind::Busy));
            }
            let native = state
                .core
                .webview
                .as_ref()
                .ok_or_else(|| SiteDataError::admission(SiteDataErrorKind::NotReady))?;
            // WebKit gives the default store no identifier to capture by.
            let store = state
                .data_store
                .native_identifier()
                .and_then(|expected| {
                    configuration::selected_store(&native.webview(), Some(expected))
                })
                .ok_or_else(|| SiteDataError::admission(SiteDataErrorKind::Unavailable))?;
            let wake = self.callbacks.borrow().wake.clone();
            let (operation, capture) = site_data::Capture::new(store, selection, wake);
            state.core.capture = capture;
            Ok(operation)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            let _ = (source, selection);
            Err(SiteDataError::admission(SiteDataErrorKind::Unavailable))
        }
    }

    fn initialize_site_data(
        &mut self,
        destination: WebViewHandle,
        snapshot: SiteDataSnapshot,
    ) -> Result<SiteDataOperation<SiteDataWriteSummary>, SiteDataError> {
        #[cfg(feature = "servo")]
        {
            self.sync_views();
            match self.views.get(&destination) {
                Some(MacOsView::Servo) => self.servo.initialize_site_data(destination, snapshot),
                #[cfg(feature = "system-webview")]
                Some(MacOsView::System(_)) => {
                    Err(SiteDataError::admission(SiteDataErrorKind::WrongEngine))
                }
                None => Err(SiteDataError::admission(SiteDataErrorKind::UnknownView)),
            }
        }
        #[cfg(not(feature = "servo"))]
        {
            let _ = (destination, snapshot);
            Err(SiteDataError::admission(SiteDataErrorKind::Unavailable))
        }
    }

    fn set_webview_registrar(&mut self, registrar: WebViewRegistrar) {
        #[cfg(feature = "system-webview")]
        {
            self.registrar = Some(registrar.clone());
        }
        #[cfg(feature = "servo")]
        self.servo.set_webview_registrar(registrar);
    }

    fn set_new_webview_handler(
        &mut self,
        webview: WebViewHandle,
        handler: Option<Rc<dyn Fn(&NewWebViewRequest) -> NewWebViewDecision>>,
    ) -> Result<(), HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return self.servo.set_new_webview_handler(webview, handler);
        }
        #[cfg(feature = "system-webview")]
        {
            if handler.is_none() {
                let previous = system_state_mut(&mut self.views, webview)?
                    .handler
                    .borrow_mut()
                    .take();
                drop(previous);
                return Ok(());
            }
            if self.new_webview_destination_handler.is_none() {
                return Err(HostError::new(
                    "native child creation needs an AppKit destination handler",
                ));
            }
            let previous = system_state_mut(&mut self.views, webview)?
                .handler
                .replace(handler);
            drop(previous);
            Ok(())
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn shutdown(&mut self) -> Result<(), HostError> {
        #[cfg(feature = "webkit-automation")]
        self.automation.disconnect(None);
        self.sync_views();
        #[cfg(feature = "system-webview")]
        {
            for (&webview, view) in &self.views {
                #[allow(irrefutable_let_patterns)]
                if let MacOsView::System(state) = view {
                    self.system_sink(webview, state.core.generation)
                        .invalidate();
                }
            }
            self.views.retain(|_, view| {
                #[cfg(feature = "servo")]
                {
                    matches!(view, MacOsView::Servo)
                }
                #[cfg(not(feature = "servo"))]
                {
                    let _ = view;
                    false
                }
            });
        }
        #[cfg(feature = "servo")]
        self.servo.shutdown()?;
        self.views.clear();
        Ok(())
    }

    fn create_webview(
        &mut self,
        session: SessionHandle,
        webview: WebViewHandle,
    ) -> Result<(), HostError> {
        #[cfg(not(feature = "servo"))]
        {
            Err(servo_not_compiled())
        }
        #[cfg(feature = "servo")]
        {
            if self.views.contains_key(&webview) {
                return Err(duplicate_webview(webview));
            }
            self.servo.create_webview(session, webview)?;
            self.views.insert(webview, MacOsView::Servo);
            Ok(())
        }
    }

    fn destroy_webview(&mut self, webview: WebViewHandle) -> Result<(), HostError> {
        #[cfg(feature = "webkit-automation")]
        if self
            .registrar
            .as_ref()
            .is_some_and(WebViewRegistrar::is_shutting_down)
        {
            // Must precede view_is_servo: sync_views may already drop retired owners.
            self.automation.disconnect(None);
        }
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            let destroyed = self.servo.destroy_webview(webview);
            if destroyed
                .as_ref()
                .err()
                .is_none_or(HostError::is_view_released)
            {
                self.views.remove(&webview);
            }
            return destroyed;
        }
        #[cfg(feature = "system-webview")]
        {
            let generation = match self.views.get(&webview) {
                Some(MacOsView::System(state)) => state.core.generation,
                _ => return Err(unknown_webview(webview)),
            };
            self.system_sink(webview, generation)
                .retire_into(self.registrar.as_ref(), webview);
            self.views.remove(&webview);
            Ok(())
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn perform_all_updates(
        &mut self,
        webviews: &[WebViewHandle],
    ) -> Result<Vec<(WebViewHandle, Result<Vec<HostEvent>, HostError>)>, HostError> {
        #[cfg(not(feature = "system-webview"))]
        {
            self.sync_views();
            self.servo.perform_all_updates(webviews).map(|results| {
                results
                    .into_iter()
                    .map(|(view, events)| (view, with_navigation_state(events)))
                    .collect()
            })
        }
        #[cfg(feature = "system-webview")]
        {
            self.sync_views();
            #[cfg(feature = "servo")]
            let servo_views: Vec<_> = webviews
                .iter()
                .copied()
                .filter(|webview| matches!(self.views.get(webview), Some(MacOsView::Servo)))
                .collect();
            let system_views: std::collections::HashSet<_> = self
                .views
                .iter()
                .filter_map(|(&handle, view)| {
                    matches!(view, MacOsView::System(_)).then_some(handle)
                })
                .collect();
            #[cfg(feature = "webkit-automation")]
            while self.automation.pump_one() {
                self.sync_views();
            }
            #[cfg(feature = "servo")]
            let servo_result = self.servo.perform_all_updates(&servo_views);
            self.sync_views();
            #[cfg(feature = "servo")]
            let mut servo_results: HashMap<_, _> = self
                .finish_servo_pump(webviews, servo_result)?
                .into_iter()
                .collect();

            Ok(webviews
                .iter()
                .copied()
                .map(|webview| {
                    #[cfg(feature = "servo")]
                    if servo_views.contains(&webview) {
                        return (
                            webview,
                            with_navigation_state(
                                servo_results
                                    .remove(&webview)
                                    .unwrap_or_else(|| Ok(Vec::new())),
                            ),
                        );
                    }
                    let result = {
                        match self.views.get(&webview) {
                            Some(MacOsView::System(state))
                                if !self.system_sink(webview, state.core.generation).is_live() =>
                            {
                                Ok(Vec::new())
                            }
                            Some(MacOsView::System(_)) => {
                                collect_system_updates(&mut self.views, &self.callbacks, webview)
                            }
                            None if system_views.contains(&webview) => Ok(Vec::new()),
                            _ => Err(unknown_webview(webview)),
                        }
                    };
                    (webview, result)
                })
                .collect())
        }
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
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(
                self.servo
                    .attach_surface_with_viewport(webview, surface, viewport),
            );
        }
        #[cfg(feature = "system-webview")]
        {
            attach_system_view(self, webview, surface, viewport)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn resize_surface(
        &mut self,
        webview: WebViewHandle,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(self.servo.resize_surface(webview, size));
        }
        #[cfg(feature = "system-webview")]
        {
            let viewport = system_viewport(&self.views, webview)?.with_size(size);
            update_system_viewport(&mut self.views, webview, viewport)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn set_surface_scale_factor(
        &mut self,
        webview: WebViewHandle,
        scale_factor: f32,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(
                self.servo.set_surface_scale_factor(webview, scale_factor),
            );
        }
        #[cfg(feature = "system-webview")]
        {
            let viewport = system_viewport(&self.views, webview)?.with_scale_factor(scale_factor);
            update_system_viewport(&mut self.views, webview, viewport)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn update_surface_viewport(
        &mut self,
        webview: WebViewHandle,
        viewport: SurfaceViewport,
        previous_viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(self.servo.update_surface_viewport(
                webview,
                viewport,
                previous_viewport,
            ));
        }
        #[cfg(feature = "system-webview")]
        {
            update_system_viewport(&mut self.views, webview, viewport)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn detach_surface(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(self.servo.detach_surface(webview));
        }
        #[cfg(feature = "system-webview")]
        {
            let state = system_state_mut(&mut self.views, webview)?;
            let native = state.core.webview.as_ref().ok_or_else(|| {
                HostError::new(format!(
                    "system webview {} has no attached WKWebView",
                    webview.raw()
                ))
            })?;
            native.set_visible(false);
            #[cfg(all(feature = "password-autosave", feature = "private-api"))]
            SystemCallbackSink {
                target: (webview.raw(), state.core.generation),
                callbacks: self.callbacks.clone(),
            }
            .disable_password_save();
            #[cfg(feature = "password-autofill")]
            SystemCallbackSink {
                target: (webview.raw(), state.core.generation),
                callbacks: self.callbacks.clone(),
            }
            .retire_password_autofill();
            #[cfg(feature = "webkit-automation")]
            {
                let target = (webview.raw(), state.core.generation);
                self.callbacks
                    .borrow_mut()
                    .views
                    .get_mut(&target)
                    .unwrap()
                    .automation
                    .attached = false;
                automation::script_messages::retire(
                    &SystemCallbackSink {
                        target,
                        callbacks: self.callbacks.clone(),
                    },
                    "script message surface detached",
                );
            }
            state
                .container
                .as_ref()
                .expect("attached system webview has a container")
                .detach();
            state.core.viewport = None;
            // The SDK container and native document survive independently of the
            // initial app slot. Release its lease only after leaving the hierarchy.
            let parent = state.destination_parent.take();
            drop(parent);
            Ok(Vec::new())
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn set_popup_policy(
        &mut self,
        webview: WebViewHandle,
        popup_policy: PopupRequestPolicy,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(self.servo.set_popup_policy(webview, popup_policy));
        }
        #[cfg(feature = "system-webview")]
        {
            if popup_policy == PopupRequestPolicy::DefaultDeny {
                self.set_new_webview_handler(webview, None)?;
                Ok(Vec::new())
            } else {
                Err(system_unsupported(webview, "managed child popup policy"))
            }
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn attach_managed_child_surface(
        &mut self,
        webview: WebViewHandle,
        child_webview_id: &str,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(self.servo.attach_managed_child_surface(
                    webview,
                    child_webview_id,
                    surface,
                    viewport,
                ))
            };
        }
        #[cfg(feature = "system-webview")]
        {
            Err(system_unsupported(webview, "managed child surfaces"))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn resize_managed_child_surface(
        &mut self,
        webview: WebViewHandle,
        child_webview_id: &str,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(self.servo.resize_managed_child_surface(
                    webview,
                    child_webview_id,
                    size,
                ))
            };
        }
        #[cfg(feature = "system-webview")]
        {
            Err(system_unsupported(webview, "managed child surfaces"))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn update_managed_child_surface_viewport(
        &mut self,
        webview: WebViewHandle,
        child_webview_id: &str,
        viewport: SurfaceViewport,
        previous_viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(self.servo.update_managed_child_surface_viewport(
                    webview,
                    child_webview_id,
                    viewport,
                    previous_viewport,
                ))
            };
        }
        #[cfg(feature = "system-webview")]
        {
            Err(system_unsupported(webview, "managed child surfaces"))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn detach_managed_child_surface(
        &mut self,
        webview: WebViewHandle,
        child_webview_id: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(
                    self.servo
                        .detach_managed_child_surface(webview, child_webview_id),
                )
            };
        }
        #[cfg(feature = "system-webview")]
        {
            Err(system_unsupported(webview, "managed child surfaces"))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn perform_managed_child_updates(
        &mut self,
        webview: WebViewHandle,
        child_webview_id: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(
                    self.servo
                        .perform_managed_child_updates(webview, child_webview_id),
                )
            };
        }
        #[cfg(feature = "system-webview")]
        {
            Err(system_unsupported(webview, "managed child surfaces"))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn dispatch_webview_command(
        &mut self,
        webview: WebViewHandle,
        command: &WebViewCommand,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(self.servo.dispatch_webview_command(webview, command));
        }
        #[cfg(feature = "system-webview")]
        {
            dispatch_system_command(&mut self.views, &self.callbacks, webview, command)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn system_webview_is_loading(&mut self, webview: WebViewHandle) -> Result<bool, HostError> {
        #[cfg(not(feature = "system-webview"))]
        {
            self.view_is_servo(webview)?;
            Err(HostError::new(
                "system-WebView loading state is unsupported by Servo",
            ))
        }
        #[cfg(feature = "system-webview")]
        {
            // Reconcile only this target; full update/shutdown paths collect unrelated
            // owners. A newly registered native child is queryable before any pump.
            let child = self.pending_children.borrow_mut().remove(&webview);
            if let Some(state) = child {
                self.views.insert(webview, MacOsView::System(state));
            }
            if let Some(MacOsView::System(state)) = self.views.get(&webview) {
                if !self.system_sink(webview, state.core.generation).is_live()
                    && !state.native_callback_is_active()
                {
                    self.views.remove(&webview);
                    return Err(unknown_webview(webview));
                }
            } else if self.view_is_servo(webview)? {
                return Err(HostError::new(
                    "system-WebView loading state is unsupported by Servo",
                ));
            }
            let native = system_state_mut(&mut self.views, webview)?
                .core
                .webview
                .as_ref()
                .ok_or_else(|| HostError::new("system WebView has no native view yet"))?;
            MainThreadMarker::new().ok_or_else(|| {
                HostError::new("system WebView must be queried on the AppKit main thread")
            })?;
            // SAFETY: the retained view is accessed on its AppKit owning thread.
            Ok(unsafe { native.webview().isLoading() })
        }
    }

    fn resolve_navigation_request(
        &mut self,
        webview: WebViewHandle,
        navigation_id: &str,
        allow: bool,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(self.servo.resolve_navigation_request(
                    webview,
                    navigation_id,
                    allow,
                ))
            };
        }
        #[cfg(feature = "system-webview")]
        {
            let generation = system_state_mut(&mut self.views, webview)?.core.generation;
            navigation::resolve(&self.system_sink(webview, generation), navigation_id, allow)?;
            collect_system_updates(&mut self.views, &self.callbacks, webview)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn resolve_simple_dialog(
        &mut self,
        webview: WebViewHandle,
        dialog_id: &str,
        confirmed: bool,
        prompt_value: Option<&str>,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(self.servo.resolve_simple_dialog(
                    webview,
                    dialog_id,
                    confirmed,
                    prompt_value,
                ))
            };
        }
        #[cfg(feature = "system-webview")]
        {
            let generation = system_state_mut(&mut self.views, webview)?.core.generation;
            dialogs::resolve(
                &self.system_sink(webview, generation),
                dialog_id,
                confirmed,
                prompt_value,
                dialogs::Answerer::App,
            )?;
            collect_system_updates(&mut self.views, &self.callbacks, webview)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn resolve_context_menu(
        &mut self,
        webview: WebViewHandle,
        context_menu_id: &str,
        action: ContextMenuAction,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(self.servo.resolve_context_menu(
                    webview,
                    context_menu_id,
                    action,
                ))
            };
        }
        #[cfg(feature = "system-webview")]
        {
            Err(system_unsupported(webview, "Servo context-menu resolution"))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn dismiss_context_menu(
        &mut self,
        webview: WebViewHandle,
        context_menu_id: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(self.servo.dismiss_context_menu(webview, context_menu_id))
            };
        }
        #[cfg(feature = "system-webview")]
        {
            Err(system_unsupported(webview, "Servo context-menu dismissal"))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    #[cfg(all(
        feature = "system-webview",
        feature = "password-autosave",
        feature = "private-api"
    ))]
    fn set_password_save_delegate(
        &mut self,
        view: WebViewHandle,
        delegate: Option<Rc<dyn crate::PasswordSaveDelegate>>,
    ) -> Result<(), crate::PasswordSaveError> {
        use crate::PasswordSaveError as Error;
        if self
            .view_is_servo(view)
            .map_err(|_| Error::UnknownWebView)?
            || NSProcessInfo::processInfo()
                .operatingSystemVersion()
                .majorVersion
                < 27
        {
            return Err(Error::Unsupported);
        }
        let state = system_state_mut(&mut self.views, view).map_err(|_| Error::UnknownWebView)?;
        let sink = SystemCallbackSink {
            target: (view.raw(), state.core.generation),
            callbacks: self.callbacks.clone(),
        };
        let Some(delegate) = delegate else {
            sink.disable_password_save();
            return Ok(());
        };
        #[cfg(feature = "webkit-automation")]
        if automation::eligible(&sink) {
            return Err(Error::Unsupported);
        }
        let native = state
            .core
            .webview
            .as_ref()
            .filter(|_| state.core.viewport.is_some())
            .ok_or(Error::NotReady)?;
        password_save::enable(&sink, view, &native.webview(), delegate)
    }

    #[cfg(all(feature = "system-webview", feature = "password-autofill"))]
    fn request_password_autofill(
        &mut self,
        view: WebViewHandle,
    ) -> Result<crate::PasswordAutofillFuture, HostError> {
        use crate::PasswordAutofillError::{NotReady, Unsupported};
        if self.view_is_servo(view)?
            || NSProcessInfo::processInfo()
                .operatingSystemVersion()
                .majorVersion
                < 27
        {
            return Ok(password_autofill::unavailable(Unsupported));
        }
        let state = system_state_mut(&mut self.views, view)?;
        let sink = SystemCallbackSink {
            target: (view.raw(), state.core.generation),
            callbacks: self.callbacks.clone(),
        };
        #[cfg(feature = "webkit-automation")]
        if automation::eligible(&sink) {
            return Ok(password_autofill::unavailable(Unsupported));
        }
        let Some(native) = state
            .core
            .webview
            .as_ref()
            .filter(|_| state.core.viewport.is_some())
        else {
            return Ok(password_autofill::unavailable(NotReady));
        };
        Ok(password_autofill::request(view, &native.webview(), &sink))
    }

    #[cfg(all(feature = "system-webview", feature = "find"))]
    fn find(
        &mut self,
        view: WebViewHandle,
        action: crate::FindAction,
    ) -> Result<crate::FindRequest, HostError> {
        if self.view_is_servo(view)? {
            return Ok(Box::pin(std::future::ready(Err(
                crate::FindError::Unsupported,
            ))));
        }
        let state = system_state_mut(&mut self.views, view)?;
        let mut callbacks = self.callbacks.borrow_mut();
        let callback = callbacks
            .views
            .get_mut(&(view.raw(), state.core.generation))
            .ok_or_else(|| unknown_webview(view))?;
        let Some(native) = state
            .core
            .webview
            .as_ref()
            .filter(|_| callback.document_ready)
        else {
            return Ok(Box::pin(std::future::ready(Err(
                crate::FindError::NotReady,
            ))));
        };
        MainThreadMarker::new()
            .ok_or_else(|| HostError::new("WebKit Find must run on the AppKit main thread"))?;
        Ok(find::submit(callback, &native.webview(), action))
    }

    fn evaluate_javascript(
        &mut self,
        webview: WebViewHandle,
        evaluation_id: &str,
        script: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                with_navigation_state(self.servo.evaluate_javascript(
                    webview,
                    evaluation_id,
                    script,
                ))
            };
        }
        #[cfg(feature = "system-webview")]
        {
            let state = system_state_mut(&mut self.views, webview)?;
            let sink = SystemCallbackSink {
                target: (webview.raw(), state.core.generation),
                callbacks: self.callbacks.clone(),
            };
            if state.core.webview.is_some() && MainThreadMarker::new().is_none() {
                return Err(HostError::new(
                    "system webview must evaluate on the AppKit main thread",
                ));
            }
            state.core.evaluate(&sink, evaluation_id, script)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn dispatch_input_event(
        &mut self,
        webview: WebViewHandle,
        event: &HostInputEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(self.servo.dispatch_input_event(webview, event));
        }
        #[cfg(feature = "system-webview")]
        {
            Err(HostError::new(format!(
            "system webview {} receives native AppKit input; forwarded HostInputEvent is unsupported",
            webview.raw()
        )))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    #[cfg(feature = "servo")]
    fn dispatch_keyboard_event(
        &mut self,
        webview: WebViewHandle,
        event: KeyboardEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        if self.view_is_servo(webview)? {
            return with_navigation_state(self.servo.dispatch_keyboard_event(webview, event));
        }
        Err(HostError::new(format!(
            "system webview {} receives native AppKit input",
            webview.raw()
        )))
    }

    fn synthesize_webview_command_events(&self) -> bool {
        false
    }

    fn perform_updates(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        #[cfg(feature = "webkit-automation")]
        {
            self.sync_views();
            while self.automation.pump_one() {
                self.sync_views();
            }
        }
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return with_navigation_state(self.servo.perform_updates(webview));
        }
        #[cfg(feature = "system-webview")]
        {
            collect_system_updates(&mut self.views, &self.callbacks, webview)
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn observe_webview_events(
        &mut self,
        webview: WebViewHandle,
        events: &[HostEvent],
    ) -> Result<(), HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return self.servo.observe_webview_events(webview, events);
        }
        #[cfg(feature = "system-webview")]
        {
            Ok(())
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }

    fn observe_managed_child_webview_events(
        &mut self,
        webview: WebViewHandle,
        child_webview_id: &str,
        events: &[HostEvent],
    ) -> Result<(), HostError> {
        let _is_servo = self.view_is_servo(webview)?;
        #[cfg(feature = "servo")]
        if _is_servo {
            return {
                self.servo
                    .observe_managed_child_webview_events(webview, child_webview_id, events)
            };
        }
        #[cfg(feature = "system-webview")]
        {
            Err(system_unsupported(webview, "managed child events"))
        }
        #[cfg(not(feature = "system-webview"))]
        {
            Err(system_not_compiled())
        }
    }
}

#[cfg(feature = "servo")]
fn with_navigation_state(
    events: Result<Vec<HostEvent>, HostError>,
) -> Result<Vec<HostEvent>, HostError> {
    let events = events?;
    let mut result = Vec::with_capacity(events.len());
    for event in events {
        let navigation_state = match &event {
            HostEvent::HistoryChanged {
                can_go_back,
                can_go_forward,
                ..
            } => Some((*can_go_back, *can_go_forward)),
            _ => None,
        };
        result.push(event);
        if let Some((can_go_back, can_go_forward)) = navigation_state {
            result.push(HostEvent::NavigationStateChanged {
                can_go_back,
                can_go_forward,
            });
        }
    }
    Ok(result)
}

#[cfg(feature = "system-webview")]
fn attach_system_view<S>(
    host: &mut MacOsViewHost<S>,
    webview: WebViewHandle,
    surface: &HostSurface,
    viewport: SurfaceViewport,
) -> Result<Vec<HostEvent>, HostError>
where
    S: AppKitViewDelegate + for<'a> SurfaceDelegate<Frame<'a> = SurfaceFrame<'a>>,
{
    let (generation, has_native_view, inactive_scheduling_policy, data_store) = {
        let state = system_state_mut(&mut host.views, webview)?;
        if state.core.viewport.is_some() {
            return Err(HostError::new(format!(
                "system webview {} already has an attached surface",
                webview.raw()
            )));
        }
        (
            state.core.generation,
            state.core.webview.is_some(),
            state.inactive_scheduling_policy,
            state.data_store,
        )
    };
    let sink = host.system_sink(webview, generation);
    let target = DelegateView {
        source: webview,
        sink: sink.clone(),
        registrar: host.registrar.clone(),
        next_request: Rc::default(),
    };
    let children = SystemNewWebView {
        data_store,
        pending: Rc::downgrade(&host.pending_children),
        destination: host.new_webview_destination_handler.clone(),
        handler: system_state_mut(&mut host.views, webview)?.handler.clone(),
    };

    #[cfg(feature = "servo")]
    let services = host.servo.services_mut();
    #[cfg(not(feature = "servo"))]
    let services = &mut host.services;
    let parent_surface = services
        .appkit_parent(surface, viewport)
        .map_err(|error| HostError::new(error.to_string()))?;
    let parent = BorrowedAppKitParent(parent_surface.window_handle());

    if has_native_view {
        let mut events = Vec::new();
        let state = system_state_mut(&mut host.views, webview)?;
        let native = state
            .core
            .webview
            .as_ref()
            .expect("system webview presence was checked");
        let container = state
            .container
            .as_ref()
            .expect("system webview presence was checked");
        container.attach(&parent)?;
        if let Err(error) = native.set_bounds(viewport) {
            container.detach();
            return Err(error);
        }
        native.set_visible(true);
        match state.core.replay_queued(&sink) {
            Ok(command_events) => events.extend(command_events),
            Err(error) => {
                if let Some(native) = &state.core.webview {
                    native.set_visible(false);
                }
                container.detach();
                return Err(error);
            }
        }
        state.core.viewport = Some(viewport);
        #[cfg(feature = "webkit-automation")]
        {
            host.callbacks
                .borrow_mut()
                .views
                .get_mut(&sink.target)
                .unwrap()
                .automation
                .attached = true;
        }
        events.extend(collect_system_updates(
            &mut host.views,
            &host.callbacks,
            webview,
        )?);
        return Ok(events);
    }

    let container = AppKitContainer::new(&parent)?;
    let built = build_system_webview(
        &container,
        viewport,
        data_store,
        sink.clone(),
        &mut host.system_context,
        inactive_scheduling_policy,
        &host.system_user_agent,
    );

    let native = match built {
        Ok(native) => native,
        Err(error) => {
            sink.clear();
            host.reset_system_generation(webview);
            return Err(error);
        }
    };

    let hook = sink.clone();
    native.set_history_hook(move || hook.navigation_requested());
    let ui = ui_delegate::Registration::attach(native.webview(), target, children);
    #[cfg(feature = "webkit-automation")]
    host.automation.attached(&sink, webview, &native.webview());
    let navigation = navigation::Registration::attach(native.webview(), sink.clone());
    let state = system_state_mut(&mut host.views, webview)?;
    state.ui_registration = Some(ui);
    state.core.navigation = Some(navigation);
    #[cfg(all(feature = "favicon", feature = "private-api"))]
    {
        state.icon_registration = favicon::IconRegistration::attach(native.webview(), sink.clone());
    }
    state.core.observation = Some(observation::Registration::attach(
        native.webview(),
        sink.clone(),
    ));
    state.core.webview = Some(native);
    state.container = Some(container);
    let mut events = match state.core.start_queued(&sink) {
        Ok(events) => events,
        Err(error) => {
            let ui = state.ui_registration.take();
            let navigation = state.core.navigation.take();
            #[cfg(all(feature = "favicon", feature = "private-api"))]
            let icon = state.icon_registration.take();
            let observation = state.core.observation.take();
            let native = state.core.webview.take();
            let container = state.container.take();
            sink.invalidate();
            drop((ui, navigation));
            #[cfg(all(feature = "favicon", feature = "private-api"))]
            drop(icon);
            drop((observation, native, container));
            host.reset_system_generation(webview);
            return Err(error);
        }
    };
    state.core.viewport = Some(viewport);
    events.extend(collect_system_updates(
        &mut host.views,
        &host.callbacks,
        webview,
    )?);
    Ok(events)
}

#[cfg(feature = "system-webview")]
fn build_system_webview(
    container: &AppKitContainer,
    viewport: SurfaceViewport,
    data_store: WebKitDataStore,
    sink: SystemCallbackSink,
    context: &mut Option<SystemWebViewContext>,
    inactive_scheduling_policy: Option<WebKitInactiveSchedulingPolicy>,
    user_agent: &super::UserAgent,
) -> Result<appkit::SystemView, HostError> {
    #[cfg(feature = "webkit-automation")]
    let eligible = automation::eligible(&sink);
    #[cfg(not(feature = "webkit-automation"))]
    let _ = sink;
    let configuration = apple::new_configuration(
        context,
        data_store,
        inactive_scheduling_policy.map(|policy| match policy {
            WebKitInactiveSchedulingPolicy::None => WKInactiveSchedulingPolicy::None,
            WebKitInactiveSchedulingPolicy::Throttle => WKInactiveSchedulingPolicy::Throttle,
            WebKitInactiveSchedulingPolicy::Suspend => WKInactiveSchedulingPolicy::Suspend,
        }),
    )?;
    let custom = apple::configure_user_agent(&configuration, user_agent)?;
    #[cfg(feature = "webkit-automation")]
    if eligible {
        automation::native::configure(&configuration, true);
    }
    let native = appkit::SystemView::new(&container.0, viewport, &configuration)?;
    #[cfg(all(debug_assertions, not(feature = "private-api")))]
    {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            eprintln!("ExplorerKit: built without the `private-api` feature; system web views report no favicons and no popup hint");
        });
    }
    if let Some(custom) = custom {
        // SAFETY: The new view is on the main thread, before its queued load.
        unsafe { native.webview().setCustomUserAgent(Some(&custom)) };
    }
    if configuration::named_stores_available()
        && configuration::selected_store(&native.webview(), data_store.native_identifier())
            .is_none()
    {
        return Err(HostError::new(
            "WebKit did not bind the requested website store",
        ));
    }
    apple::remember_context(context, &native.webview());
    Ok(native)
}

#[cfg(feature = "system-webview")]
fn dispatch_system_command(
    views: &mut HashMap<WebViewHandle, MacOsView>,
    callbacks: &Rc<RefCell<SystemCallbacks>>,
    webview: WebViewHandle,
    command: &WebViewCommand,
) -> Result<Vec<HostEvent>, HostError> {
    let state = system_state_mut(views, webview)?;
    let sink = SystemCallbackSink {
        target: (webview.raw(), state.core.generation),
        callbacks: callbacks.clone(),
    };
    #[cfg(feature = "find")]
    if super::find::navigates(command) {
        sink.dismiss_find();
    }
    state.core.dispatch(&sink, command)
}

#[cfg(feature = "system-webview")]
fn collect_system_updates(
    views: &mut HashMap<WebViewHandle, MacOsView>,
    callbacks: &Rc<RefCell<SystemCallbacks>>,
    webview: WebViewHandle,
) -> Result<Vec<HostEvent>, HostError> {
    let state = system_state_mut(views, webview)?;
    let sink = SystemCallbackSink {
        target: (webview.raw(), state.core.generation),
        callbacks: callbacks.clone(),
    };
    #[cfg(all(feature = "password-autosave", feature = "private-api"))]
    sink.deliver_review();
    Ok(state.core.collect_updates(&sink))
}

#[cfg(feature = "system-webview")]
fn update_system_viewport(
    views: &mut HashMap<WebViewHandle, MacOsView>,
    webview: WebViewHandle,
    viewport: SurfaceViewport,
) -> Result<Vec<HostEvent>, HostError> {
    let state = system_state_mut(views, webview)?;
    let native = state.core.webview.as_ref().ok_or_else(|| {
        HostError::new(format!(
            "system webview {} has no attached WKWebView",
            webview.raw()
        ))
    })?;
    native.set_bounds(viewport)?;
    state.core.viewport = Some(viewport);
    Ok(Vec::new())
}

#[cfg(feature = "system-webview")]
fn system_viewport(
    views: &HashMap<WebViewHandle, MacOsView>,
    webview: WebViewHandle,
) -> Result<SurfaceViewport, HostError> {
    match views.get(&webview) {
        Some(MacOsView::System(state)) => state.core.viewport.ok_or_else(|| {
            HostError::new(format!(
                "system webview {} does not have an attached surface",
                webview.raw()
            ))
        }),
        #[cfg(feature = "servo")]
        Some(MacOsView::Servo) => Err(HostError::new(format!(
            "webview {} is Servo-backed",
            webview.raw()
        ))),
        None => Err(unknown_webview(webview)),
    }
}

#[cfg(feature = "system-webview")]
fn system_state_mut(
    views: &mut HashMap<WebViewHandle, MacOsView>,
    webview: WebViewHandle,
) -> Result<&mut SystemWebViewState, HostError> {
    match views.get_mut(&webview) {
        Some(MacOsView::System(state)) => Ok(state),
        #[cfg(feature = "servo")]
        Some(MacOsView::Servo) => Err(HostError::new(format!(
            "webview {} is Servo-backed",
            webview.raw()
        ))),
        None => Err(unknown_webview(webview)),
    }
}

fn unknown_webview(webview: WebViewHandle) -> HostError {
    HostError::new(format!("webview {} is not registered", webview.raw()))
}

fn duplicate_webview(webview: WebViewHandle) -> HostError {
    HostError::new(format!("webview {} is already registered", webview.raw()))
}

#[cfg(feature = "system-webview")]
fn system_unsupported(webview: WebViewHandle, capability: &str) -> HostError {
    HostError::new(format!(
        "system webview {} does not support {capability}",
        webview.raw()
    ))
}

#[cfg(feature = "system-webview")]
struct BorrowedAppKitParent<'a>(WindowHandle<'a>);

#[cfg(feature = "system-webview")]
impl HasWindowHandle for BorrowedAppKitParent<'_> {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        Ok(self.0)
    }
}

#[cfg(feature = "system-webview")]
struct AppKitContainer(Retained<NSView>);

#[cfg(feature = "system-webview")]
impl AppKitContainer {
    fn new(parent: &impl HasWindowHandle) -> Result<Self, HostError> {
        let parent = appkit_parent_view(parent)?;
        let main_thread = MainThreadMarker::new().ok_or_else(|| {
            HostError::new("system webview must attach on the AppKit main thread")
        })?;
        let view = NSView::initWithFrame(NSView::alloc(main_thread), parent.bounds());
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        parent.addSubview(&view);
        Ok(Self(view))
    }

    fn attach(&self, parent: &impl HasWindowHandle) -> Result<(), HostError> {
        let parent = appkit_parent_view(parent)?;
        self.0.setFrame(parent.bounds());
        parent.addSubview(&self.0);
        Ok(())
    }

    fn detach(&self) {
        self.0.removeFromSuperview();
    }
}

#[cfg(feature = "system-webview")]
impl Drop for AppKitContainer {
    fn drop(&mut self) {
        self.detach();
    }
}

#[cfg(feature = "system-webview")]
fn appkit_parent_view(parent: &impl HasWindowHandle) -> Result<&NSView, HostError> {
    let handle = parent
        .window_handle()
        .map_err(|error| HostError::new(error.to_string()))?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return Err(HostError::new(
            "system webview requires an AppKit parent view",
        ));
    };
    // SAFETY: the app guarantees that the borrowed raw handle identifies a
    // live NSView for the duration of this call on AppKit's owning thread.
    Ok(unsafe { handle.ns_view.cast::<NSView>().as_ref() })
}

#[cfg(all(test, feature = "system-webview"))]
mod tests {
    use super::*;
    use crate::webview::apple::{
        javascript::{evaluation_event, NativeEvaluationError},
        HistorySnapshot,
    };
    use explorerkit_embedder::{JavaScriptEvaluationErrorKind, LoadStatusKind};

    #[cfg(feature = "private-api")]
    objc2::define_class!(
        #[unsafe(super(NSObject))]
        #[ivars = bool]
        struct PopupPreferenceFixture;

        unsafe impl NSObjectProtocol for PopupPreferenceFixture {}

        impl PopupPreferenceFixture {
            #[unsafe(method(_wantsPopup))]
            fn native_preference(&self) -> bool {
                *objc2::DefinedClass::ivars(self)
            }
        }
    );

    #[test]
    fn rejected_url_requests_no_navigation() {
        let callbacks = Rc::new(RefCell::new(SystemCallbacks::new(std::sync::Arc::new(
            || {},
        ))));
        let sink = SystemCallbackSink::register_raw(callbacks.clone(), 1, 1);
        let requested = |callbacks: &Rc<RefCell<SystemCallbacks>>| {
            callbacks.borrow().views[&(1, 1)].document_navigation_pending
        };
        assert!(apple::expect_load(&sink, "http://a b").is_err());
        assert!(!requested(&callbacks));
        let (_, expected) = apple::expect_load(&sink, "http://a/").unwrap();
        assert_eq!(
            expected,
            navigation::AppNavigation::Load("http://a/".to_owned())
        );
        assert!(requested(&callbacks));
    }

    #[cfg(feature = "private-api")]
    #[test]
    fn native_popup_preference_preserves_bool_and_missing_selector() {
        use objc2::AnyThread;
        assert_eq!(wants_popup(&NSObject::new()), None);
        for value in [false, true] {
            let allocated = PopupPreferenceFixture::alloc().set_ivars(value);
            // SAFETY: Initialize the fixture's NSObject superclass normally.
            let receiver: Retained<PopupPreferenceFixture> =
                unsafe { msg_send![super(allocated), init] };
            assert_eq!(wants_popup(&receiver), Some(value));
        }
    }

    use crate::input::HostInputEvent;
    use crate::runtime::{ExplorerKitError, Runtime};
    use crate::surface::SurfaceTarget;

    struct NoopDelegate;

    impl SurfaceDelegate for NoopDelegate {
        type Frame<'a> = SurfaceFrame<'a>;

        fn render_target(
            &mut self,
            _surface: &HostSurface,
            _viewport: SurfaceViewport,
        ) -> Result<SurfaceTarget<'_>, SurfaceError> {
            Err(SurfaceError::new("not used by this test"))
        }

        fn present_frame(
            &mut self,
            _surface: &HostSurface,
            frame: &mut Self::Frame<'_>,
        ) -> Result<(), SurfaceError> {
            frame.present();
            Ok(())
        }
    }

    impl AppKitViewDelegate for NoopDelegate {
        fn appkit_parent(
            &mut self,
            _surface: &HostSurface,
            _viewport: SurfaceViewport,
        ) -> Result<NativeSurface<'_>, SurfaceError> {
            Err(SurfaceError::new("not used by this test"))
        }
    }

    fn runtime() -> Runtime<MacOsViewHost<NoopDelegate>> {
        Runtime::new(MacOsViewHost::new(
            NoopDelegate,
            MacOsViewHostOptions::new(
                SurfaceHostOptions::default(),
                WebKitDataStoreIdentifier([0x34; 16]),
            ),
        ))
    }

    #[test]
    fn native_state_wakes_after_publication_even_without_a_queued_event() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        thread_local! {
            static CALLBACKS: RefCell<Weak<RefCell<SystemCallbacks>>> = const { RefCell::new(Weak::new()) };
        }
        let wakes = Arc::new(AtomicUsize::new(0));
        let observed = wakes.clone();
        let callbacks = Rc::new(RefCell::new(SystemCallbacks::new(Arc::new(move || {
            CALLBACKS.with(|slot| {
                let callbacks = slot.borrow().upgrade().unwrap();
                let callbacks = callbacks
                    .try_borrow_mut()
                    .expect("wake outside state borrow");
                let state = callbacks.views.get(&(1, 1)).unwrap();
                assert_eq!(state.observed_navigation_state, Some((false, false)));
                assert!(state.events.is_empty());
            });
            observed.fetch_add(1, Ordering::Relaxed);
        }))));
        CALLBACKS.with(|slot| *slot.borrow_mut() = Rc::downgrade(&callbacks));
        let sink = SystemCallbackSink::register_raw(callbacks, 1, 1);
        sink.native_state_observed(None, (false, false));
        sink.native_state_observed(None, (false, false)); // e.g. loading changed twice
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        sink.invalidate();
        sink.native_state_observed(Some("stale".into()), (true, true));
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn native_state_drains_coalesce_after_results_without_a_native_view() {
        let (mut runtime, host) = staging_runtime();
        let session = runtime.create_session();
        let view = runtime.create_webview(session).unwrap();
        let sink = host.borrow().system_sink(view, 1);
        sink.push(HostEvent::PageTitleChanged {
            title: Some("queued".into()),
        });
        sink.native_state_observed(Some("https://example.test/a".into()), (false, false));
        sink.native_state_observed(Some("https://example.test/b".into()), (true, false));
        let mut host = host.borrow_mut();
        let callbacks = host.callbacks.clone();
        assert_eq!(
            collect_system_updates(&mut host.views, &callbacks, view).unwrap(),
            vec![
                HostEvent::PageTitleChanged {
                    title: Some("queued".into())
                },
                HostEvent::UrlChanged {
                    url: "https://example.test/b".into()
                },
                HostEvent::NavigationStateChanged {
                    can_go_back: true,
                    can_go_forward: false
                },
            ]
        );
        sink.native_state_observed(None, (true, false));
        assert!(collect_system_updates(&mut host.views, &callbacks, view)
            .unwrap()
            .is_empty());
        sink.invalidate();
        let replacement = SystemCallbackSink::register(callbacks.clone(), view, 2);
        system_state_mut(&mut host.views, view)
            .unwrap()
            .core
            .generation = 2;
        sink.native_state_observed(Some("stale".into()), (false, true));
        assert!(replacement.drain().is_empty());
        assert!(collect_system_updates(&mut host.views, &callbacks, view)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn native_result_writers_publish_before_waking_and_reject_stale_callbacks() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        thread_local! {
            static CALLBACKS: RefCell<Weak<RefCell<SystemCallbacks>>> = const { RefCell::new(Weak::new()) };
        }
        let wakes = Arc::new(AtomicUsize::new(0));
        let observed = wakes.clone();
        let callbacks = Rc::new(RefCell::new(SystemCallbacks::new(Arc::new(move || {
            CALLBACKS.with(|slot| {
                let callbacks = slot.borrow().upgrade().unwrap();
                let state = callbacks
                    .try_borrow_mut()
                    .expect("wake runs outside callback borrows");
                assert!(
                    state.views.values().any(|view| !view.events.is_empty()),
                    "publish before wake"
                );
            });
            observed.fetch_add(1, Ordering::Relaxed);
        }))));
        CALLBACKS.with(|slot| *slot.borrow_mut() = Rc::downgrade(&callbacks));
        let sink = SystemCallbackSink::register_raw(callbacks.clone(), 1, 1);
        let wakes = &*wakes;
        let published = || {
            let before = wakes.load(Ordering::Relaxed);
            move || assert!(wakes.load(Ordering::Relaxed) > before)
        };

        let check = published();
        assert_eq!(sink.begin_evaluation("unready").unwrap(), None);
        check();
        sink.drain();
        let check = published();
        sink.push(HostEvent::PageTitleChanged {
            title: Some("title".into()),
        });
        check();
        sink.drain();
        let check = published();
        sink.document_committed();
        check();
        sink.drain();
        let token = sink.begin_evaluation("ok").unwrap().unwrap();
        let check = published();
        sink.complete_evaluation("ok", token, Ok("null".into()));
        check();
        sink.drain();
        for error in [
            NativeEvaluationError::ProcessTerminated,
            NativeEvaluationError::ViewInvalidated,
            NativeEvaluationError::Result(JavaScriptEvaluationErrorKind::EvaluationFailure),
        ] {
            sink.document_committed();
            sink.drain();
            let token = sink.begin_evaluation("error").unwrap().unwrap();
            let check = published();
            sink.complete_evaluation("error", token, Err(error));
            check();
            assert!(!sink.drain().is_empty());
        }
        sink.document_committed();
        sink.drain();
        sink.begin_evaluation("navigation").unwrap();
        let check = published();
        sink.document_committed();
        check();
        assert_eq!(
            sink.drain().len(),
            2,
            "commit and retired read share a notification"
        );
        sink.begin_evaluation("crash").unwrap();
        let check = published();
        sink.process_terminated();
        check();
        assert_eq!(
            sink.drain().len(),
            2,
            "crash and retired read share a notification"
        );
        sink.document_committed();
        sink.drain();
        #[cfg(all(feature = "favicon", feature = "private-api"))]
        let icon = {
            let icon = sink.begin_favicon().unwrap();
            let check = published();
            sink.complete_favicon(icon, favicon(1));
            check();
            sink.drain();
            icon
        };

        let old_read = sink.begin_evaluation("stale").unwrap().unwrap();
        sink.document_committed();
        sink.drain();
        let before = wakes.load(Ordering::Relaxed);
        sink.complete_evaluation("stale", old_read, Ok("null".into()));
        #[cfg(all(feature = "favicon", feature = "private-api"))]
        sink.complete_favicon(icon, favicon(2));
        assert_eq!(wakes.load(Ordering::Relaxed), before);
        sink.invalidate();
        let replacement = SystemCallbackSink::register_raw(callbacks, 1, 2);
        sink.push(HostEvent::Closed);
        sink.document_committed();
        sink.process_terminated();
        sink.complete_evaluation(
            "stale",
            old_read,
            Err(NativeEvaluationError::ProcessTerminated),
        );
        #[cfg(all(feature = "favicon", feature = "private-api"))]
        sink.complete_favicon(icon, favicon(3));
        assert_eq!(wakes.load(Ordering::Relaxed), before);
        assert!(replacement.drain().is_empty());
        let check = published();
        replacement.push(HostEvent::PageTitleChanged {
            title: Some("replacement".into()),
        });
        check();
        CALLBACKS.with(|slot| *slot.borrow_mut() = Weak::new());
    }

    #[test]
    fn native_wake_hints_coalesce_and_keep_independent_hosts_separate() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));
        let make_host = |pending: Arc<AtomicBool>, store| {
            MacOsViewHost::new(
                NoopDelegate,
                MacOsViewHostOptions::new(
                    SurfaceHostOptions::new(
                        Arc::new(move || {
                            pending.store(true, Ordering::Release);
                        }),
                        Rc::new(crate::surface::MemoryClipboard::default()),
                    ),
                    WebKitDataStoreIdentifier([store; 16]),
                ),
            )
        };
        let first_host = Rc::new(RefCell::new(make_host(first.clone(), 1)));
        let mut first_runtime = Runtime::new(StagedHost(first_host.clone()));
        let first_session = first_runtime.create_session();
        let first_view = first_runtime.create_webview(first_session).unwrap();
        let second_host = Rc::new(RefCell::new(make_host(second.clone(), 2)));
        let mut second_runtime = Runtime::new(StagedHost(second_host.clone()));
        let second_session = second_runtime.create_session();
        let second_view = second_runtime.create_webview(second_session).unwrap();
        let first_sink = first_host.borrow().system_sink(first_view, 1);
        let second_sink = second_host.borrow().system_sink(second_view, 1);
        first_sink.push(HostEvent::PageTitleChanged {
            title: Some("first".into()),
        });
        first_sink.document_committed();
        assert!(first.swap(false, Ordering::AcqRel));
        assert!(!second.load(Ordering::Acquire));
        first_runtime.perform_all_updates().unwrap();
        assert_eq!(first_runtime.drain_events().len(), 2);
        second_sink.push(HostEvent::PageTitleChanged {
            title: Some("second".into()),
        });
        assert!(second.swap(false, Ordering::AcqRel));
        assert!(!first.load(Ordering::Acquire));
        second_runtime.perform_all_updates().unwrap();
        assert_eq!(second_runtime.drain_events().len(), 1);
        first_runtime.destroy_webview(first_view).unwrap();
        first_sink.push(HostEvent::Closed);
        assert!(!first.load(Ordering::Acquire));
        second_sink.push(HostEvent::PageTitleChanged {
            title: Some("survivor".into()),
        });
        assert!(second.swap(false, Ordering::AcqRel));
        second_runtime.perform_all_updates().unwrap();
        assert_eq!(second_runtime.drain_events().len(), 1);
    }

    struct StagedHost(Rc<RefCell<MacOsViewHost<NoopDelegate>>>);

    impl Host for StagedHost {
        fn set_webview_registrar(&mut self, registrar: WebViewRegistrar) {
            self.0.borrow_mut().set_webview_registrar(registrar);
        }
        fn create_webview(
            &mut self,
            session: SessionHandle,
            webview: WebViewHandle,
        ) -> Result<(), HostError> {
            self.0.borrow_mut().create_webview_with_options(
                session,
                webview,
                MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
            )
        }
        fn destroy_webview(&mut self, webview: WebViewHandle) -> Result<(), HostError> {
            self.0.borrow_mut().destroy_webview(webview)
        }
        fn dispatch_webview_command(
            &mut self,
            webview: WebViewHandle,
            command: &WebViewCommand,
        ) -> Result<Vec<HostEvent>, HostError> {
            self.0
                .borrow_mut()
                .dispatch_webview_command(webview, command)
        }
        fn system_webview_is_loading(&mut self, view: WebViewHandle) -> Result<bool, HostError> {
            self.0.borrow_mut().system_webview_is_loading(view)
        }
        fn observe_webview_events(
            &mut self,
            webview: WebViewHandle,
            events: &[HostEvent],
        ) -> Result<(), HostError> {
            self.0.borrow_mut().observe_webview_events(webview, events)
        }
        fn perform_updates(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
            self.0.borrow_mut().perform_updates(webview)
        }
        fn perform_all_updates(
            &mut self,
            views: &[WebViewHandle],
        ) -> Result<Vec<(WebViewHandle, Result<Vec<HostEvent>, HostError>)>, HostError> {
            self.0.borrow_mut().perform_all_updates(views)
        }
        fn set_new_webview_handler(
            &mut self,
            webview: WebViewHandle,
            handler: Option<Rc<NewWebViewHandler>>,
        ) -> Result<(), HostError> {
            self.0
                .borrow_mut()
                .set_new_webview_handler(webview, handler)
        }
        fn shutdown(&mut self) -> Result<(), HostError> {
            self.0.borrow_mut().shutdown()
        }
    }

    fn staging_runtime() -> (
        Runtime<StagedHost>,
        Rc<RefCell<MacOsViewHost<NoopDelegate>>>,
    ) {
        let host = Rc::new(RefCell::new(MacOsViewHost::new(
            NoopDelegate,
            MacOsViewHostOptions::new(
                SurfaceHostOptions::default(),
                WebKitDataStoreIdentifier([0x34; 16]),
            ),
        )));
        (Runtime::new(StagedHost(host.clone())), host)
    }

    fn staged_child(host: &MacOsViewHost<NoopDelegate>, source: WebViewHandle) -> WebViewHandle {
        let registration = host
            .registrar
            .as_ref()
            .unwrap()
            .reserve_child(source, "staged".into())
            .unwrap();
        let child = registration.webview();
        SystemCallbackSink::register(host.callbacks.clone(), child, 1);
        host.pending_children.borrow_mut().insert(
            child,
            Box::new(SystemWebViewState::new(1, host.webkit_data_store)),
        );
        registration.commit_with_surface(
            PopupCreated {
                request_id: "staged".into(),
                parent_webview_id: source.raw().to_string(),
                child_webview_id: child.raw().to_string(),
                parent_url: None,
                target_url: None,
                window_features: None,
                wants_popup: None,
            },
            HostSurface::new(format!("slot-{}", child.raw())),
            SurfaceViewport::new(SurfaceSize::new(120, 90), 1.0),
        );
        child
    }

    #[test]
    fn loading_queries_validate_one_system_lifetime_per_call_without_a_pump() {
        for count in [4, 24, 62] {
            for staged in [false, true] {
                let (mut runtime, host) = staging_runtime();
                let session = runtime.create_session();
                let source = runtime.create_webview(session).unwrap();
                let views: Vec<_> = (0..count)
                    .map(|_| {
                        if staged {
                            staged_child(&host.borrow(), source)
                        } else {
                            runtime.create_webview(session).unwrap()
                        }
                    })
                    .collect();
                host.borrow().callbacks.borrow().liveness_checks.set(0);
                for (index, &view) in views.iter().enumerate() {
                    assert!(runtime
                        .system_webview_is_loading(view)
                        .unwrap_err()
                        .to_string()
                        .contains("no native view"));
                    assert_eq!(
                        host.borrow().pending_children.borrow().len(),
                        if staged { count - index - 1 } else { 0 },
                        "a query adopts only its own original child"
                    );
                }
                assert_eq!(
                    host.borrow().callbacks.borrow().liveness_checks.get(),
                    count,
                    "query bookkeeping must not walk sibling views"
                );
            }
        }
    }

    #[test]
    fn loading_query_adopts_nested_children_and_rejects_retired_targets() {
        let (mut runtime, host) = staging_runtime();
        let session = runtime.create_session();
        let source = runtime.create_webview(session).unwrap();
        let child = staged_child(&host.borrow(), source);
        let nested = staged_child(&host.borrow(), child);
        assert!(runtime
            .system_webview_is_loading(nested)
            .unwrap_err()
            .to_string()
            .contains("no native view"));
        assert!(host.borrow().views.contains_key(&nested));
        assert!(host.borrow().pending_children.borrow().contains_key(&child));

        runtime.destroy_webview(source).unwrap();
        assert!(runtime
            .system_webview_is_loading(nested)
            .unwrap_err()
            .to_string()
            .contains("no native view"));
        host.borrow().system_sink(nested, 1).invalidate();
        assert!(host
            .borrow_mut()
            .system_webview_is_loading(nested)
            .unwrap_err()
            .to_string()
            .contains("not registered"));
        assert!(!host.borrow().views.contains_key(&nested));
        assert!(host.borrow().views.contains_key(&child));

        host.borrow()
            .registrar
            .as_ref()
            .unwrap()
            .retire_webview(nested);
        assert_eq!(
            runtime.system_webview_is_loading(nested),
            Err(ExplorerKitError::UnknownWebView(nested))
        );
        runtime.destroy_webview(child).unwrap();
        assert_eq!(
            runtime.system_webview_is_loading(child),
            Err(ExplorerKitError::UnknownWebView(child))
        );
    }

    #[test]
    #[cfg(feature = "servo")]
    fn loading_query_preserves_servo_and_unknown_handle_errors() {
        let mut runtime = runtime();
        let session = runtime.create_session();
        let view = runtime.create_webview(session).unwrap();
        assert!(runtime
            .system_webview_is_loading(view)
            .unwrap_err()
            .to_string()
            .contains("unsupported by Servo"));
        runtime.destroy_webview(view).unwrap();
        assert_eq!(
            runtime.system_webview_is_loading(view),
            Err(ExplorerKitError::UnknownWebView(view))
        );
    }

    #[test]
    fn staged_children_and_nested_sources_are_commandable_before_the_next_pump() {
        let (mut runtime, host) = staging_runtime();
        let session = runtime.create_session();
        let source = runtime.create_webview(session).unwrap();
        let child = staged_child(&host.borrow(), source);
        let nested = staged_child(&host.borrow(), child);
        assert!(!host.borrow().views.contains_key(&child));
        let events = runtime.drain_events();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.created_webview.is_some())
                .count(),
            2
        );
        runtime.reload(nested).unwrap();
        assert!(host.borrow().pending_children.borrow().is_empty());
        assert!(
            matches!(host.borrow().views.get(&nested), Some(MacOsView::System(state)) if state.core.pending_commands.back() == Some(&WebViewCommand::Reload))
        );
        runtime.destroy_webview(source).unwrap();
        runtime.reload(child).unwrap();
        runtime.destroy_webview(child).unwrap();
        runtime.reload(nested).unwrap();
    }

    #[cfg(all(feature = "favicon", feature = "private-api"))]
    #[test]
    fn staged_child_favicon_callbacks_survive_source_close_and_retire_with_the_child() {
        let (mut runtime, host) = staging_runtime();
        let session = runtime.create_session();
        let source = runtime.create_webview(session).unwrap();
        let child = staged_child(&host.borrow(), source);
        let sink = host.borrow().system_sink(child, 1);
        sink.document_committed();
        let token = sink.begin_favicon().unwrap();
        sink.complete_favicon(token, favicon(1));
        assert!(!host.borrow().views.contains_key(&child));

        runtime.destroy_webview(source).unwrap();
        runtime.perform_updates(child).unwrap();
        let events = runtime.drain_events();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.event, HostEvent::FaviconChanged { .. }))
                .map(|event| (event.webview, event.event.clone()))
                .collect::<Vec<_>>(),
            vec![(
                child,
                HostEvent::FaviconChanged {
                    favicon: Some(favicon(1))
                }
            )]
        );

        let stale = sink.begin_favicon().unwrap();
        sink.document_committed();
        sink.complete_favicon(stale, favicon(2));
        runtime.perform_updates(child).unwrap();
        assert!(!runtime
            .drain_events()
            .iter()
            .any(|event| matches!(event.event, HostEvent::FaviconChanged { .. })));
        let pending = sink.begin_favicon().unwrap();
        runtime.destroy_webview(child).unwrap();
        runtime.drain_events();
        sink.complete_favicon(pending, favicon(3));
        assert!(runtime.drain_events().is_empty());
    }

    #[test]
    fn native_close_retires_staged_and_adopted_children_once_before_cleanup() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        for adopted in [false, true] {
            let (mut runtime, host) = staging_runtime();
            let session = runtime.create_session();
            let source = runtime.create_webview(session).unwrap();
            let child = staged_child(&host.borrow(), source);
            if adopted {
                runtime.reload(child).unwrap();
            }
            let pending = Arc::new(AtomicBool::new(false));
            let scheduled = pending.clone();
            host.borrow().callbacks.borrow_mut().wake = Arc::new(move || {
                scheduled.store(true, Ordering::Release);
            });
            let callbacks = {
                let host = host.borrow();
                DelegateView {
                    source: child,
                    sink: host.system_sink(child, 1),
                    registrar: host.registrar.clone(),
                    next_request: Rc::default(),
                }
            };
            callbacks.sink.push(HostEvent::PageTitleChanged {
                title: Some("before-close".into()),
            });
            assert!(pending.swap(false, Ordering::AcqRel));
            callbacks.closed();
            assert!(
                pending.swap(false, Ordering::AcqRel),
                "native close schedules its journal drain"
            );
            callbacks.closed();
            callbacks.sink.push(HostEvent::PageTitleChanged {
                title: Some("stale".into()),
            });
            assert!(
                !pending.load(Ordering::Acquire),
                "retired callbacks do not schedule new results"
            );
            assert_eq!(
                runtime.reload(child),
                Err(ExplorerKitError::UnknownWebView(child))
            );
            let events = runtime.drain_events();
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.webview == child && event.event == HostEvent::Closed)
                    .count(),
                1
            );
            let child_events: Vec<_> = events
                .iter()
                .filter(|event| event.webview == child)
                .map(|event| &event.event)
                .collect();
            assert_eq!(
                child_events[child_events.len() - 2],
                &HostEvent::PageTitleChanged {
                    title: Some("before-close".into())
                }
            );
            assert_eq!(child_events.last(), Some(&&HostEvent::Closed));
            runtime.perform_all_updates().unwrap();
            assert!(!host.borrow().views.contains_key(&child));
            assert!(host.borrow().pending_children.borrow().is_empty());
            runtime.reload(source).unwrap();
            let host_ref = host.borrow();
            let generation = match host_ref.views.get(&source).unwrap() {
                MacOsView::System(state) => state.core.generation,
                #[cfg(feature = "servo")]
                _ => unreachable!(),
            };
            let source_callbacks = DelegateView {
                source,
                sink: host_ref.system_sink(source, generation),
                ..callbacks
            };
            drop(host_ref);
            source_callbacks.closed();
            runtime.perform_all_updates().unwrap();
            assert!(
                host.borrow().views.is_empty(),
                "an empty live batch must release the last native owner"
            );
        }
    }

    struct ParentLeaseProbe {
        pending: Weak<SystemChildViews>,
        dropped: Rc<Cell<usize>>,
    }

    impl HasWindowHandle for ParentLeaseProbe {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            Err(HandleError::Unavailable)
        }
    }

    impl Drop for ParentLeaseProbe {
        fn drop(&mut self) {
            if let Some(pending) = self.pending.upgrade() {
                assert!(
                    pending.try_borrow_mut().is_ok(),
                    "lease dropped under staging guard"
                );
            }
            self.dropped.set(self.dropped.get() + 1);
        }
    }

    #[cfg(feature = "webkit-automation")]
    #[test]
    fn automation_retirement_barrier_waits_for_owners_and_callback_exit() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        struct Lease {
            owner: Weak<automation::State>,
            pending: Weak<SystemChildViews>,
            events: Rc<RefCell<Vec<&'static str>>>,
        }
        impl HasWindowHandle for Lease {
            fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
                Err(HandleError::Unavailable)
            }
        }
        impl Drop for Lease {
            fn drop(&mut self) {
                assert!(
                    self.owner.upgrade().unwrap().retirement_pending.get(),
                    "barrier must outlive owner release"
                );
                assert!(
                    self.pending.upgrade().unwrap().try_borrow_mut().is_ok(),
                    "no staging guard crosses owner destruction"
                );
                self.events.borrow_mut().push("drop");
            }
        }
        for staged in [false, true] {
            for active in [false, true] {
                for disconnect in [false, true] {
                    let (mut runtime, host) = staging_runtime();
                    let session = runtime.create_session();
                    let source = runtime.create_webview(session).unwrap();
                    let candidate = if staged {
                        staged_child(&host.borrow(), source)
                    } else {
                        runtime.create_webview(session).unwrap()
                    };
                    let events = Rc::new(RefCell::new(Vec::new()));
                    let wake_count = Arc::new(AtomicUsize::new(0));
                    let signal = wake_count.clone();
                    let (owner, token) = {
                        let mut host = host.borrow_mut();
                        host.callbacks.borrow_mut().wake = Arc::new(move || {
                            signal.fetch_add(1, Ordering::Relaxed);
                        });
                        let owner = host.automation.clone();
                        let token =
                            automation::tests::seed_retirement_probe(&owner, events.clone());
                        let lease = Rc::new(Lease {
                            owner: Rc::downgrade(&owner),
                            pending: Rc::downgrade(&host.pending_children),
                            events: events.clone(),
                        });
                        let generation = if staged {
                            let mut pending = host.pending_children.borrow_mut();
                            let state = pending.get_mut(&candidate).unwrap();
                            state.destination_parent = Some(lease);
                            state.test_callback_depth.set(usize::from(active));
                            state.core.generation
                        } else {
                            let state = system_state_mut(&mut host.views, candidate).unwrap();
                            state.destination_parent = Some(lease);
                            state.test_callback_depth.set(usize::from(active));
                            state.core.generation
                        };
                        host.system_sink(candidate, generation).invalidate();
                        host.registrar.as_ref().unwrap().retire_webview(candidate);
                        (owner, token)
                    };
                    assert!(
                        automation::tests::resolve_probe(&owner, token, Some(source))
                            .unwrap_err()
                            .to_string()
                            .contains("retirement")
                    );
                    assert!(
                        !owner.pump_one(),
                        "queued native work stays queued at the barrier"
                    );
                    assert!(events.borrow().is_empty());
                    if disconnect {
                        owner.disconnect(None);
                        assert!(owner.retirement_pending.get());
                        assert!(automation::tests::resolve_probe(&owner, token, None)
                            .unwrap_err()
                            .to_string()
                            .contains("stale"));
                    }
                    let before = wake_count.load(Ordering::Relaxed);
                    host.borrow_mut().sync_views();
                    if active {
                        assert!(events.borrow().is_empty());
                        assert!(owner.retirement_pending.get());
                        assert_eq!(wake_count.load(Ordering::Relaxed), before);
                        system_state_mut(&mut host.borrow_mut().views, candidate)
                            .unwrap()
                            .test_callback_depth
                            .set(0);
                        host.borrow_mut().sync_views();
                    }
                    assert_eq!(*events.borrow(), ["drop"]);
                    assert!(!owner.retirement_pending.get());
                    assert_eq!(wake_count.load(Ordering::Relaxed), before + 1);
                    host.borrow_mut().sync_views();
                    assert_eq!(
                        wake_count.load(Ordering::Relaxed),
                        before + 1,
                        "clearing the barrier wakes once, without a spin"
                    );
                    if disconnect {
                        assert!(automation::tests::resolve_probe(&owner, token, None)
                            .unwrap_err()
                            .to_string()
                            .contains("stale"));
                        assert!(!owner.pump_one());
                    } else {
                        automation::tests::resolve_probe(&owner, token, None).unwrap();
                        assert!(
                            owner.pump_one(),
                            "paused native command resumes after owner release"
                        );
                        assert!(!owner.pump_one());
                        assert_eq!(*events.borrow(), ["drop", "dispatch", "dispatch"]);
                    }
                    assert!(host.borrow().views.contains_key(&source));
                    assert!(!host.borrow().views.contains_key(&candidate));
                }
            }
        }
    }

    #[cfg(feature = "webkit-automation")]
    #[test]
    fn final_shutdown_disconnects_before_owner_retirement_including_sync_views() {
        struct Lease {
            check: Box<dyn Fn()>,
            count: Rc<Cell<usize>>,
        }
        impl HasWindowHandle for Lease {
            fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
                Err(HandleError::Unavailable)
            }
        }
        impl Drop for Lease {
            fn drop(&mut self) {
                (self.check)();
                self.count.set(self.count.get() + 1);
            }
        }
        for retired_count in 0..=2 {
            let (mut runtime, host) = staging_runtime();
            let session = runtime.create_session();
            let first = runtime.create_webview(session).unwrap();
            let second = runtime.create_webview(session).unwrap();
            let count = Rc::new(Cell::new(0));
            {
                let mut host = host.borrow_mut();
                let check = automation::tests::pending_shutdown_probe(&host.automation);
                system_state_mut(&mut host.views, first)
                    .unwrap()
                    .destination_parent = Some(Rc::new(Lease {
                    check: Box::new(check),
                    count: count.clone(),
                }));
                if retired_count > 0 {
                    let generation = system_state_mut(&mut host.views, first)
                        .unwrap()
                        .core
                        .generation;
                    host.system_sink(first, generation).invalidate();
                    host.registrar.as_ref().unwrap().retire_webview(first);
                    // first stays in the host until second's view_is_servo calls
                    // sync_views. Disconnect must already have happened then.
                    assert!(host.views.contains_key(&first));
                    assert!(host.views.contains_key(&second));
                    if retired_count == 2 {
                        let generation = system_state_mut(&mut host.views, second)
                            .unwrap()
                            .core
                            .generation;
                        host.system_sink(second, generation).invalidate();
                        host.registrar.as_ref().unwrap().retire_webview(second);
                    }
                }
            }
            runtime.shutdown().unwrap();
            assert_eq!(count.get(), 1);
        }
    }

    #[test]
    fn pending_owner_leases_release_after_early_retirement_and_host_shutdown() {
        for early_close in [false, true] {
            let (mut runtime, host) = staging_runtime();
            let session = runtime.create_session();
            let source = runtime.create_webview(session).unwrap();
            let child = staged_child(&host.borrow(), source);
            let dropped = Rc::new(Cell::new(0));
            {
                let host = host.borrow();
                host.pending_children
                    .borrow_mut()
                    .get_mut(&child)
                    .unwrap()
                    .destination_parent = Some(Rc::new(ParentLeaseProbe {
                    pending: Rc::downgrade(&host.pending_children),
                    dropped: dropped.clone(),
                }));
                if early_close {
                    host.system_sink(child, 1).invalidate();
                    host.registrar.as_ref().unwrap().retire_webview(child);
                }
            }
            if early_close {
                runtime.perform_updates(source).unwrap();
                assert!(!host.borrow().views.contains_key(&child));
                assert_eq!(
                    runtime.reload(child),
                    Err(ExplorerKitError::UnknownWebView(child))
                );
            } else {
                runtime.shutdown().unwrap();
            }
            assert_eq!(dropped.get(), 1);
        }
    }

    #[test]
    fn system_child_handler_requires_an_appkit_destination_provider() {
        let calls = Rc::new(Cell::new(0));
        let requested = calls.clone();
        let mut runtime = Runtime::new(MacOsViewHost::new(
            NoopDelegate,
            MacOsViewHostOptions::new(
                SurfaceHostOptions::default(),
                WebKitDataStoreIdentifier([0x34; 16]),
            )
            .with_new_webview_destination_handler(Rc::new(move |_| {
                requested.set(requested.get() + 1);
                Err(SurfaceError::new("no slot"))
            })),
        ));
        let session = runtime.create_session();
        let source = runtime
            .create_webview_with_options(
                session,
                MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
            )
            .unwrap();
        runtime
            .set_new_webview_handler(source, Some(Rc::new(|_| NewWebViewDecision::Create)))
            .unwrap();
        runtime.set_new_webview_handler(source, None).unwrap();
        assert_eq!(calls.get(), 0);

        let mut no_destination = super::tests::runtime();
        let session = no_destination.create_session();
        let source = no_destination
            .create_webview_with_options(
                session,
                MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
            )
            .unwrap();
        assert!(no_destination
            .set_new_webview_handler(source, Some(Rc::new(|_| NewWebViewDecision::Create)))
            .unwrap_err()
            .to_string()
            .contains("AppKit destination handler"));
    }

    #[test]
    fn replacing_a_child_policy_releases_captured_resources_outside_the_cell_borrow() {
        struct Probe(Weak<RefCell<Option<Rc<NewWebViewHandler>>>>, Rc<Cell<bool>>);
        impl Drop for Probe {
            fn drop(&mut self) {
                assert!(self.0.upgrade().unwrap().try_borrow_mut().is_ok());
                self.1.set(true);
            }
        }
        let (mut runtime, host) = staging_runtime();
        host.borrow_mut().new_webview_destination_handler =
            Some(Rc::new(|_| Err(SurfaceError::new("unused"))));
        let session = runtime.create_session();
        let source = runtime.create_webview(session).unwrap();
        let cell = match host.borrow().views.get(&source).unwrap() {
            MacOsView::System(state) => state.handler.clone(),
            #[cfg(feature = "servo")]
            _ => unreachable!(),
        };
        let dropped = Rc::new(Cell::new(false));
        let probe = Probe(Rc::downgrade(&cell), dropped.clone());
        runtime
            .set_new_webview_handler(
                source,
                Some(Rc::new(move |_| {
                    let _keep = &probe;
                    NewWebViewDecision::Deny
                })),
            )
            .unwrap();
        runtime
            .set_new_webview_handler(source, Some(Rc::new(|_| NewWebViewDecision::Create)))
            .unwrap();
        assert!(dropped.get());
    }

    #[test]
    fn system_webview_rejects_forwarded_host_input() {
        let mut runtime = runtime();
        let session = runtime.create_session();
        let webview = runtime
            .create_webview_with_options(
                session,
                MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
            )
            .unwrap();

        let error = runtime
            .dispatch_input_event(webview, HostInputEvent::Focus { is_focused: true })
            .unwrap_err();
        assert!(matches!(error, ExplorerKitError::Host(_)));
        assert!(error.to_string().contains("receives native AppKit input"));
    }

    #[test]
    fn system_webview_discards_callbacks_after_destroy_and_replacement() {
        let callbacks = Rc::new(RefCell::new(SystemCallbacks::new(std::sync::Arc::new(
            || {},
        ))));
        let first = SystemCallbackSink::register_raw(callbacks.clone(), 1, 1);
        first.push(HostEvent::FocusChanged { is_focused: true });
        assert_eq!(first.drain().len(), 1);

        first.invalidate();
        let replacement = SystemCallbackSink::register_raw(callbacks, 1, 2);
        first.push(HostEvent::FocusChanged { is_focused: false });
        replacement.push(HostEvent::FocusChanged { is_focused: true });

        assert!(first.drain().is_empty());
        assert_eq!(
            replacement.drain(),
            vec![HostEvent::FocusChanged { is_focused: true }]
        );
    }

    #[test]
    fn uninstantiated_system_stop_preserves_pending_load_and_callback_state() {
        let (mut runtime, host) = staging_runtime();
        let session = runtime.create_session();
        let view = runtime.create_webview(session).unwrap();
        runtime.load_url(view, "pending.test").unwrap();
        runtime.drain_events();
        let generation = system_state_mut(&mut host.borrow_mut().views, view)
            .unwrap()
            .core
            .generation;
        assert!(runtime
            .stop_loading(view)
            .unwrap_err()
            .to_string()
            .contains("no native view"));
        assert!(runtime
            .system_webview_is_loading(view)
            .unwrap_err()
            .to_string()
            .contains("no native view"));
        let mut host = host.borrow_mut();
        let state = system_state_mut(&mut host.views, view).unwrap();
        assert_eq!(state.core.generation, generation);
        assert_eq!(state.core.pending_commands.len(), 1);
        assert!(matches!(
            state.core.pending_commands.front(),
            Some(WebViewCommand::LoadUrl(_))
        ));
        assert!(state.core.webview.is_none());
        assert!(runtime.drain_events().is_empty());
        assert!(!apple::should_queue_system_command(
            true,
            false,
            &WebViewCommand::StopLoading
        ));
    }

    #[test]
    fn detached_system_focus_and_blur_wait_for_reattach() {
        assert!(apple::should_queue_system_command(
            true,
            false,
            &WebViewCommand::Focus
        ));
        assert!(apple::should_queue_system_command(
            true,
            false,
            &WebViewCommand::Blur
        ));
        assert!(!apple::should_queue_system_command(
            true,
            true,
            &WebViewCommand::Focus
        ));
    }

    #[test]
    #[cfg(feature = "servo")]
    fn default_creation_remains_servo_backed() {
        let mut runtime = runtime();
        let session = runtime.create_session();
        let webview = runtime.create_webview(session).unwrap();
        runtime
            .dispatch_input_event(webview, HostInputEvent::Focus { is_focused: true })
            .unwrap();
    }

    #[test]
    #[cfg(feature = "servo")]
    fn servo_history_also_reports_the_common_navigation_state() {
        let events = with_navigation_state(Ok(vec![HostEvent::HistoryChanged {
            entries: vec!["https://example.test/".to_owned()],
            current: 0,
            can_go_back: false,
            can_go_forward: true,
        }]))
        .unwrap();

        assert!(matches!(
            events.as_slice(),
            [
                HostEvent::HistoryChanged { .. },
                HostEvent::NavigationStateChanged {
                    can_go_back: false,
                    can_go_forward: true
                }
            ]
        ));
    }

    struct EvaluationRuntime {
        runtime: Runtime<MacOsViewHost<NoopDelegate>>,
        callbacks: Rc<RefCell<SystemCallbacks>>,
    }

    #[test]
    #[cfg(feature = "servo")]
    fn shared_pump_errors_remain_host_errors_with_or_without_servo_views() {
        struct FailedPumpHost(MacOsViewHost<NoopDelegate>);
        impl Host for FailedPumpHost {
            fn set_webview_registrar(&mut self, registrar: WebViewRegistrar) {
                self.0.set_webview_registrar(registrar);
            }
            fn create_webview(
                &mut self,
                session: SessionHandle,
                webview: WebViewHandle,
            ) -> Result<(), HostError> {
                if self.0.views.is_empty() {
                    self.0.create_webview_with_options(
                        session,
                        webview,
                        MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
                    )
                } else {
                    self.0.create_webview(session, webview)
                }
            }
            fn observe_webview_events(
                &mut self,
                _: WebViewHandle,
                _: &[HostEvent],
            ) -> Result<(), HostError> {
                Ok(())
            }
            fn perform_all_updates(
                &mut self,
                webviews: &[WebViewHandle],
            ) -> Result<Vec<(WebViewHandle, Result<Vec<HostEvent>, HostError>)>, HostError>
            {
                self.0
                    .finish_servo_pump(webviews, Err(HostError::new("shared pump failed")))
            }
        }
        for include_servo in [false, true] {
            let host = MacOsViewHost::new(
                NoopDelegate,
                MacOsViewHostOptions::new(
                    SurfaceHostOptions::default(),
                    WebKitDataStoreIdentifier([0x39; 16]),
                ),
            );
            let callbacks = host.callbacks.clone();
            let mut runtime = Runtime::new(FailedPumpHost(host));
            let session = runtime.create_session();
            let system = runtime.create_webview(session).unwrap();
            if include_servo {
                runtime.create_webview(session).unwrap();
            }
            let target = *callbacks.borrow().views.keys().next().unwrap();
            let sink = SystemCallbackSink { target, callbacks };
            let title = HostEvent::PageTitleChanged {
                title: Some("system callback survives".into()),
            };
            sink.push(title.clone());
            assert!(
                matches!(runtime.perform_all_updates(), Err(explorerkit_embedder::RuntimeError::Host(error)) if error.message() == "shared pump failed")
            );
            let events = runtime.drain_events();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].webview, system);
            assert_eq!(events[0].event, title);
            assert!(runtime.perform_all_updates().is_err());
            assert!(runtime.drain_events().is_empty());
        }
    }

    impl EvaluationRuntime {
        fn new() -> Self {
            let host = MacOsViewHost::new(
                NoopDelegate,
                MacOsViewHostOptions::new(
                    SurfaceHostOptions::default(),
                    WebKitDataStoreIdentifier([0x39; 16]),
                ),
            );
            let callbacks = host.callbacks.clone();
            Self {
                runtime: Runtime::new(host),
                callbacks,
            }
        }

        fn view(&mut self) -> (WebViewHandle, SystemCallbackSink) {
            let session = self.runtime.create_session();
            let webview = self
                .runtime
                .create_webview_with_options(
                    session,
                    MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
                )
                .unwrap();
            let target = *self
                .callbacks
                .borrow()
                .views
                .keys()
                .find(|(handle, _)| *handle == webview.raw())
                .unwrap();
            (
                webview,
                SystemCallbackSink {
                    target,
                    callbacks: self.callbacks.clone(),
                },
            )
        }

        fn events(&mut self) -> Vec<(WebViewHandle, HostEvent)> {
            self.runtime.perform_all_updates().unwrap();
            self.runtime
                .drain_events()
                .into_iter()
                .map(|event| {
                    assert!(event.managed_child_webview_id.is_none());
                    (event.webview, event.event)
                })
                .collect()
        }
    }

    #[cfg(all(feature = "favicon", feature = "private-api"))]
    fn favicon(marker: u8) -> explorerkit_embedder::FaviconImage {
        explorerkit_embedder::FaviconImage {
            width: 1,
            height: 1,
            format: explorerkit_embedder::FaviconPixelFormat::RGBA8,
            bytes: vec![marker, 0, 0, 255],
        }
    }

    #[cfg(all(feature = "favicon", feature = "private-api"))]
    #[test]
    fn current_document_favicon_successes_route_only_to_their_runtime_view() {
        let mut test = EvaluationRuntime::new();
        let (a, first) = test.view();
        let (b, second) = test.view();
        assert_eq!(first.begin_favicon(), None);
        first.document_committed();
        second.document_committed();
        test.events();
        let earlier = first.begin_favicon().unwrap();
        let latest = first.begin_favicon().unwrap();
        let sibling = second.begin_favicon().unwrap();
        first.complete_favicon(earlier, favicon(1));
        second.complete_favicon(sibling, favicon(2));
        first.complete_favicon(latest, favicon(3));
        first.complete_favicon(earlier, favicon(4));
        let events = test.events();
        assert_eq!(
            events
                .iter()
                .filter(|(v, _)| *v == a)
                .cloned()
                .collect::<Vec<_>>(),
            vec![1, 3, 4]
                .into_iter()
                .map(|marker| (
                    a,
                    HostEvent::FaviconChanged {
                        favicon: Some(favicon(marker))
                    }
                ))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            events
                .iter()
                .filter(|(v, _)| *v == b)
                .cloned()
                .collect::<Vec<_>>(),
            vec![(
                b,
                HostEvent::FaviconChanged {
                    favicon: Some(favicon(2))
                }
            )]
        );
    }

    #[cfg(all(feature = "favicon", feature = "private-api"))]
    #[test]
    fn favicon_commit_preserves_finalized_events_and_retires_pending_without_clear() {
        for transfer_to_runtime in [false, true] {
            let mut test = EvaluationRuntime::new();
            let (view, sink) = test.view();
            sink.document_committed();
            test.events();
            let finalized = sink.begin_favicon().unwrap();
            sink.complete_favicon(finalized, favicon(1));
            if transfer_to_runtime {
                test.runtime.perform_updates(view).unwrap();
            }
            let pending = sink.begin_favicon().unwrap();
            sink.document_committed(); // Same-URL reload is also a new document.
            sink.complete_favicon(pending, favicon(2));
            assert!(!sink.favicon_is_current(pending));
            assert_eq!(
                test.events(),
                vec![
                    (
                        view,
                        HostEvent::FaviconChanged {
                            favicon: Some(favicon(1))
                        }
                    ),
                    (
                        view,
                        HostEvent::LoadStatusChanged {
                            status: LoadStatusKind::HeadParsed
                        }
                    ),
                ]
            );
        }
    }

    #[cfg(all(feature = "favicon", feature = "private-api"))]
    #[test]
    fn favicon_process_and_lifetime_retirement_reject_late_completions() {
        let mut test = EvaluationRuntime::new();
        let (view, sink) = test.view();
        sink.document_committed();
        test.events();
        let pending = sink.begin_favicon().unwrap();
        sink.process_terminated();
        sink.complete_favicon(pending, favicon(1));
        assert_eq!(sink.begin_favicon(), None);
        let events = test.events();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], (_, HostEvent::Crashed { .. })));
        sink.document_committed();
        test.events();
        let after_recovery = sink.begin_favicon().unwrap();
        sink.complete_favicon(pending, favicon(2));
        assert!(test.events().is_empty());
        sink.complete_favicon(after_recovery, favicon(3));
        test.runtime.destroy_webview(view).unwrap();
        sink.complete_favicon(after_recovery, favicon(4));
        assert!(test.events().is_empty());
        let replacement =
            SystemCallbackSink::register_raw(test.callbacks.clone(), view.raw(), sink.target.1 + 1);
        replacement.document_committed();
        replacement.drain();
        sink.complete_favicon(after_recovery, favicon(5));
        assert!(replacement.drain().is_empty());
        let token = replacement.begin_favicon().unwrap();
        replacement.complete_favicon(token, favicon(6));
        assert_eq!(
            replacement.drain(),
            vec![HostEvent::FaviconChanged {
                favicon: Some(favicon(6))
            }]
        );
    }

    #[cfg(all(feature = "favicon", feature = "private-api"))]
    #[test]
    fn favicon_url_and_load_completion_events_do_not_retire_the_document_request() {
        let callbacks = Rc::new(RefCell::new(SystemCallbacks::new(std::sync::Arc::new(
            || {},
        ))));
        let sink = SystemCallbackSink::register_raw(callbacks, 1, 1);
        sink.document_committed();
        sink.drain();
        let token = sink.begin_favicon().unwrap();
        sink.push(HostEvent::UrlChanged {
            url: "https://example.org/#fragment".into(),
        });
        sink.push(HostEvent::LoadStatusChanged {
            status: LoadStatusKind::Complete,
        });
        assert!(sink.favicon_is_current(token));
        sink.drain();
        sink.complete_favicon(token, favicon(1));
        assert_eq!(
            sink.drain(),
            vec![HostEvent::FaviconChanged {
                favicon: Some(favicon(1))
            }]
        );
    }

    #[test]
    fn find_on_an_unattached_system_view_respects_build_features() {
        use crate::{FindAction, FindError};
        use std::task::{Context, Poll, Waker};

        let mut test = EvaluationRuntime::new();
        let (view, _) = test.view();
        let mut request = test.runtime.find(view, FindAction::Next).unwrap();
        let expected = if cfg!(feature = "find") {
            FindError::NotReady
        } else {
            FindError::Unsupported
        };
        assert_eq!(
            request
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Err(expected))
        );
    }

    fn success(id: &str) -> HostEvent {
        evaluation_event(id, Ok(r#"{"type":"string","value":"snapshot"}"#.to_owned()))
    }

    fn complete(sink: &SystemCallbackSink, id: &str, token: u64) {
        sink.complete_evaluation(
            id,
            token,
            Ok(r#"{"type":"string","value":"snapshot"}"#.to_owned()),
        );
    }

    #[test]
    fn unready_evaluation_is_correlated_and_never_deferred() {
        let mut test = EvaluationRuntime::new();
        let (view, sink) = test.view();
        assert!(test
            .runtime
            .evaluate_javascript(view, " \t", "unused")
            .is_err());
        test.runtime
            .evaluate_javascript(view, "unready", "must not be retained")
            .unwrap();
        // Readiness failures transfer immediately to Runtime's queue. Even a
        // failed first native construction resetting its sink cannot erase them.
        sink.clear();
        assert_eq!(
            test.events(),
            vec![(
                view,
                evaluation_event(
                    "unready",
                    Err(JavaScriptEvaluationErrorKind::WebViewNotReady),
                )
            )]
        );
        sink.document_committed();
        assert_eq!(
            test.events(),
            vec![(
                view,
                HostEvent::LoadStatusChanged {
                    status: LoadStatusKind::HeadParsed
                }
            )]
        );
        assert!(sink.callbacks.borrow().views[&sink.target]
            .pending
            .is_empty());
        test.runtime.destroy_webview(view).unwrap();
        assert!(matches!(
            test.runtime.evaluate_javascript(view, "closed", "unused"),
            Err(ExplorerKitError::UnknownWebView(_))
        ));
        assert!(test.events().is_empty());
    }

    #[test]
    fn per_view_ids_reject_pending_duplicates_and_allow_out_of_order_results() {
        let mut test = EvaluationRuntime::new();
        let (a, first) = test.view();
        let (b, second) = test.view();
        first.document_committed();
        second.document_committed();
        test.events();
        let text = first.begin_evaluation("same-id").unwrap().unwrap();
        let metadata = first.begin_evaluation(" metadata ").unwrap().unwrap();
        let sibling = second.begin_evaluation("same-id").unwrap().unwrap();
        assert!(first.begin_evaluation("same-id").is_err());
        complete(&first, " metadata ", metadata);
        complete(&first, "same-id", text);
        complete(&second, "same-id", sibling);
        let events = test.events();
        assert_eq!(
            events
                .iter()
                .filter(|(view, _)| *view == a)
                .cloned()
                .collect::<Vec<_>>(),
            vec![(a, success(" metadata ")), (a, success("same-id")),]
        );
        assert_eq!(
            events
                .iter()
                .filter(|(view, _)| *view == b)
                .cloned()
                .collect::<Vec<_>>(),
            vec![(b, success("same-id"))]
        );
        let reused = first.begin_evaluation("same-id").unwrap().unwrap();
        complete(&first, "same-id", text);
        assert!(test.events().is_empty());
        complete(&first, "same-id", reused);
        complete(&first, "same-id", reused);
        assert_eq!(test.events(), vec![(a, success("same-id"))]);
    }

    #[test]
    fn commit_preserves_historical_results_at_both_sdk_queue_stages() {
        for transfer_before_commit in [false, true] {
            let mut test = EvaluationRuntime::new();
            let (view, sink) = test.view();
            sink.document_committed();
            test.events();
            let finalized = sink.begin_evaluation("finalized").unwrap().unwrap();
            let pending = sink.begin_evaluation("pending").unwrap().unwrap();
            complete(&sink, "finalized", finalized);
            if transfer_before_commit {
                test.runtime.perform_updates(view).unwrap();
            }
            // Every observed commit is a boundary; no URL comparison is involved.
            sink.document_committed();
            complete(&sink, "pending", pending);
            let replacement = sink.begin_evaluation("pending").unwrap().unwrap();
            sink.complete_evaluation(
                "pending",
                pending,
                Err(NativeEvaluationError::ProcessTerminated),
            );
            complete(&sink, "pending", pending);
            assert!(sink.begin_evaluation("pending").is_err());
            complete(&sink, "pending", replacement);
            assert_eq!(
                test.events(),
                vec![
                    (view, success("finalized")),
                    (
                        view,
                        HostEvent::LoadStatusChanged {
                            status: LoadStatusKind::HeadParsed
                        }
                    ),
                    (
                        view,
                        evaluation_event(
                            "pending",
                            Err(JavaScriptEvaluationErrorKind::DocumentNotFound)
                        )
                    ),
                    (view, success("pending")),
                ]
            );
            // A repeated same-URL commit also retires current pending work.
            let reload = sink.begin_evaluation("reload").unwrap().unwrap();
            sink.document_committed();
            complete(&sink, "reload", reload);
            assert_eq!(
                test.events(),
                vec![
                    (
                        view,
                        HostEvent::LoadStatusChanged {
                            status: LoadStatusKind::HeadParsed
                        }
                    ),
                    (
                        view,
                        evaluation_event(
                            "reload",
                            Err(JavaScriptEvaluationErrorKind::DocumentNotFound)
                        )
                    ),
                ]
            );
        }
    }

    #[test]
    fn commands_url_changes_and_load_completion_are_not_commit_boundaries() {
        let mut test = EvaluationRuntime::new();
        let (view, sink) = test.view();
        sink.document_committed();
        test.events();
        let token = sink.begin_evaluation("old-document").unwrap().unwrap();
        test.runtime
            .dispatch_webview_command(view, WebViewCommand::Reload)
            .unwrap();
        sink.push(HostEvent::UrlChanged {
            url: "https://fixture.test/spa".to_owned(),
        });
        sink.push(HostEvent::LoadStatusChanged {
            status: LoadStatusKind::Complete,
        });
        complete(&sink, "old-document", token);
        assert_eq!(
            test.events(),
            vec![
                (
                    view,
                    HostEvent::UrlChanged {
                        url: "https://fixture.test/spa".to_owned()
                    }
                ),
                (
                    view,
                    HostEvent::LoadStatusChanged {
                        status: LoadStatusKind::Complete
                    }
                ),
                (view, success("old-document")),
            ]
        );
    }

    #[test]
    fn close_discards_both_queues_and_pending_callbacks_for_either_sibling() {
        for close_first in [false, true] {
            for transfer_before_close in [false, true] {
                let mut test = EvaluationRuntime::new();
                let first = test.view();
                let second = test.view();
                let ((closed, sink), (survivor, sibling)) = if close_first {
                    (first, second)
                } else {
                    (second, first)
                };
                sink.document_committed();
                sibling.document_committed();
                test.events();
                let queued = sink.begin_evaluation("queued").unwrap().unwrap();
                let pending = sink.begin_evaluation("shared").unwrap().unwrap();
                let live = sibling.begin_evaluation("shared").unwrap().unwrap();
                complete(&sink, "queued", queued);
                if transfer_before_close {
                    test.runtime.perform_updates(closed).unwrap();
                }
                test.runtime.destroy_webview(closed).unwrap();
                let (replacement, new_sink) = test.view();
                assert_ne!(replacement, closed);
                new_sink.document_committed();
                let new = new_sink.begin_evaluation("shared").unwrap().unwrap();
                complete(&sink, "shared", pending);
                sink.process_terminated();
                sink.document_committed();
                complete(&sibling, "shared", live);
                complete(&new_sink, "shared", new);
                let events = test.events();
                assert!(!events.iter().any(|(view, _)| *view == closed));
                assert_eq!(
                    events
                        .iter()
                        .filter(|(view, _)| *view == survivor)
                        .cloned()
                        .collect::<Vec<_>>(),
                    vec![(survivor, success("shared"))]
                );
                assert_eq!(
                    events
                        .iter()
                        .filter(|(view, _)| *view == replacement)
                        .cloned()
                        .collect::<Vec<_>>(),
                    vec![
                        (
                            replacement,
                            HostEvent::LoadStatusChanged {
                                status: LoadStatusKind::HeadParsed
                            }
                        ),
                        (replacement, success("shared")),
                    ]
                );
            }
        }
    }

    #[test]
    fn termination_error_and_notification_orders_retire_each_request_once() {
        for notification_first in [false, true] {
            let mut test = EvaluationRuntime::new();
            let (view, sink) = test.view();
            sink.document_committed();
            test.events();
            let finalized = sink.begin_evaluation("finalized").unwrap().unwrap();
            let one = sink.begin_evaluation("one").unwrap().unwrap();
            let two = sink.begin_evaluation("two").unwrap().unwrap();
            complete(&sink, "finalized", finalized);
            if notification_first {
                sink.process_terminated();
            }
            sink.complete_evaluation("one", one, Err(NativeEvaluationError::ProcessTerminated));
            // Ineligibility applies even before the notification arrives.
            assert_eq!(sink.begin_evaluation("unready").unwrap(), None);
            if !notification_first {
                sink.process_terminated();
            }
            complete(&sink, "two", two);
            sink.complete_evaluation("one", one, Err(NativeEvaluationError::ProcessTerminated));
            let events = test.events();
            assert_eq!(events.len(), 5);
            assert_eq!(events[0], (view, success("finalized")));
            assert_eq!(
                events
                    .iter()
                    .filter(|(_, event)| matches!(event, HostEvent::Crashed { .. }))
                    .count(),
                1
            );
            for id in ["one", "two"] {
                assert_eq!(
                    events
                        .iter()
                        .filter(|(_, event)| *event
                            == evaluation_event(
                                id,
                                Err(JavaScriptEvaluationErrorKind::InternalError)
                            ))
                        .count(),
                    1
                );
            }
            assert!(events.contains(&(
                view,
                evaluation_event(
                    "unready",
                    Err(JavaScriptEvaluationErrorKind::WebViewNotReady)
                )
            )));
            sink.document_committed();
            let reused = sink.begin_evaluation("one").unwrap().unwrap();
            sink.complete_evaluation("one", one, Err(NativeEvaluationError::ProcessTerminated));
            complete(&sink, "one", reused);
            assert_eq!(
                test.events(),
                vec![
                    (
                        view,
                        HostEvent::LoadStatusChanged {
                            status: LoadStatusKind::HeadParsed
                        }
                    ),
                    (view, success("one")),
                ]
            );
        }
    }

    #[test]
    fn termination_preserves_finalized_failure_and_retires_only_pending_reads() {
        for transfer_finalized_to_runtime in [false, true] {
            let mut test = EvaluationRuntime::new();
            let (view, sink) = test.view();
            sink.document_committed();
            test.events();
            let finalized = sink.begin_evaluation("finalized").unwrap().unwrap();
            let pending = sink.begin_evaluation("pending").unwrap().unwrap();
            sink.complete_evaluation(
                "finalized",
                finalized,
                Err(NativeEvaluationError::Result(
                    JavaScriptEvaluationErrorKind::SerializationError,
                )),
            );
            if transfer_finalized_to_runtime {
                test.runtime.perform_all_updates().unwrap();
            }

            sink.process_terminated();
            assert_eq!(sink.begin_evaluation("later").unwrap(), None);
            complete(&sink, "pending", pending);
            sink.complete_evaluation(
                "finalized",
                finalized,
                Err(NativeEvaluationError::ProcessTerminated),
            );

            let events = test.events();
            assert_eq!(events.len(), 4);
            assert_eq!(
                events[0],
                (
                    view,
                    evaluation_event(
                        "finalized",
                        Err(JavaScriptEvaluationErrorKind::SerializationError)
                    )
                )
            );
            assert_eq!(events[1].0, view);
            assert!(matches!(events[1].1, HostEvent::Crashed { .. }));
            assert_eq!(
                events[2],
                (
                    view,
                    evaluation_event("pending", Err(JavaScriptEvaluationErrorKind::InternalError))
                )
            );
            assert_eq!(
                events[3],
                (
                    view,
                    evaluation_event("later", Err(JavaScriptEvaluationErrorKind::WebViewNotReady))
                )
            );
            assert!(test.events().is_empty());
        }
    }

    #[test]
    fn native_view_invalidation_retires_pending_and_makes_later_reads_unready() {
        let mut test = EvaluationRuntime::new();
        let (view, sink) = test.view();
        sink.document_committed();
        test.events();
        let one = sink.begin_evaluation("one").unwrap().unwrap();
        let two = sink.begin_evaluation("two").unwrap().unwrap();
        sink.complete_evaluation("one", one, Err(NativeEvaluationError::ViewInvalidated));
        complete(&sink, "two", two);
        assert_eq!(sink.begin_evaluation("later").unwrap(), None);
        let events = test.events();
        assert_eq!(events.len(), 3);
        for id in ["one", "two"] {
            assert!(events.contains(&(
                view,
                evaluation_event(id, Err(JavaScriptEvaluationErrorKind::InternalError))
            )));
        }
        assert!(events.contains(&(
            view,
            evaluation_event("later", Err(JavaScriptEvaluationErrorKind::WebViewNotReady))
        )));
    }

    fn history(entries: &[&str], current: usize) -> HistorySnapshot {
        HistorySnapshot {
            entries: entries.iter().map(|entry| (*entry).to_owned()).collect(),
            current,
            can_go_back: current > 0,
            can_go_forward: current + 1 < entries.len(),
        }
    }

    #[test]
    fn sink_queues_the_shared_load_status_sequence() {
        let mut test = EvaluationRuntime::new();
        let (view, sink) = test.view();
        sink.load_started();
        assert_eq!(sink.begin_evaluation("early").unwrap(), None);
        sink.document_committed();
        sink.load_completed();
        let status = |status| (view, HostEvent::LoadStatusChanged { status });
        assert_eq!(
            test.events(),
            vec![
                status(LoadStatusKind::Started),
                (
                    view,
                    evaluation_event("early", Err(JavaScriptEvaluationErrorKind::WebViewNotReady))
                ),
                status(LoadStatusKind::HeadParsed),
                status(LoadStatusKind::Complete),
            ]
        );
    }

    #[test]
    fn failed_provisional_load_reports_the_shared_error_event_without_a_commit() {
        let mut test = EvaluationRuntime::new();
        let (view, sink) = test.view();
        sink.document_committed();
        let pending = sink.begin_evaluation("kept").unwrap().unwrap();
        test.events();
        sink.load_started();
        sink.load_failed(
            Some("https://missing.invalid/".to_owned()),
            -1003,
            "NSURLErrorDomain -1003: not found".to_owned(),
        );
        sink.history_observed(history(&["https://example.test/"], 0));
        assert_eq!(
            test.events(),
            vec![
                (
                    view,
                    HostEvent::LoadStatusChanged {
                        status: LoadStatusKind::Started
                    }
                ),
                (
                    view,
                    HostEvent::Error {
                        url: Some("https://missing.invalid/".to_owned()),
                        code: -1003,
                        message: "NSURLErrorDomain -1003: not found".to_owned(),
                    }
                ),
                (
                    view,
                    HostEvent::HistoryChanged {
                        entries: vec!["https://example.test/".to_owned()],
                        current: 0,
                        can_go_back: false,
                        can_go_forward: false,
                    }
                ),
            ]
        );
        // The previous document stays current: its pending read is not retired.
        sink.complete_evaluation("kept", pending, Ok("{\"type\":\"null\"}".to_owned()));
        assert!(matches!(
            test.events().as_slice(),
            [(_, HostEvent::JavaScriptEvaluationResult { ok: true, .. })]
        ));
    }

    #[test]
    fn history_readings_publish_only_changes_and_stop_after_destroy() {
        let mut test = EvaluationRuntime::new();
        let (view, sink) = test.view();
        sink.history_observed(history(&[], 0));
        assert!(
            sink.drain().is_empty(),
            "the empty attach reading is not published"
        );
        let first = history(&["https://a.test/"], 0);
        let second = history(&["https://a.test/", "https://a.test/#b"], 1);
        sink.history_observed(first.clone());
        sink.history_observed(first);
        sink.history_observed(second.clone());
        sink.history_observed(second);
        let currents: Vec<_> = test
            .events()
            .into_iter()
            .map(|(_, event)| match event {
                HostEvent::HistoryChanged { current, .. } => current,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(currents, vec![0, 1]);
        test.runtime.destroy_webview(view).unwrap();
        sink.history_observed(history(&["https://c.test/"], 0));
        assert!(sink.drain().is_empty());
    }
}

#[cfg(not(feature = "servo"))]
fn servo_not_compiled() -> HostError {
    HostError::new("Servo backend is not compiled; enable explorerkit feature 'servo'")
}

#[cfg(not(feature = "system-webview"))]
fn system_not_compiled() -> HostError {
    HostError::new(
        "SystemWebView backend is not compiled; enable explorerkit feature 'system-webview'",
    )
}

#[cfg(test)]
mod build_selection_tests {
    use super::*;
    use crate::surface::SurfaceTarget;
    use crate::Runtime;
    use std::cell::Cell;

    #[derive(Default)]
    struct UnattachedDelegate {
        native_requests: Cell<usize>,
    }

    impl SurfaceDelegate for UnattachedDelegate {
        type Frame<'a> = SurfaceFrame<'a>;

        fn render_target(
            &mut self,
            _: &HostSurface,
            _: SurfaceViewport,
        ) -> Result<SurfaceTarget<'_>, SurfaceError> {
            self.native_requests.set(self.native_requests.get() + 1);
            Err(SurfaceError::new("this fixture must not request a surface"))
        }

        fn present_frame(
            &mut self,
            _: &HostSurface,
            frame: &mut Self::Frame<'_>,
        ) -> Result<(), SurfaceError> {
            // Keep the same consumer callback body compilable in every build.
            let _ = (
                frame.info(),
                frame.viewport(),
                frame.mode(),
                frame.did_present(),
            );
            let _: Option<crate::surface::SurfaceFrameImage> = frame.read_rgba();
            let _: Option<crate::surface::macos::GpuFrame> = frame.take_gpu_frame()?;
            frame.present();
            Ok(())
        }
    }

    impl AppKitViewDelegate for UnattachedDelegate {
        fn appkit_parent(
            &mut self,
            _: &HostSurface,
            _: SurfaceViewport,
        ) -> Result<NativeSurface<'_>, SurfaceError> {
            self.native_requests.set(self.native_requests.get() + 1);
            Err(SurfaceError::new("this fixture must not request a parent"))
        }
    }

    fn host() -> MacOsViewHost<UnattachedDelegate> {
        MacOsViewHost::new(
            UnattachedDelegate::default(),
            MacOsViewHostOptions::new(
                SurfaceHostOptions::default(),
                WebKitDataStoreIdentifier([0; 16]),
            ),
        )
    }

    #[test]
    fn reports_compiled_integrations_without_native_initialization() {
        #[cfg(all(feature = "servo", feature = "system-webview"))]
        let expected = [MacOsWebViewKind::Servo, MacOsWebViewKind::SystemWebView];
        #[cfg(all(feature = "servo", not(feature = "system-webview")))]
        let expected = [MacOsWebViewKind::Servo];
        #[cfg(all(feature = "system-webview", not(feature = "servo")))]
        let expected = [MacOsWebViewKind::SystemWebView];
        assert_eq!(compiled_engines(), &expected);
        let mut host = host();
        assert!(host.views.is_empty());
        assert_eq!(host.services().native_requests.get(), 0);
        assert_eq!(host.services_mut().native_requests.get(), 0);
        assert_eq!(MacOsWebViewOptions::default().kind, MacOsWebViewKind::Servo);
    }

    #[test]
    fn compiled_kind_creates_and_disposes_without_attaching_a_surface() {
        for &kind in compiled_engines() {
            let mut runtime = Runtime::new(host());
            let session = runtime.create_session();
            let view = runtime
                .create_webview_with_options(session, MacOsWebViewOptions::new(kind))
                .unwrap();
            runtime.load_url(view, "https://example.invalid/").unwrap();
            runtime.destroy_webview(view).unwrap();
            assert!(runtime.load_url(view, "https://example.invalid/").is_err());
        }
    }

    #[test]
    fn inactive_policy_rejects_servo_before_registration() {
        let mut runtime = Runtime::new(host());
        let session = runtime.create_session();
        let sibling = runtime
            .create_webview_with_options(session, MacOsWebViewOptions::new(compiled_engines()[0]))
            .unwrap();
        let options = MacOsWebViewOptions::new(MacOsWebViewKind::Servo)
            .with_webkit_inactive_scheduling_policy(WebKitInactiveSchedulingPolicy::None);
        let error = runtime
            .create_webview_with_options(session, options)
            .unwrap_err();
        assert!(error.to_string().contains("unavailable for Servo views"));
        runtime.destroy_webview(sibling).unwrap();
        runtime.perform_all_updates().unwrap();
        assert!(runtime.drain_events().is_empty());
    }

    #[cfg(not(all(feature = "servo", feature = "system-webview")))]
    #[test]
    fn absent_kind_rejects_creation_without_disturbing_a_sibling() {
        let mut runtime = Runtime::new(host());
        let session = runtime.create_session();
        let sibling = runtime
            .create_webview_with_options(session, MacOsWebViewOptions::new(compiled_engines()[0]))
            .unwrap();
        #[cfg(not(feature = "servo"))]
        let (absent, message) = (
            MacOsWebViewKind::Servo,
            "Servo backend is not compiled; enable explorerkit feature 'servo'",
        );
        #[cfg(not(feature = "system-webview"))]
        let (absent, message) = (
            MacOsWebViewKind::SystemWebView,
            "SystemWebView backend is not compiled; enable explorerkit feature 'system-webview'",
        );
        let error = runtime
            .create_webview_with_options(session, MacOsWebViewOptions::new(absent))
            .unwrap_err();
        assert!(error.to_string().contains(message));
        #[cfg(not(feature = "servo"))]
        assert!(runtime
            .create_webview(session)
            .unwrap_err()
            .to_string()
            .contains(message));
        runtime
            .load_url(sibling, "https://example.invalid/still-live")
            .unwrap();
        runtime.destroy_webview(sibling).unwrap();
        runtime.perform_all_updates().unwrap();
        assert!(runtime.drain_events().is_empty());
    }
}
