//! Persistent WebView2 profiles and store-scoped native clearing.
#[cfg(any(feature = "password-autosave", feature = "password-autofill"))]
use super::{error, HostError, WindowsPasswordManager};
use super::{native::Controller, Mount, WindowsWebView2Host};
use crate::site_data::{
    SiteDataError as Error, SiteDataErrorKind as Kind, SiteDataMutation, SiteDataOperation,
    SiteDataStage, WebsiteStoreId,
};
use explorerkit_embedder::site_data::backend::{operation_pair, SiteDataCompletion};
use std::{
    cell::Cell,
    fs::{File, TryLockError},
    io::{Read, Seek, Write},
    os::windows::fs::OpenOptionsExt,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};
use webview2_com::{
    take_pwstr, ClearBrowsingDataCompletedHandler, Microsoft::Web::WebView2::Win32::*,
};
use windows::{
    core::{w, Interface, BOOL, HSTRING, PWSTR},
    Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_EX_NOACTIVATE, WS_POPUP},
};

pub(super) struct Profile {
    name: String,
    root: Option<PathBuf>,
}

impl Profile {
    // Use this same name for the controller options, file lock and clear helper.
    pub fn for_host(_host: &WindowsWebView2Host, id: Option<WebsiteStoreId>) -> Option<Self> {
        let suffix = id.map(|id| format!("{:032x}", u128::from_be_bytes(id.into_bytes())));
        #[cfg(feature = "password-autofill")]
        if let Some(id) = id.filter(|id| _host.password_profiles.contains_key(id)) {
            return Some(Self {
                name: format!("ekvault{:032x}", u128::from_be_bytes(id.into_bytes())),
                root: Some(_host.folder.clone()),
            });
        }
        #[cfg(any(feature = "password-autosave", feature = "password-autofill"))]
        if let Some(manager) = _host.password_manager {
            let prefix = match manager {
                #[cfg(feature = "password-autosave")]
                WindowsPasswordManager::WebView2 => "ekwebview2",
                #[cfg(feature = "password-autofill")]
                WindowsPasswordManager::Host => "ekhost",
            };
            return Some(Self {
                name: format!("{prefix}{}", suffix.as_deref().unwrap_or("default")),
                root: Some(_host.folder.clone()),
            });
        }
        Some(Self {
            name: format!("ek{}", suffix?),
            root: None,
        })
    }
}

#[cfg(any(feature = "password-autosave", feature = "password-autofill"))]
impl WindowsPasswordManager {
    pub(super) fn configure(
        self,
        profile: &ICoreWebView2Profile,
        core: &ICoreWebView2,
    ) -> Result<(), HostError> {
        let profile = profile.cast::<ICoreWebView2Profile6>().map_err(error)?;
        // Disabling autosave cannot remove native suggestions saved earlier.
        // Refuse a conflicting profile instead of changing another owner's policy.
        #[cfg(feature = "password-autosave")]
        if self == Self::WebView2 {
            unsafe { profile.SetIsPasswordAutosaveEnabled(true) }.map_err(error)?;
        }
        self.verify(&profile, core)
    }

    pub(super) fn verify(
        self,
        profile: &ICoreWebView2Profile6,
        core: &ICoreWebView2,
    ) -> Result<(), HostError> {
        let expected = match self {
            #[cfg(feature = "password-autosave")]
            Self::WebView2 => true,
            #[cfg(feature = "password-autofill")]
            Self::Host => false,
        };
        let mut saved = BOOL::default();
        let mut setting = BOOL::default();
        unsafe {
            profile
                .IsPasswordAutosaveEnabled(&mut saved)
                .map_err(error)?;
            core.Settings()
                .map_err(error)?
                .cast::<ICoreWebView2Settings4>()
                .map_err(error)?
                .IsPasswordAutosaveEnabled(&mut setting)
                .map_err(error)?;
        }
        if saved.as_bool() != expected || setting.as_bool() != expected {
            return Err(error("WebView2 password manager policy mismatch"));
        }
        Ok(())
    }
}

pub(super) struct Store {
    profile: Profile,
    pub options: ICoreWebView2ControllerOptions,
    guard: File,
}

impl Store {
    pub fn open(env: &ICoreWebView2Environment, profile: Profile) -> Result<Self, Error> {
        Self::reserve(env, profile, false)
    }

    // A controller closed mid-clear can lose its callback. The browser that
    // accepted the write may still be working, even after the app exits.
    fn check_previous_clear(
        env: &ICoreWebView2Environment10,
        mut guard: &File,
    ) -> Result<(), Error> {
        let mut pid = [0; 4];
        let length = guard
            .metadata()
            .map_err(|_| Error::admission(Kind::NativeRead))?
            .len();
        if length == 0 {
            return Ok(());
        }
        // Only a complete PID can precede a native submission. A partial write
        // failed before dispatch and must not prevent a retry.
        if length < 4 {
            return guard
                .set_len(0)
                .map_err(|_| Error::admission(Kind::NativeWrite));
        }
        if let Err(e) = guard.read_exact(&mut pid) {
            // Another reader may have already retired this stale marker.
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                return Ok(());
            }
            return Err(Error::admission(Kind::NativeRead));
        }
        let failed = |_| Error::admission(Kind::NativeRead);
        unsafe {
            let processes = env.GetProcessInfos().map_err(failed)?;
            let mut count = 0;
            processes.Count(&mut count).map_err(failed)?;
            for index in 0..count {
                let process = processes.GetValueAtIndex(index).map_err(failed)?;
                let mut kind = COREWEBVIEW2_PROCESS_KIND::default();
                process.Kind(&mut kind).map_err(failed)?;
                if kind == COREWEBVIEW2_PROCESS_KIND_BROWSER {
                    let mut id = 0;
                    process.ProcessId(&mut id).map_err(failed)?;
                    if id == i32::from_le_bytes(pid) {
                        return Err(Error::admission(Kind::Busy));
                    }
                }
            }
        }
        guard
            .set_len(0)
            .map_err(|_| Error::admission(Kind::NativeWrite))
    }

    fn reserve(
        env: &ICoreWebView2Environment,
        profile: Profile,
        exclusive: bool,
    ) -> Result<Self, Error> {
        let name = &profile.name;
        let env = env
            .cast::<ICoreWebView2Environment10>()
            .map_err(|_| Error::admission(Kind::Unavailable))?;
        let options = unsafe {
            let options = env
                .CreateCoreWebView2ControllerOptions()
                .map_err(|_| Error::admission(Kind::Unavailable))?;
            options
                .SetProfileName(&HSTRING::from(name))
                .map_err(|_| Error::admission(Kind::InvalidInput))?;
            options
                .SetIsInPrivateModeEnabled(false)
                .map_err(|_| Error::admission(Kind::Unavailable))?;
            options
        };
        // Use the effective folder, including any system override, across runtimes/processes.
        let mut path = PWSTR::null();
        unsafe { env.UserDataFolder(&mut path) }.map_err(|_| Error::admission(Kind::NativeRead))?;
        let folder = PathBuf::from(take_pwstr(path));
        if !folder.is_absolute() {
            return Err(Error::admission(Kind::NotReady));
        }
        if let Some(root) = &profile.root {
            let failed = |_| Error::admission(Kind::VerificationFailed);
            if folder.canonicalize().map_err(failed)? != root.canonicalize().map_err(failed)? {
                return Err(Error::admission(Kind::VerificationFailed));
            }
        }
        // A missing guard says nothing about native data. Always open or create
        // it, and deny replacement while a view or clear holds the lock.
        const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
        let guard = File::options()
            .share_mode(FILE_SHARE_READ_WRITE)
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(folder.join(format!("{name}.lock")))
            .map_err(|_| Error::admission(Kind::NotReady))?;
        if exclusive {
            guard.try_lock()
        } else {
            guard.try_lock_shared()
        }
        .map_err(|e| {
            Error::admission(match e {
                TryLockError::WouldBlock => Kind::Busy,
                TryLockError::Error(_) => Kind::NotReady,
            })
        })?;
        Self::check_previous_clear(&env, &guard)?;
        Ok(Self {
            profile,
            options,
            guard,
        })
    }

    pub fn verify(&self, core: &ICoreWebView2) -> Result<ICoreWebView2Profile, Error> {
        let core = core
            .cast::<ICoreWebView2_13>()
            .map_err(|_| Error::admission(Kind::Unavailable))?;
        let failed = |_| Error::admission(Kind::NativeRead);
        unsafe {
            let profile = core.Profile().map_err(failed)?;
            let mut private = BOOL::default();
            profile
                .IsInPrivateModeEnabled(&mut private)
                .map_err(failed)?;
            let mut name = PWSTR::null();
            profile.ProfileName(&mut name).map_err(failed)?;
            if !take_pwstr(name).eq_ignore_ascii_case(&self.profile.name) || private.as_bool() {
                return Err(Error::admission(Kind::VerificationFailed));
            }
            if let Some(root) = &self.profile.root {
                let mut path = PWSTR::null();
                profile.ProfilePath(&mut path).map_err(failed)?;
                let path = PathBuf::from(take_pwstr(path));
                let invalid = |_| Error::admission(Kind::VerificationFailed);
                if !path
                    .canonicalize()
                    .map_err(invalid)?
                    .starts_with(root.canonicalize().map_err(invalid)?)
                {
                    return Err(Error::admission(Kind::VerificationFailed));
                }
            }
            Ok(profile)
        }
    }
}

pub(super) struct Clear {
    // The SDK, not the waiter, owns the WebView until the callback has returned.
    helper: Option<(Controller, Mount, Store)>,
    status: Rc<Cell<Option<bool>>>,
    completion: Option<SiteDataCompletion<()>>,
}

impl Clear {
    pub fn start(
        env: &ICoreWebView2Environment,
        profile: Profile,
        composition: bool,
    ) -> Result<(Self, SiteDataOperation<()>), Error> {
        let mut store = Store::reserve(env, profile, true)?;
        let mount = Mount(
            unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    None,
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .map_err(|_| Error::admission(Kind::NotReady))?,
        );
        // A live composition controller can prevent a windowed helper from
        // opening in the same environment. The helper needs no visual.
        let controller = if composition && store.profile.root.is_some() {
            super::composition::open_controller(mount.0, env, Some(&store)).map(|pair| pair.0)
        } else {
            Controller::open(env, mount.0, Some(&store))
        }
        .map_err(|e| Error::admission(e.site_data_error_kind().unwrap_or(Kind::NotReady)))?;
        let core = unsafe { controller.0.CoreWebView2() }
            .map_err(|_| Error::admission(Kind::NativeRead))?;
        let profile = store
            .verify(&core)?
            .cast::<ICoreWebView2Profile2>()
            .map_err(|_| Error::admission(Kind::Unavailable))?;
        let status = Rc::new(Cell::new(None));
        let slot = status.clone();
        let handler = ClearBrowsingDataCompletedHandler::create(Box::new(move |result| {
            slot.set(Some(result.is_ok()));
            Ok(())
        }));
        let mut pid = 0;
        unsafe { core.BrowserProcessId(&mut pid) }
            .map_err(|_| Error::admission(Kind::NativeRead))?;
        // Keep the gate after an interrupted operation only while this browser lives.
        if store
            .guard
            .rewind()
            .and_then(|_| store.guard.write_all(&pid.to_le_bytes()))
            .is_err()
        {
            let _ = store.guard.set_len(0);
            return Err(Error::admission(Kind::NativeWrite));
        }
        if unsafe {
            profile.ClearBrowsingData(
                COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE
                    | COREWEBVIEW2_BROWSING_DATA_KINDS_SERVICE_WORKERS,
                &handler,
            )
        }
        .is_err()
        {
            let _ = store.guard.set_len(0);
            return Err(Error::admission(Kind::NativeWrite));
        }
        let (operation, completion) = operation_pair(Arc::new(|| {}));
        Ok((
            Self {
                helper: Some((controller, mount, store)),
                status,
                completion: Some(completion),
            },
            operation,
        ))
    }

    pub fn finished(&self) -> bool {
        // WebView2 may release the handler without invoking it on a lost view.
        self.status.get().is_some() || Rc::strong_count(&self.status) == 1
    }
}

impl Drop for Clear {
    fn drop(&mut self) {
        let (controller, mount, store) = self.helper.take().unwrap();
        let completion = self.completion.take().unwrap();
        let result = match self.status.get() {
            Some(_) if store.guard.set_len(0).is_err() => Err(Kind::NativeWrite),
            Some(true) => {
                if completion.cancellation_requested() {
                    Err(Kind::Cancelled)
                } else {
                    Ok(())
                }
            }
            Some(_) => Err(Kind::NativeWrite),
            None => Err(Kind::OwnerClosed),
        };
        drop((controller, mount, store));
        completion.complete(result.map_err(|kind| Error {
            kind,
            stage: SiteDataStage::Cleanup,
            mutation: SiteDataMutation::MayHaveChanged,
        }));
    }
}
