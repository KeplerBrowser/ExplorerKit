//! Opt-in password storage for a named system web view profile.
//!
//! Keep the profile handle for picker UI. Install a clone on the native host
//! before creating the Runtime. Storage work runs off the browser thread.
//! Keep the native event loop running while polling these futures.

#[cfg(test)]
use super::windows::verification::SimulatedVerification;
use super::{
    windows::{ReadAuth, WindowsVault},
    Scope, Snapshot, Uuid,
};
use crate::{site_data::WebsiteStoreId, WebViewHandle};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
};
use zeroize::Zeroizing;

pub use super::Error as PasswordError;
use PasswordError as Error;

impl std::fmt::Display for PasswordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "Password storage or authorization unavailable",
            Self::Conflict => "Conflicting password provider or record",
            Self::Stale => "Password request no longer valid",
            Self::Unsupported => "Unsupported password operation",
            Self::Partial => "The form may have received some or all of the account",
        })
    }
}

impl std::error::Error for PasswordError {}

#[cfg(test)]
pub(crate) mod tests;

mod accounts;
mod fill;
pub use accounts::PasswordAccounts;
pub use fill::PasswordPicker;

/// Trusted storage on a worker thread. The provider owns authorization,
/// encryption, keys and durability. Never expose records to the UI or logs.
/// A failure stops the operation without trying another provider.
pub trait PasswordProvider: Send + Sync + 'static {
    /// Stable storage identity. Use a different ID for each independent vault.
    fn id(&self) -> &str;
    /// Authorize and load exactly this named store and canonical HTTPS origin.
    /// Only an absent record set returns `Ok(None)`.
    fn load(
        &self,
        store: WebsiteStoreId,
        origin: &str,
    ) -> Result<Option<PasswordRecords>, PasswordError>;
}

/// A provider-only, unencrypted record set. The built-in vault never gives
/// its records to the host. Treat every copy as secret.
pub struct PasswordRecords(Snapshot);

impl PasswordRecords {
    /// Adapt existing entries from a trusted provider. Keep the same nonzero
    /// revision until storage changes and use a fresh revision for each write.
    pub fn from_accounts(
        revision: [u8; 16],
        entries: impl IntoIterator<Item = (String, Zeroizing<String>)>,
    ) -> Result<Self, PasswordError> {
        let snapshot = Snapshot {
            revision: Uuid::from_bytes(revision),
            accounts: entries
                .into_iter()
                .map(|(label, password)| super::Login { label, password })
                .collect(),
        };
        if snapshot.revision.is_nil() {
            return Err(Error::Conflict);
        }
        snapshot.validate()?;
        Ok(Self(snapshot))
    }
}

struct Storage {
    directory: PathBuf,
    owner: String,
    provider: Option<Arc<dyn PasswordProvider>>,
}

impl Storage {
    fn open(
        root: &Path,
        store: WebsiteStoreId,
        provider: Option<Arc<dyn PasswordProvider>>,
    ) -> Result<Self, Error> {
        let kind = if let Some(custom) = &provider {
            let id = custom.id();
            if id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
            {
                return Err(Error::Conflict);
            }
            format!("custom:{id}")
        } else {
            "builtin".to_owned()
        };
        let base = root.join("explorerkit-passwords");
        fs::create_dir_all(&base).map_err(|_| Error::Unavailable)?;
        let base = base.canonicalize().map_err(|_| Error::Unavailable)?;
        let name = Uuid::from_bytes(store.into_bytes()).to_string();
        let directory = base.join(&name);
        let marker = directory.join("owner");
        let prefix = format!("v1/{name}/{kind}/");
        // Publish the complete directory in one rename. An existing directory
        // without its marker is never interpreted as a new opt-in.
        if !directory.try_exists().map_err(|_| Error::Unavailable)? {
            let staged = tempfile::tempdir_in(&base).map_err(|_| Error::Unavailable)?;
            let mut file = fs::File::create_new(staged.path().join("owner"))
                .map_err(|_| Error::Unavailable)?;
            write!(file, "{prefix}{}", Uuid::new_v4())
                .and_then(|_| file.sync_all())
                .map_err(|_| Error::Unavailable)?;
            drop(file);
            if fs::rename(staged.path(), &directory).is_err() && !directory.is_dir() {
                return Err(Error::Unavailable);
            }
        }
        if directory.canonicalize().map_err(|_| Error::Unavailable)? != directory {
            return Err(Error::Conflict);
        }
        let owner = Self::marker(&marker)?;
        let suffix = owner.strip_prefix(&prefix).ok_or(Error::Conflict)?;
        if Uuid::parse_str(suffix).is_err() {
            return Err(Error::Conflict);
        }
        Ok(Self {
            directory,
            owner,
            provider,
        })
    }

    fn marker(path: &Path) -> Result<String, Error> {
        use std::io::Read;
        let mut owner = String::new();
        fs::File::open(path)
            .and_then(|file| file.take(257).read_to_string(&mut owner))
            .map_err(|_| Error::Conflict)?;
        if owner.len() > 256 {
            return Err(Error::Conflict);
        }
        Ok(owner)
    }

    fn check(&self) -> Result<(), Error> {
        if Self::marker(&self.directory.join("owner"))? != self.owner {
            return Err(Error::Conflict);
        }
        if let Some(provider) = &self.provider {
            if self
                .owner
                .split('/')
                .nth(2)
                .and_then(|s| s.strip_prefix("custom:"))
                != Some(provider.id())
            {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Access {
    storage: Arc<Storage>,
    scope: Scope,
    window: isize,
    #[cfg(test)]
    simulate_verification: Option<SimulatedVerification>,
}

impl Access {
    fn native(&self) -> WindowsVault {
        use super::windows::verification::Verification;
        let verification =
            Verification::Interactive(::windows::Win32::Foundation::HWND(self.window as _));
        #[cfg(test)]
        let verification = self
            .simulate_verification
            .clone()
            .map(Verification::Simulated)
            .unwrap_or(verification);
        WindowsVault::open(
            &self.storage.directory,
            &self.storage.owner,
            &self.scope,
            verification,
        )
    }

    fn load(&self, auth: ReadAuth, cancelled: &dyn Fn() -> bool) -> Result<Snapshot, Error> {
        let current = || {
            if cancelled() {
                return Err(Error::Stale);
            }
            self.storage.check()
        };
        current()?;
        let data = match &self.storage.provider {
            Some(provider) => provider
                .load(self.scope.store, &self.scope.origin.serialize())?
                .map(|r| r.0)
                .unwrap_or_default(),
            None => self.native().authorized_read(auth, &current)?,
        };
        data.validate()?;
        current()?;
        Ok(data)
    }
}

async fn worker<T: Send + 'static>(
    job: impl FnOnce(&dyn Fn() -> bool) -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    let (reply, result) = futures_channel::oneshot::channel();
    std::thread::Builder::new()
        .name("ExplorerKit password storage".into())
        .spawn(move || {
            if !reply.is_canceled() {
                let outcome = job(&|| reply.is_canceled());
                let _ = reply.send(outcome);
            }
        })
        .map_err(|_| Error::Unavailable)?;
    result.await.map_err(|_| Error::Unavailable)?
}

/// One explicit opt-in for a named website store. Clones share the same
/// provider, live views and outstanding requests. Dropping a picker cancels it.
#[derive(Clone)]
pub struct PasswordProfile(Rc<Profile>);

struct Profile {
    store: WebsiteStoreId,
    storage: Arc<Storage>,
    fill_auth: Cell<ReadAuth>,
    views: RefCell<HashMap<WebViewHandle, Weak<Attachment>>>,
    #[cfg(test)]
    simulate_verification: RefCell<Option<SimulatedVerification>>,
}

impl PasswordProfile {
    /// Open the built-in vault for an explicitly opted-in named store.
    /// Supply the same private application directory on each launch.
    /// Use [Self::accounts] to manage records manually. A web login cannot
    /// populate the vault.
    pub fn new(store: WebsiteStoreId, directory: impl AsRef<Path>) -> Result<Self, PasswordError> {
        Self::open(store, directory.as_ref(), None)
    }

    /// Explicitly choose trusted custom storage on the first opt-in, or
    /// reopen the same choice. Changing storage requires a separate migration.
    pub fn with_provider(
        store: WebsiteStoreId,
        directory: impl AsRef<Path>,
        provider: Arc<dyn PasswordProvider>,
    ) -> Result<Self, PasswordError> {
        Self::open(store, directory.as_ref(), Some(provider))
    }

    fn open(
        store: WebsiteStoreId,
        directory: &Path,
        provider: Option<Arc<dyn PasswordProvider>>,
    ) -> Result<Self, Error> {
        Ok(Self(Rc::new(Profile {
            store,
            storage: Arc::new(Storage::open(directory, store, provider)?),
            fill_auth: Cell::new(ReadAuth::Verify),
            views: RefCell::default(),
            #[cfg(test)]
            simulate_verification: RefCell::default(),
        })))
    }

    /// The persistent website store this opt-in is reserved for.
    pub fn store(&self) -> WebsiteStoreId {
        self.0.store
    }

    pub(crate) fn uses_builtin_vault(&self) -> bool {
        self.0.storage.provider.is_none()
    }

    fn access(&self, scope: Scope, window: isize) -> Access {
        Access {
            storage: self.0.storage.clone(),
            scope,
            window,
            #[cfg(test)]
            simulate_verification: self.0.simulate_verification.borrow().clone(),
        }
    }

    pub(crate) fn attach(&self, view: WebViewHandle, target: Target) -> Rc<Attachment> {
        let attachment = Rc::new(Attachment {
            profile: self.clone(),
            view,
            target,
            latest: RefCell::default(),
        });
        self.0
            .views
            .borrow_mut()
            .insert(view, Rc::downgrade(&attachment));
        attachment
    }

    fn attached(&self, view: WebViewHandle) -> Result<Rc<Attachment>, Error> {
        self.0
            .views
            .borrow()
            .get(&view)
            .and_then(Weak::upgrade)
            .ok_or(Error::Unavailable)
    }
}

pub(crate) struct Target {
    pub window: isize,
    pub recognize: Box<dyn Fn() -> Result<crate::PasswordAutofillFuture, Error>>,
    pub pending: Box<dyn Fn() -> Option<std::sync::Weak<()>>>,
    pub retire: Box<dyn Fn()>,
}

pub(crate) struct Attachment {
    profile: PasswordProfile,
    view: WebViewHandle,
    target: Target,
    latest: RefCell<Weak<()>>,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let mut views = self.profile.0.views.borrow_mut();
        if views
            .get(&self.view)
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            views.remove(&self.view);
        }
    }
}

impl Attachment {
    fn reserve(&self) -> Rc<()> {
        let token = Rc::new(());
        self.latest.replace(Rc::downgrade(&token));
        token
    }

    fn start(self: &Rc<Self>, origin: &str, token: Rc<()>) -> Result<Operation, Error> {
        if !self.latest.borrow().ptr_eq(&Rc::downgrade(&token)) {
            return Err(Error::Stale);
        }
        let scope = Scope::new(self.profile.store(), origin)?;
        Ok(Operation {
            owner: Rc::downgrade(self),
            token,
            access: self.profile.access(scope, self.target.window),
        })
    }
}

struct Operation {
    owner: Weak<Attachment>,
    token: Rc<()>,
    access: Access,
}

impl Operation {
    fn current(&self) -> Result<Rc<Attachment>, Error> {
        let owner = self.owner.upgrade().ok_or(Error::Stale)?;
        if !owner.latest.borrow().ptr_eq(&Rc::downgrade(&self.token)) {
            return Err(Error::Stale);
        }
        Ok(owner)
    }

    fn choice(&self, account: &super::Login) -> PasswordChoice {
        PasswordChoice {
            label: account.label.clone(),
            token: Rc::downgrade(&self.token),
        }
    }

    fn check(&self, choice: &PasswordChoice) -> Result<(), Error> {
        self.current()?;
        if !choice.token.ptr_eq(&Rc::downgrade(&self.token)) {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

/// A display label and a one-use selection scoped to its originating request.
pub struct PasswordChoice {
    token: Weak<()>,
    label: String,
}

impl PasswordChoice {
    /// Account name for the native picker. Keep it out of logs.
    pub fn label(&self) -> &str {
        &self.label
    }
}
