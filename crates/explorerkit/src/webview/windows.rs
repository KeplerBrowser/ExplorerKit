//! Standalone WebView2 pages hosted by an app-owned Win32 message loop.

mod decisions;
mod evergreen;
mod native;
mod observations;
mod stores;

pub use evergreen::{ensure_webview2_runtime, is_webview2_runtime_installed};

use std::{collections::HashMap, num::NonZeroIsize, path::PathBuf, rc::Rc};

use crate::site_data::{SiteDataError, SiteDataErrorKind, SiteDataOperation, WebsiteStoreId};
use ::windows::Win32::{
    Foundation::HWND,
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowThreadProcessId, SetWindowPos, SWP_NOACTIVATE,
        SWP_NOZORDER, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
    },
};
use decisions::Decisions;
use native::{Apartment, Controller};
use observations::Observations;
use stores::{Clear, Store};
use webview2_com::Microsoft::Web::WebView2::Win32::*;

use crate::{
    events::PopupRequestPolicy,
    host::{Host, HostError, WebViewRegistrar},
    input::HostInputEvent,
    runtime::SessionHandle,
    webview::{WebViewCommand, WebViewHandle},
    HostEvent, HostSurface, SurfaceSize, SurfaceViewport,
};

/// Creates WebView2 children on the thread that owns the supplied parent windows.
/// The application pumps Win32 messages and calls Runtime updates to drain native events.
pub struct WindowsWebView2Host {
    parent: Box<ParentResolver>,
    system_user_agent: super::UserAgent,
    views: HashMap<WebViewHandle, Page>,
    registrar: Option<WebViewRegistrar>,
    folder: PathBuf,
    clears: Vec<Clear>,
    environment: Option<ICoreWebView2Environment>,
    // Declared last so every COM owner is released before CoUninitialize.
    _apartment: Apartment,
}

type ParentResolver = dyn Fn(&HostSurface) -> Option<NonZeroIsize>;

#[derive(Default)]
struct Page {
    native: Option<MountedPage>,
    // Drop the controller before releasing the shared store lock.
    store: Option<Store>,
    pending_url: Option<String>,
    observations: Rc<Observations>,
    viewport: Option<SurfaceViewport>,
}

fn error(message: impl std::fmt::Display) -> HostError {
    HostError::new(message.to_string())
}

struct MountedPage {
    decisions: Rc<Decisions>,
    core: ICoreWebView2,
    controller: Controller,
    mount: Mount,
}

impl Drop for MountedPage {
    fn drop(&mut self) {
        self.decisions.retire();
    }
}

struct Mount(HWND);

impl Drop for Mount {
    fn drop(&mut self) {
        // Created and released on the owning UI thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn bounds(viewport: SurfaceViewport) -> Result<(i32, i32, i32, i32), HostError> {
    let size = viewport.size;
    let fits = |origin: i32, extent: u32| {
        i32::try_from(extent)
            .ok()
            .and_then(|n| origin.checked_add(n))
            .is_some()
    };
    if size.width == 0
        || size.height == 0
        || !fits(viewport.origin.x, size.width)
        || !fits(viewport.origin.y, size.height)
    {
        return Err(error(
            "WebView2 requires nonempty bounds that fit a Win32 rectangle",
        ));
    }
    Ok((
        viewport.origin.x,
        viewport.origin.y,
        size.width as i32,
        size.height as i32,
    ))
}

impl WindowsWebView2Host {
    /// Resolves an app surface to its parent HWND at attachment. Keep the parent
    /// alive until destroy succeeds. Supply an absolute user-data directory for
    /// this host's ordinary pages. Create and drive the Runtime on the UI thread.
    pub fn new(
        parent: impl Fn(&HostSurface) -> Option<NonZeroIsize> + 'static,
        folder: PathBuf,
    ) -> Result<Self, HostError> {
        if !folder.is_absolute() {
            return Err(error("WebView2 requires an absolute user-data directory"));
        }
        Ok(Self {
            parent: Box::new(parent),
            system_user_agent: Default::default(),
            views: HashMap::new(),
            registrar: None,
            folder,
            clears: Vec::new(),
            environment: None,
            _apartment: Apartment::enter()?,
        })
    }

    /// Sets the user agent before each WebView2 page navigates. Invalid values
    /// fail on attachment. An override can clear User-Agent Client Hints and
    /// affect workers shared with other views.
    pub fn with_system_user_agent(mut self, value: super::UserAgent) -> Self {
        self.system_user_agent = value;
        self
    }

    fn store_environment(&mut self) -> Result<&ICoreWebView2Environment, SiteDataError> {
        if self.environment.is_none() {
            self.environment = Some(
                native::environment(&self.folder)
                    .map_err(|_| SiteDataError::admission(SiteDataErrorKind::NotReady))?,
            );
        }
        Ok(self.environment.as_ref().expect("initialized above"))
    }

    fn page(&mut self, id: WebViewHandle) -> Result<&mut Page, HostError> {
        self.views
            .get_mut(&id)
            .ok_or_else(|| error("unknown WebView2 page"))
    }
}

impl Host for WindowsWebView2Host {
    fn set_webview_registrar(&mut self, registrar: WebViewRegistrar) {
        self.registrar = Some(registrar);
    }

    fn shutdown(&mut self) -> Result<(), HostError> {
        self.views.clear();
        self.clears.clear();
        Ok(())
    }
    fn perform_all_updates(
        &mut self,
        ids: &[WebViewHandle],
    ) -> Result<Vec<(WebViewHandle, Result<Vec<HostEvent>, HostError>)>, HostError> {
        self.views.retain(|_, page| !page.observations.closed.get());
        self.clears.retain(|clear| !clear.finished());
        Ok(ids
            .iter()
            .filter(|id| self.views.contains_key(id))
            .map(|id| (*id, Ok(self.views[id].observations.events.take())))
            .collect())
    }
    fn create_webview(&mut self, _: SessionHandle, id: WebViewHandle) -> Result<(), HostError> {
        self.views.retain(|_, page| !page.observations.closed.get());
        self.views.insert(id, Page::default());
        Ok(())
    }

    fn create_webview_with_store(
        &mut self,
        session: SessionHandle,
        id: WebViewHandle,
        store: Option<WebsiteStoreId>,
    ) -> Result<(), HostError> {
        let Some(store) = store else {
            return self.create_webview(session, id);
        };
        let store = self
            .store_environment()
            .and_then(|env| Store::open(env, store))
            .map_err(|e| HostError::site_data(e.kind))?;
        self.views.retain(|_, page| !page.observations.closed.get());
        self.views.insert(
            id,
            Page {
                store: Some(store),
                ..Page::default()
            },
        );
        Ok(())
    }

    fn clear_website_data(
        &mut self,
        store: WebsiteStoreId,
    ) -> Result<SiteDataOperation<()>, SiteDataError> {
        self.views.retain(|_, page| !page.observations.closed.get());
        let (clear, operation) = Clear::start(self.store_environment()?, store)?;
        self.clears.push(clear);
        Ok(operation)
    }

    fn destroy_webview(&mut self, id: WebViewHandle) -> Result<(), HostError> {
        let page = self
            .views
            .remove(&id)
            .ok_or_else(|| error("unknown WebView2 page"))?;
        // Settle before releasing the controller. App destruction has no native Closed event.
        page.observations.closed.set(true);
        if let Some(native) = &page.native {
            native.decisions.retire();
            if let Some(registrar) = &self.registrar {
                for event in page.observations.events.take() {
                    if matches!(event, HostEvent::SimpleDialogDismissed { .. }) {
                        registrar.record_event(id, event);
                    }
                }
            }
        }
        Ok(())
    }

    fn attach_surface(
        &mut self,
        id: WebViewHandle,
        surface: &HostSurface,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.attach_surface_with_viewport(id, surface, SurfaceViewport::new(size, 1.0))
    }

    fn attach_surface_with_viewport(
        &mut self,
        id: WebViewHandle,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        let (x, y, width, height) = bounds(viewport)?;
        let hwnd = (self.parent)(surface).ok_or_else(|| error("surface has no Win32 parent"))?;
        // Both calls read thread identities. The resolver's HWND must belong to this thread.
        if unsafe { GetWindowThreadProcessId(HWND(hwnd.get() as _), None) }
            != unsafe { GetCurrentThreadId() }
        {
            return Err(error("invalid WebView2 parent or wrong UI thread"));
        }
        let page = self
            .views
            .get_mut(&id)
            .ok_or_else(|| error("unknown WebView2 page"))?;
        if page.native.is_some() {
            return Err(error("WebView2 page is already attached"));
        }
        let registrar = self
            .registrar
            .clone()
            .ok_or_else(|| error("WebView2 needs the Runtime registrar"))?;
        let env = match &self.environment {
            Some(env) => env.clone(),
            None => {
                let env = native::environment(&self.folder)?;
                self.environment = Some(env.clone());
                env
            }
        };
        // The controller and mount belong to the SDK. Sibling HWNDs belong to the app.
        let mount = Mount(
            unsafe {
                CreateWindowExW(
                    Default::default(),
                    ::windows::core::w!("STATIC"),
                    None,
                    WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_VISIBLE,
                    x,
                    y,
                    width,
                    height,
                    Some(HWND(hwnd.get() as _)),
                    None,
                    None,
                    None,
                )
            }
            .map_err(error)?,
        );
        let controller = Controller::open(&env, mount.0, page.store.as_ref())?;
        let core = unsafe { controller.0.CoreWebView2() }.map_err(error)?;
        if let Some(store) = &page.store {
            store
                .verify(&core)
                .map_err(|e| HostError::site_data(e.kind))?;
        }
        native::configure_user_agent(&core, &self.system_user_agent)?;
        controller.resize(width, height)?;
        native::install_policies(&core).map_err(error)?;
        let observations = Rc::new(Observations::default());
        let failure_page = observations.clone();
        let failed_controller = controller.0.clone();
        let failure_registrar = registrar.clone();
        let pending = Rc::new(std::cell::OnceCell::<std::rc::Weak<Decisions>>::new());
        let failed_decisions = pending.clone();
        let failed = std::cell::Cell::new(false);
        let fatal_close = Rc::new(move || {
            if !failed.replace(true) {
                let state = failed_decisions.get().and_then(std::rc::Weak::upgrade);
                failure_page.close(id, &failure_registrar, state.as_deref());
                let _ = unsafe { failed_controller.Close() };
            }
        });
        let decisions =
            Decisions::install(id, &core, &env, observations.events.clone(), fatal_close)?;
        let _ = pending.set(Rc::downgrade(&decisions));
        observations
            .install(&core, id, registrar, &decisions)
            .map_err(error)?;
        let mounted = MountedPage {
            decisions,
            core,
            controller,
            mount,
        };
        unsafe { mounted.controller.0.SetIsVisible(true) }.map_err(error)?;
        if let Some(url) = &page.pending_url {
            mounted.decisions.navigate(&mounted.core, url)?;
        }
        page.native = Some(mounted);
        page.pending_url = None;
        page.observations = observations;
        page.viewport = Some(viewport);
        Ok(vec![])
    }

    fn update_surface_viewport(
        &mut self,
        id: WebViewHandle,
        viewport: SurfaceViewport,
        _: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        let page = self.page(id)?;
        let native = page
            .native
            .as_ref()
            .ok_or_else(|| error("WebView2 page is unattached"))?;
        let (x, y, width, height) = bounds(viewport)?;
        unsafe {
            SetWindowPos(
                native.mount.0,
                None,
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .map_err(error)?;
        native.controller.resize(width, height)?;
        page.viewport = Some(viewport);
        Ok(vec![])
    }

    fn resize_surface(
        &mut self,
        id: WebViewHandle,
        size: SurfaceSize,
    ) -> Result<Vec<HostEvent>, HostError> {
        let old = self
            .page(id)?
            .viewport
            .ok_or_else(|| error("WebView2 page is unattached"))?;
        self.update_surface_viewport(id, old.with_size(size), old)
    }

    fn detach_surface(&mut self, _: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        Err(error(
            "retained WebView2 detach is unsupported; destroy the page before closing its parent",
        ))
    }

    fn dispatch_input_event(
        &mut self,
        _: WebViewHandle,
        _: &HostInputEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        Err(error("Win32 delivers input directly to the WebView2 child"))
    }

    fn set_popup_policy(
        &mut self,
        _: WebViewHandle,
        policy: PopupRequestPolicy,
    ) -> Result<Vec<HostEvent>, HostError> {
        match policy {
            PopupRequestPolicy::DefaultDeny => Ok(vec![]),
            _ => Err(error("managed WebView2 popups are unsupported")),
        }
    }

    fn dispatch_webview_command(
        &mut self,
        id: WebViewHandle,
        command: &WebViewCommand,
    ) -> Result<Vec<HostEvent>, HostError> {
        let page = self.page(id)?;
        match (command, &page.native) {
            (WebViewCommand::LoadUrl(request), Some(native)) => {
                native.decisions.navigate(&native.core, &request.url)?
            }
            (WebViewCommand::LoadUrl(request), None) => {
                page.pending_url = Some(request.url.clone())
            }
            (WebViewCommand::Blur, _) => {
                return Err(error(
                    "the app must move focus to another window to blur WebView2",
                ))
            }
            (_, None) => return Err(error("WebView2 page is unattached")),
            (WebViewCommand::Reload, Some(native)) => {
                unsafe { native.core.Reload() }.map_err(error)?
            }
            (WebViewCommand::StopLoading, Some(native)) => {
                unsafe { native.core.Stop() }.map_err(error)?
            }
            (WebViewCommand::GoBack, Some(native)) => {
                unsafe { native.core.GoBack() }.map_err(error)?
            }
            (WebViewCommand::GoForward, Some(native)) => {
                unsafe { native.core.GoForward() }.map_err(error)?
            }
            (WebViewCommand::Focus, Some(native)) => unsafe {
                native
                    .controller
                    .0
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            }
            .map_err(error)?,
        }
        Ok(vec![])
    }

    fn resolve_navigation_request(
        &mut self,
        id: WebViewHandle,
        request: &str,
        allow: bool,
    ) -> Result<Vec<HostEvent>, HostError> {
        let page = self.page(id)?;
        page.native
            .as_ref()
            .ok_or_else(|| error("WebView2 page is unattached"))?
            .decisions
            .resolve_navigation(request, allow)?;
        Ok(page.observations.events.take())
    }

    fn resolve_simple_dialog(
        &mut self,
        id: WebViewHandle,
        request: &str,
        confirmed: bool,
        value: Option<&str>,
    ) -> Result<Vec<HostEvent>, HostError> {
        let page = self.page(id)?;
        page.native
            .as_ref()
            .ok_or_else(|| error("WebView2 page is unattached"))?
            .decisions
            .resolve_dialog(request, confirmed, value)?;
        Ok(page.observations.events.take())
    }

    fn system_webview_is_loading(&mut self, id: WebViewHandle) -> Result<bool, HostError> {
        Ok(self.page(id)?.observations.loading.get().is_some())
    }

    fn synthesize_webview_command_events(&self) -> bool {
        false
    }

    fn perform_updates(&mut self, id: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        Ok(self.page(id)?.observations.events.take())
    }

    fn observe_webview_events(
        &mut self,
        _: WebViewHandle,
        _: &[HostEvent],
    ) -> Result<(), HostError> {
        Ok(())
    }
}
