#[cfg(feature = "find")]
use super::find;
use super::{decisions::Decisions, HostEvent, WebViewHandle, WebViewRegistrar};
use crate::LoadStatusKind;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    core::{Interface, PWSTR},
    Win32::Foundation::E_POINTER,
};

pub(super) enum DocumentLoad {
    Started(String),
    Committed(String),
}

#[derive(Default)]
pub(super) struct Observations {
    #[cfg(feature = "password-autofill")]
    pub password: std::rc::Weak<super::password::Session>,
    #[cfg(feature = "find")]
    pub contexts: Rc<super::devtools::Contexts>,
    #[cfg(feature = "find")]
    pub find: std::rc::Weak<find::Document>,
    pub events: Rc<RefCell<Vec<HostEvent>>>,
    pub closed: Cell<bool>,
    pub loading: Cell<Option<u64>>,
    pub document: Cell<Option<DocumentLoad>>,
}

impl Observations {
    #[cfg(feature = "password-autofill")]
    fn password_source_changed(&self) {
        if let Some(session) = self.password.upgrade() {
            session.source_changed();
        }
    }

    #[cfg(feature = "password-autofill")]
    fn reset_password(&self) {
        if let Some(session) = self.password.upgrade() {
            session.reset();
        }
    }

    fn start(&self, nav: u64, redirected: bool, url: Option<String>) {
        if redirected && self.loading.get() != Some(nav) {
            return;
        }
        #[cfg(feature = "password-autofill")]
        if let Some(session) = self.password.upgrade() {
            session.navigation_started();
        }
        let fresh = self.loading.replace(Some(nav)) != Some(nav);
        // A redirect updates the URL for this navigation. It must not
        // revive a candidate cleared by a host stop.
        if fresh || self.document.take().is_some() {
            self.document.set(url.map(DocumentLoad::Started));
        }
        if fresh {
            #[cfg(feature = "find")]
            if let Some(find) = self.find.upgrade() {
                if let Some(session) = find.borrow().as_ref() {
                    drop(session.submit(crate::FindAction::Clear));
                }
            }
            self.push(HostEvent::LoadStatusChanged {
                status: LoadStatusKind::Started,
            });
        }
    }

    fn commit(&self, nav: u64, error_page: bool) {
        if self.loading.get() != Some(nav) {
            return;
        }
        if let (false, Some(DocumentLoad::Started(url))) = (error_page, self.document.take()) {
            self.document.set(Some(DocumentLoad::Committed(url)));
        }
    }

    fn complete(&self, nav: u64, success: bool, http_status: Option<u16>) {
        if self.loading.get() != Some(nav) {
            return;
        }
        self.loading.set(None);
        // WebView2 reports the same status for a stopped 404 and a finished
        // one. Only an explicit success can confirm a document.
        let document = self.document.take();
        #[cfg(feature = "password-autofill")]
        if let Some(session) = self.password.upgrade().filter(|_| !self.closed.get()) {
            session.navigation_finished(
                success && matches!(document, Some(DocumentLoad::Committed(_))),
            );
        }
        if let (true, Some(DocumentLoad::Committed(url))) = (success, document) {
            if let Some(event) = super::super::document_loaded(url, http_status) {
                self.push(event);
            }
        }
        self.push(HostEvent::LoadStatusChanged {
            status: LoadStatusKind::Complete,
        });
    }

    #[cfg(feature = "find")]
    fn retire_document(&self) {
        if let Some(find) = self.find.upgrade() {
            find.take();
        }
    }

    fn push(&self, event: HostEvent) {
        if !self.closed.get() {
            self.events.borrow_mut().push(event);
        }
    }

    pub fn close(
        &self,
        id: WebViewHandle,
        registrar: &WebViewRegistrar,
        decisions: Option<&Decisions>,
    ) {
        if !self.closed.replace(true) {
            self.document.take();
            #[cfg(feature = "password-autofill")]
            self.reset_password();
            #[cfg(feature = "find")]
            self.retire_document();
            if let Some(decisions) = decisions {
                decisions.retire();
            }
            for event in self.events.take() {
                registrar.record_event(id, event);
            }
            registrar.retire_webview(id);
        }
    }

    pub fn install_cursor(
        self: &Rc<Self>,
        controller: &ICoreWebView2CompositionController,
    ) -> windows::core::Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let page = self.clone();
        let mut token = 0;
        unsafe {
            controller.add_CursorChanged(
                &CursorChangedEventHandler::create(Box::new(move |controller, _| {
                    let mut id = 0;
                    controller.ok_or(E_POINTER)?.SystemCursorId(&mut id)?;
                    // Custom cursor images have no portable HostEvent representation.
                    let cursor = [
                        (IDC_HAND, "pointer"),
                        (IDC_IBEAM, "text"),
                        (IDC_CROSS, "crosshair"),
                        (IDC_WAIT, "wait"),
                        (IDC_APPSTARTING, "progress"),
                        (IDC_HELP, "help"),
                        (IDC_NO, "not-allowed"),
                        (IDC_SIZEALL, "move"),
                        (IDC_SIZENS, "ns-resize"),
                        (IDC_SIZEWE, "ew-resize"),
                        (IDC_SIZENESW, "nesw-resize"),
                        (IDC_SIZENWSE, "nwse-resize"),
                    ]
                    .into_iter()
                    .find(|(resource, _)| resource.0 as usize == id as usize)
                    .map_or("default", |(_, name)| name);
                    page.push(HostEvent::CursorChanged {
                        cursor: cursor.into(),
                    });
                    Ok(())
                })),
                &mut token,
            )
        }
    }

    pub fn install(
        self: &Rc<Self>,
        core: &ICoreWebView2,
        id: WebViewHandle,
        registrar: WebViewRegistrar,
        decisions: &Rc<Decisions>,
    ) -> windows::core::Result<()> {
        let mut token = 0;
        let page = self.clone();
        unsafe {
            core.add_DocumentTitleChanged(
                &DocumentTitleChangedEventHandler::create(Box::new(move |view, _| {
                    let mut title = PWSTR::null();
                    view.ok_or(E_POINTER)?.DocumentTitle(&mut title)?;
                    let title = CoTaskMemPWSTR::from(title).to_string();
                    page.push(HostEvent::PageTitleChanged { title: Some(title) });
                    Ok(())
                })),
                &mut token,
            )?;
            let page = self.clone();
            core.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |view, _| {
                    #[cfg(feature = "password-autofill")]
                    page.password_source_changed();
                    let mut url = PWSTR::null();
                    view.ok_or(E_POINTER)?.Source(&mut url)?;
                    page.push(HostEvent::UrlChanged {
                        url: CoTaskMemPWSTR::from(url).to_string(),
                    });
                    Ok(())
                })),
                &mut token,
            )?;
            let page = self.clone();
            core.add_HistoryChanged(
                &HistoryChangedEventHandler::create(Box::new(move |view, _| {
                    #[cfg(feature = "password-autofill")]
                    page.password_source_changed();
                    let view = view.ok_or(E_POINTER)?;
                    let mut back = Default::default();
                    let mut forward = Default::default();
                    view.CanGoBack(&mut back)?;
                    view.CanGoForward(&mut forward)?;
                    let can_go_back = back.as_bool();
                    let can_go_forward = forward.as_bool();
                    let mut url = PWSTR::null();
                    view.Source(&mut url)?;
                    page.push(HostEvent::HistoryChanged {
                        entries: vec![take_pwstr(url)],
                        current: 0,
                        can_go_back,
                        can_go_forward,
                    });
                    page.push(HostEvent::NavigationStateChanged {
                        can_go_back,
                        can_go_forward,
                    });
                    Ok(())
                })),
                &mut token,
            )?;
            let page = self.clone();
            core.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut nav = 0;
                    args.NavigationId(&mut nav)?;
                    let mut redirected = Default::default();
                    args.IsRedirected(&mut redirected)?;
                    let mut uri = PWSTR::null();
                    let url = args.Uri(&mut uri).ok().map(|_| take_pwstr(uri));
                    page.start(nav, redirected.as_bool(), url);
                    Ok(())
                })),
                &mut token,
            )?;
            let page = self.clone();
            // ContentLoading identifies a new top-level document even on a
            // same-URL reload. Only a commit replaces the session owner.
            core.add_ContentLoading(
                &ContentLoadingEventHandler::create(Box::new(move |_view, args| {
                    #[cfg(feature = "password-autofill")]
                    page.reset_password();
                    let args = args.ok_or(E_POINTER)?;
                    let mut error = Default::default();
                    args.IsErrorPage(&mut error)?;
                    let mut nav = 0;
                    args.NavigationId(&mut nav)?;
                    page.commit(nav, error.as_bool());
                    #[cfg(feature = "find")]
                    if let Some(find) = page.find.upgrade() {
                        find.take();
                        if !page.closed.get() && !error.as_bool() {
                            find.replace(Some(find::session(
                                _view.ok_or(E_POINTER)?,
                                page.contexts.clone(),
                            )));
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let page = self.clone();
            core.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut nav = 0;
                    args.NavigationId(&mut nav)?;
                    let mut success = Default::default();
                    let success = args.IsSuccess(&mut success).is_ok() && success.as_bool();
                    let status = args
                        .cast::<ICoreWebView2NavigationCompletedEventArgs2>()
                        .ok()
                        .and_then(|args| {
                            let mut code = 0;
                            args.HttpStatusCode(&mut code).ok()?;
                            u16::try_from(code).ok()
                        });
                    page.complete(nav, success, status);
                    Ok(())
                })),
                &mut token,
            )?;
            let page = self.clone();
            let pending = Rc::downgrade(decisions);
            let terminal = registrar.clone();
            core.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    let result = args
                        .ok_or_else(|| windows::core::Error::from(E_POINTER))
                        .and_then(|args| args.ProcessFailedKind(&mut kind));
                    #[cfg(feature = "password-autofill")]
                    if let Some(session) = page.password.upgrade() {
                        if result.is_err()
                            || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                            || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                        {
                            session.reset();
                        } else {
                            // A GPU or subframe failure revokes a pending choice
                            // without replacing the main document.
                            session.retire();
                        }
                    }
                    result?;
                    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                        page.close(id, &terminal, pending.upgrade().as_deref());
                    } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                        || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED
                    {
                        if let Some(state) = pending.upgrade() {
                            state.reset_pending();
                        }
                        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                            page.document.take();
                            #[cfg(feature = "find")]
                            page.retire_document();
                            if page.loading.take().is_some() {
                                page.push(HostEvent::LoadStatusChanged {
                                    status: LoadStatusKind::Complete,
                                });
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let page = self.clone();
            let decisions = Rc::downgrade(decisions);
            core.add_WindowCloseRequested(
                &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                    page.close(id, &registrar, decisions.upgrade().as_deref());
                    Ok(())
                })),
                &mut token,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_live_navigation_can_finish_the_redirected_document() {
        let page = Observations::default();
        let url = "https://example.test/land";
        page.start(1, false, Some(url.into()));
        page.commit(1, false);
        page.start(2, false, Some("https://example.test/slow".into()));
        page.start(2, true, Some(url.into()));
        page.commit(2, false);
        page.start(1, true, Some("https://example.test/stale".into()));
        page.complete(1, true, Some(201));
        page.complete(2, true, Some(200));
        page.complete(2, true, Some(200));
        let started = HostEvent::LoadStatusChanged {
            status: LoadStatusKind::Started,
        };
        assert_eq!(
            page.events.take(),
            [
                started.clone(),
                started,
                HostEvent::DocumentLoaded {
                    url: url.into(),
                    http_status: Some(200)
                },
                HostEvent::LoadStatusChanged {
                    status: LoadStatusKind::Complete
                },
            ]
        );
    }

    #[test]
    fn ambiguous_404s_and_error_pages_only_end_progress() {
        for (error_page, success) in [(false, false), (true, true)] {
            let page = Observations::default();
            page.start(1, false, Some("https://example.test/".into()));
            page.commit(1, error_page);
            page.complete(1, success, Some(404));
            assert_eq!(
                page.events.take(),
                [
                    HostEvent::LoadStatusChanged {
                        status: LoadStatusKind::Started
                    },
                    HostEvent::LoadStatusChanged {
                        status: LoadStatusKind::Complete
                    },
                ]
            );
        }
    }
}
