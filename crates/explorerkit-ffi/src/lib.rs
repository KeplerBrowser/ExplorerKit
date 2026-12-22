//! ExplorerKitFFI: the C boundary native Apple adapters use to host ExplorerKit views.
//!
//! A runtime holds many views by handle. Each build compiles in the engines its Cargo features
//! name, `servo` and `system-webview`, and the app picks one per view. A view asking for an
//! engine the build lacks gets UNSUPPORTED. The boundary is
//! package-private: `include/ExplorerKitFFI.h` is its contract, and it
//! is not part of the public ExplorerKit Rust facade.

#![cfg(any(target_os = "macos", target_os = "ios"))]

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::fmt::Write as _;
use std::mem;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use explorerkit::events::HostEvent;
use explorerkit::host::Host;
use explorerkit::input::{
    HostInputEvent, KeyboardInputEvent, KeyboardInputKey, KeyboardInputState, KeyboardNamedKey,
    PointerButton, PointerButtonAction, PointerInputEvent, PointerScrollMode,
};
#[cfg(all(target_os = "macos", feature = "servo"))]
use explorerkit::runtime::ensure_default_rustls_crypto_provider;
use explorerkit::runtime::{Runtime, RuntimeError, SessionHandle};
use explorerkit::site_data::WebsiteStoreId;
use explorerkit::surface::{HostSurface, SurfacePoint, SurfaceSize, SurfaceViewport};
use explorerkit::webview::{WebViewCommand, WebViewHandle};
use explorerkit_embedder::{encode_host_event_bridge, ControllerCommand};
#[cfg(all(
    target_os = "macos",
    any(feature = "servo", feature = "system-webview")
))]
use {
    explorerkit::surface::{
        MemoryClipboard, NativeSurface, SurfaceDelegate, SurfaceError, SurfaceFrame,
        SurfaceHostOptions, SurfaceTarget,
    },
    explorerkit::webview::macos::{
        AppKitViewDelegate, MacOsViewHost, MacOsViewHostOptions, MacOsWebViewKind,
        MacOsWebViewOptions, WebKitDataStore, WebKitDataStoreIdentifier,
    },
    raw_window_handle::{
        AppKitDisplayHandle, AppKitWindowHandle, DisplayHandle, RawDisplayHandle, RawWindowHandle,
        WindowHandle,
    },
};
#[cfg(all(target_os = "ios", feature = "system-webview"))]
use {
    explorerkit::webview::ios::{IosViewHost, WebKitDataStore, WebKitDataStoreIdentifier},
    raw_window_handle::{
        HandleError, HasWindowHandle, RawWindowHandle, UiKitWindowHandle, WindowHandle,
    },
};

const MAX_COMMAND_BYTES: usize = 1024 * 1024;
/// Handles stay exact in JSON numbers and JavaScript.
const MAX_HANDLE: u64 = (1 << 53) - 1;
const ENGINE_SERVO: u32 = 1;
const ENGINE_SYSTEM_WEBVIEW: u32 = 2;
const INPUT_POINTER_MOVE: u32 = 0;
const INPUT_POINTER_BUTTON: u32 = 1;
const INPUT_POINTER_WHEEL: u32 = 2;
const INPUT_POINTER_LEAVE: u32 = 3;
const INPUT_KEYBOARD: u32 = 4;
const INPUT_IME_COMMIT: u32 = 5;
const INPUT_FOCUS: u32 = 6;
const POINTER_BUTTON_PRIMARY: u32 = 0;
const POINTER_BUTTON_SECONDARY: u32 = 1;
const POINTER_BUTTON_MIDDLE: u32 = 2;
const POINTER_BUTTON_BACK: u32 = 3;
const POINTER_BUTTON_FORWARD: u32 = 4;
const POINTER_BUTTON_OTHER: u32 = 5;
const KEY_KIND_CHARACTER: u32 = 0;
const KEY_KIND_NAMED: u32 = 1;

type WakeCallback = unsafe extern "C" fn(*mut c_void, u64);

/// Status returned by every export except `bytes_free` and `copy_last_error`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplorerKitFFIStatus {
    Ok = 0,
    InvalidArgument = 1,
    StaleHandle = 2,
    WrongThread = 3,
    Busy = 4,
    Unsupported = 5,
    ViewFailed = 6,
    RuntimeError = 7,
    Panic = 8,
}

/// Child-local physical-pixel viewport with a top-left origin.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ExplorerKitFFIViewport {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
}

/// Flat C input translated into ExplorerKit's `HostInputEvent`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExplorerKitFFIInput {
    pub kind: u32,
    pub x: f32,
    pub y: f32,
    pub delta_x: f64,
    pub delta_y: f64,
    pub button_kind: u32,
    pub button_code: u32,
    pub action: u32,
    pub scroll_mode: u32,
    pub key_kind: u32,
    pub key_code: u32,
    pub text: *const c_char,
    pub repeat: u8,
    pub is_composing: u8,
    pub is_focused: u8,
}

use ExplorerKitFFIStatus as Status;

#[derive(Debug, PartialEq, Eq)]
struct Failure {
    status: Status,
    message: Cow<'static, str>,
}

impl Failure {
    fn new(status: Status, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

type FfiResult<T = ()> = Result<T, Failure>;

fn invalid<T>(message: &'static str) -> FfiResult<T> {
    Err(Failure::new(Status::InvalidArgument, message))
}

fn stale() -> Failure {
    Failure::new(
        Status::StaleHandle,
        "the handle was destroyed, closed or never issued",
    )
}

/// Failure of a call that does not decide the view's fate.
fn runtime_failure(error: RuntimeError) -> Failure {
    match error {
        RuntimeError::UnknownWebView(_) => stale(),
        error => Failure::new(Status::RuntimeError, error.to_string()),
    }
}

/// Destroy reporting lives here alone while the `HostError` decision is pending.
///
/// A host that released the view despite a detach error counts as released. Any other host
/// error keeps the view for a retry; for Servo views that happens only while the app holds
/// exported GPU frames.
fn destroy_failure(result: Result<(), RuntimeError>) -> Option<Failure> {
    match result {
        Ok(()) => None,
        Err(RuntimeError::Host(error)) if error.is_view_released() => None,
        Err(error) => Some(runtime_failure(error)),
    }
}

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
    // Every call except bytes_free and copy_last_error runs on the main thread, so the
    // registry and the call flag live there.
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

fn allocate_handle_from(counter: &AtomicU64) -> Option<u64> {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            (next <= MAX_HANDLE).then_some(next + 1)
        })
        .ok()
}

fn allocate_handle() -> FfiResult<u64> {
    allocate_handle_from(&NEXT_HANDLE).ok_or_else(|| {
        Failure::new(
            Status::RuntimeError,
            "ExplorerKitFFI handles are exhausted for this process",
        )
    })
}

#[derive(Default)]
struct Registry {
    /// Runtime handle to the address of its boxed `FfiRuntime`.
    runtimes: HashMap<u64, usize>,
    /// View handle to its runtime handle.
    views: HashMap<u64, u64>,
    /// The runtime that first attached a Servo view keeps Servo until it is destroyed.
    #[cfg(target_os = "macos")]
    servo_owner: Option<u64>,
    in_call: bool,
}

fn with_registry<T>(operation: impl FnOnce(&mut Registry) -> T) -> T {
    REGISTRY.with(|registry| operation(&mut registry.borrow_mut()))
}

fn set_last_error(message: &str) {
    LAST_ERROR.with(|last| {
        let mut last = last.borrow_mut();
        last.clear();
        last.push_str(message);
    });
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn catch_boundary<T>(operation: impl FnOnce() -> T) -> Result<T, ()> {
    match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(value) => Ok(value),
        Err(payload) => {
            // A custom panic payload may panic in Drop; leak it rather than unwind across C.
            mem::forget(payload);
            Err(())
        }
    }
}

const PANIC_MESSAGE: &str = "ExplorerKit panicked; the runtime was retired";

fn export(operation: impl FnOnce() -> FfiResult) -> Status {
    let failure = match catch_boundary(operation) {
        Ok(Ok(())) => return Status::Ok,
        Ok(Err(failure)) => failure,
        Err(()) => Failure::new(Status::Panic, PANIC_MESSAGE),
    };
    let _ = catch_boundary(|| set_last_error(&failure.message));
    failure.status
}

#[cfg(not(all(test, target_os = "macos")))]
fn on_main_thread() -> bool {
    extern "C" {
        fn pthread_main_np() -> std::ffi::c_int;
    }
    unsafe { pthread_main_np() != 0 }
}

#[cfg(all(test, target_os = "macos"))]
fn on_main_thread() -> bool {
    tests::on_test_main_thread()
}

struct CallGuard;

impl Drop for CallGuard {
    fn drop(&mut self) {
        with_registry(|registry| registry.in_call = false);
    }
}

/// Admits a call on the main thread when no other call is running.
fn enter() -> FfiResult<CallGuard> {
    if !on_main_thread() {
        return Err(Failure::new(
            Status::WrongThread,
            "ExplorerKitFFI calls must run on the main thread",
        ));
    }
    with_registry(|registry| {
        if registry.in_call {
            return Err(Failure::new(
                Status::Busy,
                "another ExplorerKitFFI call is running on this thread",
            ));
        }
        registry.in_call = true;
        Ok(CallGuard)
    })
}

/// Runs an accepted operation; a panic retires the whole runtime.
fn run_accepted<H: Host, T>(
    runtime: u64,
    operation: impl FnOnce(&mut FfiRuntime<H>) -> FfiResult<T>,
) -> FfiResult<T> {
    let address =
        with_registry(|registry| registry.runtimes.get(&runtime).copied()).ok_or_else(stale)?;
    match catch_boundary(|| operation(unsafe { &mut *(address as *mut FfiRuntime<H>) })) {
        Ok(result) => result,
        Err(()) => {
            retire::<H>(runtime);
            Err(Failure::new(Status::Panic, PANIC_MESSAGE))
        }
    }
}

fn with_view<H: Host, T>(
    view: u64,
    operation: impl FnOnce(&mut FfiRuntime<H>) -> FfiResult<T>,
) -> FfiResult<T> {
    let _call = enter()?;
    let runtime = with_registry(|registry| registry.views.get(&view).copied()).ok_or_else(stale)?;
    run_accepted(runtime, operation)
}

/// Removes a runtime and its views, waits for an in-flight wake, then drops it.
///
/// Returns false if dropping it panicked.
fn retire<H: Host>(runtime: u64) -> bool {
    let address = with_registry(|registry| {
        let address = registry.runtimes.remove(&runtime)?;
        registry.views.retain(|_, owner| *owner != runtime);
        #[cfg(target_os = "macos")]
        if registry.servo_owner == Some(runtime) {
            registry.servo_owner = None;
        }
        Some(address)
    });
    let Some(address) = address else {
        return true;
    };
    let runtime = unsafe { Box::from_raw(address as *mut FfiRuntime<H>) };
    runtime.wake.deactivate();
    catch_boundary(|| runtime.close()).is_ok()
}

struct CallbackGate {
    #[cfg_attr(
        not(any(
            all(
                target_os = "macos",
                any(feature = "servo", feature = "system-webview")
            ),
            all(target_os = "ios", feature = "system-webview")
        )),
        allow(dead_code, reason = "only an engine host wakes the app")
    )]
    runtime: u64,
    callback: Mutex<Option<(usize, WakeCallback)>>,
}

impl CallbackGate {
    fn new(runtime: u64, wake: Option<WakeCallback>, context: *mut c_void) -> Self {
        Self {
            runtime,
            callback: Mutex::new(wake.map(|wake| (context as usize, wake))),
        }
    }

    #[cfg_attr(
        not(any(
            all(
                target_os = "macos",
                any(feature = "servo", feature = "system-webview")
            ),
            all(target_os = "ios", feature = "system-webview")
        )),
        allow(dead_code, reason = "only an engine host wakes the app")
    )]
    fn wake(&self) {
        let callback = lock_unpoisoned(&self.callback);
        if let Some((context, wake)) = *callback {
            unsafe { wake(context as *mut c_void, self.runtime) };
        }
    }

    /// Waits for an in-flight wake to return.
    fn deactivate(&self) {
        *lock_unpoisoned(&self.callback) = None;
    }
}

mod objc {
    use std::ffi::c_void;

    #[link(name = "objc")]
    extern "C" {
        pub fn objc_retain(object: *mut c_void) -> *mut c_void;
        pub fn objc_release(object: *mut c_void);
    }
}

#[cfg(not(all(test, target_os = "macos")))]
use objc::{objc_release, objc_retain};

#[cfg(all(test, target_os = "macos"))]
use tests::{objc_release, objc_retain};

/// An app `NSView` or `UIView` retained from a successful attach until it is released.
struct RetainedView(NonNull<c_void>);

impl RetainedView {
    /// # Safety
    ///
    /// `view` must point to a live Objective-C object.
    unsafe fn retain(view: NonNull<c_void>) -> Self {
        unsafe { objc_retain(view.as_ptr()) };
        Self(view)
    }
}

impl Drop for RetainedView {
    fn drop(&mut self) {
        unsafe { objc_release(self.0.as_ptr()) };
    }
}

/// Parent views by surface id, shared by the host services and the runtime.
///
/// `FfiRuntime` drops its `Runtime` first, so every view is released only after the
/// host's native views and render targets are gone.
#[derive(Default)]
struct ParentViews(RefCell<HashMap<String, RetainedView>>);

impl ParentViews {
    fn insert(&self, surface: &HostSurface, view: RetainedView) {
        self.0.borrow_mut().insert(surface.id().to_owned(), view);
    }

    fn release(&self, surface: &HostSurface) {
        let released = self.0.borrow_mut().remove(surface.id());
        drop(released);
    }

    #[cfg_attr(
        not(any(
            all(
                target_os = "macos",
                any(feature = "servo", feature = "system-webview")
            ),
            all(target_os = "ios", feature = "system-webview")
        )),
        allow(dead_code, reason = "only an engine host reads the parent views")
    )]
    fn get(&self, surface: &HostSurface) -> Option<NonNull<c_void>> {
        self.0.borrow().get(surface.id()).map(|view| view.0)
    }
}

#[cfg(all(
    target_os = "macos",
    any(feature = "servo", feature = "system-webview")
))]
struct ParentSurfaces {
    parents: Rc<ParentViews>,
}

#[cfg(all(
    target_os = "macos",
    any(feature = "servo", feature = "system-webview")
))]
impl AppKitViewDelegate for ParentSurfaces {
    fn appkit_parent(
        &mut self,
        surface: &HostSurface,
        _viewport: SurfaceViewport,
    ) -> Result<NativeSurface<'_>, SurfaceError> {
        let view = self
            .parents
            .get(surface)
            .ok_or_else(|| SurfaceError::new("the view has no attached NSView"))?;
        let display = unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::AppKit(AppKitDisplayHandle::new()))
        };
        let window = unsafe {
            WindowHandle::borrow_raw(RawWindowHandle::AppKit(AppKitWindowHandle::new(view)))
        };
        Ok(NativeSurface::new(display, window))
    }
}

#[cfg(all(
    target_os = "macos",
    any(feature = "servo", feature = "system-webview")
))]
impl SurfaceDelegate for ParentSurfaces {
    type Frame<'a> = SurfaceFrame<'a>;

    fn render_target(
        &mut self,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<SurfaceTarget<'_>, SurfaceError> {
        self.appkit_parent(surface, viewport).map(Into::into)
    }
}

#[cfg(all(
    target_os = "macos",
    any(feature = "servo", feature = "system-webview")
))]
type PlatformHost = MacOsViewHost<ParentSurfaces>;

#[cfg(all(
    target_os = "macos",
    any(feature = "servo", feature = "system-webview")
))]
fn macos_kind(engine: u32) -> Option<MacOsWebViewKind> {
    match engine {
        ENGINE_SERVO => Some(MacOsWebViewKind::Servo),
        ENGINE_SYSTEM_WEBVIEW => Some(MacOsWebViewKind::SystemWebView),
        _ => None,
    }
}

#[cfg(all(
    target_os = "macos",
    any(feature = "servo", feature = "system-webview")
))]
impl FfiHost for MacOsViewHost<ParentSurfaces> {
    /// Follows this crate's own features, not `compiled_engines()`: Cargo unifies
    /// `explorerkit`'s features across the build, so another crate could turn on an engine
    /// this boundary did not set up, such as Servo without its rustls provider.
    fn hosts(engine: u32) -> bool {
        (engine == ENGINE_SERVO && cfg!(feature = "servo"))
            || (engine == ENGINE_SYSTEM_WEBVIEW && cfg!(feature = "system-webview"))
    }

    fn create_engine_view(
        runtime: &mut Runtime<Self>,
        session: SessionHandle,
        engine: u32,
    ) -> Result<WebViewHandle, RuntimeError> {
        let kind = macos_kind(engine).expect("create_view checks the engine first");
        runtime.create_webview_with_options(session, MacOsWebViewOptions::new(kind))
    }
}

/// Drives `MacOsViewHost`, so one runtime holds Servo and system WebKit views side by side.
/// Servo views report `navigationStateChanged` too, and system views use the runtime's
/// website data store.
#[cfg(all(
    target_os = "macos",
    any(feature = "servo", feature = "system-webview")
))]
fn platform_host(
    wake: &Arc<CallbackGate>,
    parents: &Rc<ParentViews>,
    store_id: Option<[u8; 16]>,
) -> FfiResult<PlatformHost> {
    #[cfg(feature = "servo")]
    let _ = ensure_default_rustls_crypto_provider();
    let waker = wake.clone();
    Ok(MacOsViewHost::new(
        ParentSurfaces {
            parents: parents.clone(),
        },
        MacOsViewHostOptions::new(
            SurfaceHostOptions::new(
                Arc::new(move || waker.wake()),
                Rc::new(MemoryClipboard::default()),
            ),
            data_store(store_id),
        ),
    ))
}

/// A NULL `store_id` selects WebKit's default store; 16 bytes select the app's named store.
#[cfg(any(
    all(
        target_os = "macos",
        any(feature = "servo", feature = "system-webview")
    ),
    all(target_os = "ios", feature = "system-webview")
))]
fn data_store(store_id: Option<[u8; 16]>) -> WebKitDataStore {
    store_id.map_or(WebKitDataStore::Default, |id| {
        WebKitDataStoreIdentifier(id).into()
    })
}

#[cfg(all(target_os = "ios", feature = "system-webview"))]
type PlatformHost = IosViewHost;

#[cfg(all(target_os = "ios", feature = "system-webview"))]
impl FfiHost for IosViewHost {
    fn hosts(engine: u32) -> bool {
        engine == ENGINE_SYSTEM_WEBVIEW
    }
}

/// An app `UIView` lent to the iOS host for as long as it keeps the view attached.
#[cfg(all(target_os = "ios", feature = "system-webview"))]
struct UiKitParent(RetainedView);

#[cfg(all(target_os = "ios", feature = "system-webview"))]
impl HasWindowHandle for UiKitParent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let handle = RawWindowHandle::UiKit(UiKitWindowHandle::new(self.0 .0));
        Ok(unsafe { WindowHandle::borrow_raw(handle) })
    }
}

/// Drives `IosViewHost`, so every view is a system WebKit view in the runtime's website data
/// store.
#[cfg(all(target_os = "ios", feature = "system-webview"))]
fn platform_host(
    wake: &Arc<CallbackGate>,
    parents: &Rc<ParentViews>,
    store_id: Option<[u8; 16]>,
) -> FfiResult<PlatformHost> {
    let parents = parents.clone();
    let waker = wake.clone();
    IosViewHost::new(
        move |surface| {
            let view = parents.get(surface)?;
            let parent: Rc<dyn HasWindowHandle> =
                Rc::new(UiKitParent(unsafe { RetainedView::retain(view) }));
            Some(parent)
        },
        data_store(store_id),
        move || waker.wake(),
    )
    .map_err(|error| Failure::new(Status::RuntimeError, error.message().to_owned()))
}

/// A host this boundary can drive, and the engines its views can run on.
trait FfiHost: Host + Sized {
    /// Whether this build hosts views of `engine`, a known engine.
    fn hosts(engine: u32) -> bool;

    /// Creates a detached view of `engine`, one this host hosts.
    fn create_engine_view(
        runtime: &mut Runtime<Self>,
        session: SessionHandle,
        _engine: u32,
    ) -> Result<WebViewHandle, RuntimeError> {
        runtime.create_webview(session)
    }
}

/// A build with no engine for this platform: runtimes work, and every view is refused before
/// it reaches the host.
#[cfg(not(any(
    all(
        target_os = "macos",
        any(feature = "servo", feature = "system-webview")
    ),
    all(target_os = "ios", feature = "system-webview")
)))]
struct NoEngineHost;

#[cfg(not(any(
    all(
        target_os = "macos",
        any(feature = "servo", feature = "system-webview")
    ),
    all(target_os = "ios", feature = "system-webview")
)))]
type PlatformHost = NoEngineHost;

#[cfg(not(any(
    all(
        target_os = "macos",
        any(feature = "servo", feature = "system-webview")
    ),
    all(target_os = "ios", feature = "system-webview")
)))]
impl Host for NoEngineHost {
    fn create_webview(
        &mut self,
        _: SessionHandle,
        _: WebViewHandle,
    ) -> Result<(), explorerkit::host::HostError> {
        Err(explorerkit::host::HostError::new(
            "this ExplorerKitFFI build has no engine",
        ))
    }

    fn destroy_webview(&mut self, _: WebViewHandle) -> Result<(), explorerkit::host::HostError> {
        Ok(())
    }

    fn observe_webview_events(
        &mut self,
        _: WebViewHandle,
        _: &[HostEvent],
    ) -> Result<(), explorerkit::host::HostError> {
        Ok(())
    }
}

#[cfg(not(any(
    all(
        target_os = "macos",
        any(feature = "servo", feature = "system-webview")
    ),
    all(target_os = "ios", feature = "system-webview")
)))]
impl FfiHost for NoEngineHost {
    fn hosts(_engine: u32) -> bool {
        false
    }
}

#[cfg(not(any(
    all(
        target_os = "macos",
        any(feature = "servo", feature = "system-webview")
    ),
    all(target_os = "ios", feature = "system-webview")
)))]
fn platform_host(
    _wake: &Arc<CallbackGate>,
    _parents: &Rc<ParentViews>,
    _store_id: Option<[u8; 16]>,
) -> FfiResult<PlatformHost> {
    Ok(NoEngineHost)
}

/// Why this build refuses a known engine it does not host.
fn unsupported_engine(engine: u32) -> &'static str {
    match engine {
        ENGINE_SERVO if cfg!(target_os = "ios") => "Servo does not build for iOS yet",
        ENGINE_SERVO => {
            "this ExplorerKitFFI build has no Servo engine; build it with the servo feature"
        }
        _ => {
            "this ExplorerKitFFI build has no system web view engine; \
             build it with the system-webview feature"
        }
    }
}

#[derive(Clone, Copy)]
struct ViewEntry {
    webview: WebViewHandle,
    engine: u32,
    attached: bool,
    failed: bool,
}

struct FfiRuntime<H> {
    runtime: Runtime<H>,
    /// Names the runtime that owns Servo.
    #[cfg(target_os = "macos")]
    handle: u64,
    session: SessionHandle,
    views: HashMap<u64, ViewEntry>,
    /// Destroyed views, kept until the next update tags their teardown receipts.
    tombstones: HashMap<WebViewHandle, u64>,
    wake: Arc<CallbackGate>,
    parents: Rc<ParentViews>,
    /// Whether WebKit reserves the runtime's store id, so it cannot host system web views.
    reserved_store_id: bool,
}

fn surface_for(view: u64) -> HostSurface {
    HostSurface::new(view.to_string())
}

impl<H: Host> FfiRuntime<H> {
    fn new(
        handle: u64,
        host: H,
        wake: Arc<CallbackGate>,
        parents: Rc<ParentViews>,
        store_id: Option<[u8; 16]>,
    ) -> Self {
        #[cfg(target_os = "ios")]
        let _ = handle;
        let mut runtime = Runtime::new(host);
        let session = runtime.create_session();
        Self {
            runtime,
            #[cfg(target_os = "macos")]
            handle,
            session,
            views: HashMap::new(),
            tombstones: HashMap::new(),
            wake,
            parents,
            reserved_store_id: store_id.is_some_and(|id| WebsiteStoreId::try_from(id).is_err()),
        }
    }

    /// Detaches attached views so the host returns their native handles, then drops everything.
    fn close(mut self: Box<Self>) {
        let attached: Vec<_> = self
            .views
            .values()
            .filter(|entry| entry.attached)
            .map(|entry| entry.webview)
            .collect();
        for webview in attached {
            let _ = self.runtime.detach_surface(webview);
        }
        drop(self);
    }

    fn entry(&self, view: u64) -> FfiResult<ViewEntry> {
        self.views.get(&view).copied().ok_or_else(stale)
    }

    fn usable(&self, view: u64) -> FfiResult<ViewEntry> {
        let entry = self.entry(view)?;
        if entry.failed {
            return Err(Failure::new(
                Status::ViewFailed,
                "the view failed; only view_destroy is valid",
            ));
        }
        Ok(entry)
    }

    fn set_attached(&mut self, view: u64, attached: bool) {
        if let Some(entry) = self.views.get_mut(&view) {
            entry.attached = attached;
        }
    }

    /// Failure of an attach, viewport or detach call. A host error fails the view.
    fn surface_failure(&mut self, view: u64, error: RuntimeError) -> Failure {
        match error {
            RuntimeError::Host(error) => {
                if let Some(entry) = self.views.get_mut(&view) {
                    entry.failed = true;
                }
                Failure::new(Status::ViewFailed, error.message().to_owned())
            }
            error => runtime_failure(error),
        }
    }

    fn insert_view(&mut self, view: u64, webview: WebViewHandle, engine: u32) -> FfiResult {
        self.views.insert(
            view,
            ViewEntry {
                webview,
                engine,
                attached: false,
                failed: false,
            },
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn claim_servo(&self) -> FfiResult {
        with_registry(|registry| match registry.servo_owner {
            Some(owner) if owner != self.handle => Err(Failure::new(
                Status::RuntimeError,
                "another ExplorerKitFFI runtime owns Servo in this process; \
                 create this view in that runtime or destroy it first",
            )),
            _ => {
                registry.servo_owner = Some(self.handle);
                Ok(())
            }
        })
    }

    fn attach(
        &mut self,
        view: u64,
        parent: NonNull<c_void>,
        viewport: SurfaceViewport,
    ) -> FfiResult {
        let entry = self.usable(view)?;
        if entry.attached {
            return invalid("the view is already attached");
        }
        #[cfg(target_os = "macos")]
        if entry.engine == ENGINE_SERVO {
            self.claim_servo()?;
        }
        let surface = surface_for(view);
        self.parents
            .insert(&surface, unsafe { RetainedView::retain(parent) });
        match self
            .runtime
            .attach_surface_with_viewport(entry.webview, surface.clone(), viewport)
        {
            Ok(()) => {
                self.set_attached(view, true);
                Ok(())
            }
            Err(error) => {
                let failure = self.surface_failure(view, error);
                // A failed view may still reference its parent until it is destroyed.
                if failure.status != Status::ViewFailed {
                    self.parents.release(&surface);
                }
                Err(failure)
            }
        }
    }

    fn update_viewport(&mut self, view: u64, viewport: SurfaceViewport) -> FfiResult {
        let entry = self.usable(view)?;
        self.runtime
            .update_surface_viewport(entry.webview, viewport)
            .map_err(|error| self.surface_failure(view, error))
    }

    fn detach(&mut self, view: u64) -> FfiResult {
        let entry = self.usable(view)?;
        if !entry.attached {
            return Ok(());
        }
        self.runtime
            .detach_surface(entry.webview)
            .map_err(|error| self.surface_failure(view, error))?;
        self.set_attached(view, false);
        self.parents.release(&surface_for(view));
        Ok(())
    }

    fn dispatch_command(&mut self, view: u64, command_json: &str) -> FfiResult {
        let webview = self.usable(view)?.webview;
        let command = ControllerCommand::from_json(command_json)
            .map_err(|error| Failure::new(Status::InvalidArgument, error.to_string()))?;
        let runtime = &mut self.runtime;
        match command {
            ControllerCommand::LoadUrl(request) => {
                runtime.dispatch_webview_command(webview, WebViewCommand::LoadUrl(request))
            }
            ControllerCommand::Reload => runtime.reload(webview),
            ControllerCommand::StopLoading => runtime.stop_loading(webview),
            ControllerCommand::GoBack => runtime.go_back(webview),
            ControllerCommand::GoForward => runtime.go_forward(webview),
            ControllerCommand::Focus => runtime.focus(webview),
            ControllerCommand::Blur => runtime.blur(webview),
            ControllerCommand::EvaluateJavaScript {
                evaluation_id,
                script,
            } => runtime.evaluate_javascript(webview, evaluation_id, script),
            ControllerCommand::ResolveNavigationRequest {
                navigation_id,
                allow,
            } => runtime.resolve_navigation_request(webview, navigation_id, allow),
            ControllerCommand::ResolveSimpleDialog {
                dialog_id,
                confirmed,
                prompt_value,
            } => runtime.resolve_simple_dialog(
                webview,
                dialog_id,
                confirmed,
                prompt_value.as_deref(),
            ),
            ControllerCommand::ResolveContextMenu {
                context_menu_id,
                action,
            } => runtime.resolve_context_menu(webview, context_menu_id, action),
            ControllerCommand::DismissContextMenu { context_menu_id } => {
                runtime.dismiss_context_menu(webview, context_menu_id)
            }
        }
        .map_err(runtime_failure)
    }

    fn dispatch_input(&mut self, view: u64, input: HostInputEvent) -> FfiResult {
        let entry = self.usable(view)?;
        if entry.engine == ENGINE_SYSTEM_WEBVIEW {
            return Err(Failure::new(
                Status::Unsupported,
                if cfg!(target_os = "ios") {
                    "system web views receive native UIKit input"
                } else {
                    "system web views receive native AppKit input"
                },
            ));
        }
        let webview = entry.webview;
        self.runtime
            .dispatch_input_event(webview, input)
            .map_err(runtime_failure)
    }

    fn destroy_view(&mut self, view: u64) -> FfiResult {
        let entry = self.entry(view)?;
        if let Some(failure) = destroy_failure(self.runtime.destroy_webview(entry.webview)) {
            return Err(failure);
        }
        self.forget_view(view);
        self.tombstones.insert(entry.webview, view);
        Ok(())
    }

    fn forget_view(&mut self, view: u64) {
        self.views.remove(&view);
        with_registry(|registry| registry.views.remove(&view));
        self.parents.release(&surface_for(view));
    }

    /// Updates every view, then returns the drained events and the update's own failure,
    /// always RUNTIME_ERROR, so bytes come back only with OK or RUNTIME_ERROR.
    fn update(&mut self) -> (String, Option<Failure>) {
        let failure = self
            .runtime
            .perform_all_updates()
            .err()
            .map(|error| Failure::new(Status::RuntimeError, error.to_string()));
        let handles: HashMap<WebViewHandle, u64> = self
            .views
            .iter()
            .map(|(&view, entry)| (entry.webview, view))
            .chain(self.tombstones.drain())
            .collect();
        let mut closed = Vec::new();
        let mut json = String::from("[");
        for event in self.runtime.drain_events() {
            if matches!(
                event.event,
                HostEvent::FaviconChanged { .. } | HostEvent::DocumentLoaded { .. }
            ) {
                continue;
            }
            let Some(&view) = handles.get(&event.webview) else {
                continue;
            };
            if json.len() > 1 {
                json.push(',');
            }
            let _ = write!(
                json,
                r#"{{"view":{view},"event":{}}}"#,
                encode_host_event_bridge(&event.event)
            );
            if event.managed_child_webview_id.is_none() && matches!(event.event, HostEvent::Closed)
            {
                closed.push(view);
            }
        }
        json.push(']');
        for view in closed {
            self.forget_view(view);
        }
        (json, failure)
    }
}

fn viewport(value: ExplorerKitFFIViewport) -> FfiResult<SurfaceViewport> {
    if value.width == 0 || value.height == 0 {
        return invalid("viewport width and height must be nonzero");
    }
    if !value.scale_factor.is_finite() || value.scale_factor <= 0.0 {
        return invalid("viewport scale factor must be finite and positive");
    }
    Ok(SurfaceViewport::with_origin(
        SurfacePoint::new(value.x, value.y),
        SurfaceSize::new(value.width, value.height),
        value.scale_factor,
    ))
}

/// # Safety
///
/// `value` must point to a NUL-terminated string that remains valid for the duration of the call.
unsafe fn required_string(value: *const c_char) -> FfiResult<String> {
    if value.is_null() {
        return invalid("input text is required");
    }
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map(str::to_owned)
        .map_err(|_| Failure::new(Status::InvalidArgument, "input text must be UTF-8"))
}

/// # Safety
///
/// A non-null `value` must point to `length` readable bytes for the duration of the returned
/// borrow. The bytes need not be NUL-terminated.
unsafe fn required_command_json<'a>(value: *const u8, length: usize) -> FfiResult<&'a str> {
    if value.is_null() || length == 0 || length > MAX_COMMAND_BYTES {
        return invalid("a command is 1 byte to 1 MiB");
    }
    let bytes = unsafe { std::slice::from_raw_parts(value, length) };
    std::str::from_utf8(bytes)
        .map_err(|_| Failure::new(Status::InvalidArgument, "a command must be UTF-8"))
}

fn input_event(value: ExplorerKitFFIInput) -> FfiResult<HostInputEvent> {
    match value.kind {
        INPUT_POINTER_MOVE => {
            validate_point(value.x, value.y)?;
            Ok(HostInputEvent::Pointer(PointerInputEvent::moved(
                value.x, value.y,
            )))
        }
        INPUT_POINTER_BUTTON => {
            validate_point(value.x, value.y)?;
            let action = match value.action {
                0 => PointerButtonAction::Released,
                1 => PointerButtonAction::Pressed,
                _ => return invalid("unknown pointer button action"),
            };
            let button = pointer_button(value.button_kind, value.button_code)?;
            Ok(HostInputEvent::Pointer(PointerInputEvent::button(
                action, button, value.x, value.y,
            )))
        }
        INPUT_POINTER_WHEEL => {
            validate_point(value.x, value.y)?;
            if !value.delta_x.is_finite() || !value.delta_y.is_finite() {
                return invalid("wheel deltas must be finite");
            }
            let mode = match value.scroll_mode {
                0 => PointerScrollMode::Lines,
                1 => PointerScrollMode::Pixels,
                _ => return invalid("unknown scroll mode"),
            };
            Ok(HostInputEvent::Pointer(PointerInputEvent::wheel(
                value.delta_x,
                value.delta_y,
                mode,
                value.x,
                value.y,
            )))
        }
        INPUT_POINTER_LEAVE => Ok(HostInputEvent::Pointer(PointerInputEvent::left_viewport())),
        INPUT_KEYBOARD => {
            let state = match value.action {
                0 => KeyboardInputState::Released,
                1 => KeyboardInputState::Pressed,
                _ => return invalid("unknown key action"),
            };
            Ok(HostInputEvent::Keyboard(KeyboardInputEvent {
                key: keyboard_key(value.key_kind, value.key_code, value.text)?,
                state,
                repeat: byte_bool(value.repeat)?,
                is_composing: byte_bool(value.is_composing)?,
            }))
        }
        INPUT_IME_COMMIT => {
            let text = unsafe { required_string(value.text)? };
            if text.is_empty() {
                return invalid("IME commit text must not be empty");
            }
            Ok(HostInputEvent::ImeCommit { text })
        }
        INPUT_FOCUS => Ok(HostInputEvent::Focus {
            is_focused: byte_bool(value.is_focused)?,
        }),
        _ => invalid("unknown input kind"),
    }
}

fn validate_point(x: f32, y: f32) -> FfiResult {
    if x.is_finite() && y.is_finite() {
        Ok(())
    } else {
        invalid("pointer coordinates must be finite")
    }
}

fn byte_bool(value: u8) -> FfiResult<bool> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => invalid("boolean input fields must be 0 or 1"),
    }
}

fn pointer_button(kind: u32, code: u32) -> FfiResult<PointerButton> {
    let known = match kind {
        POINTER_BUTTON_PRIMARY => Some(PointerButton::Primary),
        POINTER_BUTTON_SECONDARY => Some(PointerButton::Secondary),
        POINTER_BUTTON_MIDDLE => Some(PointerButton::Middle),
        POINTER_BUTTON_BACK => Some(PointerButton::Back),
        POINTER_BUTTON_FORWARD => Some(PointerButton::Forward),
        POINTER_BUTTON_OTHER => None,
        _ => return invalid("unknown pointer button"),
    };
    match known {
        Some(button) if code == 0 => Ok(button),
        Some(_) => invalid("a named pointer button takes button_code 0"),
        None => u16::try_from(code).map(PointerButton::Other).map_err(|_| {
            Failure::new(
                Status::InvalidArgument,
                "an other pointer button code must fit uint16_t",
            )
        }),
    }
}

fn keyboard_key(kind: u32, code: u32, text: *const c_char) -> FfiResult<KeyboardInputKey> {
    match kind {
        KEY_KIND_CHARACTER if code == 0 => {
            let text = unsafe { required_string(text)? };
            if text.is_empty() {
                invalid("character key text must not be empty")
            } else {
                Ok(KeyboardInputKey::Character(text))
            }
        }
        KEY_KIND_NAMED if text.is_null() => named_key(code).map(KeyboardInputKey::Named),
        _ => invalid("a key is either character text with key_code 0 or a named key without text"),
    }
}

fn named_key(code: u32) -> FfiResult<KeyboardNamedKey> {
    match code {
        0 => Ok(KeyboardNamedKey::Backspace),
        1 => Ok(KeyboardNamedKey::Delete),
        2 => Ok(KeyboardNamedKey::Enter),
        3 => Ok(KeyboardNamedKey::Tab),
        4 => Ok(KeyboardNamedKey::Escape),
        5 => Ok(KeyboardNamedKey::Space),
        6 => Ok(KeyboardNamedKey::ArrowLeft),
        7 => Ok(KeyboardNamedKey::ArrowRight),
        8 => Ok(KeyboardNamedKey::ArrowUp),
        9 => Ok(KeyboardNamedKey::ArrowDown),
        _ => invalid("unknown named key"),
    }
}

/// # Safety
///
/// See `explorerkit_ffi_runtime_create`.
unsafe fn create_runtime<H: Host>(
    wake: Option<WakeCallback>,
    context: *mut c_void,
    store_id: *const u8,
    out_runtime: *mut u64,
    host: impl FnOnce(&Arc<CallbackGate>, &Rc<ParentViews>, Option<[u8; 16]>) -> FfiResult<H>,
) -> FfiResult {
    if !out_runtime.is_null() {
        unsafe { out_runtime.write(0) };
    }
    let _call = enter()?;
    if out_runtime.is_null() {
        return invalid("out_runtime is required");
    }
    // NULL selects WebKit's default store.
    let store_id = (!store_id.is_null()).then(|| unsafe { store_id.cast::<[u8; 16]>().read() });
    let handle = allocate_handle()?;
    let wake = Arc::new(CallbackGate::new(handle, wake, context));
    let parents = Rc::new(ParentViews::default());
    let host = host(&wake, &parents, store_id)?;
    let runtime = Box::new(FfiRuntime::new(handle, host, wake, parents, store_id));
    let address = Box::into_raw(runtime) as usize;
    with_registry(|registry| registry.runtimes.insert(handle, address));
    unsafe { out_runtime.write(handle) };
    Ok(())
}

/// # Safety
///
/// See `explorerkit_ffi_runtime_update`.
unsafe fn update_runtime<H: Host>(
    runtime: u64,
    out_bytes: *mut *mut u8,
    out_length: *mut usize,
) -> FfiResult {
    if !out_bytes.is_null() {
        unsafe { out_bytes.write(ptr::null_mut()) };
    }
    if !out_length.is_null() {
        unsafe { out_length.write(0) };
    }
    let _call = enter()?;
    if out_bytes.is_null() || out_length.is_null() {
        return invalid("out_bytes and out_length are required");
    }
    let (json, failure) =
        run_accepted(runtime, |runtime: &mut FfiRuntime<H>| Ok(runtime.update()))?;
    let bytes = Box::into_raw(json.into_bytes().into_boxed_slice());
    unsafe {
        out_bytes.write(bytes.cast());
        out_length.write(bytes.len());
    }
    failure.map_or(Ok(()), Err)
}

fn destroy_runtime<H: Host>(runtime: u64) -> FfiResult {
    let _call = enter()?;
    if !with_registry(|registry| registry.runtimes.contains_key(&runtime)) {
        return Err(stale());
    }
    if retire::<H>(runtime) {
        Ok(())
    } else {
        Err(Failure::new(
            Status::Panic,
            "ExplorerKit panicked while dropping the runtime",
        ))
    }
}

/// # Safety
///
/// See `explorerkit_ffi_view_create`.
unsafe fn create_view<H: FfiHost>(runtime: u64, engine: u32, out_view: *mut u64) -> FfiResult {
    if !out_view.is_null() {
        unsafe { out_view.write(0) };
    }
    let _call = enter()?;
    if out_view.is_null() {
        return invalid("out_view is required");
    }
    let view = run_accepted(runtime, |runtime: &mut FfiRuntime<H>| {
        if engine != ENGINE_SERVO && engine != ENGINE_SYSTEM_WEBVIEW {
            return invalid("unknown engine");
        }
        if !H::hosts(engine) {
            return Err(Failure::new(
                Status::Unsupported,
                unsupported_engine(engine),
            ));
        }
        // macOS only: before iOS 17 system views use the default store and work with any id.
        if engine == ENGINE_SYSTEM_WEBVIEW && cfg!(target_os = "macos") && runtime.reserved_store_id
        {
            return invalid(
                "this runtime's store_id is reserved by WebKit (all zero or 00..01); \
                 create the runtime with another store_id to host system web views",
            );
        }
        let view = allocate_handle()?;
        let webview = H::create_engine_view(&mut runtime.runtime, runtime.session, engine)
            .map_err(runtime_failure)?;
        runtime.insert_view(view, webview, engine)?;
        Ok(view)
    })?;
    with_registry(|registry| registry.views.insert(view, runtime));
    unsafe { out_view.write(view) };
    Ok(())
}

fn attach_view<H: Host>(
    view: u64,
    parent: *mut c_void,
    viewport_value: ExplorerKitFFIViewport,
) -> FfiResult {
    with_view(view, |runtime: &mut FfiRuntime<H>| {
        let parent = NonNull::new(parent)
            .ok_or_else(|| Failure::new(Status::InvalidArgument, "parent is required"))?;
        runtime.attach(view, parent, viewport(viewport_value)?)
    })
}

fn update_view_viewport<H: Host>(view: u64, viewport_value: ExplorerKitFFIViewport) -> FfiResult {
    with_view(view, |runtime: &mut FfiRuntime<H>| {
        runtime.update_viewport(view, viewport(viewport_value)?)
    })
}

fn detach_view<H: Host>(view: u64) -> FfiResult {
    with_view(view, |runtime: &mut FfiRuntime<H>| runtime.detach(view))
}

/// # Safety
///
/// See `explorerkit_ffi_view_dispatch_command`.
unsafe fn dispatch_view_command<H: Host>(view: u64, bytes: *const u8, length: usize) -> FfiResult {
    with_view(view, |runtime: &mut FfiRuntime<H>| {
        let command_json = unsafe { required_command_json(bytes, length)? };
        runtime.dispatch_command(view, command_json)
    })
}

fn dispatch_view_input<H: Host>(view: u64, input: ExplorerKitFFIInput) -> FfiResult {
    with_view(view, |runtime: &mut FfiRuntime<H>| {
        let input = input_event(input)?;
        runtime.dispatch_input(view, input)
    })
}

fn destroy_view<H: Host>(view: u64) -> FfiResult {
    with_view(view, |runtime: &mut FfiRuntime<H>| {
        runtime.destroy_view(view)
    })
}

/// Creates a runtime. See `include/ExplorerKitFFI.h`.
///
/// # Safety
///
/// `store_id` must be NULL or point to 16 readable bytes, and `out_runtime` must be writable.
/// `wake` and `context` must stay valid until `explorerkit_ffi_runtime_destroy` returns or a
/// panic retires the runtime.
#[no_mangle]
pub unsafe extern "C" fn explorerkit_ffi_runtime_create(
    wake: Option<WakeCallback>,
    context: *mut c_void,
    store_id: *const u8,
    out_runtime: *mut u64,
) -> Status {
    export(|| unsafe { create_runtime(wake, context, store_id, out_runtime, platform_host) })
}

/// Updates every view and returns their events. See `include/ExplorerKitFFI.h`.
///
/// # Safety
///
/// `out_bytes` and `out_length` must be writable.
#[no_mangle]
pub unsafe extern "C" fn explorerkit_ffi_runtime_update(
    runtime: u64,
    out_bytes: *mut *mut u8,
    out_length: *mut usize,
) -> Status {
    export(|| unsafe { update_runtime::<PlatformHost>(runtime, out_bytes, out_length) })
}

/// Drops a runtime and every view it holds. See `include/ExplorerKitFFI.h`.
#[no_mangle]
pub extern "C" fn explorerkit_ffi_runtime_destroy(runtime: u64) -> Status {
    export(|| destroy_runtime::<PlatformHost>(runtime))
}

/// Frees bytes returned by `explorerkit_ffi_runtime_update`, on any thread.
///
/// # Safety
///
/// `bytes` and `length` must be one pair returned by update and not yet freed, or `bytes` NULL.
#[no_mangle]
pub unsafe extern "C" fn explorerkit_ffi_bytes_free(bytes: *mut u8, length: usize) {
    if bytes.is_null() {
        return;
    }
    let _ = catch_boundary(|| unsafe {
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(bytes, length)));
    });
}

/// Copies this thread's last error message, on any thread. Returns its full length in bytes.
///
/// # Safety
///
/// A non-null `buffer` must point to `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn explorerkit_ffi_copy_last_error(
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    catch_boundary(|| {
        LAST_ERROR.with(|last| {
            let last = last.borrow();
            if !buffer.is_null() && capacity > 0 {
                let mut copied = last.len().min(capacity - 1);
                while !last.is_char_boundary(copied) {
                    copied -= 1;
                }
                unsafe {
                    ptr::copy_nonoverlapping(last.as_ptr().cast(), buffer, copied);
                    buffer.add(copied).write(0);
                }
            }
            last.len()
        })
    })
    .unwrap_or(0)
}

/// Creates a view in a runtime. See `include/ExplorerKitFFI.h`.
///
/// # Safety
///
/// `out_view` must be writable.
#[no_mangle]
pub unsafe extern "C" fn explorerkit_ffi_view_create(
    runtime: u64,
    engine: u32,
    out_view: *mut u64,
) -> Status {
    export(|| unsafe { create_view::<PlatformHost>(runtime, engine, out_view) })
}

/// Attaches a view to an app `NSView` or `UIView`. See `include/ExplorerKitFFI.h`.
///
/// # Safety
///
/// `parent` must be a live `NSView *` on macOS or `UIView *` on iOS.
#[no_mangle]
pub unsafe extern "C" fn explorerkit_ffi_view_attach(
    view: u64,
    parent: *mut c_void,
    viewport: ExplorerKitFFIViewport,
) -> Status {
    export(|| attach_view::<PlatformHost>(view, parent, viewport))
}

/// Updates an attached view's viewport. See `include/ExplorerKitFFI.h`.
#[no_mangle]
pub extern "C" fn explorerkit_ffi_view_update_viewport(
    view: u64,
    viewport: ExplorerKitFFIViewport,
) -> Status {
    export(|| update_view_viewport::<PlatformHost>(view, viewport))
}

/// Detaches a view from its parent view. See `include/ExplorerKitFFI.h`.
#[no_mangle]
pub extern "C" fn explorerkit_ffi_view_detach(view: u64) -> Status {
    export(|| detach_view::<PlatformHost>(view))
}

/// Dispatches one ControllerCommand v1 envelope. See `include/ExplorerKitFFI.h`.
///
/// # Safety
///
/// A non-null `command` must point to `command_length` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn explorerkit_ffi_view_dispatch_command(
    view: u64,
    command: *const u8,
    command_length: usize,
) -> Status {
    export(|| unsafe { dispatch_view_command::<PlatformHost>(view, command, command_length) })
}

/// Dispatches one input event to a view. See `include/ExplorerKitFFI.h`.
///
/// # Safety
///
/// Any text pointer the input kind selects must be a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn explorerkit_ffi_view_dispatch_input(
    view: u64,
    input: ExplorerKitFFIInput,
) -> Status {
    export(|| dispatch_view_input::<PlatformHost>(view, input))
}

/// Destroys a view. See `include/ExplorerKitFFI.h`.
#[no_mangle]
pub extern "C" fn explorerkit_ffi_view_destroy(view: u64) -> Status {
    export(|| destroy_view::<PlatformHost>(view))
}

// The fake-host tests check the macOS engine rules; they run on macOS only.
#[cfg(all(test, target_os = "macos"))]
mod tests;
