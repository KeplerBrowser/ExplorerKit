//! WebView2 COM objects live and dispatch on the app's Win32 UI thread.
use super::{error, stores::Store, HostError};
use std::{cell::Cell, path::Path, rc::Rc};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DownloadStartingEventHandler, Microsoft::Web::WebView2::Win32::*,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
};
use windows::{
    core::{Interface, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{E_POINTER, HWND, RECT},
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
    },
};

pub(super) struct Apartment;
impl Apartment {
    pub fn enter() -> Result<Self, HostError> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(error)?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub(super) fn environment(folder: &Path) -> Result<ICoreWebView2Environment, HostError> {
    std::fs::create_dir_all(folder).map_err(error)?;
    let folder = HSTRING::from(folder.as_os_str());
    let result = Rc::new(Cell::new(None));
    let slot = result.clone();
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, env| {
            slot.set(Some(
                status.and_then(|_| env.ok_or_else(|| E_POINTER.into())),
            ));
            Ok(())
        }));
    unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, None, &handler) }
        .map_err(error)?;
    wait_for_completion(&result)
}

// The app owns the outer message loop. Preserve its exit code on interrupted attach.
fn wait_for_completion<T>(result: &Cell<Option<windows::core::Result<T>>>) -> Result<T, HostError> {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, PostQuitMessage, TranslateMessage, MSG,
    };
    loop {
        if let Some(result) = result.take() {
            return result.map_err(error);
        }
        let mut msg = MSG::default();
        unsafe {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(error(windows::core::Error::from_thread())),
                0 => {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return Err(error("WebView2 creation interrupted by WM_QUIT"));
                }
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

/// Closing the controller releases the native event handlers, including on partial setup.
pub(super) struct Controller(pub ICoreWebView2Controller);
impl Controller {
    pub fn open(
        env: &ICoreWebView2Environment,
        parent: HWND,
        store: Option<&Store>,
    ) -> Result<Self, HostError> {
        let result = Rc::new(Cell::new(None));
        let slot = result.clone();
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |status, controller| {
                // A completion after WM_QUIT owns the last slot and closes the late controller.
                slot.set(Some(status.and_then(|_| {
                    controller.map(Self).ok_or_else(|| E_POINTER.into())
                })));
                Ok(())
            },
        ));
        unsafe {
            if let Some(store) = store {
                env.cast::<ICoreWebView2Environment10>()
                    .map_err(error)?
                    .CreateCoreWebView2ControllerWithOptions(parent, &store.options, &handler)
            } else {
                env.CreateCoreWebView2Controller(parent, &handler)
            }
        }
        .map_err(error)?;
        wait_for_completion(&result)
    }

    pub fn resize(&self, width: i32, height: i32) -> Result<(), HostError> {
        unsafe {
            self.0.SetBounds(RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            })
        }
        .map_err(error)
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Close() };
    }
}

pub(super) fn configure_user_agent(
    core: &ICoreWebView2,
    user_agent: &crate::webview::UserAgent,
) -> Result<(), HostError> {
    if user_agent == &Default::default() {
        return Ok(());
    }
    // SAFETY: The controller is live on its UI thread, before the first navigation.
    unsafe {
        let settings: ICoreWebView2Settings2 =
            core.Settings().map_err(error)?.cast().map_err(error)?;
        let mut native = PWSTR::null();
        settings.UserAgent(&mut native).map_err(error)?;
        let value = user_agent.resolve(&webview2_com::take_pwstr(native))?;
        settings.SetUserAgent(&HSTRING::from(value)).map_err(error)
    }
}

pub(super) fn install_policies(core: &ICoreWebView2) -> windows::core::Result<()> {
    let mut token = 0;
    unsafe {
        core.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                args.ok_or(E_POINTER)?.SetHandled(true)
            })),
            &mut token,
        )?;
        core.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                let args = args.ok_or(E_POINTER)?;
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                if let Ok(options) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                    options.SetSavesInProfile(false)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        core.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, args| {
                let args = args.ok_or(E_POINTER)?;
                args.SetCancel(true)?;
                args.SetHandled(true)
            })),
            &mut token,
        )?;
    }
    Ok(())
}
