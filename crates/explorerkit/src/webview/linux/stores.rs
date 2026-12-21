use std::{
    cell::RefCell,
    collections::{hash_map::Entry, HashMap},
    fs::{DirBuilder, File, TryLockError},
    io::ErrorKind,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use explorerkit_embedder::site_data::backend::{operation_pair, SiteDataCompletion};
use gtk::glib::{self, thread_guard::ThreadGuard, TimeSpan};
use webkit2gtk::{
    ffi, gio::Cancellable, CookieManagerExt, CookiePersistentStorage, DownloadExt, WebContext,
    WebContextExt, WebViewExt, WebsiteDataManager, WebsiteDataManagerExt,
    WebsiteDataManagerExtManual, WebsiteDataTypes,
};

use super::{host_error, NativeView};
use crate::{
    host::HostError,
    site_data::{
        SiteDataError, SiteDataErrorKind as Kind, SiteDataMutation, SiteDataOperation,
        SiteDataStage, WebsiteStoreId,
    },
};

pub(super) type DownloadHandler = dyn Fn(&webkit2gtk::Download);

#[derive(Default)]
pub(super) struct Stores {
    pub(super) download_handler: Option<Rc<DownloadHandler>>,
    default: Option<WebContext>,
    named: HashMap<WebsiteStoreId, Rc<NamedStore>>,
}

struct NamedStore {
    context: WebContext,
    pending: RefCell<Option<SiteDataCompletion<()>>>,
    // Other hosts must not reopen these files while this context or its clear is live.
    _directory_lock: File,
}

impl Stores {
    pub(super) fn context(&mut self, id: Option<WebsiteStoreId>) -> Result<&WebContext, HostError> {
        let Some(id) = id else {
            if self.default.is_none() {
                let directory = program_directory(glib::user_data_dir())?;
                create_directory(&directory).map_err(host_error)?;
                self.default = Some(configure(
                    WebContext::new(),
                    &directory,
                    self.download_handler.clone(),
                )?);
            }
            return Ok(self.default.as_ref().expect("initialized default context"));
        };
        let store = self.named(id).map_err(HostError::site_data)?;
        Ok(&store.context)
    }

    fn named(&mut self, id: WebsiteStoreId) -> Result<&Rc<NamedStore>, Kind> {
        let store = match self.named.entry(id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Rc::new(NamedStore::open(
                id,
                self.download_handler.clone(),
            )?)),
        };
        if store.pending.borrow().is_some() {
            return Err(Kind::Busy);
        }
        Ok(store)
    }

    pub(super) fn clear<'a>(
        &mut self,
        id: WebsiteStoreId,
        mut views: impl Iterator<Item = &'a NativeView>,
    ) -> Result<SiteDataOperation<()>, SiteDataError> {
        let store = self.named(id).map_err(SiteDataError::admission)?;
        if views.any(|view| view.page.context().as_ref() == Some(&store.context)) {
            return Err(SiteDataError::admission(Kind::Busy));
        }
        let manager = store
            .context
            .website_data_manager()
            .ok_or_else(|| SiteDataError::admission(Kind::Unavailable))?;
        check_writable(&manager).map_err(SiteDataError::admission)?;
        let (operation, completion) = operation_pair(Arc::new(|| {}));
        store.pending.replace(Some(completion));
        let types = WebsiteDataTypes::COOKIES
            | WebsiteDataTypes::LOCAL_STORAGE
            | WebsiteDataTypes::SESSION_STORAGE
            | WebsiteDataTypes::INDEXEDDB_DATABASES
            | WebsiteDataTypes::DOM_CACHE
            | WebsiteDataTypes::SERVICE_WORKER_REGISTRATIONS
            | WebsiteDataTypes::MEMORY_CACHE
            | WebsiteDataTypes::DISK_CACHE;
        // GTK dispatches completion on the initiating main context. Keep the store
        // alive through readback even if the Runtime or its waiter goes away.
        let owner = ThreadGuard::new((store.clone(), manager.clone()));
        manager.clear(types, TimeSpan(0), Cancellable::NONE, move |result| {
            let (store, manager) = owner.into_inner();
            if result.is_err() {
                store.finish(Err(Kind::NativeWrite));
                return;
            }
            manager.fetch(types, Cancellable::NONE, move |data| {
                store.finish(match data {
                    Ok(records) if records.is_empty() => Ok(()),
                    Ok(_) => Err(Kind::VerificationFailed),
                    Err(_) => Err(Kind::NativeRead),
                });
            });
        });
        Ok(operation)
    }
}

impl NamedStore {
    fn open(id: WebsiteStoreId, handler: Option<Rc<DownloadHandler>>) -> Result<Self, Kind> {
        let relative =
            Path::new("stores").join(format!("{:032x}", u128::from_be_bytes(id.into_bytes())));
        let data = program_directory(glib::user_data_dir())
            .map_err(|_| Kind::InvalidInput)?
            .join(&relative);
        let cache = program_directory(glib::user_cache_dir())
            .map_err(|_| Kind::InvalidInput)?
            .join(relative);
        let data_path = data.to_str().ok_or(Kind::InvalidInput)?;
        let cache_path = cache.to_str().ok_or(Kind::InvalidInput)?;
        create_directory(&data).map_err(|_| Kind::NativeWrite)?;
        let directory = File::open(&data).map_err(|_| Kind::NativeRead)?;
        if !directory.metadata().map_err(|_| Kind::NativeRead)?.is_dir() {
            return Err(Kind::NativeRead);
        }
        directory.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Kind::Busy,
            TryLockError::Error(_) => Kind::NativeWrite,
        })?;
        create_directory(&cache).map_err(|_| Kind::NativeWrite)?;
        let manager = WebsiteDataManager::builder()
            .base_data_directory(data_path)
            .base_cache_directory(cache_path)
            .build();
        let context = WebContext::with_website_data_manager(&manager);
        if context.website_data_manager().as_ref() != Some(&manager)
            || manager.is_ephemeral()
            || manager.base_data_directory().as_deref() != Some(data_path)
            || manager.base_cache_directory().as_deref() != Some(cache_path)
        {
            return Err(Kind::Unavailable);
        }
        check_writable(&manager)?;
        Ok(Self {
            context: configure(context, &data, handler).map_err(|_| Kind::Unavailable)?,
            pending: RefCell::default(),
            _directory_lock: directory,
        })
    }

    fn finish(&self, result: Result<(), Kind>) {
        let completion = self.pending.take().expect("one completion per clear");
        let result = if completion.cancellation_requested() {
            Err(Kind::Cancelled)
        } else {
            result
        };
        completion.complete(result.map_err(|kind| SiteDataError {
            kind,
            stage: SiteDataStage::Cleanup,
            mutation: SiteDataMutation::MayHaveChanged,
        }));
    }
}

// WebKit can remove cookies from the live jar even when its SQLite write fails.
// Check again on clear because permissions can change after opening a store.
fn check_writable(manager: &WebsiteDataManager) -> Result<(), Kind> {
    let data = manager.base_data_directory().ok_or(Kind::Unavailable)?;
    let cache = manager.base_cache_directory().ok_or(Kind::Unavailable)?;
    const W_OK: i32 = 2;
    if glib::access(data.as_str(), W_OK) != 0 || glib::access(cache.as_str(), W_OK) != 0 {
        return Err(Kind::NativeWrite);
    }
    let cookies = Path::new(data.as_str()).join("cookies.sqlite");
    match File::options().read(true).write(true).open(cookies) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err(Kind::NativeWrite),
    }
}

fn program_directory(base: PathBuf) -> Result<PathBuf, HostError> {
    let program = glib::prgname().ok_or_else(|| host_error("missing GTK program name"))?;
    let program = Path::new(program.as_str())
        .file_name()
        .ok_or_else(|| host_error("invalid GTK program name"))?;
    Ok(base.join(program).join("explorerkit"))
}

fn create_directory(directory: &Path) -> std::io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
}

fn configure(
    context: WebContext,
    directory: &Path,
    handler: Option<Rc<DownloadHandler>>,
) -> Result<WebContext, HostError> {
    // WebKit draws its own scrollbars instead of the GTK theme's.
    context.set_use_system_appearance_for_scrollbars(false);
    let cookie_manager = context
        .cookie_manager()
        .ok_or_else(|| host_error("missing WebKitGTK cookie manager"))?;
    let cookie_path = directory.join("cookies.sqlite");
    let cookie_path = cookie_path
        .to_str()
        .ok_or_else(|| host_error("WebKitGTK cookie path must be UTF-8"))?;
    cookie_manager.set_persistent_storage(cookie_path, CookiePersistentStorage::Sqlite);
    // SAFETY: These getters read the loaded WebKitGTK version on its GTK thread.
    let version = unsafe {
        (
            ffi::webkit_get_major_version(),
            ffi::webkit_get_minor_version(),
        )
    };
    context.connect_download_started(move |_, download| match &handler {
        Some(handler) if version >= (2, 40) => {
            handler(download);
            // The first true stops emission. Run after the app but before WebKit's default save.
            download.connect_decide_destination(|download, _| {
                download.cancel();
                true
            });
        }
        _ => download.cancel(),
    });
    Ok(context)
}
