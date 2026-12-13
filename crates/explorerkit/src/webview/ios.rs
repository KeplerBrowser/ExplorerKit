//! An iOS host: system WebKit views under the Runtime, placed in the app's
//! UIKit views.
//!
//! Every view is a system `WKWebView`. The shared Apple core in `apple`
//! keeps the macOS system view's callbacks, navigation policy, page dialogs,
//! JavaScript evaluation and commands; `uikit` places the view. The views
//! share one process pool and the host's [`WebKitDataStore`]: WebKit's default
//! store, or the app's named store from iOS 17. Before iOS 17 WebKit has no
//! named stores, so the views use the default persistent store and the
//! identifier is unused.
//!
//! Site data, favicons, snapshots, automation, forwarded input and
//! page-created views are unavailable. A page's new-window request is
//! reported with the default denial. File inputs and camera or microphone
//! permission use WebKit's own UI.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

use objc2::MainThreadMarker;
use objc2_ui_kit::UIView;
use raw_window_handle::HasWindowHandle;

use super::apple::{
    self,
    configuration::SystemWebViewContext,
    dialogs, navigation, observation,
    ui_delegate::{self, DelegateView},
    NativeView, SystemCallbackSink, SystemCallbacks, SystemViewState,
};
pub use super::data_store::{WebKitDataStore, WebKitDataStoreIdentifier};
use crate::{
    events::PopupRequestPolicy,
    host::{Host, HostError, WebViewRegistrar},
    input::HostInputEvent,
    runtime::SessionHandle,
    webview::{WebViewCommand, WebViewHandle},
    HostEvent, HostSurface, SurfaceSize, SurfaceViewport,
};

mod uikit;

type SurfaceParent = dyn Fn(&HostSurface) -> Option<Rc<dyn HasWindowHandle>>;
type ViewUpdate = (WebViewHandle, Result<Vec<HostEvent>, HostError>);

/// A system WebKit runtime host for app-owned UIKit views.
pub struct IosViewHost {
    main_thread: MainThreadMarker,
    parent_for_surface: Box<SurfaceParent>,
    data_store: WebKitDataStore,
    system_user_agent: super::UserAgent,
    callbacks: Rc<RefCell<SystemCallbacks>>,
    context: Option<SystemWebViewContext>,
    registrar: Option<WebViewRegistrar>,
    views: HashMap<WebViewHandle, IosView>,
    next_generation: u64,
}

/// One Runtime view. Fields drop in order: the delegates before the native
/// view, and the view before the lease on the parent it sits in.
struct IosView {
    ui: Option<ui_delegate::Registration>,
    core: SystemViewState<uikit::SystemView>,
    parent: Option<Rc<dyn HasWindowHandle>>,
}

impl IosView {
    fn callback_is_active(&self) -> bool {
        self.ui
            .as_ref()
            .is_some_and(ui_delegate::Registration::is_active)
            || self
                .core
                .navigation
                .as_ref()
                .is_some_and(navigation::Registration::is_active)
    }
}

impl IosViewHost {
    /// Creates a host on the main thread.
    ///
    /// `parent_for_surface` returns the app's `UIView` for a surface as a
    /// UIKit window handle; the host holds it while the view is attached.
    /// `data_store` chooses the views' website data store; a
    /// [`WebKitDataStoreIdentifier`] can be passed directly for a named store. `wake`
    /// asks the app to pump the Runtime after a native callback.
    pub fn new(
        parent_for_surface: impl Fn(&HostSurface) -> Option<Rc<dyn HasWindowHandle>> + 'static,
        data_store: impl Into<WebKitDataStore>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, HostError> {
        let main_thread = MainThreadMarker::new()
            .ok_or_else(|| HostError::new("the iOS host must run on the main thread"))?;
        Ok(Self {
            main_thread,
            parent_for_surface: Box::new(parent_for_surface),
            data_store: data_store.into(),
            system_user_agent: Default::default(),
            callbacks: Rc::new(RefCell::new(SystemCallbacks::new(Arc::new(wake)))),
            context: None,
            registrar: None,
            views: HashMap::new(),
            next_generation: 0,
        })
    }

    /// Sets the user agent for this host's WebKit views before navigation.
    /// Invalid values fail on first attachment.
    pub fn with_system_user_agent(mut self, value: super::UserAgent) -> Self {
        self.system_user_agent = value;
        self
    }

    fn sink(&self, webview: WebViewHandle, generation: u64) -> SystemCallbackSink {
        SystemCallbackSink {
            target: (webview.raw(), generation),
            callbacks: self.callbacks.clone(),
        }
    }

    fn register_generation(&mut self, webview: WebViewHandle) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        SystemCallbackSink::register(self.callbacks.clone(), webview, self.next_generation);
        self.next_generation
    }

    /// Drops views the page closed once no native callback is on the stack.
    fn sweep(&mut self) {
        let closed: Vec<_> = self
            .views
            .iter()
            .filter(|(&webview, view)| {
                !self.sink(webview, view.core.generation).is_live() && !view.callback_is_active()
            })
            .map(|(&webview, _)| webview)
            .collect();
        // Native teardown runs after the map is updated.
        let closed: Vec<_> = closed
            .into_iter()
            .filter_map(|webview| self.views.remove(&webview))
            .collect();
        drop(closed);
    }

    fn view(
        &mut self,
        webview: WebViewHandle,
    ) -> Result<(&mut IosView, SystemCallbackSink), HostError> {
        self.sweep();
        let callbacks = self.callbacks.clone();
        let view = self
            .views
            .get_mut(&webview)
            .ok_or_else(|| unknown_webview(webview))?;
        let sink = SystemCallbackSink {
            target: (webview.raw(), view.core.generation),
            callbacks,
        };
        Ok((view, sink))
    }

    /// Builds the native view in `parent` and starts it with the queued
    /// commands. On failure nothing native remains and the view takes a new
    /// generation, so late callbacks from the failed view are ignored.
    fn build(
        &mut self,
        webview: WebViewHandle,
        parent: &UIView,
        viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        let configuration = apple::new_configuration(&self.context, self.data_store, None)?;
        let custom = apple::configure_user_agent(&configuration, &self.system_user_agent)?;
        let native = uikit::SystemView::new(parent, viewport, &configuration, self.main_thread);
        if let Some(custom) = custom {
            // SAFETY: The new view is on the main thread, before its queued load.
            unsafe { native.webview().setCustomUserAgent(Some(&custom)) };
        }
        apple::remember_context(&mut self.context, &native.webview());
        let registrar = self.registrar.clone();
        let (view, sink) = self.view(webview)?;
        view.ui = Some(ui_delegate::Registration::attach(
            native.webview(),
            DelegateView {
                source: webview,
                sink: sink.clone(),
                registrar,
                next_request: Rc::default(),
            },
        ));
        view.core.navigation = Some(navigation::Registration::attach(
            native.webview(),
            sink.clone(),
        ));
        view.core.observation = Some(observation::Registration::attach(
            native.webview(),
            sink.clone(),
        ));
        view.core.webview = Some(native);
        match view.core.start_queued(&sink) {
            Ok(events) => Ok(events),
            Err(error) => {
                let ui = view.ui.take();
                let navigation = view.core.navigation.take();
                let observation = view.core.observation.take();
                let native = view.core.webview.take();
                sink.invalidate();
                drop((ui, navigation, observation, native));
                let generation = self.register_generation(webview);
                if let Some(view) = self.views.get_mut(&webview) {
                    view.core.generation = generation;
                    view.core.last_url = None;
                    view.core.last_navigation_state = None;
                }
                Err(error)
            }
        }
    }

    fn set_viewport(
        &mut self,
        webview: WebViewHandle,
        viewport: impl FnOnce(SurfaceViewport) -> SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        let (view, _) = self.view(webview)?;
        let current = view.core.viewport.ok_or_else(|| {
            HostError::new(format!(
                "system webview {} does not have an attached surface",
                webview.raw()
            ))
        })?;
        let viewport = viewport(current);
        apple::check_scale(viewport)?;
        native(view, webview)?.set_frame(viewport)?;
        view.core.viewport = Some(viewport);
        Ok(Vec::new())
    }
}

impl Drop for IosViewHost {
    fn drop(&mut self) {
        for (&webview, view) in &self.views {
            self.sink(webview, view.core.generation).invalidate();
        }
        // Each WKWebView leaves its parent on drop, before the app's lease ends.
        self.views.clear();
    }
}

impl Host for IosViewHost {
    fn set_webview_registrar(&mut self, registrar: WebViewRegistrar) {
        self.registrar = Some(registrar);
    }

    fn shutdown(&mut self) -> Result<(), HostError> {
        for (&webview, view) in &self.views {
            self.sink(webview, view.core.generation).invalidate();
        }
        self.views.clear();
        Ok(())
    }

    fn create_webview(
        &mut self,
        _session: SessionHandle,
        webview: WebViewHandle,
    ) -> Result<(), HostError> {
        self.sweep();
        if self.views.contains_key(&webview) {
            return Err(HostError::new(format!(
                "webview {} is already registered",
                webview.raw()
            )));
        }
        let generation = self.register_generation(webview);
        self.views.insert(
            webview,
            IosView {
                ui: None,
                core: SystemViewState::new(generation),
                parent: None,
            },
        );
        Ok(())
    }

    fn destroy_webview(&mut self, webview: WebViewHandle) -> Result<(), HostError> {
        let registrar = self.registrar.clone();
        let (_, sink) = self.view(webview)?;
        sink.retire_into(registrar.as_ref(), webview);
        let view = self.views.remove(&webview);
        drop(view);
        Ok(())
    }

    fn perform_all_updates(
        &mut self,
        webviews: &[WebViewHandle],
    ) -> Result<Vec<ViewUpdate>, HostError> {
        // A view the page closed during this batch has no updates left.
        let known: HashSet<_> = self.views.keys().copied().collect();
        self.sweep();
        Ok(webviews
            .iter()
            .map(|&webview| {
                let result = match self.views.get_mut(&webview) {
                    Some(view) => {
                        let sink = SystemCallbackSink {
                            target: (webview.raw(), view.core.generation),
                            callbacks: self.callbacks.clone(),
                        };
                        Ok(if sink.is_live() {
                            view.core.collect_updates(&sink)
                        } else {
                            Vec::new()
                        })
                    }
                    None if known.contains(&webview) => Ok(Vec::new()),
                    None => Err(unknown_webview(webview)),
                };
                (webview, result)
            })
            .collect())
    }

    fn perform_updates(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        self.perform_all_updates(&[webview])?
            .pop()
            .map_or_else(|| Ok(Vec::new()), |(_, result)| result)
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
        apple::check_scale(viewport)?;
        let (view, _) = self.view(webview)?;
        if view.core.viewport.is_some() {
            return Err(HostError::new(format!(
                "system webview {} already has an attached surface",
                webview.raw()
            )));
        }
        let lease = (self.parent_for_surface)(surface)
            .ok_or_else(|| HostError::new("surface has no UIKit parent view"))?;
        let handle = lease
            .window_handle()
            .map_err(|error| HostError::new(error.to_string()))?;
        let parent = uikit::parent_view(&handle)?;
        let (view, sink) = self.view(webview)?;
        let mut events = if view.core.webview.is_some() {
            reattach(view, &sink, parent, viewport)?
        } else {
            self.build(webview, parent, viewport)?
        };
        let (view, sink) = self.view(webview)?;
        view.core.viewport = Some(viewport);
        view.parent = Some(lease);
        events.extend(view.core.collect_updates(&sink));
        Ok(events)
    }

    fn resize_surface(
        &mut self,
        webview: WebViewHandle,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.set_viewport(webview, |viewport| viewport.with_size(size))
    }

    fn set_surface_scale_factor(
        &mut self,
        webview: WebViewHandle,
        scale_factor: f32,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.set_viewport(webview, |viewport| viewport.with_scale_factor(scale_factor))
    }

    fn update_surface_viewport(
        &mut self,
        webview: WebViewHandle,
        viewport: SurfaceViewport,
        _previous_viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.set_viewport(webview, |_| viewport)
    }

    fn detach_surface(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        let (view, _) = self.view(webview)?;
        native(view, webview)?.detach();
        view.core.viewport = None;
        // Release the app's lease only after leaving its view.
        let parent = view.parent.take();
        drop(parent);
        Ok(Vec::new())
    }

    fn set_popup_policy(
        &mut self,
        webview: WebViewHandle,
        popup_policy: PopupRequestPolicy,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.view(webview)?;
        match popup_policy {
            PopupRequestPolicy::DefaultDeny => Ok(Vec::new()),
            PopupRequestPolicy::ManagedChild => {
                Err(unsupported(webview, "managed child popup policy"))
            }
        }
    }

    fn attach_managed_child_surface(
        &mut self,
        webview: WebViewHandle,
        _child_webview_id: &str,
        _surface: &HostSurface,
        _viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        Err(unsupported(webview, "managed child surfaces"))
    }

    fn resize_managed_child_surface(
        &mut self,
        webview: WebViewHandle,
        _child_webview_id: &str,
        _size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        Err(unsupported(webview, "managed child surfaces"))
    }

    fn update_managed_child_surface_viewport(
        &mut self,
        webview: WebViewHandle,
        _child_webview_id: &str,
        _viewport: SurfaceViewport,
        _previous_viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        Err(unsupported(webview, "managed child surfaces"))
    }

    fn detach_managed_child_surface(
        &mut self,
        webview: WebViewHandle,
        _child_webview_id: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        Err(unsupported(webview, "managed child surfaces"))
    }

    fn perform_managed_child_updates(
        &mut self,
        webview: WebViewHandle,
        _child_webview_id: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        Err(unsupported(webview, "managed child surfaces"))
    }

    fn dispatch_webview_command(
        &mut self,
        webview: WebViewHandle,
        command: &WebViewCommand,
    ) -> Result<Vec<HostEvent>, HostError> {
        let (view, sink) = self.view(webview)?;
        view.core.dispatch(&sink, command)
    }

    fn system_webview_is_loading(&mut self, webview: WebViewHandle) -> Result<bool, HostError> {
        let (view, _) = self.view(webview)?;
        let native = view
            .core
            .webview
            .as_ref()
            .ok_or_else(|| HostError::new("system WebView has no native view yet"))?;
        // SAFETY: The host lives on the main thread, where the view was made.
        Ok(unsafe { native.webview().isLoading() })
    }

    fn resolve_navigation_request(
        &mut self,
        webview: WebViewHandle,
        navigation_id: &str,
        allow: bool,
    ) -> Result<Vec<HostEvent>, HostError> {
        let (view, sink) = self.view(webview)?;
        navigation::resolve(&sink, navigation_id, allow)?;
        Ok(view.core.collect_updates(&sink))
    }

    fn resolve_simple_dialog(
        &mut self,
        webview: WebViewHandle,
        dialog_id: &str,
        confirmed: bool,
        prompt_value: Option<&str>,
    ) -> Result<Vec<HostEvent>, HostError> {
        let (view, sink) = self.view(webview)?;
        dialogs::resolve(
            &sink,
            dialog_id,
            confirmed,
            prompt_value,
            dialogs::Answerer::App,
        )?;
        Ok(view.core.collect_updates(&sink))
    }

    fn evaluate_javascript(
        &mut self,
        webview: WebViewHandle,
        evaluation_id: &str,
        script: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        let (view, sink) = self.view(webview)?;
        view.core.evaluate(&sink, evaluation_id, script)
    }

    fn dispatch_input_event(
        &mut self,
        webview: WebViewHandle,
        _event: &HostInputEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        Err(HostError::new(format!(
            "system webview {} receives native UIKit input; forwarded HostInputEvent is unsupported",
            webview.raw()
        )))
    }

    fn synthesize_webview_command_events(&self) -> bool {
        false
    }

    fn observe_webview_events(
        &mut self,
        _webview: WebViewHandle,
        _events: &[HostEvent],
    ) -> Result<(), HostError> {
        Ok(())
    }
}

/// Places the existing native view in `parent` and replays the commands
/// queued while it was detached. On failure it leaves `parent` again.
fn reattach(
    view: &mut IosView,
    sink: &SystemCallbackSink,
    parent: &UIView,
    viewport: SurfaceViewport,
) -> Result<Vec<HostEvent>, HostError> {
    let native = view
        .core
        .webview
        .as_ref()
        .expect("a reattached view has a native view");
    native.attach(parent, viewport);
    view.core.replay_queued(sink).inspect_err(|_| {
        if let Some(native) = &view.core.webview {
            native.detach();
        }
    })
}

fn native(view: &IosView, webview: WebViewHandle) -> Result<&uikit::SystemView, HostError> {
    view.core.webview.as_ref().ok_or_else(|| {
        HostError::new(format!(
            "system webview {} has no attached WKWebView",
            webview.raw()
        ))
    })
}

fn unsupported(webview: WebViewHandle, capability: &str) -> HostError {
    HostError::new(format!(
        "system webview {} does not support {capability}",
        webview.raw()
    ))
}

fn unknown_webview(webview: WebViewHandle) -> HostError {
    HostError::new(format!("webview {} is not registered", webview.raw()))
}
