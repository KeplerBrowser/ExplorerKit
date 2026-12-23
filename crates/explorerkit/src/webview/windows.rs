//! Standalone WebView2 pages hosted by an app-owned Win32 message loop.

mod accelerators;
mod composition;
mod decisions;
#[cfg(any(feature = "find", feature = "password-autofill"))]
mod devtools;
mod evergreen;
#[cfg(feature = "find")]
mod find;
mod native;
mod observations;
#[cfg(feature = "password-autofill")]
mod password;
#[cfg(all(test, feature = "password-autofill", feature = "password-autosave"))]
mod password_tests;
mod stores;

pub use accelerators::WindowsAcceleratorKey;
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
use stores::{Clear, Profile, Store};
use webview2_com::Microsoft::Web::WebView2::Win32::*;

use crate::{
    events::PopupRequestPolicy,
    host::{Host, HostError, WebViewRegistrar},
    input::HostInputEvent,
    runtime::SessionHandle,
    webview::{WebViewCommand, WebViewHandle},
    HostEvent, HostSurface, SurfaceSize, SurfaceViewport,
};

/// Selects a password manager for every page on one WebView2 host.
#[cfg(any(feature = "password-autosave", feature = "password-autofill"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsPasswordManager {
    /// Enable native password autosave. WebView2 owns suggestions and Save or Update prompts.
    #[cfg(feature = "password-autosave")]
    WebView2,
    /// Reserve a separate profile for manual Fill through `Runtime::request_password_autofill`.
    /// The app owns account selection, storage and consent.
    #[cfg(feature = "password-autofill")]
    Host,
}

/// Hosts WebView2 on the thread that owns the supplied parent windows.
/// Pages use child windows unless you opt into [composition](Self::with_composition).
/// The application pumps Win32 messages and calls Runtime updates to drain native events.
pub struct WindowsWebView2Host {
    parent: Box<ParentResolver>,
    composition: Option<composition::Targets>,
    system_user_agent: super::UserAgent,
    accelerator_handler: Option<Rc<accelerators::Handler>>,
    download_handler: Option<ICoreWebView2DownloadStartingEventHandler>,
    #[cfg(any(feature = "password-autosave", feature = "password-autofill"))]
    password_manager: Option<WindowsPasswordManager>,
    #[cfg(feature = "password-autofill")]
    password_profiles: HashMap<WebsiteStoreId, crate::passwords::PasswordProfile>,
    #[cfg(all(test, feature = "password-autofill", feature = "password-autosave"))]
    test_core: Option<Rc<std::cell::RefCell<Option<ICoreWebView2>>>>,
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
    #[cfg(feature = "password-autofill")]
    passwords: Option<crate::passwords::PasswordProfile>,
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
    #[cfg(feature = "password-autofill")]
    _provider: Option<Rc<crate::passwords::Attachment>>,
    #[cfg(feature = "password-autofill")]
    password: Option<Rc<password::Session>>,
    #[cfg(feature = "find")]
    find: Rc<find::Document>,
    decisions: Rc<Decisions>,
    core: ICoreWebView2,
    presentation: Presentation,
}

enum Presentation {
    Window(Controller, Mount),
    Visual(composition::Visual),
}

impl Presentation {
    fn controller(&self) -> &ICoreWebView2Controller {
        match self {
            Self::Window(controller, _) => &controller.0,
            Self::Visual(page) => &page.controller.0,
        }
    }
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
            composition: None,
            system_user_agent: Default::default(),
            accelerator_handler: None,
            download_handler: None,
            #[cfg(any(feature = "password-autosave", feature = "password-autofill"))]
            password_manager: None,
            #[cfg(feature = "password-autofill")]
            password_profiles: HashMap::new(),
            #[cfg(all(test, feature = "password-autofill", feature = "password-autosave"))]
            test_core: None,
            views: HashMap::new(),
            registrar: None,
            folder,
            clears: Vec::new(),
            environment: None,
            _apartment: Apartment::enter()?,
        })
    }

    /// Render pages in the lower DirectComposition target of each resolved HWND.
    /// The app owns hit testing and sends page-local physical mouse input through
    /// `Runtime::dispatch_input_event`. Newer attachments paint above older ones.
    /// Attachment fails if the target or composition controller is unavailable.
    pub fn with_composition(mut self) -> Self {
        self.composition = Some(composition::Targets::default());
        self
    }

    /// Use separate persistent profiles for the selected password manager, including
    /// for unnamed pages. Switching modes also switches cookies and other site data.
    /// Omit this option to preserve existing profiles and native settings.
    ///
    /// Keep these profiles exclusive to this host policy. WebView2 can still suggest
    /// previously saved passwords when autosave is off. ExplorerKit never migrates
    /// or enumerates saved passwords and leaves general autofill unchanged.
    #[cfg(any(feature = "password-autosave", feature = "password-autofill"))]
    pub fn with_password_manager(mut self, manager: WindowsPasswordManager) -> Self {
        self.password_manager = Some(manager);
        self
    }

    /// Reserve an isolated WebView2 profile for an opted-in named store.
    /// A host-wide password manager cannot be combined with per-store providers.
    /// Keep a clone of the profile for account selection.
    #[cfg(feature = "password-autofill")]
    pub fn with_password_profile(
        mut self,
        profile: crate::passwords::PasswordProfile,
    ) -> Result<Self, crate::passwords::PasswordError> {
        if self.password_manager.is_some() || self.password_profiles.contains_key(&profile.store())
        {
            return Err(crate::passwords::PasswordError::Conflict);
        }
        self.password_profiles.insert(profile.store(), profile);
        Ok(self)
    }

    /// Asks the host on the UI thread whether to consume an initial WebView2
    /// accelerator keydown in the focused view. Works in both hosting modes.
    ///
    /// Return `true` to consume the press, including repeats delivered to that
    /// controller. Return `false` to leave WebView2's default behavior intact.
    /// Match all modifiers so a Ctrl binding leaves Ctrl+Alt (including AltGr)
    /// available for text input.
    ///
    /// Decide immediately. Post actions and focus changes to the host's UI
    /// loop for after the callback returns. Do not reenter Runtime or pump
    /// messages here. Once focus moves, the new target owns further input.
    pub fn with_accelerator_handler(
        mut self,
        handler: impl Fn(WebViewHandle, WindowsAcceleratorKey) -> bool + 'static,
    ) -> Self {
        self.accelerator_handler = Some(Rc::new(handler));
        self
    }

    /// Sets the user agent before each WebView2 page navigates. Invalid values
    /// fail on attachment. An override can clear User-Agent Client Hints and
    /// affect workers shared with other views.
    pub fn with_system_user_agent(mut self, value: super::UserAgent) -> Self {
        self.system_user_agent = value;
        self
    }

    /// Receives each original WebView2 `DownloadStarting` event on the UI thread
    /// in both windowed and composition modes. Do not reenter Runtime.
    ///
    /// Downloads start cancelled with the default dialog suppressed. To decide
    /// later, call `GetDeferral` before returning and retain the event arguments.
    /// Read the source URI from `DownloadOperation` and the suggested path from
    /// `ResultFilePath`. To accept, call `SetResultFilePath` and `SetCancel(false)`.
    /// Complete each deferral once, including on decline or shutdown.
    ///
    /// Use the event's `DownloadOperation` for progress, cancellation and state
    /// changes. Remove your handlers and release COM references on the UI thread
    /// before dropping the host.
    pub fn with_download_handler(
        mut self,
        handler: ICoreWebView2DownloadStartingEventHandler,
    ) -> Self {
        self.download_handler = Some(handler);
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
        #[cfg(feature = "password-autofill")]
        for id in ids {
            if let Some(password) = self
                .views
                .get(id)
                .and_then(|page| page.native.as_ref())
                .and_then(|native| native.password.as_ref())
            {
                password.update();
            }
        }
        Ok(ids
            .iter()
            .filter(|id| self.views.contains_key(id))
            .map(|id| (*id, Ok(self.views[id].observations.events.take())))
            .collect())
    }
    fn create_webview(
        &mut self,
        session: SessionHandle,
        id: WebViewHandle,
    ) -> Result<(), HostError> {
        self.create_webview_with_store(session, id, None)
    }

    fn create_webview_with_store(
        &mut self,
        _: SessionHandle,
        id: WebViewHandle,
        store: Option<WebsiteStoreId>,
    ) -> Result<(), HostError> {
        #[cfg(feature = "password-autofill")]
        if self.password_manager.is_some() && !self.password_profiles.is_empty() {
            return Err(error("conflicting password providers"));
        }
        #[cfg(feature = "password-autofill")]
        let passwords = store.and_then(|id| self.password_profiles.get(&id).cloned());
        let store = Profile::for_host(self, store)
            .map(|profile| Store::open(self.store_environment()?, profile))
            .transpose()
            .map_err(|e| HostError::site_data(e.kind))?;
        self.views.retain(|_, page| !page.observations.closed.get());
        self.views.insert(
            id,
            Page {
                store,
                #[cfg(feature = "password-autofill")]
                passwords,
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
        #[cfg(feature = "password-autofill")]
        if self.password_manager.is_some() && !self.password_profiles.is_empty() {
            return Err(SiteDataError::admission(SiteDataErrorKind::InvalidInput));
        }
        let profile = Profile::for_host(self, Some(store)).expect("explicit store is named");
        let composition = self.composition.is_some();
        let (clear, operation) = Clear::start(self.store_environment()?, profile, composition)?;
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
        let parent = HWND(hwnd.get() as _);
        let presentation = if let Some(targets) = &mut self.composition {
            let visual = targets.open(parent, &env, page.store.as_ref())?;
            Presentation::Visual(visual)
        } else {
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
                        Some(parent),
                        None,
                        None,
                        None,
                    )
                }
                .map_err(error)?,
            );
            let controller = Controller::open(&env, mount.0, page.store.as_ref())?;
            Presentation::Window(controller, mount)
        };
        let core = unsafe { presentation.controller().CoreWebView2() }.map_err(error)?;
        if let Some(store) = &page.store {
            let _profile = store
                .verify(&core)
                .map_err(|e| HostError::site_data(e.kind))?;
            #[cfg(any(feature = "password-autosave", feature = "password-autofill"))]
            if let Some(manager) = self.password_manager {
                manager.configure(&_profile, &core)?;
            }
            #[cfg(feature = "password-autofill")]
            if page.passwords.is_some() {
                WindowsPasswordManager::Host.configure(&_profile, &core)?;
            }
        }
        native::configure_user_agent(&core, &self.system_user_agent)?;
        match &presentation {
            Presentation::Window(controller, _) => controller.resize(width, height)?,
            Presentation::Visual(visual) => visual.place(x, y, width, height)?,
        }
        native::install_policies(&core, self.download_handler.clone()).map_err(error)?;
        #[cfg(feature = "find")]
        let find = Rc::new(find::Document::default());
        #[cfg(any(feature = "find", feature = "password-autofill"))]
        let contexts = Rc::new(devtools::Contexts::default());
        #[cfg(feature = "password-autofill")]
        let password = (self.password_manager == Some(WindowsPasswordManager::Host)
            || page.passwords.is_some())
        .then(|| {
            let hwnd = match &presentation {
                Presentation::Window(_, mount) => mount.0,
                Presentation::Visual(_) => parent,
            };
            password::Session::new(id, presentation.controller(), hwnd, &core, contexts.clone())
        });
        let observations = Rc::new(Observations {
            #[cfg(feature = "find")]
            contexts,
            #[cfg(feature = "password-autofill")]
            password: password.as_ref().map(Rc::downgrade).unwrap_or_default(),
            #[cfg(feature = "find")]
            find: Rc::downgrade(&find),
            ..Observations::default()
        });
        if let Presentation::Visual(visual) = &presentation {
            observations
                .install_cursor(&visual.composition)
                .map_err(error)?;
        }
        let failure_page = observations.clone();
        let failed_controller = presentation.controller().clone();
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
        if let Some(handler) = &self.accelerator_handler {
            accelerators::install(
                presentation.controller(),
                id,
                observations.clone(),
                handler.clone(),
            )
            .map_err(error)?;
        }
        let mounted = MountedPage {
            #[cfg(feature = "password-autofill")]
            _provider: page.passwords.as_ref().map(|profile| {
                use ::windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};
                // SAFETY: The validated parent is owned by this UI thread.
                let window = unsafe { GetAncestor(parent, GA_ROOT) };
                let vault_window = profile.uses_builtin_vault().then_some(window);
                let session = Rc::downgrade(password.as_ref().expect("managed session"));
                profile.attach(
                    id,
                    crate::passwords::Target {
                        window: window.0 as isize,
                        recognize: {
                            let weak = session.clone();
                            Box::new(move || {
                                Ok(weak
                                    .upgrade()
                                    .ok_or(crate::passwords::PasswordError::Stale)?
                                    .request(vault_window))
                            })
                        },
                        pending: {
                            let weak = session.clone();
                            Box::new(move || weak.upgrade()?.pending_choice())
                        },
                        retire: Box::new(move || {
                            if let Some(session) = session.upgrade() {
                                session.retire();
                            }
                        }),
                    },
                )
            }),
            #[cfg(feature = "password-autofill")]
            password,
            #[cfg(feature = "find")]
            find,
            decisions,
            core,
            presentation,
        };
        unsafe { mounted.presentation.controller().SetIsVisible(true) }.map_err(error)?;
        #[cfg(all(test, feature = "password-autofill", feature = "password-autosave"))]
        if let Some(slot) = &self.test_core {
            slot.replace(Some(mounted.core.clone()));
        }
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
        match &native.presentation {
            Presentation::Window(controller, mount) => {
                unsafe {
                    SetWindowPos(
                        mount.0,
                        None,
                        x,
                        y,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                .map_err(error)?;
                controller.resize(width, height)?;
            }
            Presentation::Visual(page) => page.place(x, y, width, height)?,
        }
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
        id: WebViewHandle,
        event: &HostInputEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        let native = self
            .page(id)?
            .native
            .as_mut()
            .ok_or_else(|| error("WebView2 page is unattached"))?;
        let Presentation::Visual(page) = &mut native.presentation else {
            return Err(error("Win32 delivers input directly to the WebView2 child"));
        };
        let HostInputEvent::Pointer(pointer) = event else {
            return Err(error(
                "WebView2 composition accepts only forwarded mouse input",
            ));
        };
        page.send(*pointer)?;
        Ok(vec![])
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

    #[cfg(feature = "password-autofill")]
    fn request_password_autofill(
        &mut self,
        id: WebViewHandle,
    ) -> Result<crate::PasswordAutofillFuture, HostError> {
        use crate::PasswordAutofillError as Error;
        if self.password_manager != Some(WindowsPasswordManager::Host) {
            return Ok(Box::pin(std::future::ready(Err(Error::Unsupported))));
        }
        let Some(session) = self
            .page(id)?
            .native
            .as_ref()
            .and_then(|page| page.password.as_ref())
        else {
            return Ok(Box::pin(std::future::ready(Err(Error::NotReady))));
        };
        Ok(session.request(None))
    }

    #[cfg(all(feature = "password-autofill", feature = "password-autosave"))]
    fn set_password_save_delegate(
        &mut self,
        id: WebViewHandle,
        delegate: Option<Rc<dyn crate::PasswordSaveDelegate>>,
    ) -> Result<(), crate::PasswordSaveError> {
        use crate::PasswordSaveError as Error;
        if self.password_manager != Some(WindowsPasswordManager::Host) {
            return Err(Error::Unsupported);
        }
        let page = self.views.get(&id).ok_or(Error::UnknownWebView)?;
        let session = page
            .native
            .as_ref()
            .and_then(|native| native.password.as_ref())
            .ok_or(Error::NotReady)?;
        session.set_delegate(delegate);
        Ok(())
    }

    #[cfg(feature = "find")]
    fn find(
        &mut self,
        id: WebViewHandle,
        action: crate::FindAction,
    ) -> Result<crate::FindRequest, HostError> {
        if let Some(native) = &self.page(id)?.native {
            if let Some(session) = native.find.borrow().as_ref() {
                return Ok(session.submit(action));
            }
        }
        Ok(Box::pin(std::future::ready(Err(
            crate::FindError::NotReady,
        ))))
    }

    fn dispatch_webview_command(
        &mut self,
        id: WebViewHandle,
        command: &WebViewCommand,
    ) -> Result<Vec<HostEvent>, HostError> {
        let page = self.page(id)?;
        #[cfg(feature = "password-autofill")]
        let navigation = page
            .native
            .as_ref()
            .and_then(|native| native.password.as_ref())
            .filter(|session| session.before_command(command));
        #[cfg(feature = "find")]
        if super::find::navigates(command) {
            if let Some(native) = &page.native {
                if let Some(session) = native.find.borrow().as_ref() {
                    drop(session.submit(crate::FindAction::Clear));
                }
            }
        }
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
                page.observations.document.take();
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
                    .presentation
                    .controller()
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            }
            .map_err(error)?,
        }
        #[cfg(feature = "password-autofill")]
        if let Some(session) = navigation {
            session.navigation_queued();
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
