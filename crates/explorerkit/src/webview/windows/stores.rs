//! Persistent WebView2 profiles and store-scoped native clearing.
use super::{native::Controller, Mount};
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

pub(super) struct Store {
    name: String,
    pub options: ICoreWebView2ControllerOptions,
    guard: File,
}

impl Store {
    pub fn open(env: &ICoreWebView2Environment, id: WebsiteStoreId) -> Result<Self, Error> {
        Self::reserve(env, id, false)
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
        id: WebsiteStoreId,
        exclusive: bool,
    ) -> Result<Self, Error> {
        let name = format!("ek{:032x}", u128::from_be_bytes(id.into_bytes()));
        let env = env
            .cast::<ICoreWebView2Environment10>()
            .map_err(|_| Error::admission(Kind::Unavailable))?;
        let options = unsafe {
            let options = env
                .CreateCoreWebView2ControllerOptions()
                .map_err(|_| Error::admission(Kind::Unavailable))?;
            options
                .SetProfileName(&HSTRING::from(&name))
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
            name,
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
            if !take_pwstr(name).eq_ignore_ascii_case(&self.name) || private.as_bool() {
                return Err(Error::admission(Kind::VerificationFailed));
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
        id: WebsiteStoreId,
    ) -> Result<(Self, SiteDataOperation<()>), Error> {
        let mut store = Store::reserve(env, id, true)?;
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
        let controller = Controller::open(env, mount.0, Some(&store))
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
