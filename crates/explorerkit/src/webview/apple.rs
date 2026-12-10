//! The system WebKit view core: callback state, navigation policy, page
//! dialogs, JavaScript evaluation, observation, site data, data-store
//! selection and command application.
//!
//! The AppKit shell in `macos` creates and places the `WKWebView` and
//! implements [`NativeView`]. This module calls only Foundation, Core
//! Foundation and WebKit APIs and no private WebKit interface. Core files
//! name `WKWebView` through `wk_web_view`, which declares it on iOS. It
//! reaches the macOS-only favicon and automation state only behind
//! `target_os = "macos"`.

#[cfg(test)]
use std::cell::Cell;
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::Arc,
};

use explorerkit_embedder::{
    HostError, HostEvent, JavaScriptEvaluationErrorKind, LoadStatusKind, WebViewCommand,
    WebViewHandle,
};
use explorerkit_host::SurfaceViewport;
use objc2::{rc::Retained, MainThreadMarker};
use objc2_foundation::{NSString, NSURLRequest, NSURL};
use objc2_web_kit::{WKInactiveSchedulingPolicy, WKWebViewConfiguration, WKWebsiteDataStore};

mod wk_web_view;
pub(in crate::webview) use wk_web_view::WKWebView;
pub(in crate::webview) mod configuration;
pub(in crate::webview) mod dialogs;
pub(in crate::webview) mod javascript;
pub(in crate::webview) mod navigation;
pub(in crate::webview) mod observation;
pub(in crate::webview) mod site_data;

#[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
use super::macos::automation;
#[cfg(target_os = "macos")]
use super::macos::favicon;
use configuration::SystemWebViewContext;
use javascript::{evaluation_event, NativeEvaluationError};

/// Wakes the app's event loop. The same type as `SurfaceEventLoopWaker`,
/// which is only exported where a surface host is compiled.
pub(in crate::webview) type Waker = Arc<dyn Fn() + Send + Sync + 'static>;

/// What the core needs from a platform's native view. The platform shell
/// creates, places, shows and hides the view itself.
pub(in crate::webview) trait NativeView {
    /// The view's `WKWebView`.
    fn webview(&self) -> Retained<WKWebView>;
    /// Makes the view the first responder.
    fn focus(&self) -> Result<(), HostError>;
    /// Moves first responder off the view, to the app's parent where possible.
    fn blur(&self) -> Result<(), HostError>;
}

pub(in crate::webview) type CallbackTarget = (u64, u64);

pub(in crate::webview) struct SystemCallbacks {
    pub(in crate::webview) views: HashMap<CallbackTarget, SystemCallbackState>,
    pub(in crate::webview) wake: Waker,
    #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
    pub(in crate::webview) lifetime_sequence: u64,
    #[cfg(test)]
    pub(in crate::webview) liveness_checks: Cell<usize>,
}

impl SystemCallbacks {
    pub(in crate::webview) fn new(wake: Waker) -> Self {
        Self {
            views: HashMap::new(),
            wake,
            #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
            lifetime_sequence: 0,
            #[cfg(test)]
            liveness_checks: Cell::new(0),
        }
    }
}

#[derive(Default)]
pub(in crate::webview) struct SystemCallbackState {
    #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
    pub(in crate::webview) automation: automation::ViewState,
    #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
    pub(in crate::webview) script_messages:
        std::rc::Weak<automation::script_messages::Registration>,
    pub(in crate::webview) observed_url: Option<String>,
    pub(in crate::webview) observed_navigation_state: Option<(bool, bool)>,
    pub(in crate::webview) observed_history: Option<HistorySnapshot>,
    /// Servo's pending-prompt state: navigation requests and page dialogs.
    pub(in crate::webview) prompts: explorerkit_embedder::ServoAdapterState,
    pub(in crate::webview) dialog: Option<dialogs::PendingDialog>,
    pub(in crate::webview) next_dialog: u64,
    pub(in crate::webview) navigation_decisions: HashMap<String, navigation::Decision>,
    pub(in crate::webview) next_navigation: u64,
    pub(in crate::webview) app_navigations: navigation::AppNavigations,
    pub(in crate::webview) events: VecDeque<HostEvent>,
    pub(in crate::webview) document_ready: bool,
    pub(in crate::webview) document_navigation_pending: bool,
    pub(in crate::webview) next_request: u64,
    pub(in crate::webview) pending: HashMap<String, u64>,
    #[cfg(target_os = "macos")]
    pub(in crate::webview) favicon_request: u64,
    #[cfg(target_os = "macos")]
    pub(in crate::webview) favicon_selection: favicon::Selection,
    #[cfg(target_os = "macos")]
    pub(in crate::webview) favicons: Option<favicon::IconState>,
}

impl SystemCallbackState {
    /// Ends favicon work for the current document. Only macOS loads favicons,
    /// through a private WebKit delegate; see `macos/favicon.rs`.
    #[cfg(target_os = "macos")]
    pub(in crate::webview) fn retire_favicons(&mut self, clear: bool) -> Vec<favicon::Pending> {
        if clear {
            if let Some(favicons) = &mut self.favicons {
                favicons.clear();
            }
        }
        self.favicon_request = self.favicon_request.wrapping_add(1);
        self.favicon_selection.retire()
    }

    pub(in crate::webview) fn retire_evaluations(&mut self, error: JavaScriptEvaluationErrorKind) {
        for (id, _) in self.pending.drain() {
            self.events.push_back(evaluation_event(id, Err(error)));
        }
    }
}

/// One native back-forward list reading, reported as `HistoryChanged`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::webview) struct HistorySnapshot {
    pub(in crate::webview) entries: Vec<String>,
    pub(in crate::webview) current: usize,
    pub(in crate::webview) can_go_back: bool,
    pub(in crate::webview) can_go_forward: bool,
}

#[derive(Clone)]
pub(in crate::webview) struct SystemCallbackSink {
    pub(in crate::webview) target: CallbackTarget,
    pub(in crate::webview) callbacks: Rc<RefCell<SystemCallbacks>>,
}

impl SystemCallbackSink {
    pub(in crate::webview) fn register(
        callbacks: Rc<RefCell<SystemCallbacks>>,
        webview: WebViewHandle,
        generation: u64,
    ) -> Self {
        let target = (webview.raw(), generation);
        {
            let mut registry = callbacks.borrow_mut();
            #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
            {
                registry.lifetime_sequence += 1;
                let born = registry.lifetime_sequence;
                let state = &mut registry.views.entry(target).or_default().automation;
                state.born = born;
                state.handle = Some(webview);
            }
            #[cfg(not(all(target_os = "macos", feature = "macos-webkit-automation")))]
            registry.views.entry(target).or_default();
        }
        Self { target, callbacks }
    }

    #[cfg(test)]
    pub(in crate::webview) fn register_raw(
        callbacks: Rc<RefCell<SystemCallbacks>>,
        webview: u64,
        generation: u64,
    ) -> Self {
        let target = (webview, generation);
        callbacks.borrow_mut().views.entry(target).or_default();
        Self { target, callbacks }
    }

    pub(in crate::webview) fn wake(&self) {
        let wake = self.callbacks.borrow().wake.clone();
        wake();
    }

    pub(in crate::webview) fn publish(
        &self,
        update: impl FnOnce(&mut SystemCallbackState) -> bool,
    ) {
        {
            let mut callbacks = self.callbacks.borrow_mut();
            let Some(state) = callbacks.views.get_mut(&self.target) else {
                return;
            };
            if !update(state) {
                return;
            }
        }
        self.wake();
    }

    pub(in crate::webview) fn push(&self, event: HostEvent) {
        self.publish(|state| {
            state.events.push_back(event);
            true
        });
    }

    pub(in crate::webview) fn document_committed(&self) {
        #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
        automation::script_messages::retire(self, "script message document changed");
        #[cfg(target_os = "macos")]
        let mut pending = Vec::new();
        self.publish(|state| {
            state.document_ready = true;
            state.document_navigation_pending = false;
            #[cfg(target_os = "macos")]
            {
                pending = state.retire_favicons(false);
            }
            state.events.push_back(HostEvent::LoadStatusChanged {
                status: LoadStatusKind::HeadParsed,
            });
            #[cfg(target_os = "macos")]
            if let Some(favicons) = &mut state.favicons {
                let favicon = favicons.observe(true, true);
                state
                    .events
                    .push_back(HostEvent::FaviconChanged { favicon });
            }
            // Completion linearizes when it enters this queue. Already finalized
            // results stay before HeadParsed, including across a same-URL reload.
            state.retire_evaluations(JavaScriptEvaluationErrorKind::DocumentNotFound);
            true
        });
        #[cfg(target_os = "macos")]
        favicon::decline(pending);
    }

    pub(in crate::webview) fn load_started(&self) {
        self.push(HostEvent::LoadStatusChanged {
            status: LoadStatusKind::Started,
        });
    }

    pub(in crate::webview) fn load_completed(&self) {
        self.push(HostEvent::LoadStatusChanged {
            status: LoadStatusKind::Complete,
        });
    }

    /// A navigation failed before it committed a document.
    pub(in crate::webview) fn load_failed(&self, url: Option<String>, code: i32, message: String) {
        self.push(HostEvent::Error { url, code, message });
    }

    pub(in crate::webview) fn history_observed(&self, history: HistorySnapshot) {
        self.publish(|state| {
            if state.observed_history.as_ref() == Some(&history) {
                return false;
            }
            if state.observed_history.is_none() && history.entries.is_empty() {
                // Seed the empty reading a fresh view gives at attach.
                state.observed_history = Some(history);
                return false;
            }
            state.events.push_back(HostEvent::HistoryChanged {
                entries: history.entries.clone(),
                current: history.current,
                can_go_back: history.can_go_back,
                can_go_forward: history.can_go_forward,
            });
            state.observed_history = Some(history);
            true
        });
    }

    pub(in crate::webview) fn process_terminated(&self) {
        navigation::retire(self, true);
        #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
        automation::script_messages::retire(self, "script message process terminated");
        dialogs::retire(self);
        #[cfg(target_os = "macos")]
        let mut pending = Vec::new();
        self.publish(|state| {
            state.document_ready = false;
            #[cfg(target_os = "macos")]
            {
                pending = state.retire_favicons(true);
            }
            state.events.push_back(HostEvent::Crashed {
                url: None,
                reason: "WebKit web content process terminated".to_owned(),
                backtrace: None,
            });
            state.retire_evaluations(JavaScriptEvaluationErrorKind::InternalError);
            true
        });
        #[cfg(target_os = "macos")]
        favicon::decline(pending);
    }

    pub(in crate::webview) fn begin_evaluation(&self, id: &str) -> Result<Option<u64>, HostError> {
        let mut callbacks = self.callbacks.borrow_mut();
        let state = callbacks
            .views
            .get_mut(&self.target)
            .ok_or_else(|| HostError::new("system webview lifetime is no longer live"))?;
        if id.trim().is_empty() {
            return Err(HostError::new("JavaScript evaluation id must not be empty"));
        }
        if state.pending.contains_key(id) {
            return Err(HostError::new(format!(
                "JavaScript evaluation {id} is already pending in this webview"
            )));
        }
        if !state.document_ready {
            state.events.push_back(evaluation_event(
                id,
                Err(JavaScriptEvaluationErrorKind::WebViewNotReady),
            ));
            drop(callbacks);
            self.wake();
            return Ok(None);
        }
        state.next_request = state
            .next_request
            .checked_add(1)
            .ok_or_else(|| HostError::new("JavaScript evaluation token space exhausted"))?;
        let token = state.next_request;
        state.pending.insert(id.to_owned(), token);
        Ok(Some(token))
    }

    pub(in crate::webview) fn complete_evaluation(
        &self,
        id: &str,
        token: u64,
        result: Result<String, NativeEvaluationError>,
    ) {
        #[cfg(target_os = "macos")]
        let mut pending = Vec::new();
        self.publish(|state| {
            // Commit/process retirement removes every old token. Check before any
            // state change: even an old process error must not invalidate a new read.
            if state.pending.get(id) != Some(&token) {
                return false;
            }
            match result {
                Err(
                    NativeEvaluationError::ProcessTerminated
                    | NativeEvaluationError::ViewInvalidated,
                ) => {
                    state.document_ready = false;
                    #[cfg(target_os = "macos")]
                    {
                        pending = state.retire_favicons(true);
                    }
                    state.retire_evaluations(JavaScriptEvaluationErrorKind::InternalError);
                }
                result => {
                    state.pending.remove(id);
                    state.events.push_back(evaluation_event(
                        id,
                        result.map_err(|error| match error {
                            NativeEvaluationError::Result(error) => error,
                            _ => unreachable!("lifetime errors handled above"),
                        }),
                    ));
                }
            }
            true
        });
        #[cfg(target_os = "macos")]
        favicon::decline(pending);
    }

    /// Runs before every app or mouse back, forward, load or reload:
    /// goBack/goForward may update currentItem synchronously, before WebKit
    /// calls the navigation policy delegate. Preserve the departing identity.
    pub(in crate::webview) fn navigation_requested(&self) {
        // Capture silent same-document aliases before policy guards the departing page.
        #[cfg(target_os = "macos")]
        self.observe_favicon_history();
        if let Some(state) = self.callbacks.borrow_mut().views.get_mut(&self.target) {
            // Do not infer same-document lineage from a list change between
            // navigation policy and commit. A failed provisional navigation can
            // leave this conservative guard set until the next real commit.
            state.document_navigation_pending = true;
        }
    }

    pub(in crate::webview) fn native_state_observed(
        &self,
        url: Option<String>,
        navigation: (bool, bool),
    ) {
        #[cfg(target_os = "macos")]
        self.observe_favicon_history();
        self.publish(|state| {
            // A nil URL after process termination must not hide queued results.
            if let Some(url) = url {
                state.observed_url = Some(url);
            }
            state.observed_navigation_state = Some(navigation);
            true
        });
    }

    pub(in crate::webview) fn drain(&self) -> Vec<HostEvent> {
        self.callbacks
            .borrow_mut()
            .views
            .get_mut(&self.target)
            .map(|state| state.events.drain(..).collect())
            .unwrap_or_default()
    }

    pub(in crate::webview) fn clear(&self) {
        if let Some(state) = self.callbacks.borrow_mut().views.get_mut(&self.target) {
            state.events.clear();
        }
    }

    pub(in crate::webview) fn invalidate(&self) {
        navigation::retire(self, false);
        #[cfg(all(target_os = "macos", feature = "macos-webkit-automation"))]
        automation::script_messages::retire(self, "script message view retired");
        dialogs::retire(self);
        let previous = self.callbacks.borrow_mut().views.remove(&self.target);
        #[cfg(target_os = "macos")]
        if let Some(mut previous) = previous {
            favicon::decline(previous.favicon_selection.retire());
        }
        #[cfg(not(target_os = "macos"))]
        drop(previous);
    }

    pub(in crate::webview) fn is_live(&self) -> bool {
        let callbacks = self.callbacks.borrow();
        #[cfg(test)]
        callbacks
            .liveness_checks
            .set(callbacks.liveness_checks.get() + 1);
        callbacks.views.contains_key(&self.target)
    }
}

/// One system view's engine state. `V` is the platform's native view; the
/// platform shell owns this state alongside its own.
pub(in crate::webview) struct SystemViewState<V> {
    pub(in crate::webview) generation: u64,
    pub(in crate::webview) navigation: Option<navigation::Registration>,
    pub(in crate::webview) observation: Option<observation::Registration>,
    pub(in crate::webview) webview: Option<V>,
    pub(in crate::webview) pending_commands: VecDeque<WebViewCommand>,
    pub(in crate::webview) viewport: Option<SurfaceViewport>,
    pub(in crate::webview) last_url: Option<String>,
    pub(in crate::webview) last_navigation_state: Option<(bool, bool)>,
    pub(in crate::webview) capture: Option<site_data::Capture>,
}

impl<V: NativeView> SystemViewState<V> {
    pub(in crate::webview) fn new(generation: u64) -> Self {
        Self {
            generation,
            navigation: None,
            observation: None,
            webview: None,
            pending_commands: VecDeque::new(),
            viewport: None,
            last_url: None,
            last_navigation_state: None,
            capture: None,
        }
    }

    /// Runs `command` now, or queues it until the view can take it.
    pub(in crate::webview) fn dispatch(
        &mut self,
        sink: &SystemCallbackSink,
        command: &WebViewCommand,
    ) -> Result<Vec<HostEvent>, HostError> {
        if matches!(command, WebViewCommand::StopLoading) && self.webview.is_none() {
            return Err(HostError::new("system WebView has no native view yet"));
        }
        if should_queue_system_command(self.webview.is_some(), self.viewport.is_some(), command) {
            self.pending_commands.push_back(command.clone());
            return Ok(Vec::new());
        }
        let native = self
            .webview
            .as_ref()
            .expect("an attached system view has a native webview");
        let mut events = apply_system_command(native, sink, command)?;
        events.extend(self.collect_updates(sink));
        Ok(events)
    }

    /// Drains the view's callback events and adds URL and navigation-state
    /// changes since the last drain.
    pub(in crate::webview) fn collect_updates(
        &mut self,
        sink: &SystemCallbackSink,
    ) -> Vec<HostEvent> {
        let mut events = sink.drain();
        let (url, navigation_state) = sink
            .callbacks
            .borrow()
            .views
            .get(&sink.target)
            .map(|state| (state.observed_url.clone(), state.observed_navigation_state))
            .unwrap_or_default();
        if self.capture.as_mut().is_some_and(site_data::Capture::pump) {
            self.capture.take();
        }
        // Diff the latest native observation at drain time, preserving burst coalescing
        // and queued-result order without state or history reads from WebKit.
        if let Some(url) = url {
            if self.last_url.as_deref() != Some(url.as_str()) {
                self.last_url = Some(url.clone());
                events.push(HostEvent::UrlChanged { url });
            }
        }

        if let Some(navigation_state) = navigation_state {
            if self.last_navigation_state != Some(navigation_state) {
                self.last_navigation_state = Some(navigation_state);
                events.push(HostEvent::NavigationStateChanged {
                    can_go_back: navigation_state.0,
                    can_go_forward: navigation_state.1,
                });
            }
        }
        events
    }
}

/// A configuration for a new root view: the shared context's, or a new one
/// with the app's named data store where WebKit offers them. The caller adds
/// platform settings and records the context with [`remember_context`].
pub(in crate::webview) fn new_configuration(
    context: &Option<SystemWebViewContext>,
    data_store_identifier: [u8; 16],
    inactive_scheduling_policy: Option<WKInactiveSchedulingPolicy>,
) -> Result<Retained<WKWebViewConfiguration>, HostError> {
    let configuration = match context {
        Some(context) => context.configuration(),
        None => {
            let mtm =
                MainThreadMarker::new().ok_or_else(|| HostError::new("main thread required"))?;
            // SAFETY: A new configuration on the main thread.
            let configuration = unsafe { WKWebViewConfiguration::new(mtm) };
            // The app's named website data store, where the system has them.
            if configuration::named_stores_available() {
                let identifier = objc2_foundation::NSUUID::from_bytes(data_store_identifier);
                // SAFETY: Public WebKit API on the main thread (macOS 14 or later).
                unsafe {
                    configuration.setWebsiteDataStore(&WKWebsiteDataStore::dataStoreForIdentifier(
                        &identifier,
                        mtm,
                    ));
                }
            }
            configuration
        }
    };
    if let Some(policy) = inactive_scheduling_policy {
        // SAFETY: Creation checks availability. The configuration belongs to the main thread.
        unsafe {
            configuration
                .preferences()
                .setInactiveSchedulingPolicy(policy)
        };
    }
    Ok(configuration)
}

/// Shares the first root view's process pool and data store with later ones.
pub(in crate::webview) fn remember_context(
    context: &mut Option<SystemWebViewContext>,
    view: &WKWebView,
) {
    if context.is_none() {
        // SAFETY: The view was created on the main thread.
        let configuration = unsafe { view.configuration() };
        *context = Some(SystemWebViewContext::from_configuration(&configuration));
    }
}

pub(in crate::webview) fn should_queue_system_command(
    has_native_view: bool,
    has_surface: bool,
    command: &WebViewCommand,
) -> bool {
    !has_native_view
        || !has_surface && matches!(command, WebViewCommand::Focus | WebViewCommand::Blur)
}

/// The URL WebKit would load for `url`, or an error when NSURL rejects it.
pub(in crate::webview) fn url(url: &str) -> Result<Retained<NSURL>, HostError> {
    NSURL::URLWithString(&NSString::from_str(url))
        .ok_or_else(|| HostError::new(format!("WebKit cannot load the URL {url:?}")))
}

/// The NSURL to load and the app navigation to expect for it, which the caller
/// records with the navigation WebKit returns. A URL WebKit cannot load
/// requests no navigation.
pub(in crate::webview) fn expect_load(
    sink: &SystemCallbackSink,
    url: &str,
) -> Result<(Retained<NSURL>, navigation::AppNavigation), HostError> {
    let native = self::url(url)?;
    sink.navigation_requested();
    // WebKit reports the URL's absolute form in the navigation action.
    let reported = native
        .absoluteString()
        .map_or_else(|| url.to_owned(), |url| url.to_string());
    Ok((native, navigation::AppNavigation::Load(reported)))
}

pub(in crate::webview) fn apply_system_command(
    native: &impl NativeView,
    sink: &SystemCallbackSink,
    command: &WebViewCommand,
) -> Result<Vec<HostEvent>, HostError> {
    let event = match command {
        WebViewCommand::LoadUrl(request) => {
            let (url, expected) = expect_load(sink, &request.url)?;
            let request = NSURLRequest::requestWithURL(&url);
            // SAFETY: The retained view is used on its main thread.
            let started = unsafe { native.webview().loadRequest(&request) };
            navigation::expect_app_navigation(sink, expected, started.map(Retained::into_super));
            None
        }
        WebViewCommand::Reload => {
            sink.navigation_requested();
            // SAFETY: The retained view is used on its main thread.
            let started = unsafe { native.webview().reload() };
            navigation::expect_app_navigation(
                sink,
                navigation::AppNavigation::Reload,
                started.map(Retained::into_super),
            );
            None
        }
        WebViewCommand::StopLoading => {
            MainThreadMarker::new()
                .ok_or_else(|| HostError::new("system WebView must stop on the main thread"))?;
            // SAFETY: ExplorerKit retains this WKWebView and its delegates on the main thread.
            unsafe { native.webview().stopLoading() };
            None
        }
        WebViewCommand::GoBack => {
            sink.navigation_requested();
            // SAFETY: The retained view is used on its main thread.
            unsafe { native.webview().goBack() };
            None
        }
        WebViewCommand::GoForward => {
            sink.navigation_requested();
            // SAFETY: The retained view is used on its main thread.
            unsafe { native.webview().goForward() };
            None
        }
        WebViewCommand::Focus => {
            native.focus()?;
            Some(HostEvent::FocusChanged { is_focused: true })
        }
        WebViewCommand::Blur => {
            native.blur()?;
            Some(HostEvent::FocusChanged { is_focused: false })
        }
    };
    Ok(event.into_iter().collect())
}
