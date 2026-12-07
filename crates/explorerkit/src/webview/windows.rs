//! Standalone WebView2 pages hosted by an app-owned Win32 message loop.

use std::{cell::RefCell, collections::HashMap, num::NonZeroIsize, path::PathBuf, rc::Rc};

use ::windows::Win32::{
    Foundation::HWND,
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowThreadProcessId, SetWindowPos, SWP_NOACTIVATE,
        SWP_NOZORDER, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
    },
};
use raw_window_handle::{RawWindowHandle, Win32WindowHandle, WindowHandle};
use wry::{
    NewWindowResponse, PermissionResponse, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows,
};

use crate::{
    events::PopupRequestPolicy,
    host::{Host, HostError},
    input::HostInputEvent,
    runtime::SessionHandle,
    webview::{WebViewCommand, WebViewHandle},
    HostEvent, HostSurface, SurfaceSize, SurfaceViewport,
};

/// Creates WebView2 children on the thread that owns the supplied parent windows.
/// The application pumps Win32 messages and calls Runtime updates to drain native events.
pub struct WindowsWebView2Host {
    parent: Box<ParentResolver>,
    views: HashMap<WebViewHandle, Page>,
    context: WebContext,
}

type ParentResolver = dyn Fn(&HostSurface) -> Option<NonZeroIsize>;

#[derive(Default)]
struct Page {
    native: Option<MountedPage>,
    pending_url: Option<String>,
    events: Rc<RefCell<Vec<HostEvent>>>,
    viewport: Option<SurfaceViewport>,
}

fn error(message: impl std::fmt::Display) -> HostError {
    HostError::new(message.to_string())
}

// Drop the controller before destroying its parent. If Wry creates a child
// and subsequently fails to create the controller, dropping Mount removes it.
struct MountedPage {
    webview: WebView,
    mount: Mount,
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
            views: HashMap::new(),
            context: WebContext::new(Some(folder)),
        })
    }

    fn page(&mut self, id: WebViewHandle) -> Result<&mut Page, HostError> {
        self.views
            .get_mut(&id)
            .ok_or_else(|| error("unknown WebView2 page"))
    }
}

impl Host for WindowsWebView2Host {
    fn create_webview(&mut self, _: SessionHandle, id: WebViewHandle) -> Result<(), HostError> {
        self.views.insert(id, Page::default());
        Ok(())
    }

    fn destroy_webview(&mut self, id: WebViewHandle) -> Result<(), HostError> {
        self.views
            .remove(&id)
            .map(drop)
            .ok_or_else(|| error("unknown WebView2 page"))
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
        // STATIC provides an SDK-owned Win32 child. Only this child is
        // subclassed by Wry, so dropping it cannot disturb a sibling view.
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
        let raw =
            NonZeroIsize::new(mount.0 .0 as isize).ok_or_else(|| error("null mount window"))?;
        let parent = unsafe {
            WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(raw)))
        };
        // Report unusable storage to the app before WebView2 can display a
        // modal initialization error inside the host's message loop.
        if let Some(directory) = self.context.data_directory() {
            std::fs::create_dir_all(directory).map_err(error)?;
        }
        let events = Rc::new(RefCell::new(Vec::new()));
        let titles = Rc::clone(&events);
        let mut builder = WebViewBuilder::new_with_web_context(&mut self.context)
            .with_focused(false)
            .with_additional_browser_args("")
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_permission_handler(|_| PermissionResponse::Deny)
            .with_document_title_changed_handler(move |title| {
                titles
                    .borrow_mut()
                    .push(HostEvent::PageTitleChanged { title: Some(title) })
            });
        if let Some(url) = &page.pending_url {
            builder = builder.with_url(url);
        }
        let webview = builder.build(&parent).map_err(error)?;
        page.native = Some(MountedPage { webview, mount });
        page.pending_url = None;
        page.events = events;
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
        let mount = &page
            .native
            .as_ref()
            .ok_or_else(|| error("WebView2 page is unattached"))?
            .mount;
        let (x, y, width, height) = bounds(viewport)?;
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
                native.webview.load_url(&request.url).map_err(error)?
            }
            (WebViewCommand::LoadUrl(request), None) => {
                page.pending_url = Some(request.url.clone())
            }
            (WebViewCommand::Focus, Some(native)) => native.webview.focus().map_err(error)?,
            _ => return Err(error("unsupported WebView2 command for this page")),
        }
        Ok(vec![])
    }

    fn synthesize_webview_command_events(&self) -> bool {
        false
    }

    fn perform_updates(&mut self, id: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        Ok(std::mem::take(&mut *self.page(id)?.events.borrow_mut()))
    }

    fn observe_webview_events(
        &mut self,
        _: WebViewHandle,
        _: &[HostEvent],
    ) -> Result<(), HostError> {
        Ok(())
    }
}
