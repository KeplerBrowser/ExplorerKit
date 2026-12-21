use super::{Observations, WebViewHandle};
use std::{
    collections::HashSet,
    panic::{catch_unwind, AssertUnwindSafe},
    rc::Rc,
};
use webview2_com::{AcceleratorKeyPressedEventHandler, Microsoft::Web::WebView2::Win32::*};
use windows::Win32::{
    Foundation::E_POINTER,
    UI::Input::KeyboardAndMouse::{
        GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    },
};

/// A WebView2 accelerator and the modifier state on the window's UI thread.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowsAcceleratorKey {
    /// Win32 virtual-key code, independent of the character it would produce.
    pub virtual_key: u32,
    /// Either Ctrl key is down.
    pub control: bool,
    /// Either Shift key is down.
    pub shift: bool,
    /// Either Alt key is down. AltGr can set both this and `control`.
    pub alt: bool,
    /// Either Windows key is down.
    pub windows: bool,
}

impl WindowsAcceleratorKey {
    fn current(virtual_key: u32) -> Self {
        let down = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) < 0 };
        Self {
            virtual_key,
            control: down(VK_CONTROL),
            shift: down(VK_SHIFT),
            alt: down(VK_MENU),
            windows: down(VK_LWIN) || down(VK_RWIN),
        }
    }
}

pub(super) type Handler = dyn Fn(WebViewHandle, WindowsAcceleratorKey) -> bool;

pub(super) fn install(
    controller: &ICoreWebView2Controller,
    view: WebViewHandle,
    page: Rc<Observations>,
    handler: Rc<Handler>,
) -> windows::core::Result<()> {
    let mut claimed = HashSet::new();
    let mut token = 0;
    // Controller::drop closes the controller and releases its event handlers.
    unsafe {
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                if page.closed.get() {
                    return Ok(());
                }
                let args = args.ok_or(E_POINTER)?;
                let mut key = 0;
                let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                args.VirtualKey(&mut key)?;
                args.PhysicalKeyStatus(&mut status)?;
                if consume(&mut claimed, key, status, || {
                    handler(view, WindowsAcceleratorKey::current(key))
                }) {
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

fn consume(
    claimed: &mut HashSet<u32>,
    key: u32,
    status: COREWEBVIEW2_PHYSICAL_KEY_STATUS,
    decide: impl FnOnce() -> bool,
) -> bool {
    if status.IsKeyReleased.as_bool() {
        return claimed.remove(&key);
    }
    if status.WasKeyDown.as_bool() {
        return claimed.contains(&key);
    }
    // A focus change can send the previous release to another window.
    claimed.remove(&key);
    if catch_unwind(AssertUnwindSafe(decide)).unwrap_or(false) {
        claimed.insert(key);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down() -> COREWEBVIEW2_PHYSICAL_KEY_STATUS {
        COREWEBVIEW2_PHYSICAL_KEY_STATUS {
            RepeatCount: 1,
            ..Default::default()
        }
    }

    fn repeat() -> COREWEBVIEW2_PHYSICAL_KEY_STATUS {
        COREWEBVIEW2_PHYSICAL_KEY_STATUS {
            WasKeyDown: true.into(),
            ..down()
        }
    }

    fn up() -> COREWEBVIEW2_PHYSICAL_KEY_STATUS {
        COREWEBVIEW2_PHYSICAL_KEY_STATUS {
            IsKeyReleased: true.into(),
            ..repeat()
        }
    }

    #[test]
    fn only_initial_presses_ask_the_host() {
        let mut claimed = HashSet::new();
        let mut calls = 0;
        let mut decide = || {
            calls += 1;
            true
        };
        assert!(consume(&mut claimed, 65, down(), &mut decide));
        assert!(!consume(&mut claimed, 66, down(), || false));
        assert!(!consume(&mut claimed, 66, repeat(), &mut decide));
        assert!(consume(&mut claimed, 65, repeat(), &mut decide));
        assert!(!consume(&mut claimed, 66, up(), &mut decide));
        assert!(consume(&mut claimed, 65, up(), &mut decide));
        assert_eq!(calls, 1);
    }

    #[test]
    fn missing_release_does_not_claim_a_new_press() {
        let mut claimed = HashSet::new();
        assert!(consume(&mut claimed, 65, down(), || true));
        assert!(!consume(&mut claimed, 65, down(), || false));
        assert!(!consume(&mut claimed, 65, repeat(), || true));
        assert!(!consume(&mut claimed, 65, up(), || true));
    }
}
