//! The interactive verifier runs only on a worker, never on the window
//! thread. Automated fixtures select the simulated verifier explicitly.

mod sign_in;

use super::Error;
use ::windows::{
    core::{factory, HSTRING},
    Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier},
    Win32::{
        Foundation::{E_NOINTERFACE, HWND, REGDB_E_CLASSNOTREG},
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prompt {
    Hello,
    SignIn,
}

#[cfg(test)]
pub(crate) type SimulatedVerification =
    std::sync::Arc<dyn Fn(Prompt) -> UserConsentVerificationResult + Send + Sync>;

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

    pub(super) fn require(&self, current: &dyn Fn() -> Result<(), Error>) -> Result<(), Error> {
        use UserConsentVerificationResult as ResultCode;
        let check = || {
            current()?;
            self.check_window()
        };
        check()?;
        let _apartment = Apartment::open()?;
        let result = match self {
            Self::Interactive(window) => hello(*window)?,
            #[cfg(test)]
            Self::Simulated(prompt) => Some(prompt(Prompt::Hello)),
        };
        match result {
            Some(ResultCode::Verified) => (),
            // None denotes an unsupported interop interface before any prompt.
            None
            | Some(
                ResultCode::DeviceNotPresent
                | ResultCode::NotConfiguredForUser
                | ResultCode::DisabledByPolicy,
            ) => {
                check()?;
                match self {
                    Self::Interactive(window) => sign_in::verify(*window, &check)?,
                    #[cfg(test)]
                    Self::Simulated(prompt) => {
                        if prompt(Prompt::SignIn) != ResultCode::Verified {
                            return Err(Error::Unavailable);
                        }
                    }
                }
            }
            // Cancellation, exhausted retries, busy and unknown results are final.
            _ => return Err(Error::Unavailable),
        }
        check()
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

struct Apartment;

impl Apartment {
    fn open() -> Result<Self, Error> {
        // SAFETY: A worker that cannot use the MTA must fail closed.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| Error::Unavailable)?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Balance the successful initialization on this worker.
        unsafe { RoUninitialize() }
    }
}

fn hello(window: HWND) -> Result<Option<UserConsentVerificationResult>, Error> {
    let interop = match factory::<UserConsentVerifier, IUserConsentVerifierInterop>() {
        Ok(interop) => interop,
        Err(error) if matches!(error.code(), E_NOINTERFACE | REGDB_E_CLASSNOTREG) => {
            return Ok(None)
        }
        Err(_) => return Err(Error::Unavailable),
    };
    let message = HSTRING::from("Verify your identity to access saved passwords");
    // SAFETY: This is the desktop verification interop for the current
    // application's foreground window. The owner thread remains responsive.
    let pending: IAsyncOperation<UserConsentVerificationResult> =
        unsafe { interop.RequestVerificationForWindowAsync(window, &message) }
            .map_err(|_| Error::Unavailable)?;
    pending.join().map(Some).map_err(|_| Error::Unavailable)
}
