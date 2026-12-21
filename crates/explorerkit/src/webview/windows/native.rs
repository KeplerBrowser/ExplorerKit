//! WebView2 COM objects live and dispatch on the app's Win32 UI thread.
use super::{error, stores::Store, HostError};
use std::{
    borrow::Cow,
    cell::Cell,
    path::{Component, Path, Prefix},
    rc::Rc,
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DownloadStartingEventHandler, Microsoft::Web::WebView2::Win32::*,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
};
use windows::{
    core::{Interface, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{E_POINTER, HWND, MAX_PATH, RECT},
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

fn ordinary_component(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.contains(['<', '>', ':', '"', '/', '|', '?', '*'])
        || name.bytes().any(|b| b < 32)
    {
        return false;
    }
    // Win32 recognizes device names even with an extension or spaces before the dot.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !matches!(
        stem.strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT")),
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

// WebView2 opens verbatim folders but can lose persistent cookies in them.
// Check the raw components before Win32 can normalize them to a different path.
fn webview_folder(folder: &Path) -> Option<Cow<'_, Path>> {
    let Component::Prefix(prefix) = folder.components().next()? else {
        return None;
    };
    let (ordinary, names) = match prefix.kind() {
        Prefix::Disk(_) => return Some(Cow::Borrowed(folder)),
        Prefix::UNC(server, _) if server != "?" && server != "." => {
            return Some(Cow::Borrowed(folder))
        }
        Prefix::VerbatimDisk(_) => {
            let drive = folder.to_str()?.strip_prefix(r"\\?\")?;
            (drive.to_owned(), drive.get(2..)?.strip_prefix('\\')?)
        }
        Prefix::VerbatimUNC(server, share) if !server.is_empty() && !share.is_empty() => {
            let network = folder.to_str()?.strip_prefix(r"\\?\UNC\")?;
            (format!(r"\\{network}"), network)
        }
        _ => return None,
    };
    if ordinary.encode_utf16().count() >= MAX_PATH as usize
        || !names.split_terminator('\\').all(ordinary_component)
    {
        return None;
    }
    Some(Cow::Owned(ordinary.into()))
}

pub(super) fn environment(folder: &Path) -> Result<ICoreWebView2Environment, HostError> {
    let ordinary = webview_folder(folder)
        .ok_or_else(|| error("WebView2 requires a representable Win32 user-data directory"))?;
    std::fs::create_dir_all(folder).map_err(error)?;
    if ordinary.as_os_str() != folder.as_os_str()
        && folder.canonicalize().map_err(error)?.as_os_str()
            != ordinary.canonicalize().map_err(error)?.as_os_str()
    {
        return Err(error("WebView2 user-data directories do not match"));
    }
    let folder = HSTRING::from(ordinary.as_os_str());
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
pub(super) fn wait_for_completion<T>(
    result: &Cell<Option<windows::core::Result<T>>>,
) -> Result<T, HostError> {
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

pub(super) fn install_policies(
    core: &ICoreWebView2,
    download_handler: Option<ICoreWebView2DownloadStartingEventHandler>,
) -> windows::core::Result<()> {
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
            &DownloadStartingEventHandler::create(Box::new(move |sender, args| {
                let args = args.ok_or(E_POINTER)?;
                args.SetCancel(true)?;
                args.SetHandled(true)?;
                if let Some(handler) = &download_handler {
                    handler.Invoke(sender.as_ref(), &args)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    #[test]
    fn uses_ordinary_drive_and_unc_spelling() {
        for (input, expected) in [
            (r"C:/User Data/保存", r"C:/User Data/保存"),
            (r"\\server\share\A", r"\\server\share\A"),
            (r"\\?\c:\User Data\保存\", r"c:\User Data\保存\"),
            (r"\\?\UNC\localhost\C$\A", r"\\localhost\C$\A"),
        ] {
            let actual = webview_folder(Path::new(input)).unwrap();
            assert_eq!(actual.as_os_str(), expected);
        }
    }

    #[test]
    fn rejects_ambiguous_or_unrepresentable_folders() {
        for input in [
            r"\\?\C:",
            r"\\?\C:relative",
            r"\\?\C:/data",
            r"\\?\C:\a/b",
            r"\\?\C:\a\\b",
            r"\\?\C:\.\b",
            r"\\?\C:\a\..\b",
            r"\\?\C:\a.\b",
            r"\\?\C:\a ",
            r"\\?\C:\a:stream",
            r"\\?\C:\nul .txt",
            r"\\?\C:\COM¹",
            r"\\?\UNC\host",
            r"\\?\UNC\.\C$\a",
            r"\\?\UNC\host\share\a.",
            r"\\?\GLOBALROOT\Device\Volume",
            r"\\.\C:\a",
            r"//?/C:/a",
            "\\\\?\\C:\\a\0b",
        ] {
            assert!(webview_folder(Path::new(input)).is_none(), "{input}");
        }
        let long = format!(r"\\?\C:\{}", "𐐀".repeat(129));
        assert!(webview_folder(Path::new(&long)).is_none());
        let mut invalid = OsString::from(r"\\?\C:\");
        invalid.push(OsString::from_wide(&[0xd800]));
        assert!(webview_folder(Path::new(&invalid)).is_none());
    }
}
