//! The interactive verifier runs only on a worker, never on the window
//! thread. Automated fixtures select the simulated verifier explicitly.

use super::Error;
use ::windows::{
    core::{factory, HSTRING},
    Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier},
    Win32::{
        Foundation::HWND,
        System::{
            Threading::{GetCurrentProcessId, GetCurrentThreadId},
            WinRT::{
                IUserConsentVerifierInterop, RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
            },
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    },
};
use windows_future::IAsyncOperation;

#[cfg(test)]
pub(crate) type SimulatedVerification = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

pub(crate) enum Verification {
    Interactive(HWND),
    #[cfg(test)]
    Simulated(SimulatedVerification),
}

impl Verification {
    pub(super) fn check_window(&self) -> Result<(), Error> {
        match self {
            Self::Interactive(window) => active_on_another_thread(*window)
                .then_some(())
                .ok_or(Error::Unavailable),
            #[cfg(test)]
            Self::Simulated(_) => Ok(()),
        }
    }

    pub(super) fn require(&self) -> Result<(), Error> {
        match self {
            Self::Interactive(window) => verify(*window),
            #[cfg(test)]
            Self::Simulated(allow) => allow().then_some(()).ok_or(Error::Unavailable),
        }
    }
}

fn active_on_another_thread(window: HWND) -> bool {
    if window.0.is_null() {
        return false;
    }
    let mut process = 0;
    // SAFETY: The OS checks the window handle. The output pointer is valid.
    unsafe {
        let thread = GetWindowThreadProcessId(window, Some(&mut process));
        thread != 0
            && thread != GetCurrentThreadId()
            && process == GetCurrentProcessId()
            && GetForegroundWindow() == window
    }
}

fn verify(window: HWND) -> Result<(), Error> {
    if !active_on_another_thread(window) {
        return Err(Error::Unavailable);
    }
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: Balance the successful initialization on this worker.
            unsafe { RoUninitialize() }
        }
    }
    // SAFETY: A worker that cannot use the MTA must fail closed.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| Error::Unavailable)?;
    let _apartment = Apartment;
    let interop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()
        .map_err(|_| Error::Unavailable)?;
    let message = HSTRING::from("Verify your identity to access saved passwords");
    // SAFETY: This is the desktop verification interop for the current
    // application's foreground window. The owner thread remains responsive.
    let pending: IAsyncOperation<UserConsentVerificationResult> =
        unsafe { interop.RequestVerificationForWindowAsync(window, &message) }
            .map_err(|_| Error::Unavailable)?;
    let verified = pending.join().map_err(|_| Error::Unavailable)?;
    if verified != UserConsentVerificationResult::Verified || !active_on_another_thread(window) {
        return Err(Error::Unavailable);
    }
    Ok(())
}
