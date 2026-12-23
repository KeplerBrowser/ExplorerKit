//! Rerun password_managers on Windows after WebView2, password manager,
//! profile selection, or view lifetime changes. Both controllers must isolate
//! profile policy and honor the Runtime's one-use, document-bound choice.
use super::*;
use crate::{
    passwords::tests::{
        Prompt::{Hello, SignIn},
        Prompts,
    },
    passwords::{PasswordAccounts, PasswordProfile},
    PasswordAutofillError, PasswordAutofillRequest,
    PasswordAutofillWriteError::{Partial, Stale},
    PasswordSaveDelegate, PasswordSaveError, PasswordSaveRequest, Runtime,
};
use ::windows::{
    core::{w, Interface, BOOL, HSTRING, PWSTR},
    Win32::{
        System::Com::CoCreateGuid,
        UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_POPUP,
        },
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    fs,
    future::Future,
    path::Path,
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};
use webview2_com::{take_pwstr, ExecuteScriptCompletedHandler};
use zeroize::Zeroizing;

type TestRuntime = Runtime<WindowsWebView2Host>;
const FIXTURE: &str =
    include_str!("../../../tests/macos_system_configuration/password_autofill.html");
const URL: &str = "https://fixture.test/login.html";
const ORIGIN: &str = "https://fixture.test";
const USER: &str = "KKKKKKKKKKKKKKKKKKK";
const PASSWORD: &str = "LLLLLLLLLLLLLLLLLLLL";
const CLEAN: &str = "00/00/--/";
const COMPLETE: &str = "11/11/--/uUpP";

// Offscreen WS_EX_NOACTIVATE fixtures must not take the user's focus.
thread_local! {
    pub(super) static FOREGROUND: Cell<Option<HWND>> = const { Cell::new(None) };
}

fn wait<T>(step: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let mut msg = MSG::default();
        // Pump only this fixture's UI thread, including WebView2 completions.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out during {step}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn update(runtime: &mut TestRuntime, loading: Option<(WebViewHandle, &str)>) -> bool {
    runtime.perform_all_updates().unwrap();
    let mut loaded = false;
    for event in runtime.drain_events() {
        let text = format!("{event:?}");
        assert!(!text.contains(USER) && !text.contains(PASSWORD));
        match event.event {
            HostEvent::NavigationRequested { navigation_id, url } => {
                assert!(loading == Some((event.webview, url.as_str())));
                runtime
                    .resolve_navigation_request(event.webview, &navigation_id, true)
                    .unwrap();
            }
            HostEvent::DocumentLoaded { url, .. } => {
                assert!(loading == Some((event.webview, url.as_str())));
                loaded = true;
            }
            HostEvent::JavaScriptEvaluationResult { .. }
            | HostEvent::PopupRequested { .. }
            | HostEvent::Crashed { .. }
            | HostEvent::Error { .. } => panic!("unexpected fixture event"),
            _ => {}
        }
    }
    loaded
}

fn poll_until_ready<T>(future: impl Future<Output = T>, mut tick: impl FnMut()) -> T {
    let mut future = std::pin::pin!(future);
    wait("Runtime request", || {
        tick();
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => Some(value),
            Poll::Pending => None,
        }
    })
}

fn finish<T>(runtime: &mut TestRuntime, future: impl Future<Output = T>) -> T {
    poll_until_ready(future, || {
        update(runtime, None);
    })
}

// Only fixture controls and classifications cross this test-only page boundary.
// Never include a page result, event, or field value in a failure message.
fn page(core: &ICoreWebView2, script: &str) -> String {
    let result = Rc::new(Cell::new(None));
    let slot = result.clone();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, reply| {
        slot.set(Some(
            status
                .ok()
                .and_then(|_| serde_json::from_str::<String>(&reply).ok()),
        ));
        Ok(())
    }));
    unsafe { core.ExecuteScript(&HSTRING::from(script), &handler) }.unwrap();
    wait("fixture observation", || result.take()).expect("fixture script failed")
}

fn load(runtime: &mut TestRuntime, view: WebViewHandle, core: &ICoreWebView2, url: &str) {
    runtime.load_url(view, url).unwrap();
    wait("fixture navigation", || {
        update(runtime, Some((view, url))).then_some(())
    });
    assert!(page(core, "state()") == CLEAN);
}

fn choose(runtime: &mut TestRuntime, view: WebViewHandle) -> PasswordAutofillRequest {
    let request = runtime.request_password_autofill(view).unwrap();
    let choice = finish(runtime, request).unwrap().expect("eligible login");
    assert_eq!(choice.view(), view);
    assert!(choice.origin() == "https://fixture.test");
    choice
}

#[derive(Default)]
struct Reviews(RefCell<Vec<PasswordSaveRequest>>);

impl PasswordSaveDelegate for Reviews {
    fn request_password_save(&self, request: PasswordSaveRequest) {
        self.0.borrow_mut().push(request);
    }
}

fn host_fill(runtime: &mut TestRuntime, view: WebViewHandle, core: &ICoreWebView2) {
    let reviews = Rc::new(Reviews::default());
    runtime
        .set_password_save_delegate(view, Some(reviews.clone()))
        .unwrap();
    #[cfg(feature = "find")]
    let find = runtime
        .find(view, crate::FindAction::Search("Sign in".into()))
        .unwrap();
    let choice = choose(runtime, view);
    #[cfg(feature = "find")]
    assert_eq!(
        finish(runtime, find),
        Ok(crate::FindOutcome::Matches {
            current: 1,
            total: 1
        })
    );
    assert!(page(core, "state()") == CLEAN);
    let write = choice.fill(USER, PASSWORD);
    let busy = runtime.request_password_autofill(view).unwrap();
    assert!(matches!(
        finish(runtime, busy),
        Err(PasswordAutofillError::Busy)
    ));
    assert_eq!(finish(runtime, write), Ok(()));
    assert!(page(core, "state()") == COMPLETE);
    let review = reviews.0.borrow_mut().pop().expect("Save New");
    assert_eq!(review.view(), view);
    assert!(review.origin() == "https://fixture.test" && review.username() == USER);
    assert_eq!(review.matches_password(PASSWORD), Ok(true));
    assert_eq!(review.confirm(|value| value == PASSWORD), Ok(true));

    load(runtime, view, core, URL);
    drop(runtime.request_password_autofill(view).unwrap());
    drop(choose(runtime, view));
    let old = choose(runtime, view);
    let current = choose(runtime, view);
    assert_eq!(finish(runtime, old.fill(USER, PASSWORD)), Err(Stale));
    assert!(page(core, "sessionStorage.clear(); state()") == CLEAN);
    load(runtime, view, core, URL);
    assert_eq!(finish(runtime, current.fill(USER, PASSWORD)), Err(Stale));
    assert!(page(core, "sessionStorage.getItem('previous')") == CLEAN);
    assert!(page(core, "state()") == CLEAN);
    assert!(reviews.0.borrow().is_empty());

    recognition_cases(runtime, view, core, &reviews);
    check_reviews(runtime, view, core, &reviews);
}

fn recognition_cases(
    runtime: &mut TestRuntime,
    view: WebViewHandle,
    core: &ICoreWebView2,
    reviews: &Reviews,
) {
    // HTML form ownership and autofill tokens, including an external control.
    // https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#association-of-controls-and-forms
    // https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#autofill
    for (case, expected) in [
        ("webauthn", COMPLETE),
        ("registration-first", "11/00/00/uUpP"),
        ("external-login", "11/00/00/uUpP"),
    ] {
        load(runtime, view, core, URL);
        page(core, &format!("changeFixture('{case}')"));
        let write = choose(runtime, view).fill(USER, PASSWORD);
        assert_eq!(finish(runtime, write), Ok(()), "{case}");
        assert!(page(core, "state()") == expected, "{case}");
        let review = reviews.0.borrow_mut().pop().expect("full Fill");
        assert_eq!(review.matches_password("other"), Ok(false));
        assert_eq!(review.confirm(|value| value == PASSWORD), Ok(true));
    }
    // Observe the SDK's untrusted notifications and any intervening replacement.
    // https://html.spec.whatwg.org/multipage/input.html#common-input-element-events
    for (case, error, expected) in [
        ("form", Stale, "00/00/00/"),
        ("field", Stale, "00/00/-0/"),
        ("owner", Stale, CLEAN),
        ("action", Stale, CLEAN),
        ("duplicate", Stale, "00/00/00/"),
        ("external-extra", Stale, "00/00/-0/"),
        ("input", Partial, "10/10/-0/u"),
        ("change", Partial, "10/10/-0/uU"),
        ("late-duplicate", Partial, "10/10/00/uU"),
        ("late-role", Partial, "10/10/0-/uU"),
        ("password", Partial, "11/10/-0/uUp"),
    ] {
        load(runtime, view, core, URL);
        let choice = choose(runtime, view);
        page(core, &format!("changeFixture('{case}')"));
        assert_eq!(
            finish(runtime, choice.fill(USER, PASSWORD)),
            Err(error),
            "{case}"
        );
        assert!(page(core, "state()") == expected, "{case}");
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
        load(runtime, view, core, URL);
        let before = page(core, &format!("changeFixture('{case}')"));
        let request = runtime.request_password_autofill(view).unwrap();
        assert!(finish(runtime, request).unwrap().is_none(), "{case}");
        assert!(page(core, "state()") == before, "{case}");
    }
    load(runtime, view, core, "http://fixture.test/login.html");
    let request = runtime.request_password_autofill(view).unwrap();
    assert!(finish(runtime, request).unwrap().is_none());
    assert!(reviews.0.borrow().is_empty());
}

fn check_reviews(
    runtime: &mut TestRuntime,
    view: WebViewHandle,
    core: &ICoreWebView2,
    reviews: &Rc<Reviews>,
) {
    // Clear both fields during the last notification. Only the host's original
    // pair can supply a review after this fill.
    load(runtime, view, core, URL);
    assert!(
        page(
            core,
            "password.addEventListener('change', () => form.reset(), {once:true}); state()"
        ) == CLEAN
    );
    let write = choose(runtime, view).fill(USER, PASSWORD);
    assert_eq!(poll_until_ready(write, || {}), Ok(()));
    assert!(page(core, "state()") == "00/00/--/uUpP");
    assert!(reviews.0.borrow().is_empty());
    update(runtime, None);
    let review = reviews.0.borrow_mut().pop().expect("Update");
    assert!(review.username() == USER);
    assert_eq!(review.matches_password("other"), Ok(false));
    assert_eq!(review.confirm(|value| value == PASSWORD), Ok(true));

    let submit = |runtime: &mut TestRuntime| {
        load(runtime, view, core, URL);
        let write = choose(runtime, view).fill(USER, PASSWORD);
        assert_eq!(poll_until_ready(write, || {}), Ok(()));
        assert!(reviews.0.borrow().is_empty());
    };
    for replace in [false, true] {
        submit(runtime);
        update(runtime, None);
        let review = reviews.0.borrow_mut().pop().expect("review on update");
        if replace {
            runtime
                .set_password_save_delegate(view, Some(Rc::new(Reviews::default())))
                .unwrap();
        } else {
            load(runtime, view, core, URL);
        }
        assert_eq!(
            review.confirm::<()>(|_| panic!("revoked review")),
            Err(PasswordSaveError::Invalidated)
        );
    }
    runtime
        .set_password_save_delegate(view, Some(reviews.clone()))
        .unwrap();
    submit(runtime);
    runtime.set_password_save_delegate(view, None).unwrap();
    update(runtime, None);
    assert!(reviews.0.borrow().is_empty());
    submit(runtime);
    update(runtime, None);
    assert!(reviews.0.borrow().is_empty());
    load(runtime, view, core, URL);
    let choice = choose(runtime, view);
    runtime
        .set_password_save_delegate(view, Some(reviews.clone()))
        .unwrap();
    assert_eq!(finish(runtime, choice.fill(USER, PASSWORD)), Ok(()));
    assert!(reviews.0.borrow().is_empty());

    load(runtime, view, core, URL);
    let pending = runtime.request_password_autofill(view).unwrap();
    let replacement = Rc::new(Reviews::default());
    runtime
        .set_password_save_delegate(view, Some(replacement.clone()))
        .unwrap();
    let choice = finish(runtime, pending).unwrap().expect("eligible login");
    assert_eq!(finish(runtime, choice.fill(USER, PASSWORD)), Ok(()));
    assert!(reviews.0.borrow().is_empty() && replacement.0.borrow().is_empty());

    // A dropped waiter cannot cancel a released pair. The review is still
    // revocable when the user starts a new choice.
    load(runtime, view, core, URL);
    drop(choose(runtime, view).fill(USER, PASSWORD));
    let review = wait("review after dropped waiter", || {
        update(runtime, None);
        replacement.0.borrow_mut().pop()
    });
    drop(runtime.request_password_autofill(view).unwrap());
    assert_eq!(
        review.matches_password(PASSWORD),
        Err(PasswordSaveError::Invalidated)
    );
}

// A cancelled navigation retains the active document, but the old account
// choice must never transfer across an attempt.
// https://html.spec.whatwg.org/multipage/browsing-the-web.html#attempt-to-populate-the-history-entry's-document
fn check_cancelled_navigation(
    runtime: &mut TestRuntime,
    view: WebViewHandle,
    core: &ICoreWebView2,
) {
    let old = choose(runtime, view);
    assert!(page(core, "window.beforeCancel = document; state()") == CLEAN);
    let cancelled = Rc::new(Cell::new(false));
    let observed = cancelled.clone();
    let handler = webview2_com::NavigationStartingEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            unsafe { args.SetCancel(true)? };
            observed.set(true);
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe {
        core.add_NavigationStarting(&handler, &mut token).unwrap();
        core.Navigate(w!("https://fixture.test/cancelled")).unwrap();
    }
    wait("cancelled document navigation", || {
        runtime.perform_all_updates().unwrap();
        runtime
            .drain_events()
            .into_iter()
            .find_map(|event| match event.event {
                HostEvent::DocumentLoaded { .. } => panic!("cancellation replaced the document"),
                HostEvent::LoadStatusChanged {
                    status: crate::LoadStatusKind::Complete,
                } if event.webview == view => Some(()),
                _ => None,
            })
    });
    unsafe { core.remove_NavigationStarting(token).unwrap() };
    assert!(cancelled.get());
    assert_eq!(finish(runtime, old.fill(USER, PASSWORD)), Err(Stale));
    assert!(
        page(
            core,
            "window.beforeCancel === document ? state() : 'changed'"
        ) == CLEAN
    );
    drop(choose(runtime, view));
}

fn check_lifetime(
    runtime: &mut TestRuntime,
    view: WebViewHandle,
    core: &ICoreWebView2,
    parent: HWND,
) {
    use ::windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE, SW_SHOWNOACTIVATE};
    let old = choose(runtime, view);
    let _ = runtime.go_forward(view); // No forward history, no replacement document.
    assert_eq!(finish(runtime, old.fill(USER, PASSWORD)), Err(Stale));
    let old = choose(runtime, view);
    assert!(page(core, "history.pushState(null, '', '#account'); state()") == CLEAN);
    assert_eq!(finish(runtime, old.fill(USER, PASSWORD)), Err(Stale));
    let old = choose(runtime, view);
    unsafe {
        let _ = ShowWindow(parent, SW_HIDE);
    }
    assert_eq!(finish(runtime, old.fill(USER, PASSWORD)), Err(Stale));
    unsafe {
        let _ = ShowWindow(parent, SW_SHOWNOACTIVATE);
    }
    let old = choose(runtime, view);
    let profile = unsafe { core.cast::<ICoreWebView2_13>().unwrap().Profile().unwrap() }
        .cast::<ICoreWebView2Profile6>()
        .unwrap();
    unsafe { profile.SetIsPasswordAutosaveEnabled(true).unwrap() };
    assert_eq!(finish(runtime, old.fill(USER, PASSWORD)), Err(Stale));
    unsafe { profile.SetIsPasswordAutosaveEnabled(false).unwrap() };
    assert!(page(core, "state()") == CLEAN);

    runtime.load_url(view, URL).unwrap();
    let early = runtime.request_password_autofill(view).unwrap();
    assert!(matches!(
        poll_until_ready(early, || {}),
        Err(PasswordAutofillError::NotReady)
    ));
    wait("queued navigation", || {
        update(runtime, Some((view, URL))).then_some(())
    });
}

fn open_vault(store: WebsiteStoreId, directory: &Path) -> PasswordProfile {
    let profile = PasswordProfile::new(store, directory).unwrap();
    Prompts::install(&profile);
    profile
}

fn populate_and_reopen(
    store: WebsiteStoreId,
    directory: &Path,
    window: NonZeroIsize,
) -> PasswordProfile {
    let profile = PasswordProfile::new(store, directory).unwrap();
    let prompts = Prompts::install(&profile);
    profile.set_fill_authentication_required(false).unwrap();
    for cancel in [Hello, SignIn] {
        prompts.cancel_next(cancel);
        let accounts = poll_until_ready(profile.accounts(window, ORIGIN), || {}).unwrap();
        assert!(accounts.labels().is_empty());
        assert_eq!(
            poll_until_ready(accounts.add(USER, Zeroizing::new(PASSWORD.into())), || {}),
            Err(crate::passwords::PasswordError::Unavailable)
        );
        assert_eq!(
            prompts.take(),
            if cancel == Hello {
                vec![Hello]
            } else {
                vec![Hello, SignIn]
            }
        );
    }
    let accounts = poll_until_ready(profile.accounts(window, ORIGIN), || {}).unwrap();
    assert!(accounts.labels().is_empty());
    poll_until_ready(
        accounts.add("other", Zeroizing::new("initial".into())),
        || {},
    )
    .unwrap();
    let accounts = poll_until_ready(profile.accounts(window, ORIGIN), || {}).unwrap();
    poll_until_ready(accounts.add(USER, Zeroizing::new(PASSWORD.into())), || {}).unwrap();
    assert_eq!(prompts.take(), [Hello, SignIn].repeat(3));
    drop(profile);
    open_vault(store, directory)
}

fn check_provider(
    runtime: &mut TestRuntime,
    view: WebViewHandle,
    other: WebViewHandle,
    core: &ICoreWebView2,
    profile: &PasswordProfile,
    custom: Option<&crate::passwords::tests::Custom>,
    parent: HWND,
) {
    use crate::passwords::PasswordError as Error;
    assert_eq!(
        crate::passwords::tests::owner_window(profile, view),
        parent.0 as isize
    );
    assert!(matches!(
        finish(runtime, profile.request_autofill(other)),
        Err(Error::Unavailable)
    ));
    let legacy = runtime.request_password_autofill(view).unwrap();
    assert!(matches!(
        finish(runtime, legacy),
        Err(PasswordAutofillError::Unsupported)
    ));
    assert_eq!(
        runtime.set_password_save_delegate(view, Some(Rc::new(Reviews::default()))),
        Err(PasswordSaveError::Unsupported)
    );
    let window = NonZeroIsize::new(parent.0 as isize).unwrap();
    if let Some(custom) = custom {
        assert_eq!(
            profile.set_fill_authentication_required(false),
            Err(Error::Unsupported)
        );
        assert!(matches!(
            finish(runtime, profile.accounts(window, ORIGIN)),
            Err(Error::Unsupported)
        ));
        assert!(finish(runtime, profile.request_autofill(view))
            .unwrap()
            .is_none());
        crate::passwords::tests::supply_custom(custom, USER, PASSWORD);
    }
    assert!(page(core, "state()") == CLEAN);
    let select = |runtime: &mut TestRuntime| {
        let mut picker = finish(runtime, profile.request_autofill(view))
            .unwrap()
            .unwrap();
        assert_eq!(picker.view(), view);
        assert!(picker.origin() == "https://fixture.test");
        let choices = picker.choices().unwrap();
        let count = choices.len();
        let selected = choices.into_iter().find(|c| c.label() == USER).unwrap();
        (picker, selected, count)
    };
    assert_eq!(select(runtime).2, 2);
    let (old, foreign, _) = select(runtime);
    let (new, _, _) = select(runtime);
    assert!(old.origin() == new.origin());
    assert_eq!(finish(runtime, new.fill(foreign)), Err(Error::Stale));
    drop(old);
    if let Some(custom) = custom {
        let (picker, choice, _) = select(runtime);
        custom.revise();
        assert_eq!(finish(runtime, picker.fill(choice)), Err(Error::Stale));
        let (picker, choice, _) = select(runtime);
        custom.deny.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            finish(runtime, picker.fill(choice)),
            Err(Error::Unavailable)
        );
        custom
            .deny
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
    let (picker, choice, _) = select(runtime);
    load(runtime, view, core, URL);
    assert_eq!(finish(runtime, picker.fill(choice)), Err(Error::Stale));
    assert!(page(core, "state()") == CLEAN);
    let (picker, choice, _) = select(runtime);
    assert_eq!(finish(runtime, picker.fill(choice)), Ok(()));
    assert!(page(core, "state()") == COMPLETE);
    load(runtime, view, core, URL);
    if custom.is_none() {
        let prompts = Prompts::install(profile);
        let list = |runtime: &mut TestRuntime| -> PasswordAccounts {
            finish(runtime, profile.accounts(window, ORIGIN)).unwrap()
        };
        // Reopening defaults to verification. A cancelled Hello must not
        // cause another prompt. Cancellation in Windows sign-in is final too.
        prompts.cancel_next(Hello);
        assert!(matches!(
            finish(runtime, profile.request_autofill(view)),
            Err(Error::Unavailable)
        ));
        assert_eq!(prompts.take(), [Hello]);
        let (picker, choice, _) = select(runtime);
        prompts.cancel_next(SignIn);
        assert_eq!(
            finish(runtime, picker.fill(choice)),
            Err(Error::Unavailable)
        );
        assert_eq!(prompts.take(), [Hello, SignIn].repeat(2));
        assert!(page(core, "state()") == CLEAN);

        let settings = profile.clone();
        let (old, old_choice, _) = select(runtime);
        settings.set_fill_authentication_required(false).unwrap();
        settings.set_fill_authentication_required(true).unwrap();
        assert_eq!(finish(runtime, old.fill(old_choice)), Err(Error::Stale));
        assert_eq!(prompts.take(), [Hello, SignIn]);
        settings.set_fill_authentication_required(false).unwrap();
        let (picker, choice, _) = select(runtime);
        finish(runtime, picker.fill(choice)).unwrap();
        assert!(page(core, "state()") == COMPLETE);
        assert!(prompts.take().is_empty());
        load(runtime, view, core, URL);

        let mut picker = finish(runtime, profile.request_autofill(view))
            .unwrap()
            .unwrap();
        FOREGROUND.set(Some(HWND::default()));
        assert!(matches!(picker.choices(), Err(Error::Stale)));
        FOREGROUND.set(Some(parent));
        assert!(matches!(picker.choices(), Err(Error::Stale)));
        drop(picker);

        // Let storage return, then interrupt WebView2's final target check
        // before pumping the native completion.
        let pending_write = |runtime: &mut TestRuntime| {
            let (picker, choice, _) = select(runtime);
            let mut write = Box::pin(picker.fill(choice));
            let deadline = Instant::now() + Duration::from_secs(10);
            while crate::passwords::tests::offered(profile, view) {
                assert!(write
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending());
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
            write
        };
        let write = pending_write(runtime);
        FOREGROUND.set(Some(HWND::default()));
        assert_eq!(finish(runtime, write), Err(Error::Stale));
        FOREGROUND.set(Some(parent));
        assert!(page(core, "state()") == CLEAN);

        let write = pending_write(runtime);
        settings.set_fill_authentication_required(true).unwrap();
        assert_eq!(finish(runtime, write), Err(Error::Stale));
        assert!(page(core, "state()") == CLEAN);
        assert!(prompts.take().is_empty());

        settings.set_fill_authentication_required(false).unwrap();
        let accounts = list(runtime);
        prompts.cancel_next(Hello);
        assert_eq!(
            finish(runtime, accounts.delete(USER)),
            Err(Error::Unavailable)
        );
        assert_eq!(prompts.take(), [Hello, SignIn, Hello]);
        let accounts = list(runtime);
        prompts.cancel_next(SignIn);
        assert_eq!(
            finish(runtime, accounts.edit(USER, "cancelled", None)),
            Err(Error::Unavailable)
        );
        assert_eq!(prompts.take(), [Hello, SignIn].repeat(2));
        assert!(list(runtime).labels() == ["other", USER]);
        assert_eq!(prompts.take(), [Hello, SignIn]);
        let (picker, choice, _) = select(runtime);
        let accounts = list(runtime);
        finish(runtime, accounts.delete(USER)).unwrap();
        assert_eq!(prompts.take(), [Hello, SignIn].repeat(2));
        assert_eq!(finish(runtime, picker.fill(choice)), Err(Error::Stale));
        assert!(page(core, "state()") == CLEAN);
        let accounts = list(runtime);
        assert!(accounts.labels() == ["other"]);
        finish(runtime, accounts.edit("other", "renamed", None)).unwrap();
        let accounts = list(runtime);
        assert!(accounts.labels() == ["renamed"]);
        finish(
            runtime,
            accounts.edit("renamed", USER, Some(Zeroizing::new(PASSWORD.into()))),
        )
        .unwrap();
        let (picker, choice, count) = select(runtime);
        assert_eq!(count, 1);
        finish(runtime, picker.fill(choice)).unwrap();
        assert_eq!(prompts.take(), [Hello, SignIn].repeat(4));
        assert!(page(core, "state()") == COMPLETE);
        load(runtime, view, core, URL);
        settings.set_fill_authentication_required(true).unwrap();
        let (picker, choice, _) = select(runtime);
        finish(runtime, picker.fill(choice)).unwrap();
        assert_eq!(prompts.take(), [Hello, SignIn].repeat(2));
        assert!(page(core, "state()") == COMPLETE);
        load(runtime, view, core, URL);
    }
    let (picker, choice, _) = select(runtime);
    runtime.destroy_webview(view).unwrap();
    assert_eq!(finish(runtime, picker.fill(choice)), Err(Error::Stale));
    assert!(matches!(
        finish(runtime, profile.request_autofill(view)),
        Err(Error::Unavailable)
    ));
}

#[derive(Clone, Copy)]
enum Policy {
    Existing(Option<WindowsPasswordManager>),
    BuiltIn,
    Custom,
}

fn exercise(root: &Path, composition: bool, policy: Policy, profiles: &mut HashSet<String>) {
    let parent = Mount(unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            None,
            WS_POPUP | WS_VISIBLE,
            -32000,
            -32000,
            640,
            480,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    });
    let HWND(raw) = parent.0;
    FOREGROUND.set(matches!(policy, Policy::BuiltIn).then_some(parent.0));
    let hwnd = NonZeroIsize::new(raw as isize);
    let store = WebsiteStoreId::try_from([7; 16]).unwrap();
    let (manager, folder) = match policy {
        Policy::Existing(manager) => (manager, root.join("profiles")),
        Policy::BuiltIn => (None, root.join("builtin")),
        Policy::Custom => (None, root.join("custom")),
    };
    let custom = matches!(policy, Policy::Custom)
        .then(|| std::sync::Arc::new(crate::passwords::tests::Custom::default()));
    let directory = root.join("builtin-data");
    let provider = match policy {
        Policy::Existing(_) => None,
        Policy::BuiltIn => Some(populate_and_reopen(store, &directory, hwnd.unwrap())),
        Policy::Custom => Some(
            PasswordProfile::with_provider(
                store,
                root.join("custom-data"),
                custom.clone().unwrap(),
            )
            .unwrap(),
        ),
    };
    let mut host = WindowsWebView2Host::new(move |_| hwnd, folder.clone()).unwrap();
    if composition {
        host = host.with_composition();
    }
    if let Some(manager) = manager {
        host = host.with_password_manager(manager);
    }
    if let Some(profile) = &provider {
        host = host.with_password_profile(profile.clone()).unwrap();
    }
    // Policy can redirect the UDF. Verify the actual environment before any
    // profile is opened, modified, or cleared, including the default path.
    let env = host
        .store_environment()
        .unwrap()
        .cast::<ICoreWebView2Environment7>()
        .unwrap();
    let mut actual = PWSTR::null();
    unsafe { env.UserDataFolder(&mut actual) }.unwrap();
    assert!(
        Path::new(&take_pwstr(actual)).canonicalize().unwrap() == folder.canonicalize().unwrap()
    );
    drop(env);
    let slot = Rc::new(RefCell::new(None));
    host.test_core = Some(slot.clone());
    let mut runtime = Runtime::new(host);
    let session = runtime.create_session();
    let attach = |runtime: &mut TestRuntime, named: bool| {
        let builder = runtime.webview(session);
        let view = if named {
            builder.website_store(store)
        } else {
            builder
        }
        .create()
        .unwrap();
        let surface = HostSurface::new(if named { "named" } else { "default" });
        runtime
            .attach_surface_with_viewport(
                view,
                surface,
                SurfaceViewport::new(SurfaceSize::new(640, 480), 1.0),
            )
            .unwrap();
        let core = slot.take().expect("attached core");
        let mut name = PWSTR::null();
        let mut autosave = BOOL::default();
        // Map the fixture alone. No profile files share its directory.
        unsafe {
            let profile = core.cast::<ICoreWebView2_13>().unwrap().Profile().unwrap();
            profile.ProfileName(&mut name).unwrap();
            profile
                .cast::<ICoreWebView2Profile6>()
                .unwrap()
                .IsPasswordAutosaveEnabled(&mut autosave)
                .unwrap();
            core.cast::<ICoreWebView2_3>()
                .unwrap()
                .SetVirtualHostNameToFolderMapping(
                    w!("fixture.test"),
                    &HSTRING::from(root.join("site").as_os_str()),
                    COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY,
                )
                .unwrap();
        }
        assert_eq!(
            autosave.as_bool(),
            manager == Some(WindowsPasswordManager::WebView2)
        );
        let name = take_pwstr(name).to_ascii_lowercase();
        load(runtime, view, &core, URL);
        (view, core, name)
    };
    let (other, sibling, unnamed) = attach(&mut runtime, false);
    let (view, core, named) = attach(&mut runtime, true);
    assert!(profiles.insert(unnamed) && profiles.insert(named.clone()));
    if let Some(profile) = &provider {
        assert!(named.starts_with("ekvault"));
        check_provider(
            &mut runtime,
            view,
            other,
            &core,
            profile,
            custom.as_deref(),
            parent.0,
        );
        assert!(page(&sibling, "state()") == CLEAN);
        runtime.destroy_webview(other).unwrap();
        if custom.is_none() {
            let accounts = finish(&mut runtime, profile.accounts(hwnd.unwrap(), ORIGIN)).unwrap();
            finish(&mut runtime, accounts.delete(USER)).unwrap();
            let reopened = open_vault(store, &directory);
            let accounts = finish(&mut runtime, reopened.accounts(hwnd.unwrap(), ORIGIN)).unwrap();
            assert!(accounts.labels().is_empty());
            let (empty, page_core, _) = attach(&mut runtime, true);
            assert!(finish(&mut runtime, profile.request_autofill(empty))
                .unwrap()
                .is_none());
            assert!(page(&page_core, "state()") == CLEAN);
            runtime.destroy_webview(empty).unwrap();
        }
        return;
    }
    if manager != Some(WindowsPasswordManager::Host) {
        for id in [other, view] {
            let request = runtime.request_password_autofill(id).unwrap();
            assert!(matches!(
                finish(&mut runtime, request),
                Err(PasswordAutofillError::Unsupported)
            ));
            assert_eq!(
                runtime.set_password_save_delegate(id, Some(Rc::new(Reviews::default()))),
                Err(PasswordSaveError::Unsupported)
            );
            runtime.destroy_webview(id).unwrap();
        }
        return;
    }
    check_lifetime(&mut runtime, view, &core, parent.0);
    check_cancelled_navigation(&mut runtime, view, &core);
    host_fill(&mut runtime, view, &core);
    assert!(page(&sibling, "state()") == CLEAN);
    assert!(page(&sibling, "localStorage.marker='keep'; state()") == CLEAN);
    load(&mut runtime, view, &core, URL);
    assert!(page(&core, "localStorage.marker='clear'; state()") == CLEAN);
    assert_eq!(
        runtime.clear_website_data(store).err().unwrap().kind,
        SiteDataErrorKind::Busy
    );
    let request = runtime.request_password_autofill(view).unwrap();
    runtime.destroy_webview(view).unwrap();
    assert!(matches!(
        finish(&mut runtime, request),
        Err(PasswordAutofillError::Invalidated)
    ));
    drop(core);
    let mut clear = runtime.clear_website_data(store).unwrap();
    wait("named profile clear", || {
        update(&mut runtime, None);
        clear.try_take()
    })
    .unwrap();
    let (view, core, reopened) = attach(&mut runtime, true);
    assert!(named == reopened);
    assert!(
        page(
            &core,
            "localStorage.getItem('marker') === null ? state() : 'X'"
        ) == CLEAN
    );
    assert!(page(&sibling, "localStorage.marker === 'keep' ? state() : 'X'") == CLEAN);
    let choice = choose(&mut runtime, other);
    runtime.destroy_webview(other).unwrap();
    assert_eq!(
        finish(&mut runtime, choice.fill(USER, PASSWORD)),
        Err(Stale)
    );
    let write = choose(&mut runtime, view).fill(USER, PASSWORD);
    // Close before the asynchronous document check can release the pair.
    runtime.destroy_webview(view).unwrap();
    assert_eq!(finish(&mut runtime, write), Err(Stale));
}

struct Scratch(PathBuf);

#[test]
fn reject_conflicting_profile_owners_in_both_builder_orders() {
    let root = tempfile::tempdir().unwrap();
    let store = WebsiteStoreId::try_from([7; 16]).unwrap();
    let profile = crate::passwords::PasswordProfile::new(store, root.path()).unwrap();
    let host = || WindowsWebView2Host::new(|_| None, root.path().join("unused")).unwrap();
    assert!(host()
        .with_password_profile(profile.clone())
        .unwrap()
        .with_password_profile(profile.clone())
        .is_err());
    for legacy in [
        WindowsPasswordManager::Host,
        WindowsPasswordManager::WebView2,
    ] {
        assert!(host()
            .with_password_manager(legacy)
            .with_password_profile(profile.clone())
            .is_err());
        let mixed = host()
            .with_password_profile(profile.clone())
            .unwrap()
            .with_password_manager(legacy);
        let mut runtime = Runtime::new(mixed);
        let session = runtime.create_session();
        assert!(runtime
            .webview(session)
            .website_store(store)
            .create()
            .is_err());
        assert!(runtime.clear_website_data(store).is_err());
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // WebView2 releases profile files asynchronously after the last controller closes.
        for _ in 0..100 {
            if fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        eprintln!("WebView2 still holds the disposable fixture directory");
    }
}

#[test]
#[ignore = "requires a native Windows UI thread and WebView2 with both controller modes"]
fn password_managers() {
    assert!(std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_none());
    for composition in [false, true] {
        let id = unsafe { CoCreateGuid() }.unwrap().to_u128();
        let root = std::env::temp_dir().join(format!("explorerkit-password-{id:032x}"));
        fs::create_dir(&root).unwrap();
        let scratch = Scratch(root);
        let site = scratch.0.join("site");
        fs::create_dir(&site).unwrap();
        fs::write(site.join("login.html"), FIXTURE).unwrap();
        let mut profiles = HashSet::new();
        for manager in [
            None,
            Some(WindowsPasswordManager::WebView2),
            Some(WindowsPasswordManager::Host),
        ] {
            exercise(
                &scratch.0,
                composition,
                Policy::Existing(manager),
                &mut profiles,
            );
        }
        for policy in [Policy::BuiltIn, Policy::Custom] {
            exercise(&scratch.0, composition, policy, &mut HashSet::new());
        }
    }
}
