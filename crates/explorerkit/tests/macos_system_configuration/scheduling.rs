use std::{
    ptr::NonNull,
    rc::Rc,
    time::{Duration, Instant},
};

use block2::RcBlock;
use explorerkit::{
    events::{ExplorerKitEvent, HostEvent, LoadStatusKind},
    runtime::{NewWebViewDecision, Runtime},
    surface::{
        HostSurface, NativeSurface, SurfaceDelegate, SurfaceError, SurfaceFrame,
        SurfaceHostOptions, SurfaceSize, SurfaceTarget, SurfaceViewport,
    },
    webview::{
        macos::{
            AppKitNewWebViewDestination, AppKitViewDelegate, MacOsViewHost, MacOsViewHostOptions,
            MacOsWebViewKind, MacOsWebViewOptions, WebKitDataStoreIdentifier,
            WebKitInactiveSchedulingPolicy,
        },
        UserAgent, WebViewHandle,
    },
};
use objc2::{rc::autoreleasepool, rc::Retained, AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSView, NSWindow, NSWindowStyleMask,
};
use objc2_core_graphics::{CGEvent, CGEventField};
use objc2_foundation::{
    NSDate, NSDefaultRunLoopMode, NSError, NSPoint, NSProcessInfo, NSRect, NSSize, NSString, NSUUID,
};
use objc2_web_kit::{
    WKInactiveSchedulingPolicy, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
};
use raw_window_handle::{
    AppKitWindowHandle, DisplayHandle, HandleError, HasWindowHandle, RawWindowHandle, WindowHandle,
};

#[path = "password_autofill.rs"]
mod password_autofill;
#[path = "password_save.rs"]
mod password_save;

struct Parent(Retained<NSView>);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let view = NonNull::from(&*self.0).cast();
        // SAFETY: Parent retains the AppKit view for the borrowed lifetime.
        Ok(unsafe {
            WindowHandle::borrow_raw(RawWindowHandle::AppKit(AppKitWindowHandle::new(view)))
        })
    }
}

impl SurfaceDelegate for Parent {
    type Frame<'a> = SurfaceFrame<'a>;

    fn render_target(
        &mut self,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<SurfaceTarget<'_>, SurfaceError> {
        self.appkit_parent(surface, viewport).map(Into::into)
    }
}

impl AppKitViewDelegate for Parent {
    fn appkit_parent(
        &mut self,
        surface: &HostSurface,
        _: SurfaceViewport,
    ) -> Result<NativeSurface<'_>, SurfaceError> {
        if surface.id() == "missing" {
            return Err(SurfaceError::new("fixture slot is unavailable"));
        }
        Ok(NativeSurface::new(
            DisplayHandle::appkit(),
            Parent::window_handle(self).unwrap(),
        ))
    }
}

fn last_native(parent: &NSView) -> Retained<WKWebView> {
    parent
        .subviews()
        .lastObject()
        .expect("attached SDK container")
        .subviews()
        .firstObject()
        .expect("native child view")
        .downcast::<WKWebView>()
        .expect("WKWebView")
}

fn appkit_turn() {
    let mtm = MainThreadMarker::new().unwrap();
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: NSDefaultRunLoopMode is the process-wide AppKit mode constant.
        let mode = unsafe { NSDefaultRunLoopMode };
        if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&NSDate::distantPast()),
            mode,
            true,
        ) {
            app.sendEvent(&event);
        }
    });
}

fn wait<T>(label: &str, mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        appkit_turn();
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "{label} timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

thread_local! {
    /// Navigation requests the fixture answered without waiting for them.
    static ANSWERED: std::cell::RefCell<Vec<(WebViewHandle, String)>> = Default::default();
}

/// Takes the URLs of requests for `view` that were answered unasked-for.
fn answered(view: WebViewHandle) -> Vec<String> {
    ANSWERED.with(|answered| {
        let (mine, rest): (Vec<_>, Vec<_>) = answered
            .borrow_mut()
            .drain(..)
            .partition(|(answered, _)| *answered == view);
        *answered.borrow_mut() = rest;
        mine.into_iter().map(|(_, url)| url).collect()
    })
}

/// One pass over the runtime's events. Requests `extract` does not take are
/// allowed and recorded: system views navigate only once the app answers.
fn pump_events<T>(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    mut extract: impl FnMut(ExplorerKitEvent) -> Option<T>,
) -> Option<T> {
    runtime.perform_all_updates().unwrap();
    let mut found = None;
    for event in runtime.drain_events() {
        let request = match &event.event {
            HostEvent::Crashed { reason, .. } => panic!("fixture view crashed: {reason}"),
            HostEvent::PopupCreationFailed { error_message, .. } => {
                panic!("fixture popup failed: {error_message}");
            }
            HostEvent::NavigationRequested { navigation_id, url } => {
                Some((event.webview, navigation_id.clone(), url.clone()))
            }
            _ => None,
        };
        let dialog = match &event.event {
            HostEvent::SimpleDialogRequested { dialog_id, .. } => {
                Some((event.webview, dialog_id.clone()))
            }
            _ => None,
        };
        if found.is_none() {
            found = extract(event);
            if found.is_some() {
                continue;
            }
        }
        if let Some((view, navigation_id, url)) = request {
            ANSWERED.with(|answered| answered.borrow_mut().push((view, url)));
            runtime
                .resolve_navigation_request(view, &navigation_id, true)
                .unwrap();
        }
        // Page dialogs also wait for the app; unexpected ones are dismissed.
        if let Some((view, dialog_id)) = dialog {
            runtime
                .resolve_simple_dialog(view, &dialog_id, false, None)
                .unwrap();
        }
    }
    found
}

fn await_event<T>(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    label: &str,
    mut extract: impl FnMut(ExplorerKitEvent) -> Option<T>,
) -> T {
    wait(label, || pump_events(runtime, &mut extract))
}

/// Pumps events for `duration`, answering requests as `await_event` does.
fn settle(runtime: &mut Runtime<MacOsViewHost<Parent>>, duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        appkit_turn();
        pump_events(runtime, |_| None::<()>);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn navigation_request(event: ExplorerKitEvent, view: WebViewHandle) -> Option<(String, String)> {
    match event.event {
        HostEvent::NavigationRequested { navigation_id, url } if event.webview == view => {
            Some((navigation_id, url))
        }
        _ => None,
    }
}

fn await_navigation_request(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    view: WebViewHandle,
) -> (String, String) {
    await_event(runtime, "navigation request", |event| {
        navigation_request(event, view)
    })
}

/// Waits until `view` reports `url` and then finishes loading.
fn await_url(runtime: &mut Runtime<MacOsViewHost<Parent>>, view: WebViewHandle, url: &str) {
    let mut arrived = false;
    await_event(runtime, url, |event| {
        if event.webview != view {
            return None;
        }
        match &event.event {
            HostEvent::UrlChanged { url: changed } => arrived = changed == url,
            HostEvent::LoadStatusChanged {
                status: LoadStatusKind::Complete,
            } => return arrived.then_some(()),
            _ => {}
        }
        None
    });
}

/// Waits until `view` shows the served page titled `title`.
fn await_title(runtime: &mut Runtime<MacOsViewHost<Parent>>, view: WebViewHandle, title: &str) {
    await_event(runtime, title, |event| {
        (event.webview == view
            && matches!(&event.event, HostEvent::PageTitleChanged { title: Some(changed) } if changed == title))
        .then_some(())
    });
}

/// Serves `METHOD PATH` titled pages with a POST form, and `/redirect?to=X`
/// as a 302 to `X`, so the fixture can see redirects and form resubmission.
fn serve() -> String {
    serve_recording().0
}

fn serve_recording() -> (String, std::sync::mpsc::Receiver<(String, String)>) {
    let (send, receive) = std::sync::mpsc::channel();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        // One thread per connection: WebKit may open one and send nothing.
        for mut stream in listener.incoming().flatten() {
            let send = send.clone();
            std::thread::spawn(move || respond(&mut stream, send));
        }
    });
    (base, receive)
}

fn respond(
    stream: &mut std::net::TcpStream,
    send: std::sync::mpsc::Sender<(String, String)>,
) -> std::io::Result<()> {
    use std::io::{BufRead, BufReader, Read, Write};
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or("/").to_owned();
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header.trim().is_empty() {
            break;
        }
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("user-agent") {
                let _ = send.send((path.clone(), value.trim().to_owned()));
            }
        }
    }
    reader.read_exact(&mut vec![0; length])?;
    let response = if let Some(to) = path.strip_prefix("/redirect?to=") {
        format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    } else {
        let page = format!(
            "<!doctype html><title>{method} {path}</title><form method=post action=/posted><input name=n value=1></form>"
        );
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        )
    };
    stream.write_all(response.as_bytes())
}

fn click(target: &str) -> String {
    format!("{{ const a = document.createElement('a'); a.href = '{target}'; document.body.append(a); a.click(); }} true")
}

fn allow(runtime: &mut Runtime<MacOsViewHost<Parent>>, view: WebViewHandle, id: &str) {
    runtime.resolve_navigation_request(view, id, true).unwrap();
}

/// Which navigations a system view asks about, on a real HTTP page.
fn exercise_navigation_cases(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    session: explorerkit::SessionHandle,
    viewport: SurfaceViewport,
) {
    let base = serve();
    let at = |path: &str| format!("{base}{path}");
    let view = runtime
        .create_webview_with_options(
            session,
            MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
        )
        .unwrap();
    runtime.load_url(view, at("/start")).unwrap();
    runtime
        .attach_surface_with_viewport(view, HostSurface::new("cases"), viewport)
        .unwrap();
    await_load(runtime, view);
    runtime.reload(view).unwrap();
    await_load(runtime, view);
    runtime.load_url(view, at("/second")).unwrap();
    await_load(runtime, view);
    runtime.go_back(view).unwrap();
    await_url(runtime, view, &at("/start"));
    runtime.go_forward(view).unwrap();
    await_url(runtime, view, &at("/second"));
    assert_eq!(
        answered(view),
        Vec::<String>::new(),
        "the app's own load_url, reload, back and forward are not asked"
    );

    // A first attach with nothing queued starts about:blank. WebKit commits
    // it after the app's next commands are queued.
    let attach = |runtime: &mut Runtime<MacOsViewHost<Parent>>| {
        let view = runtime
            .create_webview_with_options(
                session,
                MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
            )
            .unwrap();
        runtime
            .attach_surface_with_viewport(view, HostSurface::new("attached"), viewport)
            .unwrap();
        view
    };
    let attached = attach(runtime);
    runtime.load_url(attached, at("/attached")).unwrap();
    await_title(runtime, attached, "GET /attached");
    assert_eq!(
        answered(attached),
        Vec::<String>::new(),
        "the app's load right after attach is not asked"
    );
    runtime.destroy_webview(attached).unwrap();
    let attached = attach(runtime);
    runtime.reload(attached).unwrap();
    runtime.load_url(attached, at("/first")).unwrap();
    runtime.load_url(attached, at("/attached")).unwrap();
    await_title(runtime, attached, "GET /attached");
    assert_eq!(
        answered(attached),
        Vec::<String>::new(),
        "the app's reload and two loads right after attach are not asked"
    );
    runtime.destroy_webview(attached).unwrap();

    // WebKit decides the app's load or reload even when the app goes back or
    // stops at once, so none is left to match the page's own navigation.
    let with_history = |runtime: &mut Runtime<MacOsViewHost<Parent>>| {
        let view = attach(runtime);
        runtime.load_url(view, at("/a")).unwrap();
        await_title(runtime, view, "GET /a");
        runtime.load_url(view, at("/b")).unwrap();
        await_title(runtime, view, "GET /b");
        view
    };
    let page_asks = |runtime: &mut Runtime<MacOsViewHost<Parent>>,
                     view: WebViewHandle,
                     script: &str,
                     url: String,
                     message: &str| {
        runtime
            .evaluate_javascript(view, "go", format!("{script}; true"))
            .unwrap();
        let (id, asked) = await_navigation_request(runtime, view);
        assert_eq!(asked, url, "{message}");
        allow(runtime, view, &id);
        runtime.destroy_webview(view).unwrap();
    };
    let to_x = format!("location = '{}'", at("/x"));
    let history = with_history(runtime);
    runtime.reload(history).unwrap();
    runtime.go_back(history).unwrap();
    await_title(runtime, history, "GET /a");
    page_asks(
        runtime,
        history,
        "location.reload()",
        at("/a"),
        "a page reload after the app's reload and back is asked",
    );
    let history = with_history(runtime);
    runtime.load_url(history, at("/x")).unwrap();
    runtime.go_back(history).unwrap();
    await_title(runtime, history, "GET /a");
    page_asks(
        runtime,
        history,
        &to_x,
        at("/x"),
        "a page load of the URL the app loaded before going back is asked",
    );
    let history = with_history(runtime);
    runtime.load_url(history, at("/x")).unwrap();
    runtime.stop_loading(history).unwrap();
    page_asks(
        runtime,
        history,
        &to_x,
        at("/x"),
        "a page load of the URL of the app's stopped load is asked",
    );
    let history = with_history(runtime);
    runtime.reload(history).unwrap();
    runtime.stop_loading(history).unwrap();
    page_asks(
        runtime,
        history,
        "location.reload()",
        at("/b"),
        "a page reload after the app's stopped reload is asked",
    );

    runtime
        .load_url(view, at("/redirect?to=/app-landed"))
        .unwrap();
    await_url(runtime, view, &at("/app-landed"));
    let app_redirect = answered(view);

    runtime
        .evaluate_javascript(view, "go", click(&at("/redirect?to=/link-landed")))
        .unwrap();
    let (id, url) = await_navigation_request(runtime, view);
    assert_eq!(url, at("/redirect?to=/link-landed"));
    allow(runtime, view, &id);
    await_url(runtime, view, &at("/link-landed"));
    let link_redirect = answered(view);

    runtime
        .evaluate_javascript(view, "go", format!("location = '{}'; true", at("/script")))
        .unwrap();
    let (id, url) = await_navigation_request(runtime, view);
    assert_eq!(url, at("/script"), "a script location change is asked");
    allow(runtime, view, &id);
    await_url(runtime, view, &at("/script"));

    answered(view);
    runtime
        .evaluate_javascript(view, "go", click("#fragment"))
        .unwrap();
    let fragment_url = at("/script#fragment");
    await_event(runtime, "fragment", |event| {
        (event.webview == view
            && matches!(&event.event, HostEvent::UrlChanged { url } if *url == fragment_url))
        .then_some(())
    });
    let fragment = answered(view);

    runtime
        .evaluate_javascript(view, "go", "document.forms[0].submit(); true")
        .unwrap();
    let (id, url) = await_navigation_request(runtime, view);
    assert_eq!(url, at("/posted"), "a form submission is asked");
    allow(runtime, view, &id);
    await_load(runtime, view);
    assert_eq!(evaluate(runtime, view, "document.title"), "POST /posted");
    answered(view);
    runtime.reload(view).unwrap();
    await_load(runtime, view);
    assert_eq!(evaluate(runtime, view, "document.title"), "POST /posted");
    assert_eq!(
        answered(view),
        Vec::<String>::new(),
        "the app's reload of a POST result is not asked"
    );

    runtime.load_url(view, at("/after")).unwrap();
    await_load(runtime, view);
    runtime.go_back(view).unwrap();
    await_url(runtime, view, &at("/posted"));
    assert_eq!(evaluate(runtime, view, "document.title"), "POST /posted");
    let back_to_post = answered(view);

    // Public WebKit API cannot tell a server redirect from a new navigation,
    // so a redirect's target is asked, after an app load and after a link.
    assert_eq!(app_redirect, [at("/app-landed")]);
    assert_eq!(link_redirect, [at("/link-landed")]);
    assert_eq!(
        fragment,
        [at("/script#fragment")],
        "a fragment click is asked"
    );
    // WebKit reports back and forward to a POST result as BackForward.
    assert_eq!(back_to_post, Vec::<String>::new());
    runtime.destroy_webview(view).unwrap();
    println!("WebKit navigation cases passed");
}

/// An extra-button event at the middle of `view`, with AppKit's `buttonNumber`.
fn other_mouse(view: &WKWebView, kind: NSEventType, button: i64) -> Retained<NSEvent> {
    let bounds = view.bounds();
    let center = NSPoint::new(bounds.size.width / 2.0, bounds.size.height / 2.0);
    let window = view.window().expect("fixture window");
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        view.convertPoint_toView(center, None),
        NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        0,
        1,
        1.0,
    )
    .unwrap();
    let native = event.CGEvent().unwrap();
    CGEvent::set_integer_value_field(Some(&native), CGEventField::MouseEventButtonNumber, button);
    let event = NSEvent::eventWithCGEvent(&native).unwrap();
    assert_eq!(event.buttonNumber(), button as isize);
    event
}

/// The mouse back and forward buttons step through history as the app's own
/// commands do, unasked; a middle click reaches the page as itself.
fn exercise_mouse_buttons(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    session: explorerkit::SessionHandle,
    viewport: SurfaceViewport,
    parent: &NSView,
) {
    let base = serve();
    let at = |path: &str| format!("{base}{path}");
    let view = runtime
        .create_webview_with_options(
            session,
            MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
        )
        .unwrap();
    runtime.load_url(view, at("/start")).unwrap();
    runtime
        .attach_surface_with_viewport(view, HostSurface::new("buttons"), viewport)
        .unwrap();
    await_load(runtime, view);
    runtime.load_url(view, at("/second")).unwrap();
    await_load(runtime, view);
    let native = last_native(parent);
    let window = native.window().unwrap();
    evaluate(
        runtime,
        view,
        "window.seen = []; for (const kind of ['mousedown', 'mouseup', 'auxclick', 'click']) \
         addEventListener(kind, (event) => seen.push(`${kind}:${event.button}`)); true",
    );

    for kind in [NSEventType::OtherMouseDown, NSEventType::OtherMouseUp] {
        window.sendEvent(&other_mouse(&native, kind, 2));
    }
    settle(runtime, Duration::from_millis(200));
    let middle = evaluate(runtime, view, "seen.join(' ')");
    assert_eq!(
        middle, "mousedown:1 mouseup:1 auxclick:1",
        "a middle click reaches the page as the middle button"
    );

    answered(view);
    // SAFETY: The fixture's view and events are used on the main thread.
    unsafe {
        let _: () = objc2::msg_send![&*native, otherMouseDown: &*other_mouse(&native, NSEventType::OtherMouseDown, 3)];
    }
    settle(runtime, Duration::from_millis(100));
    assert_eq!(
        evaluate(runtime, view, "seen.join(' ')"),
        middle,
        "the back button's press reaches neither the page nor history"
    );
    // SAFETY: As above.
    unsafe {
        let _: () = objc2::msg_send![&*native, otherMouseUp: &*other_mouse(&native, NSEventType::OtherMouseUp, 3)];
    }
    await_url(runtime, view, &at("/start"));
    // SAFETY: As above.
    unsafe {
        let _: () = objc2::msg_send![&*native, otherMouseDown: &*other_mouse(&native, NSEventType::OtherMouseDown, 4)];
        let _: () = objc2::msg_send![&*native, otherMouseUp: &*other_mouse(&native, NSEventType::OtherMouseUp, 4)];
    }
    await_url(runtime, view, &at("/second"));
    assert_eq!(
        answered(view),
        Vec::<String>::new(),
        "mouse back and forward are not asked, like the app's own"
    );
    runtime.destroy_webview(view).unwrap();
    println!("WebKit mouse buttons passed");
}

fn await_dialog(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    view: WebViewHandle,
) -> (
    String,
    explorerkit::controls::SimpleDialogKind,
    String,
    Option<String>,
) {
    await_event(runtime, "page dialog", |event| match event.event {
        HostEvent::SimpleDialogRequested {
            dialog_id,
            kind,
            message,
            default_value,
        } if event.webview == view => Some((dialog_id, kind, message, default_value)),
        _ => None,
    })
}

fn await_result(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    view: WebViewHandle,
    id: &str,
) -> serde_json::Value {
    await_event(runtime, "dialog script result", |event| match event.event {
        HostEvent::JavaScriptEvaluationResult {
            evaluation_id,
            ok,
            value_json,
            error_type,
        } if event.webview == view && evaluation_id == id => {
            assert!(ok, "{id}: {error_type:?}");
            let result: serde_json::Value = serde_json::from_str(&value_json.unwrap()).unwrap();
            Some(result["value"].clone())
        }
        _ => None,
    })
}

/// Page dialogs wait for the app's answer, as on Servo views.
fn exercise_dialogs(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    session: explorerkit::SessionHandle,
    viewport: SurfaceViewport,
) {
    use explorerkit::controls::SimpleDialogKind::{Alert, Confirm, Prompt};
    let view = runtime
        .create_webview_with_options(
            session,
            MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
        )
        .unwrap();
    runtime
        .load_url(view, "data:text/html,<title>Dialogs</title>")
        .unwrap();
    runtime
        .attach_surface_with_viewport(view, HostSurface::new("dialogs"), viewport)
        .unwrap();
    await_load(runtime, view);

    runtime
        .evaluate_javascript(view, "alert", "alert('hello'); 'after alert'")
        .unwrap();
    let (id, kind, message, _) = await_dialog(runtime, view);
    assert_eq!((kind, message.as_str()), (Alert, "hello"));
    // The script stays blocked on the dialog until the app answers.
    let mut early = false;
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        appkit_turn();
        pump_events(runtime, |event| {
            early |= matches!(&event.event, HostEvent::JavaScriptEvaluationResult { evaluation_id, .. }
                if event.webview == view && evaluation_id == "alert");
            None::<()>
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !early,
        "the alert's script finished before the app answered"
    );
    runtime
        .resolve_simple_dialog(view, &id, true, None)
        .unwrap();
    assert_eq!(await_result(runtime, view, "alert"), "after alert");
    assert!(runtime
        .resolve_simple_dialog(view, &id, true, None)
        .is_err());

    for (confirmed, expected) in [(true, true), (false, false)] {
        runtime
            .evaluate_javascript(view, "confirm", "confirm('sure?')")
            .unwrap();
        let (id, kind, _, _) = await_dialog(runtime, view);
        assert_eq!(kind, Confirm);
        runtime
            .resolve_simple_dialog(view, &id, confirmed, None)
            .unwrap();
        assert_eq!(await_result(runtime, view, "confirm"), expected);
    }

    for (confirmed, value, expected) in [
        (true, Some("typed"), serde_json::json!("typed")),
        (true, None, serde_json::json!("default")),
        (false, None, serde_json::Value::Null),
    ] {
        runtime
            .evaluate_javascript(view, "prompt", "prompt('name?', 'default')")
            .unwrap();
        let (id, kind, _, default) = await_dialog(runtime, view);
        assert_eq!((kind, default.as_deref()), (Prompt, Some("default")));
        runtime
            .resolve_simple_dialog(view, &id, confirmed, value)
            .unwrap();
        assert_eq!(await_result(runtime, view, "prompt"), expected);
    }

    // A dialog still pending when its view is destroyed is settled for WebKit
    // and its id is retired.
    runtime
        .evaluate_javascript(view, "pending", "confirm('left open')")
        .unwrap();
    let (id, _, _, _) = await_dialog(runtime, view);
    runtime.destroy_webview(view).unwrap();
    assert!(runtime
        .resolve_simple_dialog(view, &id, true, None)
        .is_err());
    // The app had read the request: exactly one dismissal follows destroy.
    let mut dismissed = 0;
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        appkit_turn();
        pump_events(runtime, |event| {
            if matches!(&event.event, HostEvent::SimpleDialogDismissed { dialog_id } if *dialog_id == id)
            {
                dismissed += 1;
            }
            None::<()>
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        dismissed, 1,
        "one dismissal for a read dialog after destroy"
    );
    println!("WebKit page dialogs passed");
}

/// Page-started navigations wait for the app's answer, as on Servo views.
fn exercise_navigation_policy(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    session: explorerkit::SessionHandle,
    viewport: SurfaceViewport,
    parent: &NSView,
) {
    let start = "data:text/html,<title>Start</title>";
    let views: Vec<_> = ["allowed", "denied"]
        .into_iter()
        .map(|name| {
            let view = runtime
                .create_webview_with_options(
                    session,
                    MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
                )
                .unwrap();
            runtime.load_url(view, start).unwrap();
            runtime
                .attach_surface_with_viewport(view, HostSurface::new(name), viewport)
                .unwrap();
            await_load(runtime, view);
            view
        })
        .collect();
    let (allowed, denied) = (views[0], views[1]);

    // The app's own load_url above was not asked about; a page link is.
    let go = click;
    runtime
        .evaluate_javascript(allowed, "go", go("about:blank#allowed"))
        .unwrap();
    let (allowed_id, url) = await_navigation_request(runtime, allowed);
    assert_eq!(url, "about:blank#allowed");
    runtime
        .evaluate_javascript(denied, "go", go("about:blank#denied"))
        .unwrap();
    let (denied_id, _) = await_navigation_request(runtime, denied);
    assert_ne!(allowed_id, denied_id, "ids are independent per view");
    assert!(
        runtime
            .resolve_navigation_request(denied, &allowed_id, true)
            .is_err(),
        "another view's id is not pending here"
    );

    runtime
        .resolve_navigation_request(allowed, &allowed_id, true)
        .unwrap();
    await_event(runtime, "allowed navigation", |event| {
        (event.webview == allowed
            && matches!(&event.event, HostEvent::UrlChanged { url } if url == "about:blank#allowed"))
        .then_some(())
    });
    let stale = runtime
        .resolve_navigation_request(allowed, &allowed_id, true)
        .unwrap_err();
    assert_eq!(
        stale.to_string(),
        format!("navigation request {allowed_id} is no longer pending")
    );

    runtime
        .resolve_navigation_request(denied, &denied_id, false)
        .unwrap();
    // Give a wrongly allowed navigation time to commit before checking.
    settle(runtime, Duration::from_millis(500));
    assert_eq!(
        evaluate(runtime, denied, "location.protocol + document.title"),
        "data:Start"
    );

    // An unanswered request is cancelled when its view goes away.
    let native = last_native(parent);
    runtime
        .evaluate_javascript(denied, "go", go("about:blank#unanswered"))
        .unwrap();
    let (unanswered, _) = await_navigation_request(runtime, denied);
    runtime.destroy_webview(denied).unwrap();
    assert!(runtime
        .resolve_navigation_request(denied, &unanswered, true)
        .is_err());
    settle(runtime, Duration::from_millis(500));
    // SAFETY: This test retains the released native view on the main thread.
    let url = unsafe { native.URL() }
        .and_then(|url| url.absoluteString())
        .map(|url| url.to_string());
    assert!(
        url.as_deref().is_some_and(|url| url.starts_with("data:")),
        "the destroyed view's request was cancelled: {url:?}"
    );
    runtime.destroy_webview(allowed).unwrap();
    println!("WebKit navigation policy passed");
}

fn await_load(runtime: &mut Runtime<MacOsViewHost<Parent>>, view: WebViewHandle) {
    await_event(runtime, "document load", |event| {
        (event.webview == view
            && matches!(
                event.event,
                HostEvent::LoadStatusChanged {
                    status: LoadStatusKind::Complete
                }
            ))
        .then_some(())
    });
}

fn evaluate(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    view: WebViewHandle,
    script: &str,
) -> serde_json::Value {
    runtime.evaluate_javascript(view, "check", script).unwrap();
    await_event(runtime, "JavaScript result", |event| match event.event {
        HostEvent::JavaScriptEvaluationResult {
            evaluation_id,
            ok,
            value_json,
            error_type,
        } if event.webview == view && evaluation_id == "check" => {
            assert!(ok, "{script}: {error_type:?}");
            let result: serde_json::Value = serde_json::from_str(&value_json.unwrap()).unwrap();
            Some(result["value"].clone())
        }
        _ => None,
    })
}

fn exercise_snapshot(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    session: explorerkit::SessionHandle,
    viewport: SurfaceViewport,
) {
    use base64::Engine;
    use explorerkit::{runtime::RuntimeError, webview::macos::WebKitSnapshot};

    fn verify(snapshot: WebKitSnapshot, width: u32) {
        let height = (width as f64 * 0.75).round() as u32;
        assert_eq!((snapshot.width, snapshot.height), (width, height));
        assert_eq!(snapshot.rgba.len(), (width * height * 4) as usize);
        for (x, y, expected) in [
            (width / 4, height / 4, [255, 0, 0, 255]),
            (3 * width / 4, height / 4, [0, 255, 0, 255]),
            (width / 4, 3 * height / 4, [0, 0, 255, 255]),
            (3 * width / 4, 3 * height / 4, [255, 255, 0, 255]),
        ] {
            let index = ((y * width + x) * 4) as usize;
            let pixel = &snapshot.rgba[index..index + 4];
            assert!(
                pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 3),
                "unexpected snapshot pixel at {x},{y}: {pixel:?}"
            );
        }
    }

    let view = runtime
        .create_webview_with_options(
            session,
            MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
        )
        .unwrap();
    assert_eq!(
        runtime.snapshot_system_webview(view, 960).unwrap_err(),
        RuntimeError::SurfaceNotAttached(view)
    );
    runtime
        .attach_surface_with_viewport(view, HostSurface::new("snapshot"), viewport)
        .unwrap();
    assert!(runtime.snapshot_system_webview(view, 0).is_err());
    let html = r#"<!doctype html><title>ExplorerKit snapshot fixture</title><style>
        html,body{width:100%;height:100%;margin:0}
        body{display:grid;grid-template:1fr 1fr/1fr 1fr}
        i:nth-child(1){background:red} i:nth-child(2){background:lime}
        i:nth-child(3){background:blue} i:nth-child(4){background:yellow}
        </style><i></i><i></i><i></i><i></i>"#;
    let encoded = base64::engine::general_purpose::STANDARD.encode(html);
    runtime
        .load_url(view, format!("data:text/html;base64,{encoded}"))
        .unwrap();
    assert!(runtime.snapshot_system_webview(view, u32::MAX).is_err());
    await_event(runtime, "snapshot fixture document", |event| {
        (event.webview == view
            && matches!(event.event, HostEvent::PageTitleChanged { title: Some(title) }
                if title == "ExplorerKit snapshot fixture"))
        .then_some(())
    });
    let ready = evaluate(runtime, view, "document.querySelectorAll('i').length");
    assert_eq!(ready.as_f64(), Some(4.0));
    for width in [960, 959] {
        let mut request = runtime.snapshot_system_webview(view, width).unwrap();
        verify(
            wait("responsive WebKit snapshot", || request.try_recv().unwrap()).unwrap(),
            width,
        );
    }
    let mut tiny = runtime.snapshot_system_webview(view, 1).unwrap();
    let tiny = wait("one-pixel WebKit snapshot", || tiny.try_recv().unwrap()).unwrap();
    assert_eq!((tiny.width, tiny.height, tiny.rgba.len()), (1, 1, 4));

    runtime
        .evaluate_javascript(
            view,
            "snapshot-stall",
            "const end = performance.now() + 1100; while (performance.now() < end) {}",
        )
        .unwrap();
    let start = Instant::now();
    let mut request = runtime.snapshot_system_webview(view, 960).unwrap();
    while start.elapsed() < Duration::from_millis(250) {
        appkit_turn();
        assert!(
            request.try_recv().unwrap().is_none(),
            "snapshot completed during the WebContent stall"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    verify(
        wait("WebKit snapshot after WebContent recovers", || {
            request.try_recv().unwrap()
        })
        .unwrap(),
        960,
    );
    println!(
        "WebKit snapshot pixels and recovery passed (stall completion after {:?})",
        start.elapsed()
    );

    runtime.detach_surface(view).unwrap();
    assert_eq!(
        runtime.snapshot_system_webview(view, 960).unwrap_err(),
        RuntimeError::SurfaceNotAttached(view)
    );
    runtime.destroy_webview(view).unwrap();
    assert_eq!(
        runtime.snapshot_system_webview(view, 960).unwrap_err(),
        RuntimeError::UnknownWebView(view)
    );
}

fn assert_configuration(view: &WKWebView, store: &NSUUID, expected: WKInactiveSchedulingPolicy) {
    // SAFETY: These objects belong to the process main thread, on macOS 14 or later.
    unsafe {
        let configuration = view.configuration();
        assert_eq!(
            configuration.preferences().inactiveSchedulingPolicy(),
            expected
        );
        assert_eq!(
            configuration.websiteDataStore().identifier().as_deref(),
            Some(store)
        );
    }
}

/// ExplorerKit's own navigation delegate: load events, no error for a load a
/// newer one cancels, and a released registration that no longer publishes.
fn exercise_navigation_delegate(
    runtime: &mut Runtime<MacOsViewHost<Parent>>,
    session: explorerkit::SessionHandle,
    viewport: SurfaceViewport,
    parent: &NSView,
) {
    let view = runtime
        .create_webview_with_options(
            session,
            MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
        )
        .unwrap();
    runtime
        .attach_surface_with_viewport(view, HostSurface::new("navigation"), viewport)
        .unwrap();
    // The attach load and this first load are both cancelled by the next one.
    runtime
        .load_url(view, "data:text/html,<title>First</title>")
        .unwrap();
    runtime
        .load_url(view, "data:text/html,<title>Navigation</title>")
        .unwrap();
    let title = HostEvent::PageTitleChanged {
        title: Some("Navigation".to_owned()),
    };
    let complete = HostEvent::LoadStatusChanged {
        status: LoadStatusKind::Complete,
    };
    let mut seen = Vec::new();
    await_event(runtime, "navigation title and load", |event| {
        if event.webview == view {
            seen.push(event.event);
        }
        (seen.contains(&title) && seen.contains(&complete)).then_some(())
    });
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, HostEvent::Error { .. })),
        "a cancelled provisional load reported an error: {seen:?}"
    );
    let statuses: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            HostEvent::LoadStatusChanged { status } => Some(*status),
            _ => None,
        })
        .collect();
    assert!(statuses.contains(&LoadStatusKind::Started), "{seen:?}");
    assert!(statuses.contains(&LoadStatusKind::HeadParsed), "{seen:?}");
    assert!(seen.iter().any(
        |event| matches!(event, HostEvent::HistoryChanged { entries, .. } if !entries.is_empty())
    ));

    let native = last_native(parent);
    // SAFETY: Read the retained native view on the main thread.
    assert!(unsafe { native.navigationDelegate() }.is_some());
    runtime.destroy_webview(view).unwrap();
    // SAFETY: This test retains the released native view on the main thread.
    assert!(unsafe { native.navigationDelegate() }.is_none());
    let changed = Rc::new(std::cell::Cell::new(false));
    let observed = changed.clone();
    let reply =
        RcBlock::new(move |_: *mut objc2::runtime::AnyObject, _: *mut NSError| observed.set(true));
    // SAFETY: A title change on the retained view after its registration dropped.
    unsafe {
        native.evaluateJavaScript_completionHandler(
            &NSString::from_str("document.title = 'After'"),
            Some(&reply),
        );
    }
    wait("title change after release", || changed.get().then_some(()));
    runtime.perform_all_updates().unwrap();
    assert!(runtime
        .drain_events()
        .iter()
        .all(|event| event.webview != view));
    println!("WebKit navigation delegate passed");
}

fn exercise_user_agent(store: &NSUUID, parent: &Retained<NSView>, viewport: SurfaceViewport) {
    let (base, requests) = serve_recording();
    let mut default = String::new();
    for (index, agent) in [
        None,
        Some(UserAgent::default()),
        Some(UserAgent::default().append("Example/1").append("Reader/2")),
        Some(UserAgent::custom("Other/3")),
        Some(UserAgent::custom("Other/3").append("Reader/2")),
    ]
    .into_iter()
    .enumerate()
    {
        let destination = Rc::new(Parent(parent.clone()));
        let mut options = MacOsViewHostOptions::new(
            SurfaceHostOptions::default(),
            WebKitDataStoreIdentifier(store.as_bytes()),
        )
        .with_new_webview_destination_handler(Rc::new(move |_| {
            Ok(AppKitNewWebViewDestination::new(
                HostSurface::new("child"),
                viewport,
                destination.clone(),
            ))
        }));
        if let Some(agent) = agent {
            options = options.with_system_user_agent(agent);
        }
        let mut runtime = Runtime::new(MacOsViewHost::new(Parent(parent.clone()), options));
        let session = runtime.create_session();
        let create = |runtime: &mut Runtime<MacOsViewHost<Parent>>, path: &str| {
            let root = runtime
                .create_webview_with_options(
                    session,
                    MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
                )
                .unwrap();
            runtime
                .load_url(root, format!("{base}/redirect?to={path}"))
                .unwrap();
            runtime
                .attach_surface_with_viewport(root, HostSurface::new("root"), viewport)
                .unwrap();
            await_title(runtime, root, &format!("GET {path}"));
            root
        };
        let root = create(&mut runtime, "/root");
        let js = evaluate(&mut runtime, root, "navigator.userAgent");
        if index == 0 {
            default = js.as_str().unwrap().to_owned();
            assert!(!default.is_empty());
        }
        let expected = match index {
            0 | 1 => default.clone(),
            2 => format!("{default} Example/1 Reader/2"),
            3 => "Other/3".to_owned(),
            _ => "Other/3 Reader/2".to_owned(),
        };
        assert_eq!(js, expected);
        runtime
            .set_new_webview_handler(root, Some(Rc::new(|_| NewWebViewDecision::Create)))
            .unwrap();
        runtime
            .evaluate_javascript(
                root,
                "open",
                "window.child = window.open('/child', '_blank'); true",
            )
            .unwrap();
        let child = await_event(&mut runtime, "UA popup", |event| event.created_webview);
        await_title(&mut runtime, child, "GET /child");
        assert_eq!(
            evaluate(&mut runtime, child, "window.opener.child === window"),
            true
        );
        assert_eq!(
            evaluate(&mut runtime, child, "navigator.userAgent"),
            expected
        );
        // SAFETY: The child is still mounted on the AppKit thread.
        let child_store = unsafe { last_native(parent).configuration().websiteDataStore() };
        runtime.destroy_webview(child).unwrap();
        let native = last_native(parent);
        // SAFETY: The root and the retained store belong to this thread.
        assert!(std::ptr::eq(&*child_store, &*unsafe {
            native.configuration().websiteDataStore()
        }));
        runtime.detach_surface(root).unwrap();
        runtime
            .attach_surface_with_viewport(root, HostSurface::new("again"), viewport)
            .unwrap();
        assert_eq!(
            evaluate(&mut runtime, root, "navigator.userAgent"),
            expected
        );
        runtime.destroy_webview(root).unwrap();
        let next = create(&mut runtime, "/next");
        assert_eq!(
            evaluate(&mut runtime, next, "navigator.userAgent"),
            expected
        );
        runtime.destroy_webview(next).unwrap();
        let seen: Vec<_> = requests
            .try_iter()
            .filter(|(path, _)| path != "/favicon.ico")
            .collect();
        let paths = [
            "/redirect?to=/root",
            "/root",
            "/child",
            "/redirect?to=/next",
            "/next",
        ];
        assert_eq!(seen, paths.map(|path| (path.to_owned(), expected.clone())));

        #[cfg(feature = "servo")]
        if expected == "Other/3 Reader/2" {
            let servo = runtime.create_webview(session).unwrap();
            runtime.load_url(servo, format!("{base}/servo")).unwrap();
            runtime
                .attach_surface_with_viewport(servo, HostSurface::new("servo"), viewport)
                .unwrap();
            await_title(&mut runtime, servo, "GET /servo");
            let default = servo::UserAgentPlatform::default().to_user_agent_string();
            assert_eq!(
                evaluate(&mut runtime, servo, "navigator.userAgent"),
                default
            );
            let request = requests.try_iter().find(|(path, _)| path == "/servo");
            assert_eq!(request.unwrap().1, default);
            runtime.destroy_webview(servo).unwrap();
            println!("Servo kept its own user agent in the mixed host");
        }
    }
    let options = MacOsViewHostOptions::new(
        SurfaceHostOptions::default(),
        WebKitDataStoreIdentifier(store.as_bytes()),
    )
    .with_system_user_agent(UserAgent::custom("Bad\r\nHeader"));
    let mut runtime = Runtime::new(MacOsViewHost::new(Parent(parent.clone()), options));
    let session = runtime.create_session();
    let root = runtime
        .create_webview_with_options(
            session,
            MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
        )
        .unwrap();
    runtime.load_url(root, format!("{base}/invalid")).unwrap();
    let error = runtime
        .attach_surface_with_viewport(root, HostSurface::new("invalid"), viewport)
        .unwrap_err();
    assert!(error.to_string().contains("invalid user agent"));
    runtime.destroy_webview(root).unwrap();
    assert!(requests.try_recv().is_err());
    println!("WebKit root, redirect, popup, reattachment and recreated user agents passed");
}

fn exercise(store: &NSUUID, mtm: MainThreadMarker) {
    NSApplication::sharedApplication(mtm).finishLaunching();
    // SAFETY: This window belongs to the process main thread and its Retained owns the release.
    let window = unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(100., 100.), NSSize::new(320., 240.)),
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window
    };
    let parent = window.contentView().unwrap();
    if std::env::args().any(|arg| arg == "--password-save") {
        password_save::run(store, parent);
        window.close();
        return;
    }
    if std::env::args().any(|arg| arg == "--password-autofill") {
        password_autofill::run(store, parent);
        window.close();
        return;
    }
    let viewport = SurfaceViewport::new(SurfaceSize::new(320, 240), 1.0);
    exercise_user_agent(store, &parent, viewport);
    if std::env::args().any(|arg| arg == "--user-agent") {
        window.close();
        return;
    }
    window.orderFront(None);
    let destination = Rc::new(Parent(parent.clone()));
    let options = MacOsViewHostOptions::new(
        SurfaceHostOptions::default(),
        WebKitDataStoreIdentifier(store.as_bytes()),
    )
    .with_new_webview_destination_handler(Rc::new(move |_| {
        Ok(AppKitNewWebViewDestination::new(
            HostSurface::new("popup"),
            viewport,
            destination.clone(),
        ))
    }));
    let mut runtime = Runtime::new(MacOsViewHost::new(Parent(parent.clone()), options));
    let session = runtime.create_session();
    let root_options = || MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView);
    use WebKitInactiveSchedulingPolicy::{Suspend, Throttle};

    exercise_snapshot(&mut runtime, session, viewport);
    exercise_navigation_delegate(&mut runtime, session, viewport, &parent);
    exercise_navigation_policy(&mut runtime, session, viewport, &parent);
    exercise_navigation_cases(&mut runtime, session, viewport);
    exercise_mouse_buttons(&mut runtime, session, viewport, &parent);
    exercise_dialogs(&mut runtime, session, viewport);

    if NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion
        < 14
    {
        let error = runtime
            .create_webview_with_options(
                session,
                root_options().with_webkit_inactive_scheduling_policy(Throttle),
            )
            .unwrap_err();
        assert!(error.to_string().contains("requires macOS 14 or later"));
        let default = runtime
            .create_webview_with_options(session, root_options())
            .unwrap();
        runtime.destroy_webview(default).unwrap();
    } else {
        // SAFETY: Read WebKit's untouched default on its owning thread.
        let native_default = unsafe {
            WKWebViewConfiguration::new(mtm)
                .preferences()
                .inactiveSchedulingPolicy()
        };
        let mut roots = Vec::new();
        for (index, (setting, expected)) in [
            (Some(Throttle), WKInactiveSchedulingPolicy::Throttle),
            (
                Some(WebKitInactiveSchedulingPolicy::None),
                WKInactiveSchedulingPolicy::None,
            ),
            (Some(Suspend), WKInactiveSchedulingPolicy::Suspend),
            (None, native_default),
        ]
        .into_iter()
        .enumerate()
        {
            let mut options = root_options();
            if let Some(setting) = setting {
                options = options.with_webkit_inactive_scheduling_policy(setting);
            }
            if index == 0 {
                options = options.with_webkit_automation(cfg!(feature = "webkit-automation"));
            }
            let view = runtime
                .create_webview_with_options(session, options)
                .unwrap();
            if index == 0 {
                runtime
                    .load_url(view, "data:text/html,<title>Root</title>")
                    .unwrap();
                let result = runtime.attach_surface_with_viewport(
                    view,
                    HostSurface::new("missing"),
                    viewport,
                );
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("fixture slot is unavailable"));
            }
            runtime
                .attach_surface_with_viewport(
                    view,
                    HostSurface::new(format!("root-{index}")),
                    viewport,
                )
                .unwrap();
            let native = last_native(&parent);
            assert_configuration(&native, store, expected);
            roots.push((view, native, expected));
        }

        let (root, native, expected) = &roots[0];
        await_load(&mut runtime, *root);
        assert_eq!(
            evaluate(
                &mut runtime,
                *root,
                r#"
            window.nonce = "retained";
            document.body.innerHTML = '<input id="draft">';
            document.querySelector('#draft').value = "edit";
            window.nonce;
        "#
            ),
            "retained"
        );

        runtime
            .set_new_webview_handler(*root, Some(Rc::new(|_| NewWebViewDecision::Create)))
            .unwrap();
        runtime
            .evaluate_javascript(
                *root,
                "open",
                "Boolean(window.open('about:blank', 'child'))",
            )
            .unwrap();
        let popup = await_event(&mut runtime, "native popup", |event| {
            if event.webview == *root && matches!(event.event, HostEvent::PopupCreated { .. }) {
                event.created_webview
            } else {
                None
            }
        });
        assert_configuration(&last_native(&parent), store, *expected);
        settle(&mut runtime, Duration::from_millis(500));
        let child_first_load = answered(popup);
        runtime
            .load_url(popup, "data:text/html,<title>Child</title>")
            .unwrap();
        await_load(&mut runtime, popup);
        assert_eq!(
            answered(popup),
            Vec::<String>::new(),
            "the app's load_url is not asked"
        );
        assert_eq!(
            child_first_load,
            ["about:blank"],
            "a popup's first load is asked on the child"
        );
        assert_eq!(
            evaluate(&mut runtime, popup, "window.opener !== null"),
            true
        );

        runtime.detach_surface(*root).unwrap();
        assert!(native.window().is_none());
        runtime
            .attach_surface_with_viewport(*root, HostSurface::new("reattach"), viewport)
            .unwrap();
        assert!(std::ptr::eq(&*last_native(&parent), &**native));
        assert_eq!(
            evaluate(
                &mut runtime,
                *root,
                r#"window.nonce + ":" + document.querySelector('#draft').value"#
            ),
            "retained:edit"
        );
        for (_, native, expected) in &roots {
            assert_configuration(native, store, *expected);
        }

        runtime.destroy_webview(popup).unwrap();
    }

    drop(runtime);
    window.close();
}

pub(super) fn run_child(mtm: MainThreadMarker, uuid: &str) {
    let uuid = NSUUID::initWithUUIDString(NSUUID::alloc(), &NSString::from_str(uuid)).unwrap();
    exercise(&uuid, mtm);
}

pub(super) fn run(mtm: MainThreadMarker) {
    let uuid = NSUUID::new();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--inactive-scheduling-child")
        .arg(uuid.UUIDString().to_string())
        .args(std::env::args().skip(1))
        .status()
        .unwrap();
    if NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion
        >= 14
    {
        NSApplication::sharedApplication(mtm).finishLaunching();
        // SAFETY: Only this test's fresh store is created and removed on the main thread.
        unsafe {
            drop(WKWebsiteDataStore::dataStoreForIdentifier(&uuid, mtm));
            let done = Rc::new(std::cell::Cell::new(false));
            let completed = done.clone();
            let reply = RcBlock::new(move |error: *mut NSError| {
                assert!(error.is_null(), "fixture store cleanup failed");
                completed.set(true);
            });
            WKWebsiteDataStore::removeDataStoreForIdentifier_completionHandler(&uuid, &reply, mtm);
            wait("fixture store cleanup", || done.get().then_some(()));
        }
    }
    assert!(status.success(), "WebKit configuration fixture failed");
    if !std::env::args().any(|arg| {
        matches!(
            arg.as_str(),
            "--user-agent" | "--password-autofill" | "--password-save"
        )
    }) {
        println!("WebKit inactive scheduling passed");
    }
}
