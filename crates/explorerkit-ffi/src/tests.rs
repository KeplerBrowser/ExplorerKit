use super::*;
use explorerkit::host::{HostError, WebViewRegistrar};
use explorerkit::webview::WebViewHandle;
use explorerkit_embedder::ContextMenuAction;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

thread_local! {
    static OFF_MAIN: Cell<bool> = const { Cell::new(false) };
    static RETAINED: RefCell<HashMap<usize, i64>> = RefCell::new(HashMap::new());
    static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static PARENTS: RefCell<HashMap<usize, usize>> = RefCell::new(HashMap::new());
}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

/// Sends a selector that takes no arguments.
///
/// # Safety
///
/// `receiver` must be a live Objective-C object or class that answers `selector`, and the
/// method must return a pointer-sized value.
unsafe fn send(receiver: *mut c_void, selector: &CStr) -> usize {
    type Send = unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize;
    let send = unsafe { mem::transmute::<unsafe extern "C" fn(), Send>(objc_msgSend) };
    unsafe { send(receiver, sel_registerName(selector.as_ptr())) }
}

/// A new `NSObject` that the test never releases.
fn new_object() -> *mut c_void {
    unsafe { send(objc_getClass(c"NSObject".as_ptr()), c"new") as *mut c_void }
}

/// The object's retain count as libobjc keeps it.
fn objc_retain_count(object: *mut c_void) -> usize {
    unsafe { send(object, c"retainCount") }
}

pub(super) fn on_test_main_thread() -> bool {
    !OFF_MAIN.with(Cell::get)
}

/// Records a retain, then retains through libobjc.
///
/// # Safety
///
/// `object` must be a live Objective-C object.
pub(super) unsafe fn objc_retain(object: *mut c_void) -> *mut c_void {
    RETAINED.with(|counts| *counts.borrow_mut().entry(object as usize).or_default() += 1);
    LOG.with(|log| log.borrow_mut().push(format!("retain:{}", object as usize)));
    unsafe { objc::objc_retain(object) }
}

/// Records a release, then releases through libobjc.
///
/// # Safety
///
/// `object` must be a live Objective-C object this side retained.
pub(super) unsafe fn objc_release(object: *mut c_void) {
    RETAINED.with(|counts| *counts.borrow_mut().entry(object as usize).or_default() -= 1);
    LOG.with(|log| {
        log.borrow_mut()
            .push(format!("release:{}", object as usize))
    });
    unsafe { objc::objc_release(object) }
}

fn retain_count(object: *mut c_void) -> i64 {
    RETAINED.with(|counts| {
        counts
            .borrow()
            .get(&(object as usize))
            .copied()
            .unwrap_or(0)
    })
}

fn take_log() -> Vec<String> {
    LOG.with(|log| log.take())
}

#[derive(Default)]
struct TestState {
    calls: RefCell<Vec<String>>,
    created: RefCell<Vec<WebViewHandle>>,
    updates: RefCell<HashMap<WebViewHandle, VecDeque<HostEvent>>>,
    closes: RefCell<Vec<WebViewHandle>>,
    registrar: RefCell<Option<WebViewRegistrar>>,
    fail_attach: Cell<bool>,
    fail_viewport: Cell<bool>,
    fail_detach: Cell<bool>,
    engine_error: Cell<bool>,
    destroy_error: Cell<Option<HostError>>,
    dialog_on_destroy: Cell<bool>,
    panic_on: Cell<Option<&'static str>>,
    during_update: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl TestState {
    fn call(&self, call: impl Into<String>) {
        self.calls.borrow_mut().push(call.into());
    }

    fn maybe_panic(&self, point: &'static str) {
        if self.panic_on.get() == Some(point) {
            self.panic_on.set(None);
            panic!("injected {point} panic");
        }
    }

    fn webview(&self, index: usize) -> WebViewHandle {
        self.created.borrow()[index]
    }

    fn queue(&self, webview: WebViewHandle, event: HostEvent) {
        self.updates
            .borrow_mut()
            .entry(webview)
            .or_default()
            .push_back(event);
    }
}

struct TestHost(Rc<TestState>);

/// Hosts both engines, so the boundary's per-engine rules can be tested in any build.
impl FfiHost for TestHost {
    fn hosts(_engine: u32) -> bool {
        true
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        LOG.with(|log| log.borrow_mut().push("host-drop".into()));
    }
}

impl Host for TestHost {
    fn set_webview_registrar(&mut self, registrar: WebViewRegistrar) {
        *self.0.registrar.borrow_mut() = Some(registrar);
    }

    fn create_webview(
        &mut self,
        _session: SessionHandle,
        webview: WebViewHandle,
    ) -> Result<(), HostError> {
        self.0.maybe_panic("create");
        self.0.created.borrow_mut().push(webview);
        Ok(())
    }

    fn destroy_webview(&mut self, webview: WebViewHandle) -> Result<(), HostError> {
        self.0.maybe_panic("destroy");
        self.0.call(format!("destroy:{}", webview.raw()));
        if let Some(error) = self.0.destroy_error.take() {
            return Err(error);
        }
        if self.0.dialog_on_destroy.get() {
            if let Some(registrar) = self.0.registrar.borrow().as_ref() {
                registrar.record_event(
                    webview,
                    HostEvent::SimpleDialogDismissed {
                        dialog_id: "teardown-dialog".into(),
                    },
                );
            }
        }
        Ok(())
    }

    fn perform_all_updates(
        &mut self,
        webviews: &[WebViewHandle],
    ) -> Result<Vec<(WebViewHandle, Result<Vec<HostEvent>, HostError>)>, HostError> {
        self.0.maybe_panic("update");
        if let Some(during) = self.0.during_update.borrow_mut().take() {
            during();
        }
        if self.0.engine_error.replace(false) {
            // Like SurfaceHost, keep the views' events on their handles through the registrar.
            if let Some(registrar) = self.0.registrar.borrow().as_ref() {
                for &webview in webviews {
                    for event in self
                        .0
                        .updates
                        .borrow_mut()
                        .remove(&webview)
                        .unwrap_or_default()
                    {
                        registrar.record_event(webview, event);
                    }
                }
            }
            return Err(HostError::new("engine failed"));
        }
        let closes = self.0.closes.take();
        if let Some(registrar) = self.0.registrar.borrow().as_ref() {
            for webview in closes {
                registrar.retire_webview(webview);
            }
        }
        Ok(webviews
            .iter()
            .map(|&webview| {
                let events = self
                    .0
                    .updates
                    .borrow_mut()
                    .remove(&webview)
                    .unwrap_or_default();
                (webview, Ok(events.into()))
            })
            .collect())
    }

    fn attach_surface_with_viewport(
        &mut self,
        webview: WebViewHandle,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.0.call(format!(
            "attach:{}:{}:{}x{}",
            webview.raw(),
            surface.id(),
            viewport.size.width,
            viewport.size.height
        ));
        self.0.maybe_panic("attach");
        if self.0.fail_attach.replace(false) {
            return Err(HostError::new("attach failed"));
        }
        Ok(Vec::new())
    }

    fn update_surface_viewport(
        &mut self,
        webview: WebViewHandle,
        viewport: SurfaceViewport,
        _previous: SurfaceViewport,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.0.call(format!(
            "viewport:{}:{}x{}",
            webview.raw(),
            viewport.size.width,
            viewport.size.height
        ));
        self.0.maybe_panic("viewport");
        if self.0.fail_viewport.replace(false) {
            return Err(HostError::new("viewport failed"));
        }
        Ok(Vec::new())
    }

    fn detach_surface(&mut self, webview: WebViewHandle) -> Result<Vec<HostEvent>, HostError> {
        self.0.maybe_panic("detach");
        self.0.call(format!("detach:{}", webview.raw()));
        if self.0.fail_detach.replace(false) {
            return Err(HostError::new("detach failed"));
        }
        Ok(Vec::new())
    }

    fn dispatch_webview_command(
        &mut self,
        webview: WebViewHandle,
        command: &WebViewCommand,
    ) -> Result<Vec<HostEvent>, HostError> {
        let name = match command {
            WebViewCommand::LoadUrl(request) => format!("load:{}", request.url),
            WebViewCommand::Reload => "reload".into(),
            WebViewCommand::GoBack => "go-back".into(),
            WebViewCommand::GoForward => "go-forward".into(),
            WebViewCommand::Focus => "focus".into(),
            WebViewCommand::Blur => "blur".into(),
            WebViewCommand::StopLoading => {
                return Err(HostError::new("stop loading is unsupported"));
            }
        };
        self.0.call(format!("command:{}:{name}", webview.raw()));
        Ok(Vec::new())
    }

    fn evaluate_javascript(
        &mut self,
        webview: WebViewHandle,
        evaluation_id: &str,
        _script: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.0.maybe_panic("evaluate");
        self.0
            .call(format!("evaluate:{}:{evaluation_id}", webview.raw()));
        Ok(vec![HostEvent::JavaScriptEvaluationResult {
            evaluation_id: evaluation_id.to_owned(),
            ok: true,
            value_json: Some("2".into()),
            error_type: None,
        }])
    }

    fn resolve_navigation_request(
        &mut self,
        webview: WebViewHandle,
        navigation_id: &str,
        allow: bool,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.0.call(format!(
            "navigation:{}:{navigation_id}:{allow}",
            webview.raw()
        ));
        Ok(Vec::new())
    }

    fn resolve_simple_dialog(
        &mut self,
        webview: WebViewHandle,
        dialog_id: &str,
        confirmed: bool,
        prompt_value: Option<&str>,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.0.call(format!(
            "dialog:{}:{dialog_id}:{confirmed}:{prompt_value:?}",
            webview.raw()
        ));
        Ok(Vec::new())
    }

    fn resolve_context_menu(
        &mut self,
        webview: WebViewHandle,
        context_menu_id: &str,
        action: ContextMenuAction,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.0.call(format!(
            "context-menu:{}:{context_menu_id}:{}",
            webview.raw(),
            action.as_str()
        ));
        Ok(Vec::new())
    }

    fn dismiss_context_menu(
        &mut self,
        webview: WebViewHandle,
        context_menu_id: &str,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.0.call(format!(
            "dismiss-context-menu:{}:{context_menu_id}",
            webview.raw()
        ));
        Ok(Vec::new())
    }

    fn dispatch_input_event(
        &mut self,
        webview: WebViewHandle,
        event: &HostInputEvent,
    ) -> Result<Vec<HostEvent>, HostError> {
        self.0.maybe_panic("input");
        self.0.call(format!("input:{}:{event:?}", webview.raw()));
        Ok(Vec::new())
    }

    fn observe_webview_events(
        &mut self,
        _webview: WebViewHandle,
        _events: &[HostEvent],
    ) -> Result<(), HostError> {
        Ok(())
    }
}

const STORE_ID: [u8; 16] = [0x42; 16];

fn status(result: FfiResult) -> Status {
    match result {
        Ok(()) => Status::Ok,
        Err(failure) => {
            set_last_error(&failure.message);
            failure.status
        }
    }
}

fn last_error() -> String {
    let length = unsafe { explorerkit_ffi_copy_last_error(ptr::null_mut(), 0) };
    let mut buffer = vec![0_u8; length + 1];
    unsafe { explorerkit_ffi_copy_last_error(buffer.as_mut_ptr().cast(), buffer.len()) };
    buffer.pop();
    String::from_utf8(buffer).unwrap()
}

struct Fixture {
    state: Rc<TestState>,
    runtime: u64,
}

fn runtime_with_wake(wake: Option<WakeCallback>, context: *mut c_void) -> Fixture {
    let state = Rc::new(TestState::default());
    let host_state = state.clone();
    let mut runtime = 0;
    assert_eq!(
        status(unsafe {
            create_runtime(wake, context, STORE_ID.as_ptr(), &mut runtime, |_, _, _| {
                Ok(TestHost(host_state))
            })
        }),
        Status::Ok
    );
    assert_ne!(runtime, 0);
    Fixture { state, runtime }
}

fn runtime() -> Fixture {
    runtime_with_wake(None, ptr::null_mut())
}

impl Fixture {
    fn view(&self) -> u64 {
        self.view_of(ENGINE_SERVO)
    }

    fn view_of(&self, engine: u32) -> u64 {
        let mut view = 0;
        assert_eq!(
            status(unsafe { create_view::<TestHost>(self.runtime, engine, &mut view) }),
            Status::Ok
        );
        view
    }

    fn update(&self) -> (Status, String) {
        let mut bytes = ptr::null_mut();
        let mut length = 0;
        let result =
            status(unsafe { update_runtime::<TestHost>(self.runtime, &mut bytes, &mut length) });
        let json = if bytes.is_null() {
            String::new()
        } else {
            let json =
                String::from_utf8(unsafe { std::slice::from_raw_parts(bytes, length) }.to_vec())
                    .unwrap();
            unsafe { explorerkit_ffi_bytes_free(bytes, length) };
            json
        };
        (result, json)
    }

    fn destroy(&self) -> Status {
        status(destroy_runtime::<TestHost>(self.runtime))
    }

    fn calls(&self) -> Vec<String> {
        self.state.calls.take()
    }
}

const VIEWPORT: ExplorerKitFFIViewport = ExplorerKitFFIViewport {
    x: 0,
    y: 0,
    width: 320,
    height: 240,
    scale_factor: 2.0,
};

/// A real `NSObject` standing in for parent `id` on this thread.
fn parent(id: usize) -> *mut c_void {
    PARENTS.with(|parents| {
        *parents
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| new_object() as usize)
    }) as *mut c_void
}

fn attach(view: u64, parent: *mut c_void) -> Status {
    status(attach_view::<TestHost>(view, parent, VIEWPORT))
}

fn command(view: u64, json: &str) -> Status {
    status(unsafe { dispatch_view_command::<TestHost>(view, json.as_ptr(), json.len()) })
}

fn focus_input() -> ExplorerKitFFIInput {
    let mut focus = input(INPUT_FOCUS);
    focus.is_focused = 1;
    focus
}

/// Every view call, as the C boundary sees it.
fn view_statuses(view: u64) -> Vec<Status> {
    vec![
        attach(view, parent(9)),
        status(update_view_viewport::<TestHost>(view, VIEWPORT)),
        status(detach_view::<TestHost>(view)),
        command(view, r#"{"version":1,"command":"reload"}"#),
        status(dispatch_view_input::<TestHost>(view, focus_input())),
    ]
}

#[test]
fn handles_are_never_reused_and_exhaust_at_2_pow_53() {
    let fixture = runtime();
    let first = fixture.view();
    let second = fixture.view();
    let other = runtime();
    let mut handles = vec![fixture.runtime, first, second, other.runtime];
    assert_eq!(status(destroy_view::<TestHost>(first)), Status::Ok);
    handles.push(fixture.view());
    handles.sort_unstable();
    handles.dedup();
    assert_eq!(handles.len(), 5);
    assert!(handles.iter().all(|&handle| handle != 0));

    let counter = AtomicU64::new(MAX_HANDLE - 1);
    assert_eq!(allocate_handle_from(&counter), Some(MAX_HANDLE - 1));
    assert_eq!(allocate_handle_from(&counter), Some(MAX_HANDLE));
    assert_eq!(allocate_handle_from(&counter), None);
    assert_eq!(allocate_handle_from(&counter), None);
}

#[test]
fn a_handle_of_the_other_kind_is_stale() {
    let fixture = runtime();
    let view = fixture.view();
    assert!(view_statuses(fixture.runtime)
        .into_iter()
        .all(|status| status == Status::StaleHandle));
    assert_eq!(
        status(destroy_view::<TestHost>(fixture.runtime)),
        Status::StaleHandle
    );
    let as_runtime = Fixture {
        state: fixture.state.clone(),
        runtime: view,
    };
    assert_eq!(as_runtime.update().0, Status::StaleHandle);
    assert_eq!(as_runtime.destroy(), Status::StaleHandle);
    let mut nested = 0;
    for engine in [ENGINE_SERVO, ENGINE_SYSTEM_WEBVIEW, 0] {
        assert_eq!(
            status(unsafe { create_view::<TestHost>(view, engine, &mut nested) }),
            Status::StaleHandle,
            "engine {engine}"
        );
    }
    assert_eq!(fixture.update(), (Status::Ok, "[]".into()));
}

#[test]
fn calls_off_the_main_thread_fail_before_lookup() {
    let fixture = runtime();
    let view = fixture.view();
    OFF_MAIN.with(|off| off.set(true));

    let mut out = u64::MAX;
    assert_eq!(
        status(unsafe {
            create_runtime(
                None,
                ptr::null_mut(),
                STORE_ID.as_ptr(),
                &mut out,
                |_, _, _| Ok(TestHost(Rc::default())),
            )
        }),
        Status::WrongThread
    );
    assert_eq!(out, 0, "out_runtime is 0 on failure");
    out = u64::MAX;
    assert_eq!(
        status(unsafe { create_view::<TestHost>(fixture.runtime, ENGINE_SERVO, &mut out) }),
        Status::WrongThread
    );
    assert_eq!(out, 0, "out_view is 0 on failure");
    assert!(view_statuses(view)
        .into_iter()
        .all(|status| status == Status::WrongThread));
    let mut bytes = ptr::dangling_mut::<u8>();
    let mut length = usize::MAX;
    assert_eq!(
        status(unsafe { update_runtime::<TestHost>(fixture.runtime, &mut bytes, &mut length) }),
        Status::WrongThread
    );
    assert_eq!((bytes, length), (ptr::null_mut(), 0), "no bytes on failure");
    assert_eq!(status(destroy_view::<TestHost>(view)), Status::WrongThread);
    assert_eq!(fixture.destroy(), Status::WrongThread);
    assert_eq!(
        status(update_view_viewport::<TestHost>(u64::MAX, VIEWPORT)),
        Status::WrongThread
    );
    assert!(last_error().contains("main thread"));

    OFF_MAIN.with(|off| off.set(false));
    assert!(fixture.calls().is_empty());
    assert_eq!(attach(view, parent(1)), Status::Ok);
    assert_eq!(fixture.destroy(), Status::Ok);
}

#[test]
fn a_nested_call_is_busy_and_changes_nothing() {
    let fixture = runtime();
    let view = fixture.view();
    let nested = Rc::new(RefCell::new(Vec::new()));
    let seen = nested.clone();
    let runtime = fixture.runtime;
    *fixture.state.during_update.borrow_mut() = Some(Box::new(move || {
        let mut statuses = view_statuses(view);
        statuses.push(status(destroy_view::<TestHost>(view)));
        statuses.push(status(destroy_runtime::<TestHost>(runtime)));
        let mut out_runtime = u64::MAX;
        statuses.push(status(unsafe {
            create_runtime(
                None,
                ptr::null_mut(),
                STORE_ID.as_ptr(),
                &mut out_runtime,
                |_, _, _| Ok(TestHost(Rc::default())),
            )
        }));
        let mut out_view = u64::MAX;
        statuses.push(status(unsafe {
            create_view::<TestHost>(runtime, ENGINE_SERVO, &mut out_view)
        }));
        let mut bytes = ptr::dangling_mut::<u8>();
        let mut length = usize::MAX;
        statuses.push(status(unsafe {
            update_runtime::<TestHost>(runtime, &mut bytes, &mut length)
        }));
        assert_eq!((out_runtime, out_view), (0, 0));
        assert_eq!((bytes, length), (ptr::null_mut(), 0));
        *seen.borrow_mut() = statuses;
    }));

    assert_eq!(fixture.update(), (Status::Ok, "[]".into()));
    assert_eq!(nested.borrow().len(), 10);
    assert!(nested.borrow().iter().all(|status| *status == Status::Busy));
    assert_eq!(fixture.state.created.borrow().len(), 1);
    assert!(fixture.calls().is_empty());
    assert_eq!(attach(view, parent(1)), Status::Ok);
}

/// # Safety
///
/// `context` must point to a live `AtomicUsize`.
unsafe extern "C" fn count_wake(context: *mut c_void, _runtime: u64) {
    unsafe { &*(context as *const AtomicUsize) }.fetch_add(1, Ordering::Relaxed);
}

#[test]
fn a_panic_retires_the_runtime_and_all_its_views() {
    for point in [
        "evaluate", "input", "update", "attach", "viewport", "detach", "destroy", "create",
    ] {
        let wakes = AtomicUsize::new(0);
        let fixture = runtime_with_wake(
            Some(count_wake),
            (&wakes as *const AtomicUsize).cast_mut().cast(),
        );
        let first = fixture.view();
        let second = fixture.view();
        assert_eq!(attach(first, parent(1)), Status::Ok);
        let gate = with_registry(|registry| {
            let address = registry.runtimes[&fixture.runtime];
            unsafe { &*(address as *const FfiRuntime<TestHost>) }
                .wake
                .clone()
        });
        take_log();
        fixture.state.panic_on.set(Some(point));

        let mut created = u64::MAX;
        let result = match point {
            "evaluate" => command(
                first,
                r#"{"version":1,"command":"evaluateJavaScript","evaluationId":"e","script":"1"}"#,
            ),
            "input" => status(dispatch_view_input::<TestHost>(second, focus_input())),
            "update" => fixture.update().0,
            "attach" => attach(second, parent(2)),
            "viewport" => status(update_view_viewport::<TestHost>(first, VIEWPORT)),
            "detach" => status(detach_view::<TestHost>(first)),
            "destroy" => status(destroy_view::<TestHost>(first)),
            _ => status(unsafe {
                create_view::<TestHost>(fixture.runtime, ENGINE_SERVO, &mut created)
            }),
        };
        assert_eq!(result, Status::Panic, "{point}");
        assert!(last_error().contains("panicked"));
        assert_eq!(created, if point == "create" { 0 } else { u64::MAX });
        gate.wake();
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        for view in [first, second] {
            assert!(view_statuses(view)
                .into_iter()
                .all(|status| status == Status::StaleHandle));
            assert_eq!(status(destroy_view::<TestHost>(view)), Status::StaleHandle);
        }
        assert_eq!(fixture.update().0, Status::StaleHandle);
        assert_eq!(fixture.destroy(), Status::StaleHandle);
        assert_eq!(retain_count(parent(1)), 0, "{point}");
        assert_eq!(retain_count(parent(2)), 0, "{point}");
        let log = take_log();
        let host_drop = log.iter().position(|entry| entry == "host-drop").unwrap();
        let first_parent = format!("release:{}", parent(1) as usize);
        let first_release = log.iter().position(|entry| *entry == first_parent);
        assert!(
            first_release.is_some_and(|index| index > host_drop),
            "{point}: the parent outlives the host: {log:?}"
        );
        if point == "attach" {
            let second_parent = format!("release:{}", parent(2) as usize);
            let second_release = log.iter().position(|entry| *entry == second_parent);
            assert!(
                second_release.is_some_and(|index| index > host_drop),
                "{point}: retirement releases the parent being attached: {log:?}"
            );
        }
    }
}

#[test]
fn every_controller_command_reaches_its_runtime_call() {
    let fixture = runtime();
    let view = fixture.view();
    let webview = fixture.state.webview(0).raw();
    for json in [
        r#"{"version":1,"command":"loadUrl","url":"https://example.com/"}"#,
        r#"{"version":1,"command":"reload"}"#,
        r#"{"version":1,"command":"goBack"}"#,
        r#"{"version":1,"command":"goForward"}"#,
        r#"{"version":1,"command":"focus"}"#,
        r#"{"version":1,"command":"blur"}"#,
        r#"{"version":1,"command":"evaluateJavaScript","evaluationId":"evaluation-1","script":"1 + 1"}"#,
        r#"{"version":1,"command":"resolveNavigationRequest","navigationId":"navigation-1","allow":true}"#,
        r#"{"version":1,"command":"resolveSimpleDialog","dialogId":"dialog-1","confirmed":true,"promptValue":"Servo"}"#,
        r#"{"version":1,"command":"resolveContextMenu","contextMenuId":"context-menu-1","action":"copy-link"}"#,
        r#"{"version":1,"command":"dismissContextMenu","contextMenuId":"context-menu-2"}"#,
    ] {
        assert_eq!(command(view, json), Status::Ok, "{json}");
    }
    assert_eq!(
        fixture.calls(),
        vec![
            format!("command:{webview}:load:https://example.com/"),
            format!("command:{webview}:reload"),
            format!("command:{webview}:go-back"),
            format!("command:{webview}:go-forward"),
            format!("command:{webview}:focus"),
            format!("command:{webview}:blur"),
            format!("evaluate:{webview}:evaluation-1"),
            format!("navigation:{webview}:navigation-1:true"),
            format!("dialog:{webview}:dialog-1:true:Some(\"Servo\")"),
            format!("context-menu:{webview}:context-menu-1:copy-link"),
            format!("dismiss-context-menu:{webview}:context-menu-2"),
        ]
    );

    assert_eq!(
        command(view, r#"{"version":1,"command":"stopLoading"}"#),
        Status::RuntimeError
    );
    assert!(last_error().contains("unsupported"));
    assert_eq!(
        command(view, r#"{"version":2,"command":"reload"}"#),
        Status::InvalidArgument
    );
    assert_eq!(command(view, "{"), Status::InvalidArgument);
    assert_eq!(
        status(unsafe { dispatch_view_command::<TestHost>(view, ptr::null(), 1) }),
        Status::InvalidArgument
    );
    let oversized = vec![b' '; MAX_COMMAND_BYTES + 1];
    assert_eq!(
        status(unsafe {
            dispatch_view_command::<TestHost>(view, oversized.as_ptr(), oversized.len())
        }),
        Status::InvalidArgument
    );
    assert_eq!(
        status(unsafe { dispatch_view_command::<TestHost>(view, [0xFF].as_ptr(), 1) }),
        Status::InvalidArgument
    );
    assert!(fixture.calls().is_empty());
}

#[test]
fn update_wraps_each_event_with_its_view_handle() {
    let fixture = runtime();
    let first = fixture.view();
    let second = fixture.view();
    fixture.state.queue(
        fixture.state.webview(0),
        HostEvent::FaviconChanged { favicon: None },
    );
    fixture.state.queue(
        fixture.state.webview(0),
        HostEvent::DocumentLoaded {
            url: "https://example.com/".into(),
            http_status: None,
        },
    );
    fixture.state.queue(
        fixture.state.webview(0),
        HostEvent::Error {
            url: None,
            code: -1,
            message: "first".into(),
        },
    );
    fixture.state.queue(
        fixture.state.webview(1),
        HostEvent::FocusChanged { is_focused: true },
    );
    assert_eq!(attach(first, parent(1)), Status::Ok);

    let (result, json) = fixture.update();
    assert_eq!(result, Status::Ok);
    assert_eq!(
        json,
        format!(
            r#"[{{"view":{first},"event":{}}},{{"view":{first},"event":{}}},{{"view":{second},"event":{}}}]"#,
            encode_host_event_bridge(&HostEvent::SurfaceAttached {
                size: SurfaceSize::new(320, 240)
            }),
            encode_host_event_bridge(&HostEvent::Error {
                url: None,
                code: -1,
                message: "first".into(),
            }),
            encode_host_event_bridge(&HostEvent::FocusChanged { is_focused: true }),
        )
    );
    assert_eq!(fixture.update(), (Status::Ok, "[]".into()));
}

#[test]
fn a_destroyed_view_delivers_its_teardown_receipt_once() {
    let fixture = runtime();
    let view = fixture.view();
    let sibling = fixture.view();
    assert_eq!(attach(view, parent(1)), Status::Ok);
    fixture.update();
    fixture.state.dialog_on_destroy.set(true);

    assert_eq!(status(destroy_view::<TestHost>(view)), Status::Ok);
    assert_eq!(retain_count(parent(1)), 0);
    assert!(view_statuses(view)
        .into_iter()
        .all(|status| status == Status::StaleHandle));
    assert_eq!(status(destroy_view::<TestHost>(view)), Status::StaleHandle);

    let (result, json) = fixture.update();
    assert_eq!(result, Status::Ok);
    assert_eq!(
        json,
        format!(
            r#"[{{"view":{view},"event":{}}}]"#,
            encode_host_event_bridge(&HostEvent::SimpleDialogDismissed {
                dialog_id: "teardown-dialog".into()
            })
        )
    );
    assert_eq!(fixture.update(), (Status::Ok, "[]".into()));
    assert_eq!(attach(sibling, parent(2)), Status::Ok);
}

#[test]
fn a_closed_page_retires_its_handle_and_updates_keep_succeeding() {
    let fixture = runtime();
    let closing = fixture.view();
    let sibling = fixture.view();
    assert_eq!(attach(closing, parent(1)), Status::Ok);
    assert_eq!(attach(sibling, parent(2)), Status::Ok);
    fixture.update();
    fixture
        .state
        .closes
        .borrow_mut()
        .push(fixture.state.webview(0));
    fixture.state.queue(
        fixture.state.webview(1),
        HostEvent::FocusChanged { is_focused: true },
    );

    let (result, json) = fixture.update();
    assert_eq!(result, Status::Ok);
    assert!(json.contains(&format!(r#"{{"view":{closing},"event":{{"name":"closed""#)));
    assert!(json.contains(&format!(
        r#"{{"view":{sibling},"event":{{"name":"focusChanged""#
    )));
    assert_eq!(retain_count(parent(1)), 0);
    assert!(view_statuses(closing)
        .into_iter()
        .all(|status| status == Status::StaleHandle));
    assert_eq!(
        status(destroy_view::<TestHost>(closing)),
        Status::StaleHandle
    );

    for _ in 0..3 {
        assert_eq!(fixture.update(), (Status::Ok, "[]".into()));
    }
    assert_eq!(
        command(sibling, r#"{"version":1,"command":"reload"}"#),
        Status::Ok
    );
    assert_eq!(retain_count(parent(2)), 1);
}

#[test]
fn a_command_before_the_close_is_drained_is_stale() {
    let fixture = runtime();
    let view = fixture.view();
    let registrar = fixture.state.registrar.borrow().clone().unwrap();
    registrar.retire_webview(fixture.state.webview(0));
    assert_eq!(
        command(view, r#"{"version":1,"command":"reload"}"#),
        Status::StaleHandle
    );
    let (result, json) = fixture.update();
    assert_eq!(result, Status::Ok);
    assert!(json.contains(r#""name":"closed""#));
}

#[test]
fn a_failed_surface_call_fails_only_that_view() {
    for failing in ["attach", "viewport", "detach"] {
        let fixture = runtime();
        let view = fixture.view();
        let sibling = fixture.view();
        assert_eq!(attach(sibling, parent(2)), Status::Ok);
        if failing != "attach" {
            assert_eq!(attach(view, parent(1)), Status::Ok);
        }
        let result = match failing {
            "attach" => {
                fixture.state.fail_attach.set(true);
                attach(view, parent(1))
            }
            "viewport" => {
                fixture.state.fail_viewport.set(true);
                status(update_view_viewport::<TestHost>(view, VIEWPORT))
            }
            _ => {
                fixture.state.fail_detach.set(true);
                status(detach_view::<TestHost>(view))
            }
        };
        assert_eq!(result, Status::ViewFailed, "{failing}");
        assert!(last_error().contains(&format!("{failing} failed")));
        assert!(view_statuses(view)
            .into_iter()
            .all(|status| status == Status::ViewFailed));
        assert_eq!(retain_count(parent(1)), 1, "a failed view keeps its parent");

        assert_eq!(fixture.update().0, Status::Ok);
        assert_eq!(
            command(sibling, r#"{"version":1,"command":"reload"}"#),
            Status::Ok
        );
        assert_eq!(status(destroy_view::<TestHost>(view)), Status::Ok);
        assert_eq!(retain_count(parent(1)), 0);
        assert_eq!(status(destroy_view::<TestHost>(view)), Status::StaleHandle);
        assert_eq!(fixture.destroy(), Status::Ok);
        assert_eq!(retain_count(parent(2)), 0);
    }
}

#[test]
fn preflight_rejections_leave_the_view_usable() {
    let fixture = runtime();
    let view = fixture.view();
    assert_eq!(
        status(attach_view::<TestHost>(view, ptr::null_mut(), VIEWPORT)),
        Status::InvalidArgument
    );
    assert_eq!(
        status(attach_view::<TestHost>(
            view,
            parent(1),
            ExplorerKitFFIViewport {
                width: 0,
                ..VIEWPORT
            }
        )),
        Status::InvalidArgument
    );
    assert_eq!(retain_count(parent(1)), 0);
    assert_eq!(
        status(update_view_viewport::<TestHost>(view, VIEWPORT)),
        Status::RuntimeError,
        "a detached viewport update is a state error"
    );
    assert_eq!(status(detach_view::<TestHost>(view)), Status::Ok);
    assert_eq!(attach(view, parent(1)), Status::Ok);
    assert_eq!(attach(view, parent(1)), Status::InvalidArgument);
    assert_eq!(retain_count(parent(1)), 1);
    assert_eq!(status(detach_view::<TestHost>(view)), Status::Ok);
    assert_eq!(retain_count(parent(1)), 0);
    assert_eq!(status(detach_view::<TestHost>(view)), Status::Ok);

    let mut out = u64::MAX;
    assert_eq!(
        status(unsafe { create_view::<TestHost>(fixture.runtime, 0, &mut out) }),
        Status::InvalidArgument
    );
}

#[test]
fn a_null_store_id_selects_the_default_store_and_hosts_system_views() {
    let mut runtime = 0;
    let mut received = Some([0x42; 16]);
    assert_eq!(
        status(unsafe {
            create_runtime(
                None,
                ptr::null_mut(),
                ptr::null(),
                &mut runtime,
                |_, _, store| {
                    received = store;
                    Ok(TestHost(Rc::default()))
                },
            )
        }),
        Status::Ok
    );
    assert_eq!(received, None);
    let mut view = 0;
    assert_eq!(
        status(unsafe { create_view::<TestHost>(runtime, ENGINE_SYSTEM_WEBVIEW, &mut view) }),
        Status::Ok
    );
    assert_ne!(view, 0);
    assert_eq!(status(destroy_runtime::<TestHost>(runtime)), Status::Ok);
}

#[test]
fn destroy_keeps_a_view_only_while_the_host_keeps_it() {
    let fixture = runtime();
    let view = fixture.view();
    assert_eq!(attach(view, parent(1)), Status::Ok);
    fixture
        .state
        .destroy_error
        .set(Some(HostError::new("exported frames are held")));
    assert_eq!(status(destroy_view::<TestHost>(view)), Status::RuntimeError);
    assert_eq!(retain_count(parent(1)), 1);
    assert_eq!(
        command(view, r#"{"version":1,"command":"reload"}"#),
        Status::Ok
    );

    fixture
        .state
        .destroy_error
        .set(Some(HostError::view_released("detach failed")));
    assert_eq!(status(destroy_view::<TestHost>(view)), Status::Ok);
    assert_eq!(retain_count(parent(1)), 0);
    assert_eq!(status(destroy_view::<TestHost>(view)), Status::StaleHandle);
}

#[test]
fn one_runtime_owns_servo_until_it_is_destroyed() {
    let owner = runtime();
    let owner_view = owner.view();
    let other = runtime();
    let other_view = other.view();
    assert_eq!(attach(owner_view, parent(1)), Status::Ok);

    assert_eq!(attach(other_view, parent(2)), Status::RuntimeError);
    assert!(last_error().contains("another ExplorerKitFFI runtime owns Servo"));
    assert_eq!(retain_count(parent(2)), 0);
    assert!(other.calls().is_empty());
    assert_eq!(
        command(other_view, r#"{"version":1,"command":"reload"}"#),
        Status::Ok
    );

    assert_eq!(status(destroy_view::<TestHost>(owner_view)), Status::Ok);
    assert_eq!(attach(other_view, parent(2)), Status::RuntimeError);
    assert_eq!(owner.destroy(), Status::Ok);
    assert_eq!(attach(other_view, parent(2)), Status::Ok);
}

#[test]
fn system_views_take_native_input_and_leave_servo_unclaimed() {
    let owner = runtime();
    let servo = owner.view();
    assert_eq!(attach(servo, parent(1)), Status::Ok);

    let other = runtime();
    let system = other.view_of(ENGINE_SYSTEM_WEBVIEW);
    assert_eq!(attach(system, parent(2)), Status::Ok);
    assert_eq!(
        status(dispatch_view_input::<TestHost>(system, focus_input())),
        Status::Unsupported
    );
    assert!(last_error().contains("system web views receive native AppKit input"));
    assert_eq!(
        status(dispatch_view_input::<TestHost>(system, input(u32::MAX))),
        Status::InvalidArgument,
        "an invalid event is checked before the engine"
    );
    assert_eq!(
        status(dispatch_view_input::<TestHost>(servo, focus_input())),
        Status::Ok
    );

    let servo_elsewhere = other.view();
    assert_eq!(attach(servo_elsewhere, parent(3)), Status::RuntimeError);
    assert!(last_error().contains("another ExplorerKitFFI runtime owns Servo"));
    assert_eq!(other.destroy(), Status::Ok);
    assert_eq!(owner.destroy(), Status::Ok);
}

#[test]
fn a_reserved_store_id_refuses_system_views_but_not_servo_views() {
    let mut last = [0; 16];
    last[15] = 1;
    for store_id in [[0; 16], last] {
        let mut runtime = 0;
        assert_eq!(
            status(unsafe {
                create_runtime(
                    None,
                    ptr::null_mut(),
                    store_id.as_ptr(),
                    &mut runtime,
                    |_, _, _| Ok(TestHost(Rc::default())),
                )
            }),
            Status::Ok
        );
        let mut view = u64::MAX;
        assert_eq!(
            status(unsafe { create_view::<TestHost>(runtime, ENGINE_SYSTEM_WEBVIEW, &mut view) }),
            Status::InvalidArgument
        );
        assert_eq!(view, 0);
        assert!(last_error().contains("store_id is reserved by WebKit"));
        assert_eq!(
            status(unsafe { create_view::<TestHost>(runtime, ENGINE_SERVO, &mut view) }),
            Status::Ok
        );
        assert_eq!(status(destroy_runtime::<TestHost>(runtime)), Status::Ok);
    }
}

/// The macOS host serves exactly the engines this build compiles in, and names the missing
/// feature for the others.
#[test]
fn the_macos_host_serves_the_compiled_engines() {
    for (engine, compiled, feature) in [
        (ENGINE_SERVO, cfg!(feature = "servo"), "servo feature"),
        (
            ENGINE_SYSTEM_WEBVIEW,
            cfg!(feature = "system-webview"),
            "system-webview feature",
        ),
    ] {
        assert_eq!(PlatformHost::hosts(engine), compiled, "engine {engine}");
        assert!(
            unsupported_engine(engine).contains(feature),
            "engine {engine}"
        );
    }
    assert!(!PlatformHost::hosts(0));
}

#[test]
fn the_adapter_recovers_from_a_runtime_error_by_recreating() {
    let owner = runtime();
    let owner_view = owner.view();
    assert_eq!(attach(owner_view, parent(1)), Status::Ok);
    let failed = runtime();
    let failed_view = failed.view();
    assert_eq!(attach(failed_view, parent(2)), Status::RuntimeError);

    assert_eq!(failed.destroy(), Status::Ok);
    assert_eq!(
        command(failed_view, r#"{"version":1,"command":"reload"}"#),
        Status::StaleHandle
    );
    assert_eq!(owner.destroy(), Status::Ok);
    let replacement = runtime();
    let replacement_view = replacement.view();
    assert_eq!(attach(replacement_view, parent(2)), Status::Ok);
    assert_eq!(
        command(replacement_view, r#"{"version":1,"command":"reload"}"#),
        Status::Ok
    );
    assert_eq!(replacement.update().0, Status::Ok);
}

#[test]
fn an_engine_error_during_update_drops_no_event() {
    let fixture = runtime();
    let view = fixture.view();
    assert_eq!(
        command(
            view,
            r#"{"version":1,"command":"evaluateJavaScript","evaluationId":"before","script":"1"}"#
        ),
        Status::Ok
    );
    fixture.state.queue(
        fixture.state.webview(0),
        HostEvent::FocusChanged { is_focused: true },
    );
    fixture.state.engine_error.set(true);

    let (result, json) = fixture.update();
    assert_eq!(result, Status::RuntimeError);
    assert!(last_error().contains("engine failed"));
    assert!(json.contains(r#""evaluationId":"before""#));
    assert!(json.contains(&format!(
        r#"{{"view":{view},"event":{{"name":"focusChanged""#
    )));

    assert_eq!(fixture.update(), (Status::Ok, "[]".into()));
}

#[test]
fn runtime_destroy_releases_parents_after_the_host() {
    let fixture = runtime();
    let view = fixture.view();
    let before = objc_retain_count(parent(1));
    assert_eq!(attach(view, parent(1)), Status::Ok);
    assert_eq!(objc_retain_count(parent(1)), before + 1);
    take_log();
    fixture.calls();
    assert_eq!(fixture.destroy(), Status::Ok);
    assert_eq!(objc_retain_count(parent(1)), before);
    assert_eq!(
        take_log(),
        vec![
            "host-drop".to_owned(),
            format!("release:{}", parent(1) as usize)
        ]
    );
    assert_eq!(
        fixture.calls(),
        vec![format!("detach:{}", fixture.state.webview(0).raw())]
    );
    assert_eq!(
        command(view, r#"{"version":1,"command":"reload"}"#),
        Status::StaleHandle
    );
}

#[test]
fn last_error_copies_are_truncated_and_terminated() {
    set_last_error("abcdef");
    let mut buffer = [0x7F_u8; 4];
    assert_eq!(
        unsafe { explorerkit_ffi_copy_last_error(buffer.as_mut_ptr().cast(), buffer.len()) },
        6
    );
    assert_eq!(&buffer, b"abc\0");
    assert_eq!(last_error(), "abcdef");
    unsafe { explorerkit_ffi_bytes_free(ptr::null_mut(), 0) };

    set_last_error("ab\u{e9}");
    let mut buffer = [0x7F_u8; 4];
    assert_eq!(
        unsafe { explorerkit_ffi_copy_last_error(buffer.as_mut_ptr().cast(), buffer.len()) },
        4
    );
    assert_eq!(&buffer, b"ab\0\x7F", "a character is never split");
}

#[test]
fn last_error_belongs_to_its_thread() {
    set_last_error("main");
    thread::spawn(|| {
        assert_eq!(last_error(), "");
        set_last_error("worker");
        assert_eq!(last_error(), "worker");
    })
    .join()
    .unwrap();
    assert_eq!(last_error(), "main");
}

#[test]
fn a_retained_view_holds_one_real_objc_reference() {
    let object = new_object();
    let before = objc_retain_count(object);
    let retained = unsafe { RetainedView::retain(NonNull::new(object).unwrap()) };
    assert_eq!(objc_retain_count(object), before + 1);
    drop(retained);
    assert_eq!(objc_retain_count(object), before);
}

#[cfg(feature = "servo")]
#[test]
fn the_exported_servo_runtime_creates_updates_and_destroys() {
    let mut runtime = 0;
    assert_eq!(
        unsafe {
            explorerkit_ffi_runtime_create(None, ptr::null_mut(), STORE_ID.as_ptr(), &mut runtime)
        },
        Status::Ok
    );
    let mut view = 0;
    assert_eq!(
        unsafe { explorerkit_ffi_view_create(runtime, ENGINE_SERVO, &mut view) },
        Status::Ok
    );
    let mut bytes = ptr::null_mut();
    let mut length = 0;
    assert_eq!(
        unsafe { explorerkit_ffi_runtime_update(runtime, &mut bytes, &mut length) },
        Status::Ok
    );
    assert_eq!(unsafe { std::slice::from_raw_parts(bytes, length) }, b"[]");
    unsafe { explorerkit_ffi_bytes_free(bytes, length) };
    assert_eq!(explorerkit_ffi_view_detach(view), Status::Ok);
    assert_eq!(explorerkit_ffi_view_destroy(view), Status::Ok);
    assert_eq!(explorerkit_ffi_runtime_destroy(runtime), Status::Ok);
    assert_eq!(
        explorerkit_ffi_runtime_destroy(runtime),
        Status::StaleHandle
    );
}

fn input(kind: u32) -> ExplorerKitFFIInput {
    ExplorerKitFFIInput {
        kind,
        x: 0.0,
        y: 0.0,
        delta_x: 0.0,
        delta_y: 0.0,
        button_kind: 0,
        button_code: 0,
        action: 0,
        scroll_mode: 0,
        key_kind: 0,
        key_code: 0,
        text: ptr::null(),
        repeat: 0,
        is_composing: 0,
        is_focused: 0,
    }
}

fn input_status(value: ExplorerKitFFIInput) -> Status {
    status(input_event(value).map(|_| ()))
}

#[test]
fn input_abi_preserves_character_named_and_other_button_values() {
    let enter_text = c"Enter";
    let mut character = input(INPUT_KEYBOARD);
    character.action = 1;
    character.text = enter_text.as_ptr();
    assert_eq!(
        input_event(character).unwrap(),
        HostInputEvent::Keyboard(KeyboardInputEvent {
            key: KeyboardInputKey::Character("Enter".into()),
            state: KeyboardInputState::Pressed,
            repeat: false,
            is_composing: false,
        })
    );

    let mut named = input(INPUT_KEYBOARD);
    named.key_kind = KEY_KIND_NAMED;
    named.key_code = 2;
    assert_eq!(
        input_event(named).unwrap(),
        HostInputEvent::Keyboard(KeyboardInputEvent::new(
            KeyboardInputKey::Named(KeyboardNamedKey::Enter),
            KeyboardInputState::Released,
        ))
    );
    named.text = enter_text.as_ptr();
    assert_eq!(input_status(named), Status::InvalidArgument);

    character.key_code = 1;
    assert_eq!(input_status(character), Status::InvalidArgument);

    let mut other = input(INPUT_POINTER_BUTTON);
    other.button_kind = POINTER_BUTTON_OTHER;
    other.button_code = u32::from(u16::MAX);
    assert!(matches!(
        input_event(other).unwrap(),
        HostInputEvent::Pointer(PointerInputEvent::Button {
            button: PointerButton::Other(u16::MAX),
            ..
        })
    ));
    other.button_code = u32::from(u16::MAX) + 1;
    assert_eq!(input_status(other), Status::InvalidArgument);
    let mut noncanonical = input(INPUT_POINTER_BUTTON);
    noncanonical.button_code = 1;
    assert_eq!(input_status(noncanonical), Status::InvalidArgument);
}

#[test]
fn coordinate_abi_preserves_child_local_physical_pixels() {
    let converted = viewport(ExplorerKitFFIViewport {
        x: 24,
        y: 36,
        width: 640,
        height: 480,
        scale_factor: 2.0,
    })
    .unwrap();
    assert_eq!(converted.origin, SurfacePoint::new(24, 36));
    assert_eq!(converted.size, SurfaceSize::new(640, 480));
    assert_eq!(converted.scale_factor, 2.0);

    let mut pointer = input(INPUT_POINTER_MOVE);
    pointer.x = 18.0;
    pointer.y = 26.0;
    assert!(matches!(
        input_event(pointer).unwrap(),
        HostInputEvent::Pointer(PointerInputEvent::Moved { x: 18.0, y: 26.0 })
    ));

    let mut wheel = input(INPUT_POINTER_WHEEL);
    wheel.x = 18.0;
    wheel.y = 26.0;
    wheel.delta_x = 3.5;
    wheel.delta_y = -12.25;
    wheel.scroll_mode = 1;
    assert!(matches!(
        input_event(wheel).unwrap(),
        HostInputEvent::Pointer(PointerInputEvent::Wheel {
            delta_x: 3.5,
            delta_y: -12.25,
            mode: PointerScrollMode::Pixels,
            x: 18.0,
            y: 26.0,
        })
    ));
}

#[test]
fn runtime_destroy_waits_for_an_in_flight_wake() {
    struct BlockingWake {
        calls: AtomicUsize,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    /// # Safety
    ///
    /// The test keeps `context` alive until the wake returns.
    unsafe extern "C" fn wake(context: *mut c_void, _runtime: u64) {
        let context = unsafe { &*(context as *const BlockingWake) };
        context.calls.fetch_add(1, Ordering::Relaxed);
        context.entered.send(()).unwrap();
        lock_unpoisoned(&context.release).recv().unwrap();
    }

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let context = Box::new(BlockingWake {
        calls: AtomicUsize::new(0),
        entered: entered_tx,
        release: Mutex::new(release_rx),
    });
    let fixture = runtime_with_wake(
        Some(wake),
        (&*context as *const BlockingWake).cast_mut().cast(),
    );
    let gate = with_registry(|registry| {
        let address = registry.runtimes[&fixture.runtime];
        unsafe { &*(address as *const FfiRuntime<TestHost>) }
            .wake
            .clone()
    });
    let waking = {
        let gate = gate.clone();
        thread::spawn(move || gate.wake())
    };
    entered_rx.recv().unwrap();

    let destroy_returned = Arc::new(AtomicBool::new(false));
    let releaser = {
        let destroy_returned = destroy_returned.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            assert!(!destroy_returned.load(Ordering::SeqCst));
            release_tx.send(()).unwrap();
        })
    };
    assert_eq!(fixture.destroy(), Status::Ok);
    destroy_returned.store(true, Ordering::SeqCst);
    waking.join().unwrap();
    releaser.join().unwrap();
    gate.wake();
    assert_eq!(context.calls.load(Ordering::Relaxed), 1);
}

#[cfg(not(any(feature = "servo", feature = "system-webview")))]
#[test]
fn a_build_without_an_engine_creates_runtimes_but_refuses_every_view() {
    let mut runtime = 0;
    assert_eq!(
        unsafe {
            explorerkit_ffi_runtime_create(None, ptr::null_mut(), STORE_ID.as_ptr(), &mut runtime)
        },
        Status::Ok
    );
    for (engine, reason) in [
        (
            ENGINE_SERVO,
            "no Servo engine; build it with the servo feature",
        ),
        (
            ENGINE_SYSTEM_WEBVIEW,
            "no system web view engine; build it with the system-webview feature",
        ),
    ] {
        let mut view = u64::MAX;
        assert_eq!(
            unsafe { explorerkit_ffi_view_create(runtime, engine, &mut view) },
            Status::Unsupported
        );
        assert_eq!(view, 0);
        assert!(last_error().contains(reason), "engine {engine}");
    }
    let mut bytes = ptr::null_mut();
    let mut length = 0;
    assert_eq!(
        unsafe { explorerkit_ffi_runtime_update(runtime, &mut bytes, &mut length) },
        Status::Ok
    );
    assert_eq!(unsafe { std::slice::from_raw_parts(bytes, length) }, b"[]");
    unsafe { explorerkit_ffi_bytes_free(bytes, length) };
    assert_eq!(explorerkit_ffi_runtime_destroy(runtime), Status::Ok);
}
