//! Rerun --password-autofill after changes to password autofill, view lifetime or WebKit.
use std::{
    cell::Cell,
    future::Future,
    task::{Context, Poll, Waker},
};

use explorerkit::{
    PasswordAutofillError, PasswordAutofillRequest,
    PasswordAutofillWriteError::{Partial, Stale, Unknown},
};
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSURL};

use super::*;

type TestRuntime = Runtime<MacOsViewHost<Parent>>;
const URL: &str = "https://fixture.invalid/login";
const USER: &str = "KKKKKKKKKKKKKKKKKKK";
const PASSWORD: &str = "LLLLLLLLLLLLLLLLLLLL";
const CLEAN: &str = "00/00/--/";
const COMPLETE: &str = "11/11/--/uUpP";

fn check_events(runtime: &mut TestRuntime) {
    runtime.perform_all_updates().unwrap();
    for event in runtime.drain_events() {
        let text = format!("{event:?}");
        assert!(!text.contains(USER) && !text.contains(PASSWORD));
        assert!(!matches!(
            event.event,
            HostEvent::JavaScriptEvaluationResult { .. }
                | HostEvent::NavigationRequested { .. }
                | HostEvent::PopupRequested { .. }
                | HostEvent::Crashed { .. }
                | HostEvent::Error { .. }
        ));
    }
}

fn finish<T>(runtime: &mut TestRuntime, future: impl Future<Output = T> + 'static) -> T {
    let mut future = std::pin::pin!(future);
    wait("password autofill", || {
        check_events(runtime);
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Pending => None,
            Poll::Ready(result) => Some(result),
        }
    })
}

// Observe from the page world independently of the Runtime, even after retiring a view.
fn page(native: &WKWebView, script: &str) -> String {
    let result = Rc::new(Cell::new(None));
    let received = result.clone();
    let reply = RcBlock::new(move |value: *mut AnyObject, _: *mut NSError| {
        // SAFETY: Only the copied classification outlives WebKit's borrowed result.
        let text = unsafe { value.as_ref() }
            .and_then(|value| value.downcast_ref::<NSString>())
            .map(ToString::to_string);
        received.set(Some(text));
    });
    // SAFETY: The retained view and its callback run on the AppKit thread.
    unsafe {
        native.evaluateJavaScript_completionHandler(&NSString::from_str(script), Some(&reply))
    };
    wait("page observation", || result.take()).expect("fixture script failed")
}

fn idle(native: &WKWebView) {
    wait("idle fixture", || {
        // SAFETY: The view is still retained on the AppKit thread.
        (!unsafe { native.isLoading() }).then_some(())
    });
}

fn load(runtime: &mut TestRuntime, view: WebViewHandle, native: &WKWebView, url: &str) {
    check_events(runtime);
    let base = NSURL::URLWithString(&NSString::from_str(url)).unwrap();
    let html = NSString::from_str(include_str!("password_autofill.html"));
    // SAFETY: This main-thread load supplies all content locally. CSP blocks network and submits.
    unsafe { native.loadHTMLString_baseURL(&html, Some(&base)) }.unwrap();
    await_load(runtime, view);
    idle(native);
    assert!(page(native, "location.href") == url);
    assert_eq!(page(native, "state()"), CLEAN);
}

fn choose(runtime: &mut TestRuntime, view: WebViewHandle) -> PasswordAutofillRequest {
    let request = runtime.request_password_autofill(view).unwrap();
    let choice = finish(runtime, request).unwrap().expect("login form");
    assert_eq!(choice.view(), view);
    assert_eq!(choice.origin(), "https://fixture.invalid");
    choice
}

pub(super) fn run(store: &NSUUID, parent: Retained<NSView>) {
    let major = NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion;
    assert!(major >= 14, "fixture requires a disposable named store");
    let options = MacOsViewHostOptions::new(
        SurfaceHostOptions::default(),
        WebKitDataStoreIdentifier(store.as_bytes()),
    );
    let host = MacOsViewHost::new(Parent(parent.clone()), options);
    #[cfg(feature = "webkit-automation")]
    let automation = host.webkit_automation();
    let mut runtime = Runtime::new(host);
    let session = runtime.create_session();
    #[cfg(feature = "servo")]
    {
        let servo = runtime.create_webview(session).unwrap();
        let request = runtime.request_password_autofill(servo).unwrap();
        assert!(matches!(
            finish(&mut runtime, request),
            Err(PasswordAutofillError::Unsupported)
        ));
        runtime.destroy_webview(servo).unwrap();
    }
    let viewport = SurfaceViewport::new(SurfaceSize::new(640, 480), 1.0);
    let attach = |runtime: &mut TestRuntime, slot: &str| {
        let options = MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView)
            .with_webkit_inactive_scheduling_policy(WebKitInactiveSchedulingPolicy::None);
        let view = runtime
            .create_webview_with_options(session, options)
            .unwrap();
        runtime
            .attach_surface_with_viewport(view, HostSurface::new(slot), viewport)
            .unwrap();
        let native = last_native(&parent);
        assert!(!native.window().unwrap().isVisible());
        assert_configuration(&native, store, WKInactiveSchedulingPolicy::None);
        // SAFETY: WebKit returns a retained snapshot of the controller's script list.
        let scripts: Retained<NSArray<AnyObject>> = unsafe {
            let controller = native.configuration().userContentController();
            objc2::msg_send![&*controller, userScripts]
        };
        assert!(scripts.is_empty());
        await_load(runtime, view);
        load(runtime, view, &native, URL);
        (view, native)
    };
    let (view, native) = attach(&mut runtime, "target");
    if !cfg!(feature = "password-autofill") || major < 27 {
        let request = runtime.request_password_autofill(view).unwrap();
        assert!(matches!(
            finish(&mut runtime, request),
            Err(PasswordAutofillError::Unsupported)
        ));
        assert_eq!(page(&native, "state()"), CLEAN);
        runtime.destroy_webview(view).unwrap();
        println!("WebKit password autofill unavailable as expected");
        return;
    }

    let (other, sibling) = attach(&mut runtime, "sibling");
    #[cfg(feature = "webkit-automation")]
    {
        automation.set_view_automation(other, true).unwrap();
        let request = runtime.request_password_autofill(other).unwrap();
        assert!(matches!(
            finish(&mut runtime, request),
            Err(PasswordAutofillError::Unsupported)
        ));
        automation.set_view_automation(other, false).unwrap();
    }
    let first = choose(&mut runtime, view);
    assert_eq!(
        page(
            &native,
            "typeof window.webkit?.messageHandlers?.explorerkitPasswordAutofill"
        ),
        "undefined"
    );
    #[cfg(feature = "webkit-automation")]
    assert!(automation.set_view_automation(view, true).is_err());
    let second = choose(&mut runtime, other);
    let result = first.fill(USER, PASSWORD);
    #[cfg(feature = "webkit-automation")]
    assert!(automation.set_view_automation(view, true).is_err());
    let blocked = runtime.request_password_autofill(view).unwrap();
    assert!(matches!(
        finish(&mut runtime, blocked),
        Err(PasswordAutofillError::Busy)
    ));
    assert_eq!(finish(&mut runtime, result), Ok(()));
    #[cfg(feature = "webkit-automation")]
    assert!(automation.set_view_automation(view, true).is_err());
    drop(second);
    assert_eq!(page(&native, "state()"), COMPLETE);
    assert_eq!(page(&sibling, "state()"), CLEAN);
    assert_eq!(page(&native, "state()"), COMPLETE);

    load(&mut runtime, view, &native, URL);
    drop(runtime.request_password_autofill(view).unwrap());
    drop(choose(&mut runtime, view));
    #[cfg(feature = "webkit-automation")]
    assert!(automation.set_view_automation(view, true).is_err());
    assert_eq!(page(&native, "state()"), CLEAN);
    let old = choose(&mut runtime, view);
    let current = choose(&mut runtime, view);
    assert_eq!(finish(&mut runtime, old.fill(USER, PASSWORD)), Err(Stale));
    assert_eq!(page(&native, "sessionStorage.clear(); state()"), CLEAN);
    load(&mut runtime, view, &native, URL);
    assert_eq!(
        finish(&mut runtime, current.fill(USER, PASSWORD)),
        Err(Stale)
    );
    assert_eq!(page(&native, "sessionStorage.getItem('previous')"), CLEAN);
    assert_eq!(page(&native, "state()"), CLEAN);

    for (case, observation) in [
        ("webauthn", COMPLETE),
        ("registration-first", "11/00/00/uUpP"),
        ("external-login", "11/00/00/uUpP"),
    ] {
        load(&mut runtime, view, &native, URL);
        page(&native, &format!("changeFixture('{case}')"));
        let result = choose(&mut runtime, view).fill(USER, PASSWORD);
        assert_eq!(finish(&mut runtime, result), Ok(()), "{case}");
        assert_eq!(page(&native, "state()"), observation, "{case}");
        assert_eq!(page(&sibling, "state()"), CLEAN);
    }

    for (case, expected, observation) in [
        ("form", Err(Stale), "00/00/00/"),
        ("field", Err(Stale), "00/00/-0/"),
        ("owner", Err(Stale), CLEAN),
        ("action", Err(Stale), CLEAN),
        ("duplicate", Err(Stale), "00/00/00/"),
        ("external-extra", Err(Stale), "00/00/-0/"),
        ("input", Err(Partial), "10/10/-0/u"),
        ("change", Err(Partial), "10/10/-0/uU"),
        ("late-duplicate", Err(Partial), "10/10/00/uU"),
        ("late-role", Err(Partial), "10/10/0-/uU"),
        ("password", Err(Partial), "11/10/-0/uUp"),
    ] {
        load(&mut runtime, view, &native, URL);
        let choice = choose(&mut runtime, view);
        page(&native, &format!("changeFixture('{case}')"));
        assert_eq!(
            finish(&mut runtime, choice.fill(USER, PASSWORD)),
            expected,
            "{case}"
        );
        assert_eq!(page(&native, "state()"), observation, "{case}");
        assert_eq!(page(&sibling, "state()"), CLEAN);
    }

    for case in [
        "duplicate",
        "external-extra",
        "owner",
        "reversed",
        "unmarked",
        "unmarked-password",
        "password-webauthn",
        "frame",
        "hidden",
        "disabled",
        "readonly",
        "registration",
        "section",
        "passkey",
        "signup",
        "code",
        "action",
        "malformed",
        "formaction",
        "image",
        "formmethod",
        "formtarget",
        "base",
    ] {
        load(&mut runtime, view, &native, URL);
        let before = page(&native, &format!("changeFixture('{case}')"));
        idle(&native);
        let request = runtime.request_password_autofill(view).unwrap();
        assert!(finish(&mut runtime, request).unwrap().is_none(), "{case}");
        assert_eq!(page(&native, "state()"), before, "{case}");
    }
    load(&mut runtime, view, &native, "http://fixture.invalid/login");
    let insecure = runtime.request_password_autofill(view).unwrap();
    assert!(finish(&mut runtime, insecure).unwrap().is_none());
    load(
        &mut runtime,
        view,
        &native,
        "https://fixture.invalid:8443/login",
    );
    let request = runtime.request_password_autofill(view).unwrap();
    let choice = finish(&mut runtime, request).unwrap().unwrap();
    assert_eq!(choice.origin(), "https://fixture.invalid:8443");
    runtime.detach_surface(view).unwrap();
    assert_eq!(
        finish(&mut runtime, choice.fill(USER, PASSWORD)),
        Err(Stale)
    );
    let detached = runtime.request_password_autofill(view).unwrap();
    assert!(matches!(
        finish(&mut runtime, detached),
        Err(PasswordAutofillError::NotReady)
    ));
    assert_eq!(page(&native, "state()"), CLEAN);
    runtime
        .attach_surface_with_viewport(view, HostSurface::new("again"), viewport)
        .unwrap();

    let choice = choose(&mut runtime, other);
    drop(choice.fill(USER, PASSWORD));
    wait("released fill", || {
        check_events(&mut runtime);
        (page(&sibling, "state()") == COMPLETE).then_some(())
    });
    load(&mut runtime, other, &sibling, URL);
    let request = runtime.request_password_autofill(other).unwrap();
    runtime.destroy_webview(other).unwrap();
    assert!(matches!(
        finish(&mut runtime, request),
        Err(PasswordAutofillError::Invalidated)
    ));
    assert_eq!(page(&sibling, "state()"), CLEAN);

    load(&mut runtime, view, &native, URL);
    let result = choose(&mut runtime, view).fill(USER, PASSWORD);
    runtime.destroy_webview(view).unwrap();
    assert_eq!(finish(&mut runtime, result), Err(Unknown));
    let observed = page(&native, "state()");
    assert!(observed == CLEAN || observed == COMPLETE);
    check_events(&mut runtime);
    println!("WebKit password autofill targeting, eligibility, cancellation and retirement passed");
}
