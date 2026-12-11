//! Decisions owned by one mounted WebView2 controller, on its UI thread.
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use ::windows::{
    core::{w, Interface, Result as ComResult, HSTRING, PCWSTR, PWSTR},
    Win32::System::Com::CoCreateGuid,
};
use explorerkit_embedder::{ServoAdapterState, SimpleDialogKind, SimpleDialogRequest};
use webview2_com::{
    take_pwstr, Microsoft::Web::WebView2::Win32::*, ScriptDialogOpeningEventHandler,
    WebResourceRequestedEventHandler,
};

use super::{error, HostError, HostEvent, WebViewHandle};

const APP_HEADER: PCWSTR = w!("X-ExplorerKit-App-Navigation");

struct Navigation {
    args: ICoreWebView2WebResourceRequestedEventArgs,
    hold: ICoreWebView2Deferral,
}

struct Dialog {
    id: String,
    kind: SimpleDialogKind,
    args: ICoreWebView2ScriptDialogOpeningEventArgs,
    hold: ICoreWebView2Deferral,
}

impl Dialog {
    fn finish(self, confirmed: bool, value: Option<&str>) -> ComResult<()> {
        // Complete even when WebView2 has already lost the originating document.
        let answer = (|| unsafe {
            if confirmed && self.kind != SimpleDialogKind::Alert {
                if let Some(value) = value {
                    self.args.SetResultText(&HSTRING::from(value))?;
                }
                self.args.Accept()?;
            }
            Ok(())
        })();
        answer.and(unsafe { self.hold.Complete() })
    }
}

#[derive(Default)]
struct Pending {
    prompts: ServoAdapterState,
    navigation: HashMap<String, Navigation>,
    dialog: Option<Dialog>,
}

pub(super) struct Decisions {
    core: ICoreWebView2,
    environment: ICoreWebView2Environment,
    deny: ICoreWebView2WebResourceResponse,
    namespace: String,
    next: Cell<u64>,
    pending: RefCell<Pending>,
    events: Rc<RefCell<Vec<HostEvent>>>,
    fatal_close: Rc<dyn Fn()>,
    retired: Cell<bool>,
    // A newer app load supersedes its predecessor's exemption. A late request
    // with the old token takes the ordinary policy path.
    app_marker: RefCell<Option<String>>,
    resource_token: Cell<Option<i64>>,
    dialog_token: Cell<Option<i64>>,
}

impl Decisions {
    pub(super) fn install(
        view: WebViewHandle,
        core: &ICoreWebView2,
        environment: &ICoreWebView2Environment,
        events: Rc<RefCell<Vec<HostEvent>>>,
        fatal_close: Rc<dyn Fn()>,
    ) -> Result<Rc<Self>, HostError> {
        let deny = unsafe {
            environment.CreateWebResourceResponse(
                None,
                204,
                w!("No Content"),
                w!("Cache-Control: no-store"),
            )
        }
        .map_err(error)?;
        let mount = unsafe { CoCreateGuid() }.map_err(error)?;
        let decisions = Rc::new(Self {
            core: core.clone(),
            environment: environment.clone(),
            deny,
            namespace: format!("{}-{mount:?}", view.raw()),
            next: Cell::new(0),
            pending: Default::default(),
            events,
            fatal_close,
            retired: Cell::new(false),
            app_marker: Default::default(),
            resource_token: Default::default(),
            dialog_token: Default::default(),
        });
        decisions.register().map_err(error)?;
        Ok(decisions)
    }

    fn register(self: &Rc<Self>) -> ComResult<()> {
        let weak = Rc::downgrade(self);
        let mut token = 0;
        unsafe {
            self.core
                .Settings()?
                .SetAreDefaultScriptDialogsEnabled(false)?;
            self.core.add_ScriptDialogOpening(
                &ScriptDialogOpeningEventHandler::create(Box::new(move |_, args| {
                    if let (Some(state), Some(args)) = (weak.upgrade(), args) {
                        state.capture_dialog(args)?;
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        self.dialog_token.set(Some(token));
        let Ok(filters) = self.core.cast::<ICoreWebView2_22>() else {
            eprintln!("ExplorerKit: this WebView2 runtime cannot defer network document requests");
            return Ok(());
        };
        // Limit this feature to the HTTP(S) document fetches we can hold,
        // including frame requests. Local document navigations are observed elsewhere.
        let weak = Rc::downgrade(self);
        let deny = self.deny.clone();
        let fatal_close = Rc::clone(&self.fatal_close);
        unsafe {
            self.core.add_WebResourceRequested(
                &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    if let Some(state) = weak.upgrade() {
                        if !state.retired.get() {
                            if let Err(failure) = state.capture_request(&args) {
                                deny_request(&args, &deny, &*fatal_close)?;
                                return Err(failure);
                            }
                            return Ok(());
                        }
                    }
                    deny_request(&args, &deny, &*fatal_close)
                })),
                &mut token,
            )?;
            self.resource_token.set(Some(token));
            for uri in [w!("http://*"), w!("https://*")] {
                filters.AddWebResourceRequestedFilterWithRequestSourceKinds(
                    uri,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn navigate(&self, core: &ICoreWebView2, url: &str) -> Result<(), HostError> {
        let network = url.split_once(':').is_some_and(|(scheme, _)| {
            scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
        });
        self.app_marker.borrow_mut().take();
        if !network || self.resource_token.get().is_none() {
            return unsafe { core.Navigate(&HSTRING::from(url)) }.map_err(error);
        }
        // WebResourceRequested has no frame or navigation ID. A one-use mark
        // identifies only this host-issued GET, even alongside identical page requests.
        let guid = unsafe { CoCreateGuid() }.map_err(error)?;
        let marker = format!("{guid:?}");
        let headers = HSTRING::from(format!("X-ExplorerKit-App-Navigation: {marker}\r\n"));
        let env = self
            .environment
            .cast::<ICoreWebView2Environment2>()
            .map_err(error)?;
        let navigator = core.cast::<ICoreWebView2_2>().map_err(error)?;
        let request =
            unsafe { env.CreateWebResourceRequest(&HSTRING::from(url), w!("GET"), None, &headers) }
                .map_err(error)?;
        *self.app_marker.borrow_mut() = Some(marker);
        let result = unsafe { navigator.NavigateWithWebResourceRequest(&request) };
        if result.is_err() {
            self.app_marker.borrow_mut().take();
        }
        result.map_err(error)
    }

    fn next_id(&self, prefix: &str) -> String {
        let next = self.next.get() + 1;
        self.next.set(next);
        format!("{prefix}-{}-{next}", self.namespace)
    }

    fn capture_request(&self, args: &ICoreWebView2WebResourceRequestedEventArgs) -> ComResult<()> {
        let request = unsafe { args.Request()? };
        let headers = unsafe { request.Headers()? };
        let mut marked = Default::default();
        unsafe { headers.Contains(APP_HEADER, &mut marked)? };
        if marked.as_bool() {
            let mut value = PWSTR::null();
            unsafe { headers.GetHeader(APP_HEADER, &mut value)? };
            let value = take_pwstr(value);
            unsafe { headers.RemoveHeader(APP_HEADER)? };
            let mut marker = self.app_marker.borrow_mut();
            if marker.as_ref() == Some(&value) {
                marker.take();
                return Ok(());
            }
        }
        let mut uri = PWSTR::null();
        unsafe { request.Uri(&mut uri)? };
        let url = take_pwstr(uri);
        let decision = Navigation {
            args: args.clone(),
            hold: unsafe { args.GetDeferral()? },
        };
        if self.retired.get() {
            return self.finish_navigation(decision, false);
        }
        let id = self.next_id("navigation");
        let mut state = self.pending.borrow_mut();
        state.prompts.request_navigation_with_id(id.clone(), url);
        state.navigation.insert(id, decision);
        self.events
            .borrow_mut()
            .extend(state.prompts.drain_events());
        Ok(())
    }

    pub(super) fn resolve_navigation(&self, id: &str, allow: bool) -> Result<(), HostError> {
        let nav = {
            let mut state = self.pending.borrow_mut();
            state
                .prompts
                .resolve_navigation_request(id)
                .map_err(HostError::new)?;
            state
                .navigation
                .remove(id)
                .ok_or_else(|| error("missing WebView2 request"))?
        };
        self.finish_navigation(nav, allow).map_err(error)
    }

    fn finish_navigation(&self, nav: Navigation, allow: bool) -> ComResult<()> {
        if !allow {
            deny_request(&nav.args, &self.deny, &*self.fatal_close)?;
        }
        unsafe { nav.hold.Complete() }
    }

    fn capture_dialog(&self, args: ICoreWebView2ScriptDialogOpeningEventArgs) -> ComResult<()> {
        if self.retired.get() {
            return Ok(());
        }
        let mut kind = COREWEBVIEW2_SCRIPT_DIALOG_KIND::default();
        unsafe { args.Kind(&mut kind)? };
        let kind = match kind {
            COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT => SimpleDialogKind::Alert,
            COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM => SimpleDialogKind::Confirm,
            COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT => SimpleDialogKind::Prompt,
            // Leave beforeunload cancelled. It has no public simple-dialog kind.
            _ => return Ok(()),
        };
        let mut message = PWSTR::null();
        unsafe { args.Message(&mut message)? };
        let message = take_pwstr(message);
        let default_value = if kind == SimpleDialogKind::Prompt {
            let mut text = PWSTR::null();
            unsafe { args.DefaultText(&mut text)? };
            Some(take_pwstr(text))
        } else {
            None
        };
        let id = self.next_id("webview2-dialog");
        let dialog = Dialog {
            id: id.clone(),
            kind,
            hold: unsafe { args.GetDeferral()? },
            args,
        };
        if self.retired.get() {
            return dialog.finish(false, None);
        }
        let previous = self.take_dialog();
        {
            let mut state = self.pending.borrow_mut();
            state.prompts.show_simple_dialog(SimpleDialogRequest {
                dialog_id: id,
                kind,
                message,
                default_value,
            });
            state.dialog = Some(dialog);
            self.events
                .borrow_mut()
                .extend(state.prompts.drain_events());
        }
        if let Some(previous) = previous {
            previous.finish(false, None)?;
        }
        Ok(())
    }

    pub(super) fn resolve_dialog(
        &self,
        id: &str,
        confirmed: bool,
        value: Option<&str>,
    ) -> Result<(), HostError> {
        let (dialog, result) = {
            let mut state = self.pending.borrow_mut();
            let kind = state
                .dialog
                .as_ref()
                .filter(|d| d.id == id)
                .map(|d| d.kind)
                .ok_or_else(|| error(format!("simple dialog {id} is no longer pending")))?;
            let result = state
                .prompts
                .answer_simple_dialog(
                    id,
                    confirmed,
                    value.filter(|_| kind == SimpleDialogKind::Prompt),
                )
                .map_err(HostError::new)?;
            // The caller receives its answer synchronously.
            state.prompts.drain_events();
            (state.dialog.take().unwrap(), result)
        };
        dialog.finish(confirmed, result.as_deref()).map_err(error)
    }

    fn take_dialog(&self) -> Option<Dialog> {
        let mut state = self.pending.borrow_mut();
        let dialog = state.dialog.take()?;
        state.prompts.hide_embedder_control(&dialog.id);
        let mut events = self.events.borrow_mut();
        let requested = events.iter().position(|e| matches!(e, HostEvent::SimpleDialogRequested { dialog_id, .. } if dialog_id == &dialog.id));
        if let Some(index) = requested {
            events.remove(index);
            state.prompts.drain_events();
        } else {
            events.extend(state.prompts.drain_events());
        }
        Some(dialog)
    }

    pub(super) fn retire(&self) {
        if !self.retired.replace(true) {
            self.reset_pending();
        }
    }

    /// Retire requests belonging to a lost document. A recovered controller can
    /// still publish new requests; IDs are never reused on that controller.
    pub(super) fn reset_pending(&self) {
        self.app_marker.borrow_mut().take();
        let pending = {
            let mut state = self.pending.borrow_mut();
            let all = std::mem::take(&mut state.navigation);
            self.events.borrow_mut().retain(|event| !matches!(event, HostEvent::NavigationRequested { navigation_id, .. } if all.contains_key(navigation_id)));
            for id in all.keys() {
                let _ = state.prompts.resolve_navigation_request(id);
            }
            all
        };
        let dialog = self.take_dialog();
        for nav in pending.into_values() {
            let _ = self.finish_navigation(nav, false);
        }
        if let Some(dialog) = dialog {
            let _ = dialog.finish(false, None);
        }
    }
}

fn deny_request(
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    response: &ICoreWebView2WebResourceResponse,
    fatal_close: &dyn Fn(),
) -> ComResult<()> {
    // If WebView2 cannot apply the denial, only retiring this controller
    // guarantees that its unmatched request cannot continue as an approval.
    unsafe { args.SetResponse(response) }.inspect_err(|_| fatal_close())
}

impl Drop for Decisions {
    fn drop(&mut self) {
        self.retire();
        unsafe {
            if let Some(token) = self.resource_token.take() {
                let _ = self.core.remove_WebResourceRequested(token);
            }
            if let Some(token) = self.dialog_token.take() {
                let _ = self.core.remove_ScriptDialogOpening(token);
            }
        }
    }
}
